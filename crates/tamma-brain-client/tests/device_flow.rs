//! Wave 16B loopback suite: one-click browser sign-in (RFC 8628 device flow) against the mock
//! Tamma Desktop identity portal, automatic device registration on the mock Brain, silent
//! seat refresh (before expiry and after a `401`), sign-out revocation, and strict
//! non-disclosure of the device code, seat value and refresh value.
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
use tamma_brain_client::{
    BrainClientError, BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor,
    LoginIdParams, LoginStartParams, MemorySeatVault, RegisterParams, RetryPolicy, RevokeParams,
    RunPendingParams, RunRespondParams, RunStartParams, SeatVault, StepContext, BORROWED_SEAT,
};

const MARKER: &str = "SENTINEL-16b-device-flow";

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

async fn rig(opts: MockAuthOptions, paid: bool) -> Rig {
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), MARKER)
        .await
        .unwrap();
    let auth = MockAuthServer::start(ledger, opts).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(20),
    };
    let svc = BrainService::open(cfg, Arc::new(Pass)).unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(paid),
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

fn start(label: Option<&str>) -> LoginStartParams {
    LoginStartParams {
        label: label.map(str::to_owned),
    }
}

fn id(v: &Value) -> LoginIdParams {
    LoginIdParams {
        login_id: v["login_id"].as_str().map(str::to_owned),
    }
}

async fn wait_for(svc: &BrainService, login: &Value, want: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let v = svc.login_status(id(login)).unwrap();
        if v["status"] == want {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "sign-in never reached {want}: {v}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until the client itself has rotated and stored the retried sign-in: the login is
/// pending again and carries the denial `reason`. Waiting on the mock's request count instead
/// races the client, which only stores the new pending view after the start response returns.
async fn wait_for_retried(svc: &BrainService, login: &Value, reason: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let v = svc.login_status(id(login)).unwrap();
        if v["status"] == "pending" && v["reason"] == reason {
            return v;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected automatic retry after {reason}; status={v}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn run_params() -> RunStartParams {
    serde_json::from_value(json!({
        "workflow_id": "feature.v1",
        "issue": {"title": "Fix retry loop", "summary": "Backoff never resets"},
        "wait": true,
    }))
    .unwrap()
}

/// Every secret the portal handed out (device codes, seat values, refresh values).
fn secrets(auth: &MockAuthServer) -> Vec<String> {
    let mut all = auth.device_codes();
    all.extend(auth.minted_seats());
    all.extend(auth.minted_refresh());
    assert!(!all.is_empty());
    all
}

fn assert_no_secrets(auth: &MockAuthServer, v: &Value) {
    let text = v.to_string();
    for s in secrets(auth) {
        assert!(!text.contains(&s), "a sign-in secret leaked into {text}");
    }
    for banned in ["device_code", "seat_jwt", "refresh_token"] {
        assert!(!text.contains(banned), "{banned} field in {text}");
    }
}

fn file_contains(path: &std::path::Path, needle: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

/// The rig's in-memory keychain (the test binary's stand-in for the OS keychain).
fn vault(r: &Rig) -> Arc<MemorySeatVault> {
    MemorySeatVault::for_dir(&r.dir.path().join("brain"))
}

/// A keychain item's value (`""` when absent).
fn item(r: &Rig, name: &str) -> String {
    vault(r)
        .get(name)
        .unwrap()
        .map(|v| v.as_str().to_owned())
        .unwrap_or_default()
}

/// No legacy secret file, revoked or not, is anywhere in the data folder.
fn assert_no_secret_files(brain_dir: &std::path::Path) {
    for entry in std::fs::read_dir(brain_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with("session.dat") && !name.starts_with("device.key"),
            "{name} must never be written"
        );
    }
}

async fn signed_in(r: &Rig) -> Value {
    let login = r.svc.login_start(start(Some("CI laptop"))).await.unwrap();
    assert!(r.auth.approve_latest());
    wait_for(&r.svc, &login, "completed").await
}

#[tokio::test]
async fn device_flow_signs_in_registers_the_device_and_runs() {
    let r = rig(MockAuthOptions::default(), true).await;
    let login = r.svc.login_start(start(Some("CI laptop"))).await.unwrap();
    assert_eq!(login["status"], "pending");
    assert!(login["login_id"].as_str().unwrap().starts_with("login-"));
    let code = r.auth.latest_user_code().unwrap();
    assert_eq!(login["user_code"], code.as_str());
    assert_eq!(
        login["verification_uri"],
        format!("{}/device", r.auth.url())
    );
    assert_eq!(
        login["verification_uri_complete"],
        format!("{}/device?user_code={code}", r.auth.url())
    );
    assert!(login["expires_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(r.auth.labels(), vec![Some("CI laptop".to_owned())]);

    // One flow at a time: starting again returns the pending one.
    let again = r.svc.login_start(start(None)).await.unwrap();
    assert_eq!(again["login_id"], login["login_id"]);
    assert_eq!(r.auth.count(auth_paths::DEVICE_START), 1);

    let st = r.svc.status().unwrap();
    assert_eq!(st["active_login"]["status"], "pending");
    assert_eq!(st["auth_url"], r.auth.url());
    assert_eq!(st["auth_url_source"], "env");
    assert_eq!(st["signed_in"], false);

    // The poller honours slow_down, then the user approves in the browser.
    r.auth.slow_down_latest();
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(r.svc.login_status(id(&login)).unwrap()["status"], "pending");
    assert!(r.auth.approve_latest());
    let done = wait_for(&r.svc, &login, "completed").await;
    assert_eq!(done["seat_tier"], "pro");
    assert_eq!(done["tamma_ai_enabled"], true);
    assert_eq!(done["device_registered"], true, "{done}");
    assert!(done.get("user_code").is_none());
    assert_eq!(r.brain.count("/v1/devices/register"), 1);

    let st = r.svc.status().unwrap();
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["device_registered"], true);
    assert_eq!(st["tamma_ai_entitled"], true);
    assert_eq!(st["seat_tier"], "pro");
    assert_eq!(st["seat_refreshable"], true);
    assert_eq!(st["active_login"]["status"], "completed");

    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert!(r.brain.fan_in_verified());
    // No refresh was needed for a fresh, long-lived seat.
    assert_eq!(r.auth.count(auth_paths::TOKEN_REFRESH), 0);

    // Nothing secret in any response, in SQLite or anywhere on disk: the sign-in and the
    // device key are in the keychain only.
    for v in [&login, &again, &done, &st, &run] {
        assert_no_secrets(&r.auth, v);
    }
    let brain_dir = r.dir.path().join("brain");
    assert_no_secret_files(&brain_dir);
    let seed = item(&r, DEVICE_SEED_ITEM);
    assert!(!seed.is_empty());
    for entry in std::fs::read_dir(&brain_dir).unwrap().flatten() {
        let path = entry.path();
        assert!(!file_contains(&path, &seed), "device key on disk");
        for s in secrets(&r.auth) {
            assert!(
                !file_contains(&path, &s),
                "secret on disk in {}",
                path.display()
            );
        }
    }
    let session = item(&r, SESSION_ITEM);
    for dc in r.auth.device_codes() {
        assert!(!session.contains(&dc), "device code persisted");
    }
    // Positive control: the keychain item holds the sign-in.
    assert!(session.contains(&r.auth.minted_refresh()[0]));
}

#[tokio::test]
async fn sign_in_while_free_contacts_only_the_portal() {
    let r = rig(MockAuthOptions::default(), false).await;
    let done = signed_in(&r).await;
    assert_eq!(done["device_registered"], false);
    assert_eq!(done["tamma_ai_enabled"], true);
    let st = r.svc.status().unwrap();
    assert_eq!(st["mode"], "free_basic_local");
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["tamma_ai_entitled"], true);
    let e = r.svc.run_start(run_params()).await.unwrap_err();
    assert_eq!(e, BrainClientError::TammaAiDisabled);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        r.brain.request_count(),
        0,
        "Free mode must not reach the Brain"
    );
}

#[tokio::test]
async fn denied_expired_and_cancelled_sign_ins() {
    let r = rig(MockAuthOptions::default(), true).await;

    let a = r.svc.login_start(start(None)).await.unwrap();
    assert!(r.auth.deny_latest());
    let v = wait_for(&r.svc, &a, "denied").await;
    assert!(v.get("verification_uri").is_none());

    let b = r.svc.login_start(start(None)).await.unwrap();
    assert_ne!(a["login_id"], b["login_id"]);
    assert!(r.auth.expire_latest());
    wait_for(&r.svc, &b, "expired").await;
    // The finished sign-in is no longer addressable once a newer one exists.
    let e = r.svc.login_status(id(&a)).unwrap_err();
    assert_eq!(e.stable_code(), "BRAIN.NOT_FOUND");

    let c = r.svc.login_start(start(None)).await.unwrap();
    let v = r.svc.login_cancel(id(&c)).unwrap();
    assert_eq!(v["status"], "cancelled");
    assert_eq!(v["cancelled"], true);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let polls = r.auth.count(auth_paths::DEVICE_POLL);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        r.auth.count(auth_paths::DEVICE_POLL),
        polls,
        "poller stopped"
    );
    assert_eq!(r.svc.login_cancel(id(&c)).unwrap()["cancelled"], false);

    for v in [&a, &b, &c] {
        assert_no_secrets(&r.auth, v);
    }
    let st = r.svc.status().unwrap();
    assert_eq!(st["signed_in"], false);
    assert_eq!(r.brain.request_count(), 0);
}

#[tokio::test]
async fn untrusted_verification_links_are_rejected() {
    for bad in [
        "http://portal.example/device",
        // A well-formed link on another origin than the portal.
        "https://portal.example/device",
        "https://portal.example/device?device_code=x",
        "https://portal.example/device?access_token=x",
        "javascript:alert(1)",
    ] {
        let r = rig(
            MockAuthOptions {
                verification_uri_override: Some(bad.to_owned()),
                ..Default::default()
            },
            true,
        )
        .await;
        let e = r.svc.login_start(start(None)).await.unwrap_err();
        assert_eq!(e.stable_code(), "BRAIN.INVALID_URL", "{bad}");
        assert!(r.svc.status().unwrap()["active_login"].is_null());
    }
}

/// A refresh after a `401` that moves the seat from paid to free: the start chosen for the
/// full Brain is not sent again with the free seat (the edge router would take it to Lite),
/// and the registration made with the full Brain no longer counts.
#[tokio::test]
async fn a_refresh_that_moves_the_seat_to_free_does_not_resend_the_start() {
    let r = rig(MockAuthOptions::default(), true).await;
    let done = signed_in(&r).await;
    assert_eq!(done["device_registered"], true, "{done}");
    r.auth
        .set_seat_tier(tamma_brain_client::protocol::SeatTier::Free);
    let current = r.auth.minted_seats().last().cloned().unwrap();
    r.brain.ledger().revoke(&current);

    let e = r.svc.run_start(run_params()).await.unwrap_err();
    assert!(e.is_unauthorized(), "{e:?}");
    assert_eq!(r.auth.count(auth_paths::TOKEN_REFRESH), 1);
    let starts: Vec<u16> = r
        .brain
        .seen()
        .iter()
        .filter(|s| s.path == "/v1/workflows/start")
        .map(|s| s.status)
        .collect();
    assert_eq!(starts, vec![401], "sent once, with the old seat only");
    let st = r.svc.status().unwrap();
    assert_eq!(st["seat_tier"], "free", "{st}");
    assert_eq!(st["engine"], "lite", "{st}");
    assert_eq!(st["device_registered"], false, "{st}");
    assert_eq!(st["full_registered"], false, "{st}");
    let before = r.brain.request_count();
    let e = r.svc.run_start(run_params()).await.unwrap_err();
    assert_eq!(e.stable_code(), "BRAIN.DEVICE_NOT_REGISTERED", "{e:?}");
    assert_eq!(r.brain.request_count(), before);
}

#[tokio::test]
async fn seats_refresh_silently_before_expiry_and_after_a_401() {
    // The first seat expires within the refresh window.
    let r = rig(
        MockAuthOptions {
            seat_lifetime_ms: 30_000,
            ..Default::default()
        },
        true,
    )
    .await;
    signed_in(&r).await;
    r.auth.set_seat_lifetime_ms(3_600_000);

    // Before expiry: refreshed once, rotated value persisted, run succeeds.
    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(r.auth.count(auth_paths::TOKEN_REFRESH), 1);
    let session = item(&r, SESSION_ITEM);
    let rots = r.auth.minted_refresh();
    assert!(session.contains(rots.last().unwrap().as_str()));
    assert!(!session.contains(&rots[0]), "rotated value replaced");
    assert_no_secret_files(&r.dir.path().join("brain"));

    // After a 401 (seat expired server-side): refreshed once and retried.
    let current = r.auth.minted_seats().last().cloned().unwrap();
    r.brain.ledger().revoke(&current);
    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(r.auth.count(auth_paths::TOKEN_REFRESH), 2);
    assert!(
        r.brain.seen().iter().any(|s| s.status == 401),
        "the Brain rejected the expired seat once"
    );
    assert!(
        !r.auth.reuse_detected(),
        "a refresh value was never presented twice"
    );
    assert_eq!(r.svc.status().unwrap()["seat_tier"], "pro");
    assert_no_secrets(&r.auth, &r.svc.status().unwrap());
}

/// An expired run token is the run's refusal, not the seat's: no seat refresh (which would
/// spend the single-use refresh value) and no second request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_run_token_is_not_retried_after_a_seat_refresh() {
    let r = rig(MockAuthOptions::default(), true).await;
    signed_in(&r).await;
    let started = r
        .svc
        .run_start(
            serde_json::from_value(json!({
                "workflow_id": "await-human.v1",
                "issue": {"title": "Fix retry loop", "summary": ""},
                "wait": false,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_owned();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let wait = loop {
        let p = r
            .svc
            .run_pending(RunPendingParams {
                run_id: Some(run.clone()),
            })
            .unwrap();
        if let Some(w) = p["pending"].as_array().and_then(|a| a.first()).cloned() {
            break w;
        }
        assert!(tokio::time::Instant::now() < deadline, "never asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let refreshes = r.auth.count(auth_paths::TOKEN_REFRESH);
    let responds = r.brain.count("/v1/workflows/respond");
    r.brain.inject(
        "/v1/workflows/respond",
        401,
        tamma_brain_client::protocol::ErrorCode::RunTokenExpired,
    );
    let answer: RunRespondParams = serde_json::from_value(json!({
        "run_id": run, "wait_id": wait["wait_id"], "choice": "reject", "answered_by": "user",
    }))
    .unwrap();
    let e = r.svc.run_respond(answer).await.unwrap_err();
    assert_eq!(e.http_status(), Some(401));
    assert_eq!(
        r.auth.count(auth_paths::TOKEN_REFRESH),
        refreshes,
        "no seat refresh"
    );
    assert_eq!(
        r.brain.count("/v1/workflows/respond"),
        responds + 1,
        "sent once"
    );
}

#[tokio::test]
async fn logout_revokes_the_refresh_value_and_clears_the_session() {
    let r = rig(MockAuthOptions::default(), true).await;
    signed_in(&r).await;
    let v = r.svc.logout().await.unwrap();
    assert_eq!(v["revoked"], true);
    assert_eq!(v["signed_out"], true);
    assert_eq!(v["signed_in"], false);
    assert_eq!(v["device_registered"], false);
    assert_eq!(v["seat_tier"], "free");
    assert_eq!(r.auth.revoked_count(), 1);
    assert!(
        !vault(&r).contains(SESSION_ITEM),
        "sign-out clears the keychain"
    );
    assert_no_secret_files(&r.dir.path().join("brain"));
    assert_no_secrets(&r.auth, &v);
    let e = r.svc.run_start(run_params()).await.unwrap_err();
    assert_eq!(e.stable_code(), "BRAIN.NOT_SIGNED_IN");

    let v = r.svc.logout().await.unwrap();
    assert_eq!(v["revoked"], false);
    assert_eq!(v["signed_out"], false);
    assert_eq!(r.auth.count(auth_paths::TOKEN_REVOKE), 1);
}

fn archived_files(brain_dir: &std::path::Path, prefix: &str) -> Vec<std::path::PathBuf> {
    let mut out: Vec<_> = std::fs::read_dir(brain_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix))
        })
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn sign_out_then_sign_in_succeeds_with_new_device_id_and_archives_old_files() {
    let r = rig(
        MockAuthOptions {
            email: Some("ada@example.com".into()),
            ..Default::default()
        },
        true,
    )
    .await;
    let brain_dir = r.dir.path().join("brain");
    let old_status = r.svc.status().unwrap();
    let old_device_id = old_status["device_id"].as_str().unwrap().to_owned();
    let old_thumb = old_status["key_thumbprint"].as_str().unwrap().to_owned();
    let old_json_bytes = std::fs::read(brain_dir.join("device.json")).unwrap();
    let old_seed = item(&r, DEVICE_SEED_ITEM);

    let first = signed_in(&r).await;
    assert_eq!(first["email"], "ada@example.com");

    // Sign out: revokes the old device at the portal, archives old device files, and creates a new identity.
    let out = r.svc.logout().await.unwrap();
    assert_eq!(out["signed_out"], true);
    assert_eq!(out["revoked"], true);
    let new_device_id = out["device_id"].as_str().unwrap().to_owned();
    let new_thumb = out["key_thumbprint"].as_str().unwrap().to_owned();
    assert_ne!(
        new_device_id, old_device_id,
        "sign-out must rotate device_id"
    );
    assert_ne!(new_thumb, old_thumb, "sign-out must rotate key pair");

    // The old public record is archived with owner-only permissions; the revoked private key
    // is replaced in the keychain and kept nowhere, and the sign-in is cleared.
    let archived_json = archived_files(&brain_dir, "device.json.revoked-");
    assert_eq!(archived_json.len(), 1, "device.json must be archived");
    assert_eq!(std::fs::read(&archived_json[0]).unwrap(), old_json_bytes);
    let new_seed = item(&r, DEVICE_SEED_ITEM);
    assert!(!new_seed.is_empty() && new_seed != old_seed);
    assert!(!vault(&r).contains(SESSION_ITEM));
    assert_no_secret_files(&brain_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let p = &archived_json[0];
        let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o600,
            "{} must keep owner-only permissions",
            p.display()
        );
    }

    // Signing in again succeeds with the fresh device_id even though the portal tombstoned the old one.
    let second = signed_in(&r).await;
    assert_eq!(second["status"], "completed", "{second}");
    assert_eq!(second["device_registered"], true, "{second}");
    assert_eq!(second["email"], "ada@example.com");
    assert_eq!(
        r.auth.started_device_ids(),
        vec![old_device_id, new_device_id]
    );
    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
}

#[tokio::test]
async fn revoked_device_poll_rotates_and_retries_sign_in_once_without_looping() {
    let r = rig(MockAuthOptions::default(), true).await;
    let brain_dir = r.dir.path().join("brain");
    let old_id = r.svc.status().unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_json = std::fs::read(brain_dir.join("device.json")).unwrap();
    let old_seed = item(&r, DEVICE_SEED_ITEM);

    // Simulate a device already tombstoned on the server (e.g. signed out on v0.1.9).
    r.auth.tombstone_device(&old_id);

    let login = r.svc.login_start(start(Some("CI laptop"))).await.unwrap();
    let first_code = login["user_code"].as_str().unwrap().to_owned();
    assert!(r.auth.approve_latest());

    // The poll receives {status:"denied", reason:"device_revoked"}; client rotates and retries ONCE.
    let pending = wait_for_retried(&r.svc, &login, "device_revoked").await;
    assert_eq!(r.auth.count(auth_paths::DEVICE_START), 2);
    assert_ne!(pending["user_code"].as_str().unwrap(), first_code);

    let rotated_id = r.svc.status().unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(rotated_id, old_id);
    assert_eq!(
        std::fs::read(&archived_files(&brain_dir, "device.json.revoked-")[0]).unwrap(),
        old_json
    );
    assert_ne!(item(&r, DEVICE_SEED_ITEM), old_seed);
    assert_no_secret_files(&brain_dir);

    // Approving the retried sign-in succeeds cleanly.
    assert!(r.auth.approve_latest());
    let done = wait_for(&r.svc, &login, "completed").await;
    assert_eq!(done["device_registered"], true, "{done}");
    assert!(done.get("reason").is_none());

    // No loops: if the retry ALSO fails with device_key_conflict, stop after exactly one retry.
    let starts_before = r.auth.count(auth_paths::DEVICE_START);
    let login2 = r.svc.login_start(start(None)).await.unwrap();
    assert!(r.auth.deny_latest_with_reason("device_key_conflict"));

    wait_for_retried(&r.svc, &login2, "device_key_conflict").await;
    assert_eq!(r.auth.count(auth_paths::DEVICE_START), starts_before + 2);
    assert!(r.auth.deny_latest_with_reason("device_key_conflict"));
    let denied = wait_for(&r.svc, &login2, "denied").await;
    assert_eq!(denied["reason"], "device_key_conflict", "{denied}");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        r.auth.count(auth_paths::DEVICE_START),
        starts_before + 2,
        "must retry at most once (no loops)"
    );
}

#[tokio::test]
async fn user_denial_preserves_reason_without_rotating_or_retrying() {
    let r = rig(MockAuthOptions::default(), true).await;
    let before_id = r.svc.status().unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let login = r.svc.login_start(start(None)).await.unwrap();
    assert!(r.auth.deny_latest_with_reason("user_denied"));
    let denied = wait_for(&r.svc, &login, "denied").await;
    assert_eq!(denied["reason"], "user_denied", "{denied}");
    assert_eq!(r.auth.count(auth_paths::DEVICE_START), 1);
    assert_eq!(r.svc.status().unwrap()["device_id"], before_id);
}

#[tokio::test]
async fn re_registration_after_rotation_still_requires_workflow_consent() {
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), MARKER)
        .await
        .unwrap();
    let auth = MockAuthServer::start(ledger, MockAuthOptions::default())
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    let svc = BrainService::open(cfg, Arc::new(Pass)).unwrap();
    // Note: workflow consent is NOT accepted.
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(brain.url()),
        engine: None,
    })
    .unwrap();

    // Sign in, sign out (rotates identity), then sign in again without consent.
    let login1 = svc.login_start(start(Some("CI laptop"))).await.unwrap();
    assert!(auth.approve_latest());
    let done1 = wait_for(&svc, &login1, "completed").await;
    assert_eq!(done1["device_registered"], false);
    assert_eq!(brain.request_count(), 0);

    let out = svc.logout().await.unwrap();
    assert_eq!(out["revoked"], true);

    let login2 = svc.login_start(start(Some("CI laptop"))).await.unwrap();
    assert!(auth.approve_latest());
    let done2 = wait_for(&svc, &login2, "completed").await;
    assert_eq!(done2["device_registered"], false);
    assert_eq!(
        brain.request_count(),
        0,
        "re-registration after rotation must not bypass workflow consent"
    );

    // Accepting consent then allows registering the new device.
    svc.accept_workflow_consent().unwrap();
    svc.register_device(tamma_brain_client::RegisterParams {
        label: Some("CI laptop".into()),
    })
    .await
    .unwrap();
    assert_eq!(brain.count("/v1/devices/register"), 1);
}

// ── borrowed seat (`TAMMA_BORROWED_SEAT=1`) ─────────────────────────────────────────────────

/// Opens the rig's state as a second app would: the same device files and session, with
/// borrowed-seat mode on or off.
fn reopen(r: &Rig, borrowed: bool) -> BrainService {
    let mut cfg = BrainConfig::new(r.dir.path().join("brain"));
    cfg.auth_url_override = Some(r.auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    cfg.borrowed_seat = borrowed;
    BrainService::open(cfg, Arc::new(Pass)).unwrap()
}

/// The lent seat: the public `device.json`, then the keychain's device key and sign-in.
fn seat_state(r: &Rig) -> Vec<Vec<u8>> {
    vec![
        std::fs::read(r.dir.path().join("brain/device.json")).unwrap(),
        item(r, DEVICE_SEED_ITEM).into_bytes(),
        item(r, SESSION_ITEM).into_bytes(),
    ]
}

#[test]
fn only_exactly_1_turns_borrowed_seat_on() {
    assert!(tamma_brain_client::borrowed_seat_value(Some("1")));
    for off in [
        None,
        Some(""),
        Some("0"),
        Some("true"),
        Some(" 1"),
        Some("1 "),
        Some("yes"),
    ] {
        assert!(!tamma_brain_client::borrowed_seat_value(off), "{off:?}");
    }
}

#[tokio::test]
async fn borrowed_seat_refuses_sign_in_sign_out_and_unlink_without_network_or_file_changes() {
    let r = rig(MockAuthOptions::default(), true).await;
    signed_in(&r).await;
    let brain_dir = r.dir.path().join("brain");
    let before = seat_state(&r);
    let svc = reopen(&r, true);
    let status = svc.status().unwrap();
    assert!(svc.borrowed_seat());
    assert_eq!(status["borrowed_seat"], true);
    assert_eq!(status["signed_in"], true);
    assert_eq!(status["device_registered"], true);
    let device_id = status["device_id"].as_str().unwrap().to_owned();
    let auth_seen = r.auth.seen().len();
    let brain_seen = r.brain.request_count();

    let refused = |e: BrainClientError| {
        assert_eq!(e, BrainClientError::BorrowedSeat);
        assert_eq!(e.stable_code(), BORROWED_SEAT);
        assert_eq!(BORROWED_SEAT, "BRAIN.BORROWED_SEAT");
        assert!(e
            .to_string()
            .contains("another computer's Tamma AI sign-in"));
    };
    refused(svc.login_start(start(Some("bench"))).await.unwrap_err());
    refused(svc.logout().await.unwrap_err());
    refused(
        svc.revoke_device(RevokeParams::default())
            .await
            .unwrap_err(),
    );
    refused(
        svc.revoke_device(RevokeParams {
            device_id: Some(device_id.clone()),
        })
        .await
        .unwrap_err(),
    );

    // Nothing reached the portal or the Brain, and the lent files are untouched.
    assert_eq!(r.auth.seen().len(), auth_seen);
    assert_eq!(r.brain.request_count(), brain_seen);
    assert_eq!(seat_state(&r), before);
    assert!(archived_files(&brain_dir, "device.json.revoked-").is_empty());
    assert_no_secret_files(&brain_dir);
    let after = svc.status().unwrap();
    assert_eq!(after["signed_in"], true);
    assert_eq!(after["device_registered"], true);
    assert_eq!(after["device_id"], device_id.as_str());
    assert!(after["active_login"].is_null());

    // Linking (an idempotent re-register) still works.
    let v = svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    assert_eq!(v["device_id"], device_id.as_str());
    assert_eq!(seat_state(&r)[..2], before[..2]);
}

#[tokio::test]
async fn without_borrowed_seat_a_reopened_app_signs_in_unlinks_and_signs_out_as_before() {
    let r = rig(MockAuthOptions::default(), true).await;
    signed_in(&r).await;
    let brain_dir = r.dir.path().join("brain");
    let svc = reopen(&r, false);
    assert_eq!(svc.status().unwrap()["borrowed_seat"], false);

    let starts = r.auth.started_device_ids().len();
    let login = svc.login_start(start(None)).await.unwrap();
    assert_eq!(login["status"], "pending");
    assert_eq!(r.auth.started_device_ids().len(), starts + 1);
    svc.login_cancel(id(&login)).unwrap();

    let v = svc.revoke_device(RevokeParams::default()).await.unwrap();
    assert_eq!(v["this_device"], true);
    assert_eq!(v["revoked"], true);

    let v = svc.logout().await.unwrap();
    assert_eq!(v["signed_out"], true);
    assert!(!vault(&r).contains(SESSION_ITEM));
    assert_eq!(archived_files(&brain_dir, "device.json.revoked-").len(), 1);
    assert_no_secret_files(&brain_dir);
}

#[tokio::test]
async fn a_borrowed_seat_never_sends_its_refresh_value_near_expiry_or_after_a_401() {
    // The lent session still holds a refresh value, and its seat is due for a refresh.
    let r = rig(
        MockAuthOptions {
            seat_lifetime_ms: 60_300,
            ..Default::default()
        },
        true,
    )
    .await;
    signed_in(&r).await;
    let brain_dir = r.dir.path().join("brain");
    let before = seat_state(&r);
    let svc = reopen(&r, true);
    let status = svc.status().unwrap();
    assert_eq!(status["seat_refreshable"], false);
    let expires = status["seat_expires_at_ms"].as_u64().unwrap();
    tokio::time::sleep(Duration::from_millis(
        expires
            .saturating_sub(60_000)
            .saturating_sub(tamma_brain_client::device::now_ms())
            + 100,
    ))
    .await;

    // Near expiry: the request goes out with the current seat, unrefreshed.
    svc.register_device(RegisterParams::default())
        .await
        .unwrap();
    // After a 401: no refresh either, the request fails.
    let current = r.auth.minted_seats().last().cloned().unwrap();
    r.brain.ledger().revoke(&current);
    assert!(svc
        .register_device(RegisterParams::default())
        .await
        .is_err());

    assert_eq!(r.auth.count(auth_paths::TOKEN_REFRESH), 0);
    assert!(r.auth.presented_refresh().is_empty());
    assert_eq!(seat_state(&r), before);
    assert!(archived_files(&brain_dir, "device.json.revoked-").is_empty());
}

#[tokio::test]
async fn real_free_user_browser_sign_in_auto_registers_on_lite_and_runs() {
    let r = rig(
        MockAuthOptions {
            seat_tier: tamma_brain_client::protocol::SeatTier::Free,
            tamma_ai_enabled: true,
            email: Some("free@example.com".into()),
            ..Default::default()
        },
        true,
    )
    .await;
    let done = signed_in(&r).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["seat_tier"], "free", "{done}");
    assert_eq!(done["tamma_ai_enabled"], true, "{done}");
    assert_eq!(done["device_registered"], true, "{done}");
    assert_eq!(done["email"], "free@example.com", "{done}");
    assert_eq!(r.brain.count("/v1/devices/register"), 1);
    assert_eq!(r.brain.count("/v1/lite/devices/register"), 0);

    let st = r.svc.status().unwrap();
    assert_eq!(st["signed_in"], true, "{st}");
    assert_eq!(st["seat_tier"], "free", "{st}");
    assert_eq!(st["tamma_ai_entitled"], true, "{st}");
    assert_eq!(st["engine"], "lite", "{st}");
    assert_eq!(st["engine_choosable"], false, "{st}");
    assert_eq!(st["device_registered"], true, "{st}");

    let run = r.svc.run_start(run_params()).await.unwrap();
    assert_eq!(run["status"], "completed", "{run}");
    assert_eq!(r.brain.count("/v1/workflows/start"), 1);
    assert_eq!(r.brain.count("/v1/lite/workflows/start"), 0);
}
