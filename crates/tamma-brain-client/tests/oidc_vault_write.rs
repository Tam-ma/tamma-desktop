//! A refresh-token vault write that fails at runtime (a locked keychain, access denied, no
//! backend) does not stop sign-in: the seat is still stored, and the failure is logged by its
//! stable code only, never with the token. Its own test binary, because it installs the
//! process-wide log subscriber.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tamma_brain_client::mock::{MockBrain, SeatLedger};
use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
use tamma_brain_client::mock_issuer::{MockIssuer, MockUser};
use tamma_brain_client::oidc::{IssuerVault, VAULT_KEY};
use tamma_brain_client::{
    BrainClientError, BrainConfig, BrainResult, BrainService, CallOutcome, ConfigureParams,
    ExactCallExecutor, LoginIdParams, LoginStartParams, StepContext,
};
use zeroize::Zeroizing;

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

/// A vault whose writes fail the way the OS keychain's do (`sign_in_keychain::unavailable`).
/// It remembers what it was asked to write, so the test knows the write was tried.
#[derive(Debug, Default)]
struct LockedKeychain {
    attempted: Mutex<Vec<String>>,
}

impl IssuerVault for LockedKeychain {
    fn get(&self, _key: &str) -> BrainResult<Option<Zeroizing<String>>> {
        Ok(None)
    }
    fn set(&self, key: &str, value: &str) -> BrainResult<()> {
        assert_eq!(key, VAULT_KEY);
        self.attempted.lock().unwrap().push(value.to_owned());
        Err(BrainClientError::Local("keychain unavailable".into()))
    }
    fn delete(&self, _key: &str) -> BrainResult<()> {
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

#[tokio::test]
async fn a_failed_vault_write_still_completes_sign_in_and_logs_no_token() {
    let logs = Logs::default();
    let writer = logs.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();

    let ledger = SeatLedger::default();
    let brain = MockBrain::start_with_ledger(ledger.clone(), "SENTINEL-vault")
        .await
        .unwrap();
    let auth = MockAuthServer::start(ledger, MockAuthOptions::default())
        .await
        .unwrap();
    let issuer = MockIssuer::start("tamma-desktop").await.unwrap();
    auth.use_issuer(issuer.link());
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BrainConfig::new(dir.path().join("brain"));
    cfg.auth_url_override = Some(auth.url());
    cfg.login_poll_unit = Duration::from_millis(10);
    let svc = BrainService::open(cfg, Arc::new(Pass)).unwrap();
    let vault = Arc::new(LockedKeychain::default());
    svc.set_issuer_vault(vault.clone());
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(false),
        brain_url: Some(brain.url()),
        engine: None,
    })
    .unwrap();

    let login = svc
        .login_start(LoginStartParams { label: None })
        .await
        .unwrap();
    assert_eq!(login["status"], "pending", "{login}");
    assert!(issuer.approve_latest(MockUser {
        id: "usr_42".into(),
        email: Some("person@example.test".into()),
    }));
    let id = || LoginIdParams {
        login_id: login["login_id"].as_str().map(str::to_owned),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let done: Value = loop {
        let v = svc.login_status(id()).unwrap();
        if v["status"] != "pending" {
            break v;
        }
        assert!(tokio::time::Instant::now() < deadline, "stuck: {v}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    // Sign-in completed with a seat, although the refresh token could not be kept.
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(svc.status().unwrap()["signed_in"], true);
    let issued = issuer.issued_refresh();
    let rt = issued.last().expect("the issuer issued a refresh token");
    let attempted = vault.attempted.lock().unwrap().clone();
    assert_eq!(attempted.len(), 1, "the write was tried once");
    assert!(attempted[0].contains(rt.as_str()));

    // The failure is logged by its stable code; no token is in the log.
    let text = logs.text();
    assert!(
        text.contains("sign-in service vault write failed"),
        "no vault warning in: {text}"
    );
    assert!(text.contains("BRAIN.LOCAL_STATE"), "{text}");
    for secret in issued.iter().chain(&issuer.issued_access()) {
        assert!(
            !text.contains(secret.as_str()),
            "a sign-in token was logged"
        );
    }
}
