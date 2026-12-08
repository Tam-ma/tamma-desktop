//! Check what the daemon can report before an outbound Brain request is possible.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::json;
use std::sync::Arc;
use tamma_brain_client::{
    protocol::DocumentKind, service::RefusingExecutor, Artifact, BrainClientError, BrainConfig,
    BrainService, BrainStore, DeviceIdentity, LoginIdParams, RemoteRunDriver, RemoteWorkflowBrain,
    RunIdParams, RunPendingParams, TriageReceipt,
};
use zeroize::Zeroizing;

#[tokio::test]
async fn a_fresh_store_distinguishes_absent_runs_and_absent_signin_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let svc = BrainService::open(
        BrainConfig::new(dir.path().into()),
        Arc::new(RefusingExecutor),
    )
    .unwrap();
    assert!(format!("{svc:?}").contains("BrainService"));
    let absent = "missing-run";
    let pending = svc.run_pending(RunPendingParams {
        run_id: Some(absent.into()),
    });
    let cancel = svc.run_cancel(RunIdParams {
        run_id: absent.into(),
    });
    for result in [pending, cancel] {
        assert!(matches!(result,Err(BrainClientError::NotFound(m)) if m.contains(absent)));
    }
    let status = svc.login_status(LoginIdParams { login_id: None });
    assert!(
        matches!(status,Err(BrainClientError::NotFound(m)) if m=="no sign-in has been started")
    );
    assert!(svc.run_pending(RunPendingParams { run_id: None }).unwrap()["count"] == 0);
    svc.shutdown(std::time::Duration::from_secs(2)).await;
}

#[tokio::test]
async fn invalid_installation_ticket_is_refused_before_transport_and_diagnostics_hide_content() {
    let dir = tempfile::tempdir().unwrap();
    let device = Arc::new(
        DeviceIdentity::load_or_create(
            dir.path(),
            &*tamma_brain_client::MemorySeatVault::for_dir(dir.path()),
        )
        .unwrap(),
    );
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let brain = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        "http://127.0.0.1:0".into(),
        device.clone(),
        Some(Zeroizing::new("fixture-private".into())),
        store.clone(),
    );
    assert!(
        matches!(brain.github_confirm("bad").await,Err(BrainClientError::Invalid(m)) if m.contains("ticket"))
    );
    let driver = RemoteRunDriver::new(
        brain,
        store,
        Arc::new(RefusingExecutor),
        tokio_util::sync::CancellationToken::new(),
    );
    let diagnostic = format!("{driver:?}");
    assert!(
        diagnostic.contains(device.device_id())
            && diagnostic.contains("signed_in: true")
            && !diagnostic.contains("fixture-private")
    );
    let artifact = Artifact {
        kind: DocumentKind::Plan,
        bytes: Zeroizing::new(b"bytes".to_vec()),
        summary: "fixture-private".into(),
    };
    let diagnostic = format!("{artifact:?}");
    assert!(
        diagnostic.contains("byte_len: 5")
            && !diagnostic.contains("fixture-private")
            && !diagnostic.contains("bytes")
    );
}

#[test]
fn triage_receipts_accept_only_representable_child_counts() {
    for (n, want) in [
        (0, Some(0)),
        (u32::MAX as u64, Some(u32::MAX)),
        (u32::MAX as u64 + 1, None),
    ] {
        let receipt =
            TriageReceipt::from_allowlisted_json(&json!({"child_count":n,"split":true})).unwrap();
        assert_eq!(receipt.child_count, want);
        let wire = serde_json::to_value(receipt).unwrap();
        assert!(wire["split"] == true && wire["child_count"] == json!(want));
    }
}

#[test]
fn configured_origins_are_trimmed_and_an_empty_override_is_ignored() {
    const CHILD: &str = "TAMMA_FIXTURE_CONFIG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "configured_origins_are_trimmed_and_an_empty_override_is_ignored",
            ])
            .env("TAMMA_HOME", dir.path())
            .env(CHILD, "1")
            .env("TAMMA_BRAIN_URL", " http://127.0.0.1:1 ")
            .env("TAMMA_AUTH_URL", "   ")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let cfg = BrainConfig::for_state_root(std::path::Path::new("state"));
    assert!(
        cfg.url_override.as_deref() == Some("http://127.0.0.1:1")
            && cfg.auth_url_override.is_none()
    );
}

#[tokio::test]
async fn reusing_a_rotated_fixture_refresh_invalidates_that_devices_current_value() {
    use tamma_brain_client::{
        mock::SeatLedger,
        mock_auth::{MockAuthOptions, MockAuthServer},
        DeviceAuthClient,
    };
    let server = MockAuthServer::start(SeatLedger::default(), MockAuthOptions::default())
        .await
        .unwrap();
    let portal = DeviceAuthClient::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        server.url(),
    );
    let dir = tempfile::tempdir().unwrap();
    let device = DeviceIdentity::load_or_create(
        dir.path(),
        &*tamma_brain_client::MemorySeatVault::for_dir(dir.path()),
    )
    .unwrap();
    let old = portal
        .enroll_test_seat(&server.issue_enrollment_code(), &device, None)
        .await
        .unwrap();
    let current = portal.refresh(&old.refresh_token, &device).await.unwrap();
    for stale in [&old.refresh_token, &current.refresh_token] {
        assert!(portal.refresh(stale, &device).await.is_err());
    }
    assert!(server.reuse_detected());
}
