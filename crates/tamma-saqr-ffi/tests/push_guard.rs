//! Content-free wakes and the zero-PTY guard.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tamma_saqr_ffi::*;

#[test]
fn wake_payload_is_exactly_one_opaque_code() {
    assert_eq!(
        validate_wake_payload(r#"{"wakeCode":"wk_0123456789"}"#.into())
            .unwrap()
            .wake_code,
        "wk_0123456789"
    );
    for (raw, code) in [
        (
            r#"{"wakeCode":"wk_0123456789","title":"Deploy?"}"#,
            "PUSH.NOT_CONTENT_FREE",
        ),
        (
            r#"{"wakeCode":"wk_0123456789","wakeCode":"wk_9876543210"}"#,
            "PUSH.NOT_CONTENT_FREE",
        ),
        (r#"{"aps":{"alert":"hi"}}"#, "PUSH.MALFORMED"),
        (r#"{"wakeCode":"short"}"#, "PUSH.MALFORMED"),
        (r#"{"wakeCode":"has spaces in it"}"#, "PUSH.MALFORMED"),
        (r#"{"wakeCode":12345678}"#, "PUSH.MALFORMED"),
        (r#"["wakeCode"]"#, "PUSH.MALFORMED"),
        ("{}", "PUSH.MALFORMED"),
        ("not json", "PUSH.MALFORMED"),
    ] {
        assert_eq!(
            validate_wake_payload(raw.into()).unwrap_err().code(),
            code,
            "{raw}"
        );
    }
    let huge = format!(r#"{{"wakeCode":"{}"}}"#, "a".repeat(2000));
    assert_eq!(
        validate_wake_payload(huge).unwrap_err().code(),
        "PUSH.MALFORMED"
    );
}

#[test]
fn zero_pty_contract() {
    for m in [
        "pty.write",
        "PTY.lease.acquire",
        "terminal.open",
        "shell.exec",
        "tty.raw",
        "x.pty",
    ] {
        assert!(is_pty_method(m.into()), "{m}");
        assert_eq!(
            assert_mobile_command_allowed(m.into()).unwrap_err().code(),
            "REMOTE.PTY_FORBIDDEN"
        );
        assert_eq!(
            assert_offline_command_allowed(m.into()).unwrap_err().code(),
            "REMOTE.PTY_FORBIDDEN"
        );
    }
    assert_eq!(
        assert_mobile_command_allowed("orc.prompt".into()).unwrap(),
        SaqrCommandDelivery::Holdable
    );
    assert_eq!(
        assert_mobile_command_allowed("orc.stop".into()).unwrap(),
        SaqrCommandDelivery::LiveOnly
    );
    let list = remote_method_allowlist();
    assert!(!list.is_empty());
    assert!(list.iter().all(|m| !is_pty_method(m.method.clone())));
}
