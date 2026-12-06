//! Sign-in at an OpenID Connect sign-in service (no GitHub needed): the device code flow at
//! the mock issuer, the access-token exchange at the mock portal, the refresh token kept only
//! in the vault (rotation, reuse and revocation send the person back to sign-in), and today's
//! portal sign-in when no service is configured.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tamma_brain_client::auth_flow::auth_paths;
use tamma_brain_client::mock::{MockBrain, SeatLedger};
use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
use tamma_brain_client::mock_issuer::{MockIssuer, MockUser};
use tamma_brain_client::oidc::{
    IssuerClient, IssuerPoll, IssuerVault, OidcClientConfig, RefreshFailure, VAULT_KEY,
};
use tamma_brain_client::{
    BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor, LoginIdParams,
    LoginStartParams, MemoryVault, StepContext,
};

const DESKTOP_CLIENT: &str = "tamma-desktop";

#[derive(Debug, Default)]
struct Pass;

impl ExactCallExecutor for Pass {
    fn execute(
        &self,
        _ctx: &StepContext<'_>,
        _call: &tamma_brain_client::protocol::ExactCall,
    ) -> CallOutcome {
        CallOutcome::default()
    }
}

struct Rig {
    dir: tempfile::TempDir,
    _brain: MockBrain,
    auth: MockAuthServer,
    issuer: MockIssuer,
    vault: Arc<MemoryVault>,
    svc: BrainService,
}

async fn rig(with_issuer: bool) -> Rig {
    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), "SENTINEL-oidc")
        .await
        .unwrap();
    let auth = MockAuthServer::start(ledger, MockAuthOptions::default())
        .await
        .unwrap();
    let issuer = MockIssuer::start(DESKTOP_CLIENT).await.unwrap();
    if with_issuer {
        auth.use_issuer(issuer.link());
    }
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    let svc = BrainService::open(cfg, Arc::new(Pass)).unwrap();
    let vault = Arc::new(MemoryVault::default());
    svc.set_issuer_vault(vault.clone());
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(false),
        brain_url: Some(brain.url()),
        engine: None,
    })
    .unwrap();
    Rig {
        dir,
        _brain: brain,
        auth,
        issuer,
        vault,
        svc,
    }
}

fn person() -> MockUser {
    MockUser {
        id: "usr_42".into(),
        email: Some("person@example.test".into()),
    }
}

fn id(v: &Value) -> LoginIdParams {
    LoginIdParams {
        login_id: v["login_id"].as_str().map(str::to_owned),
    }
}

async fn start(svc: &BrainService) -> Value {
    svc.login_start(LoginStartParams { label: None })
        .await
        .unwrap()
}

async fn wait_until(svc: &BrainService, login: &Value, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let v = svc.login_status(id(login)).unwrap();
        if ok(&v) {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "stuck: {v}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for(svc: &BrainService, login: &Value, want: &str) -> Value {
    wait_until(svc, login, |v| v["status"] == want).await
}

fn stored(vault: &MemoryVault) -> Option<String> {
    vault.get(VAULT_KEY).unwrap().map(|v| {
        serde_json::from_str::<Value>(&v).unwrap()["rt"]
            .as_str()
            .unwrap()
            .to_owned()
    })
}

/// Every file under the state dir, as text.
fn state_files(r: &Rig) -> String {
    fn walk(p: &std::path::Path, out: &mut String) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Ok(b) = std::fs::read(&path) {
                out.push_str(&String::from_utf8_lossy(&b));
            }
        }
    }
    let mut out = String::new();
    walk(r.dir.path(), &mut out);
    out
}

/// A full sign-in at the issuer: device code shown, approved, seat stored.
async fn sign_in(r: &Rig) -> Value {
    let login = start(&r.svc).await;
    assert_eq!(login["status"], "pending", "{login}");
    let link = login["verification_uri_complete"].as_str().unwrap();
    assert!(
        link.starts_with(&format!("{}/activate?user_code=", r.issuer.url())),
        "{link}"
    );
    assert_eq!(
        login["user_code"].as_str(),
        r.issuer.latest_user_code().as_deref()
    );
    assert!(r.issuer.approve_latest(person()));
    wait_for(&r.svc, &login, "completed").await
}

#[tokio::test]
async fn without_a_sign_in_service_desktop_uses_todays_portal_sign_in() {
    let r = rig(false).await;
    let login = start(&r.svc).await;
    assert_eq!(login["status"], "pending");
    assert!(login["verification_uri"]
        .as_str()
        .unwrap()
        .starts_with(&r.auth.url()));
    assert_eq!(r.auth.count(auth_paths::SIGN_IN_CONFIG), 1);
    assert_eq!(r.auth.count(auth_paths::DEVICE_START), 1);
    assert_eq!(r.issuer.count("/device_authorization"), 0);
    assert!(r.auth.approve_latest());
    wait_for(&r.svc, &login, "completed").await;
    assert!(r.vault.get(VAULT_KEY).unwrap().is_none());
}

#[tokio::test]
async fn sign_in_at_the_service_needs_no_github_and_keeps_its_tokens_out_of_files() {
    let r = rig(true).await;
    let done = sign_in(&r).await;
    assert_eq!(r.svc.status().unwrap()["signed_in"], true, "{done}");
    assert_eq!(r.auth.count(auth_paths::DEVICE_START), 0);
    assert_eq!(r.auth.count(auth_paths::OIDC_EXCHANGE), 1);
    assert_eq!(r.auth.exchanged_users(), vec!["usr_42".to_owned()]);
    // The refresh token is in the vault only; neither token is in a file or the view.
    let rt = r.issuer.issued_refresh();
    assert_eq!(stored(&r.vault).as_deref(), rt.last().map(String::as_str));
    let files = state_files(&r);
    let shown = format!("{done}{}", r.svc.status().unwrap());
    for secret in r
        .issuer
        .issued_access()
        .iter()
        .chain(&rt)
        .chain(&r.issuer.device_codes())
    {
        assert!(
            !files.contains(secret.as_str()),
            "a service token was written to disk"
        );
        assert!(
            !shown.contains(secret.as_str()),
            "a service token was shown"
        );
    }
}

#[tokio::test]
async fn a_denied_or_expired_sign_in_at_the_service_ends_without_a_seat() {
    let r = rig(true).await;
    let login = start(&r.svc).await;
    r.issuer.slow_down_next();
    assert!(r.issuer.deny_latest());
    wait_for(&r.svc, &login, "denied").await;
    let login = start(&r.svc).await;
    assert!(r.issuer.expire_latest());
    wait_for(&r.svc, &login, "expired").await;
    assert_eq!(r.svc.status().unwrap()["signed_in"], false);
    assert_eq!(r.auth.count(auth_paths::OIDC_EXCHANGE), 0);
    assert!(r.vault.get(VAULT_KEY).unwrap().is_none());
}

#[tokio::test]
async fn the_next_sign_in_is_silent_and_rotates_the_refresh_token() {
    let r = rig(true).await;
    sign_in(&r).await;
    let first = stored(&r.vault).unwrap();
    r.svc.clear_session().unwrap();
    let login = start(&r.svc).await;
    assert_eq!(login["status"], "pending");
    assert!(login["user_code"].is_null(), "no code for a silent sign-in");
    wait_for(&r.svc, &login, "completed").await;
    assert_eq!(r.issuer.count("/device_authorization"), 1);
    assert_eq!(r.issuer.presented_refresh(), vec![first.clone()]);
    let second = stored(&r.vault).unwrap();
    assert_ne!(first, second, "the refresh token rotates");
    assert_eq!(r.auth.exchanged_users().len(), 2);
}

#[tokio::test]
async fn a_revoked_or_reused_refresh_token_sends_the_person_back_to_sign_in() {
    let r = rig(true).await;
    sign_in(&r).await;
    r.svc.clear_session().unwrap();
    // Suspension or "sign out everywhere" at the service.
    r.issuer.revoke_all();
    let login = start(&r.svc).await;
    let shown = wait_until(&r.svc, &login, |v| v["user_code"].is_string()).await;
    assert_eq!(shown["status"], "pending");
    assert!(
        r.vault.get(VAULT_KEY).unwrap().is_none(),
        "a refused token is deleted"
    );
    assert!(r.issuer.approve_latest(person()));
    wait_for(&r.svc, &login, "completed").await;
    assert!(stored(&r.vault).is_some());
}

#[tokio::test]
async fn a_busy_service_keeps_the_refresh_token_for_the_next_try() {
    let r = rig(true).await;
    sign_in(&r).await;
    let kept = stored(&r.vault).unwrap();
    r.svc.clear_session().unwrap();
    r.issuer.fail_token(503, 1);
    let login = start(&r.svc).await;
    wait_for(&r.svc, &login, "failed").await;
    assert_eq!(stored(&r.vault).as_deref(), Some(kept.as_str()));
    let login = start(&r.svc).await;
    wait_for(&r.svc, &login, "completed").await;
    assert_eq!(r.issuer.count("/device_authorization"), 1);
}

#[tokio::test]
async fn a_revoked_device_rotates_and_trades_a_fresh_access_token_once() {
    let r = rig(true).await;
    let before = r.svc.status().unwrap()["device_id"].clone();
    r.auth.deny_next_exchange("device_revoked");
    sign_in(&r).await;
    let after = r.svc.status().unwrap()["device_id"].clone();
    assert_ne!(before, after, "the device identity was rotated");
    assert_eq!(r.auth.count(auth_paths::OIDC_EXCHANGE), 2);
    assert_eq!(r.issuer.presented_refresh().len(), 1);
}

#[tokio::test]
async fn an_email_in_use_refusal_forgets_the_token_so_the_next_sign_in_is_a_full_one() {
    let r = rig(true).await;
    sign_in(&r).await;
    r.svc.clear_session().unwrap();
    // The silent sign-in reaches the portal, which refuses for good.
    r.auth.fail_next_exchange(409, "email_in_use");
    let login = start(&r.svc).await;
    let done = wait_for(&r.svc, &login, "denied").await;
    assert_eq!(done["reason"], "email_in_use", "{done}");
    assert!(
        r.vault.get(VAULT_KEY).unwrap().is_none(),
        "no silent retry loop"
    );
    // The next sign-in shows a code; nothing is retried silently.
    let login = start(&r.svc).await;
    assert!(login["user_code"].is_string(), "{login}");
    assert!(r.issuer.approve_latest(person()));
    wait_for(&r.svc, &login, "completed").await;
}

#[tokio::test]
async fn a_final_denial_or_bad_token_forgets_the_token_and_a_busy_portal_keeps_it() {
    let r = rig(true).await;
    sign_in(&r).await;
    r.svc.clear_session().unwrap();
    r.auth.deny_next_exchange("account_disabled");
    let login = start(&r.svc).await;
    wait_for(&r.svc, &login, "denied").await;
    assert!(r.vault.get(VAULT_KEY).unwrap().is_none());

    sign_in(&r).await;
    r.svc.clear_session().unwrap();
    r.auth.fail_next_exchange(503, "oidc_unavailable");
    let login = start(&r.svc).await;
    wait_for(&r.svc, &login, "failed").await;
    assert!(r.vault.get(VAULT_KEY).unwrap().is_some(), "kept on 503");

    r.auth.fail_next_exchange(401, "token_used");
    let login = start(&r.svc).await;
    wait_for(&r.svc, &login, "failed").await;
    assert!(r.vault.get(VAULT_KEY).unwrap().is_none(), "dropped on 401");
}

#[tokio::test]
async fn a_verification_link_off_the_service_origin_is_refused() {
    let r = rig(true).await;
    r.issuer
        .set_verification_uri("https://elsewhere.example/activate");
    let e = r
        .svc
        .login_start(LoginStartParams { label: None })
        .await
        .unwrap_err();
    assert_eq!(e.stable_code(), "BRAIN.INVALID_URL");
    assert!(r.svc.status().unwrap()["active_login"].is_null());
}

#[tokio::test]
async fn sign_out_forgets_the_service_refresh_token() {
    let r = rig(true).await;
    sign_in(&r).await;
    assert!(r.vault.get(VAULT_KEY).unwrap().is_some());
    r.svc.logout().await.unwrap();
    assert!(r.vault.get(VAULT_KEY).unwrap().is_none());
    let login = start(&r.svc).await;
    assert!(
        login["user_code"].is_string(),
        "a full sign-in follows sign-out"
    );
}

#[tokio::test]
async fn the_mock_issuer_rotates_refresh_tokens_and_revokes_a_family_on_reuse() {
    let issuer = MockIssuer::start(DESKTOP_CLIENT).await.unwrap();
    let cfg = OidcClientConfig {
        issuer: issuer.url(),
        client_id: Some(issuer.client_id().into()),
        display_name: None,
        loopback: false,
    };
    let client = IssuerClient::new(reqwest::Client::new(), &cfg, false).unwrap();
    let ep = client.discover().await.unwrap();
    let started = client.device_authorize(&ep).await.unwrap();
    assert!(matches!(
        client.poll_device(&ep, &started.device_code).await.unwrap(),
        IssuerPoll::Pending
    ));
    issuer.approve_latest(person());
    let IssuerPoll::Tokens(t1) = client.poll_device(&ep, &started.device_code).await.unwrap()
    else {
        panic!("approved");
    };
    // An approved code is redeemable once.
    assert!(matches!(
        client.poll_device(&ep, &started.device_code).await.unwrap(),
        IssuerPoll::Expired
    ));
    let rt1 = t1.refresh_token.unwrap();
    let t2 = client.refresh(&ep, &rt1).await.unwrap();
    // Within the grace window the same next tokens come back.
    let again = client.refresh(&ep, &rt1).await.unwrap();
    assert_eq!(again.refresh_token, t2.refresh_token);
    issuer.set_grace_ms(0);
    assert!(matches!(
        client.refresh(&ep, &rt1).await,
        Err(RefreshFailure::Rejected)
    ));
    assert!(issuer.reuse_detected());
    // The whole family is revoked: the newest token is refused too.
    let rt2 = t2.refresh_token.unwrap();
    assert!(matches!(
        client.refresh(&ep, &rt2).await,
        Err(RefreshFailure::Rejected)
    ));
}

#[tokio::test]
async fn discovery_must_name_the_same_issuer() {
    let issuer = MockIssuer::start(DESKTOP_CLIENT).await.unwrap();
    // `localhost` names the same server under another issuer string.
    let other = issuer.url().replace("127.0.0.1", "localhost");
    let cfg = OidcClientConfig {
        issuer: other,
        client_id: Some(DESKTOP_CLIENT.into()),
        display_name: None,
        loopback: false,
    };
    let client = IssuerClient::new(reqwest::Client::new(), &cfg, false).unwrap();
    assert!(client.discover().await.is_err());
}

#[tokio::test]
async fn an_unregistered_client_cannot_start_a_device_sign_in() {
    let issuer = MockIssuer::start(DESKTOP_CLIENT).await.unwrap();
    let cfg = OidcClientConfig {
        issuer: issuer.url(),
        client_id: Some("someone-else".into()),
        display_name: None,
        loopback: false,
    };
    let client = IssuerClient::new(reqwest::Client::new(), &cfg, false).unwrap();
    let ep = client.discover().await.unwrap();
    assert!(client.device_authorize(&ep).await.is_err());
}
