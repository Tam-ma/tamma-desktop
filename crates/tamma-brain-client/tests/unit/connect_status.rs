use super::*;

#[derive(Debug)]
struct EmptyHost;
impl GithubHost for EmptyHost {
    fn github_projects(&self) -> Vec<LocalRepo> {
        vec![]
    }
    fn repo_id(&self, _: &str, _: &str) -> Result<u64, String> {
        Err("no repositories".into())
    }
    fn deliver(&self, _: &[(String, GitHubEvent)]) {}
    fn reconcile(&self, _: &[String]) {}
}

#[test]
fn lost_loopback_listener_requests_a_code_only_for_the_active_attempt() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let svc = BrainService::open(
        crate::BrainConfig::new(dir.path().into()),
        Arc::new(crate::service::RefusingExecutor),
    )?;
    let app = GithubApp::new(
        Arc::new(svc),
        Arc::new(EmptyHost),
        GithubAppConfig::default(),
    );
    assert!(format!("{app:?}").contains("GithubApp"));
    for (status, expected) in [
        (ConnectStatus::Waiting, true),
        (ConnectStatus::Confirming, true),
        (ConnectStatus::Connected, false),
        (ConnectStatus::Cancelled, false),
        (ConnectStatus::Expired, false),
        (ConnectStatus::Failed, false),
    ] {
        *app.connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ConnectEntry {
            view: ConnectView {
                connect_id: "current".into(),
                status,
                install_url: None,
                expires_at_ms: None,
                needs_code: false,
                message: None,
            },
            cancel: CancellationToken::new(),
        });
        app.set_needs_code("previous");
        assert_eq!(app.status()?["connect"]["needs_code"], false);
        app.set_needs_code("current");
        assert_eq!(app.status()?["connect"]["needs_code"], expected);
    }
    Ok(())
}

#[test]
fn connect_response_encoding_rejects_non_textual_keys() {
    let bad = std::collections::BTreeMap::from([((1, 2), true)]);
    assert!(
        matches!(to_json(&bad),Err(BrainClientError::Local(m)) if m.contains("key must be a string"))
    );
}

#[test]
fn confirmation_checks_readiness_before_loading_the_client_and_explains_a_signout_race() {
    let off = confirmation_client::<()>(Err(BrainClientError::TammaAiDisabled), || {
        panic!("client loaded while disabled")
    });
    assert!(off == Err(copy::TURN_ON));
    let signed_out = confirmation_client::<()>(Ok(()), || Err(BrainClientError::NotSignedIn));
    assert!(signed_out == Err(copy::SIGN_IN));
}

#[test]
fn plain_polling_expires_at_the_retry_deadline() {
    let now = tokio::time::Instant::now();
    let end = now + Duration::from_secs(10);
    assert!(!interval_active(None, now));
    assert!(interval_active(Some(end), now));
    assert!(!interval_active(Some(end), end));
    assert!(!interval_active(Some(now), end));
}
