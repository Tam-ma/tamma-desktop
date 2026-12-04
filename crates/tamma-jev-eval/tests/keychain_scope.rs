//! The keychain scope follows `$TAMMA_HOME`, as the daemon's does. Its own test binary, since
//! it sets a process-wide variable.

use tamma_jev_eval::key;

#[test]
fn keychain_scope_follows_tamma_home() {
    let home = tempfile::tempdir().expect("tempdir");
    let explicit = tempfile::tempdir().expect("tempdir");
    std::env::set_var(tamma_core::paths::TAMMA_HOME_ENV, home.path());
    // The state root's own spelling (`StateRoot::open`), which the keychain account is made from.
    let canonical = std::fs::canonicalize(home.path()).expect("canonical");
    assert_eq!(
        key::keychain_scope(None).expect("scope"),
        key::keychain_account(&canonical)
    );
    // An explicit --state-root wins over TAMMA_HOME.
    let other = std::fs::canonicalize(explicit.path()).expect("canonical");
    assert_eq!(
        key::keychain_scope(Some(explicit.path().to_path_buf())).expect("scope"),
        key::keychain_account(&other)
    );
    assert_ne!(
        key::keychain_account(&canonical),
        key::keychain_account(&other)
    );
}
