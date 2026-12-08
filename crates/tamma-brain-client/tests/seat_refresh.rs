//! Background seat refresh against the loopback identity portal: renews once about a minute
//! before expiry, backs off on `5xx`, stops on `invalid_grant`, never runs for a borrowed seat
//! or without a refresh value, and never presents a refresh value that a request's lazy
//! refresh already presented.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tamma_brain_client::auth_flow::auth_paths;
use tamma_brain_client::device::{now_ms, SeatSession, SessionStore};
use tamma_brain_client::mock::{MockBrain, SeatLedger};
use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
use tamma_brain_client::protocol::ExactCall;
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor, LoginIdParams,
    LoginStartParams, RegisterParams, StepContext,
};
use zeroize::Zeroizing;

#[derive(Debug, Default)]
struct Pass;

impl ExactCallExecutor for Pass {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }
}

/// Seats minted with this lifetime are due for a refresh `DUE_AFTER` after minting (the
/// refresh window is one minute).
const DUE_AFTER_MS: u64 = 600;
const SHORT_LIFETIME_MS: u64 = 60_000 + DUE_AFTER_MS;
const LONG_LIFETIME_MS: u64 = 3_600_000;

struct Rig {
    dir: tempfile::TempDir,
    _brain: MockBrain,
    auth: MockAuthServer,
    svc: Arc<BrainService>,
}

fn cfg(dir: &std::path::Path, auth: &MockAuthServer, borrowed: bool) -> BrainConfig {
    let mut cfg = BrainConfig::new(dir.join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    cfg.refresh_backoff = vec![Duration::from_millis(50), Duration::from_millis(100)];
    cfg.borrowed_seat = borrowed;
    cfg
}

async fn rig() -> Rig {
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), "SENTINEL-seat-refresh")
        .await
        .unwrap();
    let auth = MockAuthServer::start(
        ledger,
        MockAuthOptions {
            seat_lifetime_ms: SHORT_LIFETIME_MS,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(cfg(dir.path(), &auth, false), Arc::new(Pass)).unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(brain.url()),
        engine: None,
    })
    .unwrap();
    Rig {
        dir,
        _brain: brain,
        auth,
        svc: Arc::new(svc),
    }
}

/// Browser sign-in through the mock portal; returns the seat's expiry.
async fn sign_in(svc: &BrainService, auth: &MockAuthServer) -> u64 {
    let login = svc
        .login_start(LoginStartParams { label: None })
        .await
        .unwrap();
    assert!(auth.approve_latest());
    let login_id = login["login_id"].as_str().map(str::to_owned);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let v = svc.login_status(LoginIdParams {
            login_id: login_id.clone(),
        });
        if v.unwrap()["status"] == "completed" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "sign-in never completed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    expiry(svc)
}

fn expiry(svc: &BrainService) -> u64 {
    let v: Value = svc.status().unwrap();
    v["seat_expires_at_ms"].as_u64().unwrap()
}

fn refreshes(auth: &MockAuthServer) -> usize {
    auth.count(auth_paths::TOKEN_REFRESH)
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for: {what}");
}

#[tokio::test]
async fn refreshes_once_about_a_minute_before_expiry() {
    let r = rig().await;
    // Started signed out: the sign-in wakes it.
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    assert_eq!(refreshes(&r.auth), 0);

    eventually("a background refresh", || refreshes(&r.auth) == 1).await;
    assert!(now_ms() < first_expiry, "refreshed before the seat expired");
    eventually("the new seat stored", || expiry(&r.svc) > first_expiry).await;
    assert!(expiry(&r.svc) > now_ms() + LONG_LIFETIME_MS - 60_000);

    // The new seat is far from expiry: nothing more.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(refreshes(&r.auth), 1);
    assert!(!r.auth.reuse_detected());
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_seat_minted_inside_the_refresh_window_is_not_refreshed_back_to_back() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    // Every new seat is due again 600 ms after it is minted.
    eventually("a background refresh", || refreshes(&r.auth) == 1).await;
    eventually("the new seat stored", || expiry(&r.svc) > first_expiry).await;
    tokio::time::sleep(Duration::from_millis(DUE_AFTER_MS + 600)).await;
    assert_eq!(refreshes(&r.auth), 1);
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_busy_portal_is_retried_with_backoff() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    r.auth.fail_refreshes(429, "RATE_LIMITED", 2);

    eventually("refreshed after two refusals", || {
        expiry(&r.svc) > first_expiry
    })
    .await;
    let presented = r.auth.presented_refresh();
    assert_eq!(presented.len(), 3, "two refusals, then one success");
    // A 429 uses nothing up, so the same value is presented again.
    assert!(presented.iter().all(|p| p == &presented[0]));
    assert!(!r.auth.reuse_detected());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(refreshes(&r.auth), 3);
    r.svc.shutdown(Duration::from_secs(3)).await;
}

/// The refresh value is gone after an attempt whose outcome is unknown: the seat stays usable
/// until it expires, nothing sends the value again (background, a request near expiry, or the
/// app after a restart).
async fn assert_never_sent_again(r: &Rig, first_expiry: u64) {
    eventually("one refresh attempt", || refreshes(&r.auth) == 1).await;
    eventually("the refresh value dropped", || {
        r.svc.status().unwrap()["seat_refreshable"] == false
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let v = r.svc.status().unwrap();
    assert_eq!(v["signed_in"], true);
    assert_eq!(expiry(&r.svc), first_expiry);
    // A request with the seat near expiry doesn't send it either.
    r.svc
        .register_device(RegisterParams::default())
        .await
        .unwrap();
    let reopened = BrainService::open(cfg(r.dir.path(), &r.auth, false), Arc::new(Pass)).unwrap();
    assert_eq!(reopened.status().unwrap()["seat_refreshable"], false);
    assert_eq!(refreshes(&r.auth), 1);
    assert_eq!(r.auth.presented_refresh().len(), 1);
    assert!(!r.auth.reuse_detected());
}

#[tokio::test]
async fn a_server_error_is_never_retried_with_the_same_value() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    for status in [500, 502, 503, 504] {
        assert!(!tamma_brain_client::seat_refresh::is_transient(
            &tamma_brain_client::BrainClientError::Api {
                status,
                code: None,
                message: String::new(),
                retry_after_ms: None,
            }
        ));
    }
    r.auth.fail_refreshes(503, "UNAVAILABLE", 5);
    assert_never_sent_again(&r, first_expiry).await;
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_lost_answer_is_never_retried_with_the_same_value() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    // The portal rotates the value, then the answer never arrives.
    r.auth.lose_refresh_answers(1);
    assert_never_sent_again(&r, first_expiry).await;
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn an_unreachable_portal_keeps_the_refresh_value() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    // Nothing is listening: connecting fails, so nothing was sent and the value stays.
    r.auth.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let wait = first_expiry.saturating_sub(60_000).saturating_sub(now_ms()) + 500;
    tokio::time::sleep(Duration::from_millis(wait)).await;
    let v = r.svc.status().unwrap();
    assert_eq!(v["signed_in"], true);
    assert_eq!(v["seat_refreshable"], true);
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn tamma_ai_off_pauses_the_refresh_and_turning_it_on_wakes_it() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    let off = |on: bool| ConfigureParams {
        tamma_ai_enabled: Some(on),
        brain_url: None,
        engine: None,
    };
    r.svc.configure(off(false)).unwrap();
    let wait = first_expiry.saturating_sub(60_000).saturating_sub(now_ms()) + 500;
    tokio::time::sleep(Duration::from_millis(wait)).await;
    assert_eq!(refreshes(&r.auth), 0);

    r.svc.configure(off(true)).unwrap();
    eventually("refreshed once Tamma AI is on", || {
        expiry(&r.svc) > first_expiry
    })
    .await;
    assert_eq!(refreshes(&r.auth), 1);
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn signing_out_cancels_the_scheduled_refresh() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    // Started twice: still one refresher.
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.svc.logout().await.unwrap();
    let wait = first_expiry.saturating_sub(60_000).saturating_sub(now_ms()) + 500;
    tokio::time::sleep(Duration::from_millis(wait)).await;
    assert_eq!(refreshes(&r.auth), 0);
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn shutdown_lets_a_refresh_in_flight_finish_and_keeps_its_value() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    r.auth.set_refresh_delay_ms(500);
    // The refresh starts at the due time and the portal holds it for 500 ms.
    let due = first_expiry - 60_000;
    tokio::time::sleep(Duration::from_millis(due.saturating_sub(now_ms()) + 200)).await;
    assert_eq!(refreshes(&r.auth), 0, "still in flight");
    r.svc.shutdown(Duration::from_secs(3)).await;

    assert_eq!(refreshes(&r.auth), 1);
    let reopened = BrainService::open(cfg(r.dir.path(), &r.auth, false), Arc::new(Pass)).unwrap();
    let v = reopened.status().unwrap();
    assert_eq!(v["seat_refreshable"], true);
    assert!(v["seat_expires_at_ms"].as_u64().unwrap() > first_expiry);
}

#[tokio::test]
async fn invalid_grant_stops_without_a_retry() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.fail_refreshes(400, "INVALID_GRANT", 10);

    eventually("one refresh attempt", || refreshes(&r.auth) == 1).await;
    // Well past every backoff delay: no second attempt with the same value.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(refreshes(&r.auth), 1);
    // The existing handling is unchanged: the session stays as it was.
    let v = r.svc.status().unwrap();
    assert_eq!(v["signed_in"], true);
    assert_eq!(expiry(&r.svc), first_expiry);
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_borrowed_seat_is_never_refreshed_in_the_background() {
    let r = rig().await;
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    // A second app on the same files, borrowed.
    let borrowed =
        Arc::new(BrainService::open(cfg(r.dir.path(), &r.auth, true), Arc::new(Pass)).unwrap());
    borrowed.start_seat_refresher();
    let wait = first_expiry.saturating_sub(60_000).saturating_sub(now_ms()) + 600;
    tokio::time::sleep(Duration::from_millis(wait)).await;
    assert_eq!(refreshes(&r.auth), 0);
    borrowed.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_seat_without_a_refresh_value_is_never_refreshed() {
    let r = rig().await;
    let origin = r.svc.status().unwrap()["brain_url"]
        .as_str()
        .unwrap()
        .to_owned();
    let brain_dir = r.dir.path().join("brain");
    SessionStore::new(
        &brain_dir,
        tamma_brain_client::MemorySeatVault::for_dir(&brain_dir),
    )
    .save_session(&SeatSession {
        brain_origin: origin,
        auth_origin: Some(r.auth.url()),
        seat_jwt: Zeroizing::new("h.e30.s".to_owned()),
        refresh_token: None,
        expires_at_ms: Some(now_ms() + SHORT_LIFETIME_MS),
        seat_tier: None,
        tamma_ai_enabled: Some(true),
        email: None,
    })
    .unwrap();
    // The app reopened after the session was stored (from the same keychain).
    let svc =
        Arc::new(BrainService::open(cfg(r.dir.path(), &r.auth, false), Arc::new(Pass)).unwrap());
    assert_eq!(svc.status().unwrap()["signed_in"], true);
    svc.start_seat_refresher();
    tokio::time::sleep(Duration::from_millis(DUE_AFTER_MS + 600)).await;
    assert_eq!(refreshes(&r.auth), 0);
    assert!(r.auth.presented_refresh().is_empty());
    svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn lazy_and_background_refresh_never_present_the_same_value_twice() {
    let r = rig().await;
    r.svc.start_seat_refresher();
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    // Requests start the moment the seat is due, racing the background refresh.
    let due = first_expiry - 60_000;
    tokio::time::sleep(Duration::from_millis(due.saturating_sub(now_ms()))).await;
    let mut requests = Vec::new();
    for _ in 0..8 {
        let svc = r.svc.clone();
        requests.push(tokio::spawn(async move {
            svc.register_device(RegisterParams::default()).await
        }));
    }
    for req in requests {
        req.await.unwrap().unwrap();
    }
    eventually("the seat refreshed", || expiry(&r.svc) > first_expiry).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let presented = r.auth.presented_refresh();
    let unique: HashSet<_> = presented.iter().collect();
    assert_eq!(
        unique.len(),
        presented.len(),
        "a refresh value was presented twice"
    );
    assert_eq!(refreshes(&r.auth), 1);
    assert!(!r.auth.reuse_detected());
    r.svc.shutdown(Duration::from_secs(3)).await;
}

/// Waits until the stored seat is due for a refresh.
async fn until_due(first_expiry: u64) {
    let due = first_expiry - 60_000;
    tokio::time::sleep(Duration::from_millis(due.saturating_sub(now_ms()) + 50)).await;
}

#[tokio::test]
async fn a_refused_refresh_value_is_never_sent_again_by_a_request_or_after_a_restart() {
    for status in [400u16, 401, 408] {
        let r = rig().await;
        let first_expiry = sign_in(&r.svc, &r.auth).await;
        r.auth.fail_refreshes(status, "REFUSED", 5);
        until_due(first_expiry).await;
        // A request near expiry: one refresh, refused; the request goes out with the seat.
        r.svc
            .register_device(RegisterParams::default())
            .await
            .unwrap();
        assert_eq!(refreshes(&r.auth), 1, "{status}");
        r.svc
            .register_device(RegisterParams::default())
            .await
            .unwrap();
        let reopened =
            BrainService::open(cfg(r.dir.path(), &r.auth, false), Arc::new(Pass)).unwrap();
        assert_eq!(
            reopened.status().unwrap()["seat_refreshable"],
            false,
            "{status}"
        );
        reopened
            .register_device(RegisterParams::default())
            .await
            .unwrap();
        assert_eq!(r.auth.presented_refresh().len(), 1, "{status}");
        assert!(!r.auth.reuse_detected());
    }
}

#[tokio::test]
async fn the_refresher_wakes_when_a_requests_refresh_ends() {
    let r = rig().await;
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    r.auth.set_refresh_delay_ms(300);
    r.auth.fail_refreshes(429, "RATE_LIMITED", 1);
    until_due(first_expiry).await;
    let svc = r.svc.clone();
    let request = tokio::spawn(async move { svc.register_device(RegisterParams::default()).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The request's refresh is in flight: still reported as refreshable.
    assert_eq!(r.svc.status().unwrap()["seat_refreshable"], true);
    // Started now, the refresher finds the refresh in flight; when it ends (429, the value is
    // put back) the refresher renews the seat.
    r.svc.start_seat_refresher();
    request.await.unwrap().unwrap();
    eventually("the background refresh after the request's", || {
        expiry(&r.svc) > first_expiry
    })
    .await;
    assert_eq!(refreshes(&r.auth), 2);
    assert!(!r.auth.reuse_detected());
    r.svc.shutdown(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_dropped_caller_keeps_the_rotated_value() {
    let r = rig().await;
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    r.auth.set_refresh_delay_ms(300);
    until_due(first_expiry).await;
    let svc = r.svc.clone();
    let request = tokio::spawn(async move { svc.register_device(RegisterParams::default()).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Cancelled mid-refresh (a run cancel, a woken poll).
    request.abort();
    eventually("the rotated value stored", || expiry(&r.svc) > first_expiry).await;
    let v = r.svc.status().unwrap();
    assert_eq!(v["seat_refreshable"], true);
    assert_eq!(refreshes(&r.auth), 1);
    assert!(!r.auth.reuse_detected());
}

#[tokio::test]
async fn a_seat_saved_during_a_refresh_wins_and_is_not_reported_refreshable() {
    let r = rig().await;
    let first_expiry = sign_in(&r.svc, &r.auth).await;
    r.auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    r.auth.set_refresh_delay_ms(300);
    until_due(first_expiry).await;
    let svc = r.svc.clone();
    let request = tokio::spawn(async move { svc.register_device(RegisterParams::default()).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // A seat stored by hand (`tamma ai login --token-stdin`) while the refresh is out.
    r.svc
        .set_session(
            serde_json::from_value(serde_json::json!({"seat_jwt": "h.e30.manual"})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.svc.status().unwrap()["seat_refreshable"], false);
    let _ = request.await.unwrap();
    // The refresh's answer doesn't overwrite it.
    let v = r.svc.status().unwrap();
    assert_eq!(v["seat_refreshable"], false);
    assert!(v["seat_expires_at_ms"].is_null());
    assert_eq!(refreshes(&r.auth), 1);
}

#[tokio::test]
async fn background_refresh_waits_for_workflow_consent_then_wakes() {
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), "SENTINEL-seat-refresh-consent")
        .await
        .unwrap();
    let auth = MockAuthServer::start(
        ledger,
        MockAuthOptions {
            // Immediately due for refresh (< 60 s).
            seat_lifetime_ms: 30_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let svc = Arc::new(BrainService::open(cfg(dir.path(), &auth, false), Arc::new(Pass)).unwrap());
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(brain.url()),
        engine: None,
    })
    .unwrap();
    svc.start_seat_refresher();

    let first_expiry = sign_in(&svc, &auth).await;
    auth.set_seat_lifetime_ms(LONG_LIFETIME_MS);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        refreshes(&auth),
        0,
        "background refresh must not run before workflow consent is accepted"
    );

    svc.accept_workflow_consent().unwrap();
    eventually("background refresh wakes once consent is accepted", || {
        refreshes(&auth) == 1 && expiry(&svc) > first_expiry
    })
    .await;
    svc.shutdown(Duration::from_secs(3)).await;
}
