//! The event-append choke point refuses any payload carrying a secret value Tamma holds.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::json;
use tamma_store::AppendRequest;

#[test]
fn append_with_a_known_secret_fails_and_writes_nothing() {
    let fx = Fixture::new();
    let store = fx.open();
    store
        .append(AppendRequest::events(vec![ev(
            "SECRET.STORE.COMPLETED",
            json!({"n": 1}),
            &[],
        )]))
        .unwrap();
    let head = store.head().unwrap();
    // Any value the process holds as a secret is known to the guard.
    let _held = tamma_secrets::SecretValue::new("store-guard-marker-7781").unwrap();
    for payload in [
        json!({"note": "store-guard-marker-7781"}),
        json!({"nested": {"list": ["x", "prefix store-guard-marker-7781 suffix"]}}),
    ] {
        let err = store
            .append(AppendRequest::events(vec![
                ev("SECRET.STORE.COMPLETED", json!({"ok": true}), &[]),
                ev("SECRET.STORE.COMPLETED", payload, &[]),
            ]))
            .unwrap_err();
        assert!(!err.to_string().contains("store-guard-marker"));
    }
    assert_eq!(store.head().unwrap(), head, "nothing was written");
    // Metadata about the secret (target, name) is fine.
    store
        .append(AppendRequest::events(vec![ev(
            "SECRET.STORE.COMPLETED",
            json!({"target": "github_secret", "name": "API_TOKEN"}),
            &[],
        )]))
        .unwrap();
}

#[test]
fn escaped_multiline_values_and_saved_fingerprints_are_refused() {
    let fx = Fixture::new();
    let store = fx.open();
    let head = store.head().unwrap();
    // A multi-line, quote-free value shaped like a key file (built at run time: not a real key).
    let pem = [
        "-----BEGIN TEST BLOCK-----",
        "store-pem-marker-0001",
        "-----END TEST BLOCK-----",
    ]
    .join("\n");
    let _held = tamma_secrets::SecretValue::new(pem.clone()).unwrap();
    let _quoted = tamma_secrets::SecretValue::new("store\"quote\\marker-02").unwrap();
    for payload in [
        json!({"key": pem.clone()}),
        json!({"v": "x store\"quote\\marker-02 y"}),
    ] {
        assert!(store
            .append(AppendRequest::events(vec![ev(
                "SECRET.STORE.COMPLETED",
                payload,
                &[]
            )]))
            .is_err());
    }
    // After a restart only the fingerprint is known (the value is not held in memory).
    tamma_secrets::guard::add_fingerprint("store-restart-fp-0003");
    assert!(store
        .append(AppendRequest::events(vec![ev(
            "SECRET.STORE.COMPLETED",
            json!({"out": "read store-restart-fp-0003 from .env"}),
            &[],
        )]))
        .is_err());
    assert_eq!(store.head().unwrap(), head, "nothing was written");
}

#[test]
fn short_held_values_are_refused_as_whole_tokens_only() {
    let fx = Fixture::new();
    let store = fx.open();
    let _pin = tamma_secrets::SecretValue::new("62839104").unwrap();
    let _pw = tamma_secrets::SecretValue::new("k9qz").unwrap();
    // Inside an unrelated longer number: fine.
    store
        .append(AppendRequest::events(vec![ev(
            "SECRET.STORE.COMPLETED",
            json!({"order": "7762839104550"}),
            &[],
        )]))
        .unwrap();
    let head = store.head().unwrap();
    for payload in [
        json!({"pin": "62839104"}),
        json!({"note": "pin is 62839104."}),
        json!({"password": "k9qz"}),
    ] {
        assert!(store
            .append(AppendRequest::events(vec![ev(
                "SECRET.STORE.COMPLETED",
                payload,
                &[]
            )]))
            .is_err());
    }
    assert_eq!(store.head().unwrap(), head);
}
