#![allow(clippy::disallowed_types)]
use serde_json::{json, Value};
use tamma_desktop_lib::{
    daemon_client::{ClientError, RpcError, RPC_CONFLICT},
    daemon_link::{receipt_for, ReceiptState},
};

#[test]
fn connection_failures_leave_receipts_unknown_and_rejections_are_final() {
    use ClientError as E;
    use ReceiptState::{Denied, Unknown};
    let rpc = |code| {
        E::Rpc(RpcError {
            code,
            message: "Request refused".into(),
            data: None,
        })
    };
    let cases = [
        (
            E::Io(std::io::Error::other("peer lost")),
            "DAEMON.IO",
            Unknown,
        ),
        (E::TooLarge { len: 512 }, "DAEMON.FRAME_TOO_LARGE", Denied),
        (E::BadLength { len: 0 }, "DAEMON.MALFORMED_FRAME", Denied),
        (E::BadKind { kind: 9 }, "DAEMON.MALFORMED_FRAME", Denied),
        (
            E::Json(serde_json::from_str::<Value>("{").unwrap_err()),
            "DAEMON.BAD_JSON",
            Denied,
        ),
        (rpc(RPC_CONFLICT), "DAEMON.CONFLICT", Denied),
        (rpc(-32602), "DAEMON.RPC_ERROR", Denied),
        (E::Closed, "DAEMON.CLOSED", Unknown),
        (E::Timeout, "DAEMON.TIMEOUT", Unknown),
        (
            E::Endpoint("unavailable".into()),
            "DAEMON.BAD_ENDPOINT",
            Denied,
        ),
    ];
    for (error, code, state) in cases {
        assert_eq!(error.code(), code);
        let receipt = receipt_for("command-7".into(), Err(error));
        assert_eq!(receipt.state, state);
        assert_eq!(receipt.command_id, "command-7");
        assert!(receipt.reason.is_some_and(|s| !s.is_empty()));
    }
}

#[test]
fn replay_cursor_retains_full_precision_on_the_ui_channel() {
    let event = tamma_desktop_lib::daemon_link::BridgeEvent::Events {
        events: vec![],
        high_water: u64::MAX,
        reset: true,
        replay: true,
    };
    let wire = serde_json::to_value(event).unwrap();
    assert_eq!(wire["highWater"], json!("18446744073709551615"));
    assert_eq!(
        tamma_desktop_lib::daemon_client::seq_of(wire.get("highWater")),
        Some(u64::MAX)
    );
}
