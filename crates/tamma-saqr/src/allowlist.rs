//! The explicit remote command allowlist (MOBILE-REMOTE §1, §5–6).
//!
//! Remote principals reach a dedicated gateway with an explicit method allowlist; everything
//! not listed is refused. Host governance (Action Catalog floors, the autonomy dial) still
//! applies to every allowed command when the daemon executes it.
//!
//! The Mobile Companion intentionally has **no raw PTY terminal**: any terminal/PTY/shell method
//! is refused with `REMOTE.PTY_FORBIDDEN`, regardless of session state.

use crate::error::{codes, Result, SaqrError};

/// How a remote command may be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Read-only or time-sensitive: live connectivity only (approval verdicts, stop).
    LiveOnly,
    /// May be queued offline and held by the relay as a sealed envelope.
    Holdable,
}

/// Remote methods and their delivery class.
pub const REMOTE_METHODS: &[(&str, Delivery)] = &[
    ("device.list", Delivery::LiveOnly),
    ("remote.ping", Delivery::LiveOnly),
    ("orc.prompt", Delivery::Holdable),
    ("orc.steer", Delivery::Holdable),
    ("orc.stop", Delivery::LiveOnly),
    ("thread.list", Delivery::LiveOnly),
    ("thread.read", Delivery::LiveOnly),
    ("inbox.list", Delivery::LiveOnly),
    ("task.respond", Delivery::LiveOnly),
    ("workflow.list", Delivery::LiveOnly),
    ("workflow.read", Delivery::LiveOnly),
    ("diff.read", Delivery::LiveOnly),
    ("quota.read", Delivery::LiveOnly),
    ("events.resume", Delivery::LiveOnly),
    ("command.status", Delivery::LiveOnly),
    ("peer.message.deliver", Delivery::Holdable),
    ("peer.message.reply", Delivery::Holdable),
    ("peer.message.ack", Delivery::Holdable),
];

/// Method prefixes that would expose a terminal — never reachable remotely.
const PTY_PREFIXES: &[&str] = &["pty.", "terminal.", "shell.", "tty."];

/// `true` for terminal-shaped methods.
pub fn is_pty_method(method: &str) -> bool {
    let m = method.to_ascii_lowercase();
    PTY_PREFIXES.iter().any(|p| m.starts_with(p)) || m.contains(".pty.") || m.ends_with(".pty")
}

fn pty_forbidden() -> SaqrError {
    SaqrError::forbidden(
        codes::PTY_FORBIDDEN,
        "remote devices cannot attach to or write a terminal; the PTY lease is local-only",
    )
}

/// Checks a live (Noise session) remote command.
pub fn check_live(method: &str) -> Result<Delivery> {
    if is_pty_method(method) {
        return Err(pty_forbidden());
    }
    REMOTE_METHODS
        .iter()
        .find(|(m, _)| *m == method)
        .map(|(_, d)| *d)
        .ok_or_else(|| {
            SaqrError::forbidden(
                codes::METHOD_FORBIDDEN,
                "this method is not available to remote devices",
            )
        })
}

/// Checks a command arriving in an offline (held) envelope.
pub fn check_offline(method: &str) -> Result<()> {
    match check_live(method)? {
        Delivery::Holdable => Ok(()),
        Delivery::LiveOnly => Err(SaqrError::forbidden(
            codes::LIVE_REQUIRED,
            "this command needs a live connection and cannot be delivered offline",
        )),
    }
}

/// Remote methods this crate answers with its own named-field allowlist, never through the
/// host's executor (and so never through the host's own reply allowlist).
pub const PROJECTED_HERE: &[&str] = &["device.list"];

/// The only fields of a `device.list` device row a paired device receives. Key material
/// (`jkt`, `noiseFingerprint`), a peer's network route (`peerRoute`), its host id, counters and
/// anything a later change adds to the local row stay on this computer.
pub const DEVICE_LIST_ROW_FIELDS: &[&str] = &[
    "deviceId",
    "label",
    "platform",
    "status",
    "approvedAt",
    "lastSeenAt",
];

/// What a paired device receives for `device.list`: each row rebuilt from
/// [`DEVICE_LIST_ROW_FIELDS`] only, plus the computer's `hostName` (the person's label for it,
/// never the OS computer name). Nothing else of the local reply is copied.
pub fn device_list_reply(local: &serde_json::Value) -> serde_json::Value {
    use serde_json::{Map, Value};
    let devices: Vec<Value> = local["devices"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            let kept: Map<String, Value> = DEVICE_LIST_ROW_FIELDS
                .iter()
                .filter_map(|&f| {
                    row.get(f)
                        .filter(|v| !v.is_object() && !v.is_array())
                        .map(|v| (f.to_owned(), v.clone()))
                })
                .collect();
            Value::Object(kept)
        })
        .collect();
    let mut out = serde_json::json!({ "devices": devices });
    if let Some(name) = local["hostName"].as_str() {
        out["hostName"] = Value::from(name);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_list_replies_keep_only_named_fields() {
        let local = serde_json::json!({
            "hostName": "Studio",
            "localPath": "/home/someone/state",
            "devices": [{
                "deviceId": "dev-1",
                "label": "Phone",
                "platform": "ios",
                "status": "active",
                "approvedAt": 1,
                "lastSeenAt": 2,
                "deviceKind": "desktop",
                "jkt": "thumbprint",
                "noiseFingerprint": "fingerprint",
                "peerRoute": "ws://10.0.0.2:47321/saqr",
                "remoteHostId": "host-other",
                "generation": 3,
                "envelopeEpoch": 4,
                "futureField": {"nested": "value"},
            }, "not a row"],
        });
        assert_eq!(
            device_list_reply(&local),
            serde_json::json!({
                "hostName": "Studio",
                "devices": [{
                    "deviceId": "dev-1",
                    "label": "Phone",
                    "platform": "ios",
                    "status": "active",
                    "approvedAt": 1,
                    "lastSeenAt": 2,
                }],
            })
        );
        let text = device_list_reply(&local).to_string();
        for leak in [
            "peerRoute",
            "jkt",
            "noiseFingerprint",
            "10.0.0.2",
            "futureField",
            "localPath",
        ] {
            assert!(!text.contains(leak), "{leak}");
        }
    }

    #[test]
    fn device_list_is_a_remote_method() {
        for m in PROJECTED_HERE {
            assert!(REMOTE_METHODS.iter().any(|(r, _)| r == m), "{m}");
        }
    }

    #[test]
    fn pty_methods_are_always_refused() {
        for m in [
            "pty.write",
            "pty.attach",
            "PTY.lease.acquire",
            "terminal.open",
            "shell.exec",
            "workspace.pty.spawn",
        ] {
            assert_eq!(
                check_live(m).map_err(|e| e.code),
                Err(codes::PTY_FORBIDDEN),
                "{m}"
            );
            assert_eq!(
                check_offline(m).map_err(|e| e.code),
                Err(codes::PTY_FORBIDDEN),
                "{m}"
            );
        }
    }

    #[test]
    fn allowlist_and_delivery_classes() {
        assert_eq!(check_live("orc.prompt"), Ok(Delivery::Holdable));
        assert_eq!(check_live("task.respond"), Ok(Delivery::LiveOnly));
        assert_eq!(check_offline("orc.prompt"), Ok(()));
        assert_eq!(
            check_offline("task.respond").map_err(|e| e.code),
            Err(codes::LIVE_REQUIRED)
        );
        assert_eq!(
            check_live("device.pair.approve").map_err(|e| e.code),
            Err(codes::METHOD_FORBIDDEN)
        );
        assert_eq!(
            check_live("backup.export").map_err(|e| e.code),
            Err(codes::METHOD_FORBIDDEN)
        );
    }
}
