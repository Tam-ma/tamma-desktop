#![allow(clippy::unwrap_used)]
use std::time::{Duration, Instant};

use serde_json::json;
use tamma_core::ErrorCode;
use tamma_pty::{b64, lease::LeaseState, OutputPage, PtyError, TermSize};

#[test]
fn binary_pages_round_trip_through_the_client_encoding() {
    let mut wire = json!({
        "terminal_id":"term", "epoch":"run", "from":5, "next":9, "head":9,
        "retained_from":0, "data":"AP8bCg==", "more":false, "reset":null,
        "decoder_reset":false, "skipped_leading":0, "partial_line_start":false, "exit":null
    });
    let page: OutputPage = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(page.data, [0, 255, 27, 10]);
    assert_eq!(serde_json::to_value(&page).unwrap(), wire);
    assert_eq!(b64::encode(&page.data), wire["data"]);
    assert_eq!(
        b64::decode(wire["data"].as_str().unwrap()).unwrap(),
        page.data
    );
    wire["data"] = json!("invalid!");
    assert!(b64::decode("invalid!").is_err());
    assert!(serde_json::from_value::<OutputPage>(wire).is_err());
}

#[test]
fn frame_activity_extends_the_lease_until_the_exact_deadline() {
    let mut lease = LeaseState::default();
    let now = Instant::now();
    let ttl = Duration::from_secs(2);
    let grant = lease.acquire(1, "writer", ttl, false, now).unwrap();
    let active = now + Duration::from_secs(1);
    lease.admit(1, grant.fence, 1, active).unwrap();
    assert_eq!(lease.holder(now + ttl), Some((1, grant.fence, "writer")));
    let err = PtyError::from(lease.acquire(2, "next", ttl, false, now + ttl).unwrap_err());
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert_eq!(
        err.data(),
        Some(json!({"reason":"held","holder":1,"expires_in_ms":1000}))
    );
    assert_eq!(lease.holder(active + ttl), None);
    let next = lease.acquire(2, "next", ttl, false, active + ttl).unwrap();
    assert!(!next.took_over);
    assert!(next.fence > grant.fence);
    assert_eq!(lease.revoke(), Some(next.fence));
    assert_eq!(lease.last_fence(), next.fence);
    assert_eq!(lease.revoke(), None);
}

#[test]
fn terminal_dimensions_validate_both_axes_at_the_boundary() {
    for rows in [0, 1, 1000, 1001] {
        for cols in [0, 1, 1000, 1001] {
            let size = TermSize { rows, cols };
            match size.validate() {
                Ok(actual) => {
                    assert!([1, 1000].contains(&rows) && [1, 1000].contains(&cols));
                    assert_eq!(actual, size);
                }
                Err(error) => {
                    assert!([0, 1001].contains(&rows) || [0, 1001].contains(&cols));
                    assert_eq!(error.code(), ErrorCode::InvalidParams);
                }
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn terminating_a_windows_terminal_leader_stops_its_process() {
    use std::process::{Command, Stdio};
    use tamma_pty::process::{terminate_tree, tree_members};
    // Keep the command interpreter waiting for input on a pipe owned by the test.
    let mut child = Command::new("cmd.exe")
        .args(["/D", "/Q"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    terminate_tree(pid, Duration::ZERO);
    // Close stdin so a failed termination also returns to the test.
    drop(child.stdin.take());
    assert!(!child.wait().unwrap().success());
    assert!(tree_members(pid).is_empty());
}

#[test]
fn all_terminal_errors_have_their_client_code_and_lease_detail() {
    use tamma_pty::LeaseError;
    let cases = [
        PtyError::NotFound("term".into()),
        PtyError::InvalidCwd("cwd".into()),
        PtyError::Invalid("request".into()),
        PtyError::Spawn("spawn".into()),
        PtyError::Exited("term".into()),
        PtyError::TooMany(1),
        PtyError::Io(std::io::Error::other("fixture")),
        PtyError::Lease(LeaseError::NoLease),
    ];
    for error in cases {
        let expected = match &error {
            PtyError::NotFound(_) => ErrorCode::NotFound,
            PtyError::InvalidCwd(_) | PtyError::Invalid(_) => ErrorCode::InvalidParams,
            PtyError::Spawn(_) | PtyError::Io(_) => ErrorCode::Internal,
            PtyError::Exited(_) | PtyError::Lease(_) => ErrorCode::Conflict,
            PtyError::TooMany(_) => ErrorCode::Overloaded,
        };
        assert_eq!(error.code(), expected);
        assert_eq!(
            error.data(),
            matches!(error, PtyError::Lease(_)).then(|| json!({"reason":"no_lease"}))
        );
    }
}
