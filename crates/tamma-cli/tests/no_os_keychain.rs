//! Tests never reach this computer's keychain: a daemon a test starts gives its secret
//! providers an in-memory keychain (`tamma_core::os_keychain::is_test_harness`), and the OS
//! store itself panics in a test binary (`tamma_core::os_keychain::forbid_in_tests`).
#[test]
fn the_os_keychain_is_replaced_in_tests() {
    assert!(tamma_core::os_keychain::is_test_harness());
    let dir = tempfile::tempdir().unwrap();
    let config = tammad::DaemonConfig::new(tamma_core::StateRoot::open(dir.path()).unwrap());
    let value = tamma_secrets::SecretValue::new("in-memory-only-value-01").unwrap();
    let r = config.secrets.store("check", &value).unwrap();
    assert_eq!(
        config.secrets.resolve(&r).unwrap().expose(),
        "in-memory-only-value-01"
    );
    assert!(config.secrets.delete_owned(&r).unwrap());
}
