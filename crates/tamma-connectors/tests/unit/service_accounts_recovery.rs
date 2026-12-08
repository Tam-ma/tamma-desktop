use super::*;

#[test]
fn credential_debug_exposes_only_the_kind_and_redaction_marker() {
    let credential = CredentialSpec {
        kind: "fixture-kind".into(),
        secret: tamma_secrets::SecretInput::Plain("fixture-value".into()),
        username: Some("fixture-name".into()),
    };
    let diagnostic = format!("{credential:?}");
    assert!(diagnostic.contains("fixture-kind") && diagnostic.contains("<redacted>"));
    assert!(!diagnostic.contains("fixture-value") && !diagnostic.contains("fixture-name"));
}

#[cfg(feature = "test-fixtures")]
#[test]
fn a_tracker_account_cannot_supply_a_forge_adapter() -> Result<()> {
    use crate::{null_sink, ConnectorsConfig};
    use std::sync::Arc;
    let dir = tempfile::tempdir()?;
    let fake = Arc::new(crate::testing::FakeProviders::new());
    // A distinctive credential: the secret guard holds it, so it must not also be a word that
    // appears in the account's own events (like the login "fixture-user").
    let token = format!("tracker-credential-{}", 4417);
    fake.add_token(&token, "fixture-user", "Fixture");
    let mut cfg = ConnectorsConfig::new(dir.path().to_owned());
    cfg.transport = fake;
    cfg.vault = Some(Arc::new(crate::vault::MemoryVault::new()));
    let svc = Connectors::open(cfg, null_sink())?;
    svc.call(
        "connector.account.bind",
        "fixture",
        json!({"account_id":"tracker","kind":"linear","credential":{"secret":token}}),
    )?;
    let account = svc.require_account("tracker")?;
    assert!(
        matches!(super::super::forge::forge_of(&account),Err(e) if e.stable_code()==Some(codes::ACCOUNT_KIND))
    );
    Ok(())
}
