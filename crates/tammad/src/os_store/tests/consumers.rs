use super::{memory, StoreError};
use crate::brain_keychain::BrainKeychain;
use crate::net_digests::{DigestVault, KeychainVault};
use crate::provider_keychain::ProviderKeychain;
use crate::sign_in_keychain::SignInKeychain;
use std::path::Path;
use tamma_brain_client::{IssuerVault, SeatVault};
use tamma_providers::env_secrets::{EnvSecretKey, EnvSecretStore};

#[test]
fn each_daemon_home_reads_its_own_sign_in_and_digest_key() {
    memory::install();
    let home = Path::new("primary-home");
    let other_home = Path::new("other-home");
    let issuer = SignInKeychain::for_state_root(home);
    let digest = KeychainVault::for_state_root(home);
    let other = SignInKeychain::for_state_root(other_home);
    let key = "digests";
    issuer.set(key, "issuer-fixture").unwrap();
    digest.save("digest-fixture").unwrap();
    assert!(other.get(key).unwrap().is_none());
    assert!(KeychainVault::for_state_root(other_home)
        .load()
        .unwrap()
        .is_none());
    assert_eq!(
        SignInKeychain::for_state_root(home)
            .get(key)
            .unwrap()
            .unwrap()
            .as_str(),
        "issuer-fixture"
    );
    issuer.delete(key).unwrap();
    assert!(issuer.get(key).unwrap().is_none());
    assert_eq!(
        KeychainVault::for_state_root(home)
            .load()
            .unwrap()
            .unwrap()
            .as_str(),
        "digest-fixture"
    );
    memory::fail_with(Some(StoreError::Unavailable));
    for error in [
        issuer.get(key).unwrap_err(),
        issuer.set(key, "fixture").unwrap_err(),
        issuer.delete(key).unwrap_err(),
    ] {
        assert!(
            matches!(error, tamma_brain_client::BrainClientError::Local(ref message) if message == "keychain unavailable")
        );
    }
    assert!(digest.load().is_err());
    assert!(digest.save("other").is_err());
}

#[test]
fn provider_variables_resolve_by_home_account_nonce_and_generation() {
    memory::install();
    let make = |home: &str| ProviderKeychain::for_state_root(Path::new(home));
    let store = make("first");
    let key = EnvSecretKey {
        account: "fixture".into(),
        nonce: "registration".into(),
        var: "FIXTURE_VAR".into(),
        generation: 1,
    };
    assert_eq!(store.backend(), "os-keychain");
    store.set(&key, "fixture-value").unwrap();
    for changed in [
        EnvSecretKey {
            account: "other".into(),
            ..key.clone()
        },
        EnvSecretKey {
            nonce: "renewed".into(),
            ..key.clone()
        },
        EnvSecretKey {
            generation: 2,
            ..key.clone()
        },
        EnvSecretKey {
            var: "OTHER".into(),
            ..key.clone()
        },
    ] {
        assert_eq!(store.get(&changed).unwrap(), None);
        store.delete(&changed).unwrap();
    }
    assert_eq!(make("other").get(&key).unwrap(), None);
    assert_eq!(
        make("first").get(&key).unwrap().as_deref(),
        Some("fixture-value")
    );
    for fault in [StoreError::TooLong, StoreError::Unavailable] {
        memory::fail_with(Some(fault));
        let error = store.set(&key, "second-fixture").unwrap_err();
        assert_eq!(
            error.message.contains("too long"),
            fault == StoreError::TooLong
        );
        assert!(!error.message.contains("second-fixture"));
        assert!(store.get(&key).is_err());
        assert!(store.delete(&key).is_err());
    }
    memory::fail_with(None);
    assert_eq!(store.get(&key).unwrap().as_deref(), Some("fixture-value"));
    store.delete(&key).unwrap();
    assert_eq!(store.get(&key).unwrap(), None);
}

#[test]
fn each_daemon_home_keeps_its_own_seat_sign_in_and_device_key() {
    use tamma_brain_client::seat_vault::{DEVICE_SEED_ITEM, SESSION_ITEM};
    memory::install();
    let home = BrainKeychain::for_state_root(Path::new("brain-home"));
    let other = BrainKeychain::for_state_root(Path::new("brain-other-home"));
    home.set(SESSION_ITEM, "session-fixture").unwrap();
    home.set(DEVICE_SEED_ITEM, "seed-fixture").unwrap();
    assert!(other.get(SESSION_ITEM).unwrap().is_none());
    assert!(other.get(DEVICE_SEED_ITEM).unwrap().is_none());
    assert_eq!(
        BrainKeychain::for_state_root(Path::new("brain-home"))
            .get(DEVICE_SEED_ITEM)
            .unwrap()
            .unwrap()
            .as_str(),
        "seed-fixture"
    );
    home.delete(SESSION_ITEM).unwrap();
    assert!(home.get(SESSION_ITEM).unwrap().is_none());
    home.delete(SESSION_ITEM).unwrap();
    memory::fail_with(Some(StoreError::Unavailable));
    for error in [
        home.get(DEVICE_SEED_ITEM).unwrap_err(),
        home.set(SESSION_ITEM, "fixture").unwrap_err(),
        home.delete(DEVICE_SEED_ITEM).unwrap_err(),
    ] {
        assert_eq!(
            error,
            tamma_brain_client::BrainClientError::KeychainUnavailable
        );
        assert!(!error.to_string().contains("fixture"));
    }
    memory::fail_with(None);
}
