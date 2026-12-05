use super::*;
use crate::os_store::{get, memory, StoreError};
#[test]
fn staged_keys_are_read_only_in_their_scope_and_pruned_by_generation() {
    memory::install();
    let vault = Keychain("project-a".into());
    let other = Keychain("project-b".into());
    let first = Secret::new("fixture-one").unwrap();
    let second = Secret::new("fixture-two").unwrap();
    assert_eq!(
        vault.stage("other", 1, &first).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        vault.stage("jev", 2, &first).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    let reference = vault.stage("jev", 1, &first).unwrap();
    assert_eq!(reference.backend, "os-keychain");
    assert_eq!(reference.account_id, "jev");
    assert_eq!(reference.generation, 1);
    assert_eq!(
        get("app.tamma.desktop.jev", "project-a")
            .unwrap()
            .unwrap()
            .as_str(),
        first.expose()
    );
    assert_eq!(
        other.resolve("jev", &reference).unwrap_err().code,
        ErrorCode::NotFound
    );
    other.stage("jev", 1, &second).unwrap();
    vault.prune("jev", Some(1)).unwrap();
    assert_eq!(
        vault.resolve("jev", &reference).unwrap().expose(),
        first.expose()
    );
    for (account, backend, generation) in [
        ("other", "os-keychain", 1),
        ("jev", "other", 1),
        ("jev", "os-keychain", 2),
    ] {
        let bad = SecretRef {
            backend: backend.into(),
            generation,
            ..reference.clone()
        };
        assert_eq!(
            vault.resolve(account, &bad).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
    assert_eq!(
        vault.prune("other", None).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    crate::os_store::set(SERVICE, "project-a", "").unwrap();
    assert_eq!(
        vault.resolve("jev", &reference).unwrap_err().code,
        ErrorCode::InvalidParams
    );
    vault.stage("jev", 1, &second).unwrap();
    assert_eq!(
        vault.resolve("jev", &reference).unwrap().expose(),
        second.expose()
    );
    for keep in [None, Some(2)] {
        vault.stage("jev", 1, &first).unwrap();
        vault.prune("jev", keep).unwrap();
        assert_eq!(
            vault.resolve("jev", &reference).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            other.resolve("jev", &reference).unwrap().expose(),
            second.expose()
        );
    }
}
#[test]
fn unavailable_store_preserves_the_prior_key_and_reports_a_sanitized_error() {
    memory::install();
    let vault = Keychain("project".into());
    let first = Secret::new("first-fixture").unwrap();
    let reference = vault.stage("jev", 1, &first).unwrap();
    memory::fail_with(Some(StoreError::Unavailable));
    for error in [
        vault
            .stage("jev", 1, &Secret::new("next-fixture").unwrap())
            .unwrap_err(),
        vault.resolve("jev", &reference).unwrap_err(),
        vault.prune("jev", None).unwrap_err(),
    ] {
        assert_eq!(error.code, ErrorCode::Internal);
        assert_eq!(error.message, "OS credential store unavailable");
    }
    memory::fail_with(None);
    assert_eq!(
        vault.resolve("jev", &reference).unwrap().expose(),
        first.expose()
    );
}
