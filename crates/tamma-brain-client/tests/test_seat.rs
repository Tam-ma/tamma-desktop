//! Owner-made test seats (benchmarks): signing in without a browser with a one-time
//! enrollment code, bound to the device key made in this data folder, then refreshing with a
//! key proof. Runs against the loopback mock identity portal and mock Brain; every key is
//! generated at runtime and nothing touches the OS keychain.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::auth_flow::auth_paths;
use tamma_brain_client::mock::{MockBrain, SeatLedger};
use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
use tamma_brain_client::protocol::ExactCall;
use tamma_brain_client::seat_vault::{DEVICE_SEED_ITEM, SESSION_ITEM};
use tamma_brain_client::SeatVault as _;
use tamma_brain_client::{
    BrainClientError, BrainConfig, BrainService, CallOutcome, ConfigureParams,
    EnrollTestSeatParams, ExactCallExecutor, RetryPolicy, RunStartParams, StepContext,
};

const MARKER: &str = "SENTINEL-test-seat";

#[derive(Debug, Default)]
struct Pass;

impl ExactCallExecutor for Pass {
    fn execute(&self, _ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        match call {
            ExactCall::VerifyGate { .. } => CallOutcome {
                tests_passed: Some(true),
                lint_passed: Some(true),
                ..Default::default()
            },
            _ => CallOutcome::default(),
        }
    }
}

struct Rig {
    dir: tempfile::TempDir,
    brain: MockBrain,
    auth: MockAuthServer,
    svc: BrainService,
}

fn config(dir: &std::path::Path, auth: &MockAuthServer, borrowed: bool) -> BrainConfig {
    let mut cfg = BrainConfig::new(dir.join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.borrowed_seat = borrowed;
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    cfg
}

async fn rig(opts: MockAuthOptions) -> Rig {
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), MARKER)
        .await
        .unwrap();
    let auth = MockAuthServer::start(ledger, opts).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path(), &auth, false), Arc::new(Pass)).unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(brain.url()),
        engine: None,
    })
    .unwrap();
    Rig {
        dir,
        brain,
        auth,
        svc,
    }
}

fn params(code: &str) -> EnrollTestSeatParams {
    serde_json::from_value(json!({"enrollment_code": code, "label": "bench setup 2"})).unwrap()
}

fn run_params() -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": "feature.v1",
        "issue": {"title": "Fix retry loop", "summary": "Backoff never resets"},
        "wait": true,
    }))
    .unwrap()
}

fn files_under(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// A keychain item of the rig's data folder (`""` when absent).
fn stored(r: &Rig, item: &str) -> String {
    tamma_brain_client::MemorySeatVault::for_dir(&r.dir.path().join("brain"))
        .get(item)
        .unwrap()
        .map(|v| v.as_str().to_owned())
        .unwrap_or_default()
}

fn file_contains(path: &std::path::Path, needle: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

#[tokio::test]
async fn a_code_signs_the_test_seat_in_binds_this_device_key_and_registers_it() {
    let r = rig(MockAuthOptions::default()).await;
    let code = r.auth.issue_enrollment_code();
    assert_eq!(r.auth.enrollment_codes(), std::slice::from_ref(&code));
    let v = r.svc.enroll_test_seat(params(&code)).await.unwrap();
    assert_eq!(v["test_seat"], true);
    assert_eq!(v["signed_in"], true);
    assert_eq!(v["seat_tier"], "pro");
    assert_eq!(v["device_registered"], true, "{v}");
    assert_eq!(r.auth.count(auth_paths::TEST_SEAT_ENROLL), 1);

    // The seat is bound to this folder's device key: the mock portal checked the proof against
    // the thumbprint, and the Brain registered the same device id.
    let device_id = v["device_id"].as_str().unwrap();
    assert_eq!(r.auth.started_device_ids(), vec![device_id.to_owned()]);
    let seat = r.auth.minted_seats().pop().unwrap();
    let claims: Value = serde_json::from_slice(
        &tamma_brain_client::device::b64d(seat.split('.').nth(1).unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(claims["test_seat"], true);

    // Nothing secret comes back, and the code is stored nowhere.
    let text = v.to_string();
    for s in [&code, &seat, &r.auth.minted_refresh()[0]] {
        assert!(!text.contains(s.as_str()), "a secret leaked into {text}");
    }
    let mut files = Vec::new();
    files_under(r.dir.path(), &mut files);
    assert!(!files.is_empty());
    for f in &files {
        assert!(!file_contains(f, &code), "the code was written to {f:?}");
    }
    // Seat and refresh values and the device key live only in the keychain, as after a
    // browser sign-in: never in a file.
    let session = stored(&r, SESSION_ITEM);
    assert!(session.contains(&seat));
    let seed = stored(&r, DEVICE_SEED_ITEM);
    assert!(!seed.is_empty());
    for f in &files {
        for s in [&seat, &r.auth.minted_refresh()[0], &seed] {
            assert!(!file_contains(f, s), "a secret was written to {f:?}");
        }
        let name = f.file_name().unwrap().to_string_lossy();
        assert!(name != "session.dat" && name != "device.key", "{f:?}");
    }

    // Single use: the same code again is refused as a bad code.
    let e = r.svc.enroll_test_seat(params(&code)).await.unwrap_err();
    assert!(matches!(e, BrainClientError::Invalid(_)), "{e:?}");
    assert!(!e.to_string().contains(&code));
}

#[tokio::test]
async fn a_test_seat_refreshes_with_a_key_proof_and_keeps_working() {
    let r = rig(MockAuthOptions {
        seat_lifetime_ms: 30_000,
        ..Default::default()
    })
    .await;
    let code = r.auth.issue_enrollment_code();
    r.svc.enroll_test_seat(params(&code)).await.unwrap();
    r.auth.set_seat_lifetime_ms(3_600_000);

    // The seat is within a minute of expiry: the next Brain call refreshes it first, with a
    // proof the mock portal insists on for a test seat.
    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    // (Registering the device right after enrolment may already have refreshed it once.)
    let refreshes = r.auth.count(auth_paths::TOKEN_REFRESH);
    assert!(refreshes >= 1);
    assert_eq!(
        r.auth.refresh_proofs(),
        refreshes,
        "every refresh carried a proof"
    );
    assert!(r
        .auth
        .seen()
        .iter()
        .filter(|s| s.path == auth_paths::TOKEN_REFRESH)
        .all(|s| s.status == 200));
    let rots = r.auth.minted_refresh();
    assert!(stored(&r, SESSION_ITEM).contains(rots.last().unwrap().as_str()));
    assert!(!r.auth.reuse_detected());
}

#[tokio::test]
async fn a_revoked_device_id_is_rotated_once_and_the_same_code_still_works() {
    let r = rig(MockAuthOptions::default()).await;
    let first = r.svc.status().unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned();
    r.auth.tombstone_device(&first);
    let code = r.auth.issue_enrollment_code();
    let v = r.svc.enroll_test_seat(params(&code)).await.unwrap();
    assert_eq!(v["signed_in"], true);
    assert_ne!(v["device_id"].as_str().unwrap(), first);
    assert_eq!(r.auth.count(auth_paths::TEST_SEAT_ENROLL), 2);
}

#[tokio::test]
async fn a_malformed_code_or_a_borrowed_seat_is_refused_before_any_request() {
    let r = rig(MockAuthOptions::default()).await;
    for bad in [
        "",
        "tse_short",
        "not-a-code-at-all-but-long-enough-to-be-47-chars",
    ] {
        let e = r.svc.enroll_test_seat(params(bad)).await.unwrap_err();
        assert!(matches!(e, BrainClientError::Invalid(_)), "{e:?}");
    }
    let code = r.auth.issue_enrollment_code();
    let borrowed = BrainService::open(config(r.dir.path(), &r.auth, true), Arc::new(Pass)).unwrap();
    let e = borrowed.enroll_test_seat(params(&code)).await.unwrap_err();
    assert_eq!(e, BrainClientError::BorrowedSeat);
    assert!(r.auth.seen().is_empty(), "no request reached the portal");
    assert_eq!(r.brain.request_count(), 0);
}

#[tokio::test]
async fn the_code_is_redacted_from_the_params_debug() {
    let p = params("tse_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    let shown = format!("{p:?}");
    assert!(!shown.contains("tse_"), "{shown}");
}

#[tokio::test]
async fn a_free_test_seat_auto_registers_on_lite_and_starts_a_lite_run() {
    use tamma_brain_client::protocol::SeatTier;
    let r = rig(MockAuthOptions {
        seat_tier: SeatTier::Free,
        tamma_ai_enabled: true,
        ..Default::default()
    })
    .await;
    let code = r.auth.issue_enrollment_code();
    let v = r.svc.enroll_test_seat(params(&code)).await.unwrap();
    assert_eq!(v["test_seat"], true);
    assert_eq!(v["signed_in"], true);
    assert_eq!(v["seat_tier"], "free", "{v}");
    assert_eq!(v["tamma_ai_entitled"], true, "{v}");
    assert_eq!(v["engine"], "lite", "{v}");
    assert_eq!(v["device_registered"], true, "{v}");
    assert_eq!(r.brain.count("/v1/devices/register"), 1);
    assert_eq!(r.brain.count("/v1/lite/devices/register"), 0);

    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(r.brain.count("/v1/workflows/start"), 1);
    assert_eq!(r.brain.count("/v1/lite/workflows/start"), 0);
}

#[tokio::test]
async fn a_free_test_seat_enrolled_before_enable_and_consent_registers_and_runs_on_lite() {
    use tamma_brain_client::protocol::SeatTier;
    use tamma_brain_client::Engine;

    // Order A: enroll -> enable (no consent yet) -> engine lite -> accept_workflow_consent (local)
    // -> retry configure_and_register(tamma_ai_enabled: true) -> run_start.
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), MARKER)
        .await
        .unwrap();
    let auth = MockAuthServer::start(
        ledger,
        MockAuthOptions {
            seat_tier: SeatTier::Free,
            tamma_ai_enabled: true,
            brain_url: Some(brain.url()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path(), &auth, false), Arc::new(Pass)).unwrap();
    let code = auth.issue_enrollment_code();
    let enrolled = svc.enroll_test_seat(params(&code)).await.unwrap();
    assert_eq!(enrolled["signed_in"], true);
    assert_eq!(enrolled["seat_tier"], "free");
    assert_eq!(enrolled["tamma_ai_entitled"], true, "{enrolled}");
    assert_eq!(enrolled["device_registered"], false, "{enrolled}");
    assert_eq!(brain.request_count(), 0, "Tamma AI is OFF");

    let enabled = svc
        .configure_and_register(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: None,
            engine: None,
        })
        .await
        .unwrap();
    assert_eq!(enabled["tamma_ai_enabled"], true);
    assert_eq!(enabled["device_registered"], false);
    assert_eq!(brain.request_count(), 0, "consent not yet accepted");

    let eng = svc
        .configure_and_register(ConfigureParams {
            tamma_ai_enabled: None,
            brain_url: None,
            engine: Some(Engine::Lite),
        })
        .await
        .unwrap();
    assert_eq!(eng["device_registered"], false);
    assert_eq!(brain.request_count(), 0, "consent still not accepted");

    let consent = svc.accept_workflow_consent().unwrap();
    assert_eq!(consent["accepted"], true, "{consent}");
    assert_eq!(brain.request_count(), 0, "consent is pure local state");

    // Retrying `configure_and_register(tamma_ai_enabled: Some(true))` after consent registers.
    let retried = svc
        .configure_and_register(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: None,
            engine: None,
        })
        .await
        .unwrap();
    assert_eq!(retried["device_registered"], true, "{retried}");
    assert_eq!(brain.count("/v1/devices/register"), 1);
    assert_eq!(brain.count("/v1/lite/devices/register"), 0);

    let run = svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(brain.count("/v1/workflows/start"), 1);
    assert_eq!(brain.count("/v1/lite/workflows/start"), 0);

    // Order B: enroll -> workflow-consent -> brain-configure --tamma-ai on -> run_start.
    let dir2 = tempfile::tempdir().unwrap();
    let svc2 = BrainService::open(config(dir2.path(), &auth, false), Arc::new(Pass)).unwrap();
    let before = brain.request_count();
    let code2 = auth.issue_enrollment_code();
    svc2.enroll_test_seat(params(&code2)).await.unwrap();
    assert_eq!(brain.request_count(), before, "Tamma AI is OFF");

    let consent2 = svc2.accept_workflow_consent().unwrap();
    assert_eq!(consent2["accepted"], true);
    assert_eq!(brain.request_count(), before, "Tamma AI is still OFF");

    let enabled2 = svc2
        .configure_and_register(ConfigureParams {
            tamma_ai_enabled: Some(true),
            brain_url: None,
            engine: None,
        })
        .await
        .unwrap();
    assert_eq!(enabled2["device_registered"], true, "{enabled2}");
    assert_eq!(enabled2["engine"], "lite", "{enabled2}");
    assert_eq!(brain.count("/v1/devices/register"), 2);
    assert_eq!(brain.count("/v1/lite/devices/register"), 0);

    let run2 = svc2.run_start(run_params()).await.unwrap();
    assert_eq!(run2["status"], "completed", "{run2}");
    assert_eq!(brain.count("/v1/workflows/start"), 2);
    assert_eq!(brain.count("/v1/lite/workflows/start"), 0);
}

#[tokio::test]
async fn enroll_and_register_without_consent_never_refresh_near_expiry_seat() {
    use tamma_brain_client::protocol::SeatTier;
    use tamma_brain_client::RegisterParams;

    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), MARKER)
        .await
        .unwrap();
    let auth = MockAuthServer::start(
        ledger,
        MockAuthOptions {
            seat_tier: SeatTier::Free,
            tamma_ai_enabled: true,
            // Inside the 60 s refresh window: calling `client.route().await` would hit
            // `/api/v1/token/refresh` unless consent is checked first.
            seat_lifetime_ms: 30_000,
            brain_url: Some(brain.url()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(config(dir.path(), &auth, false), Arc::new(Pass)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: None,
        engine: None,
    })
    .unwrap();

    // No workflow consent yet: enroll must not call the Brain or refresh the near-expiry seat.
    let code = auth.issue_enrollment_code();
    let enrolled = svc.enroll_test_seat(params(&code)).await.unwrap();
    assert_eq!(enrolled["signed_in"], true);
    assert_eq!(enrolled["device_registered"], false);
    assert_eq!(auth.count(auth_paths::TOKEN_REFRESH), 0);
    assert_eq!(brain.request_count(), 0);

    // Direct `register_device` without consent must also fail locally before refreshing.
    let err = svc
        .register_device(RegisterParams::default())
        .await
        .unwrap_err();
    assert_eq!(err, BrainClientError::ConsentRequired);
    assert_eq!(auth.count(auth_paths::TOKEN_REFRESH), 0);
    assert_eq!(brain.request_count(), 0);
}
