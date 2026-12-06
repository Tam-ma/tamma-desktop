#![allow(clippy::disallowed_types)]
use tamma_lawh::{
    crypto::{derive_tenant_keys, Key},
    ErrorKind, LawhError,
};

#[test]
fn catalog_storage_and_encoding_errors_expose_only_the_failure_class() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let sqlite = db
        .execute("INSERT INTO missing VALUES (1)", [])
        .unwrap_err();
    let json = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
    for (err, message) in [
        (LawhError::from(sqlite), "internal catalog error"),
        (
            LawhError::from(rusqlite::Error::QueryReturnedNoRows),
            "internal catalog error",
        ),
        (LawhError::from(json), "internal encoding error"),
        (
            LawhError::from(std::io::Error::other("private path")),
            "internal storage error",
        ),
    ] {
        assert_eq!(
            (err.kind, err.status(), err.code),
            (ErrorKind::Internal, 500, "LAWH.INTERNAL")
        );
        assert_eq!(err.message, message);
        assert!(err.data.is_none());
    }
}

#[test]
fn derived_key_diagnostics_identify_only_the_epoch() {
    let keys = derive_tenant_keys(&Key::random(), "fixture", 7);
    assert_eq!(format!("{keys:?}"), "TenantKeys { epoch: 7, .. }");
    for key in [
        keys.content_key,
        keys.live_key,
        keys.pepper,
        keys.storage_wrap_key,
    ] {
        assert_eq!(format!("{key:?}"), "Key(<redacted>)");
    }
}

#[test]
fn incomplete_seed_payload_has_a_distinct_storage_error() {
    use tamma_lawh::crypto::{seal, unwrap_seed};
    let root = Key::random();
    let wrapped = seal(&root, b"lawh/tenant-seed/v1|fixture|2", b"truncated").unwrap();
    assert_eq!(
        unwrap_seed(&root, "fixture", 2, &wrapped)
            .unwrap_err()
            .message,
        "tenant seed has the wrong length"
    );
}
