//! Tests never reach this computer's keychain: any service a test starts gets an in-memory
//! store, and touching the real one panics.
#[test]
fn the_os_keychain_is_replaced_in_tests() {
    assert!(tamma_secrets::keychain::os_keychain_is_mocked());
    let registry = tamma_secrets::SecretRegistry::system("no-os-keychain-check");
    let value = tamma_secrets::SecretValue::new("in-memory-only-value-01").unwrap();
    let r = registry.store("check", &value).unwrap();
    assert_eq!(
        registry.resolve(&r).unwrap().expose(),
        "in-memory-only-value-01"
    );
    assert!(registry.delete_owned(&r).unwrap());
}
