use super::*;
use std::process::{Command, Stdio};

#[test]
fn watch_reports_the_same_process_before_and_after_its_input_closes() {
    assert!(ProcessWatch::open(0).is_none());
    assert_eq!(process_creation_time(0), None);
    // findstr reads the pipe until EOF. Holding stdin open keeps the child alive for the
    // first observation, without timing assumptions.
    let mut child = Command::new("findstr.exe")
        .arg("fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let watch = ProcessWatch::open(child.id()).unwrap();
    assert_eq!(Some(watch.created()), process_creation_time(child.id()));
    assert!(watch.running());
    drop(child.stdin.take());
    let _ = child.wait().unwrap();
    assert!(!watch.running());
    assert!(watch.created() > 0);
}

#[test]
fn snapshot_retry_classification_preserves_the_original_windows_error() {
    for code in [
        ERROR_NOT_ENOUGH_MEMORY,
        ERROR_NO_MORE_FILES,
        ERROR_BAD_LENGTH,
        ERROR_INSUFFICIENT_BUFFER,
        ERROR_PARTIAL_COPY,
    ] {
        assert!(
            matches!(classify_os_error(Some(code)), SnapshotError::Transient(Some(observed)) if observed == code)
        );
    }
    for code in [None, Some(5), Some(0)] {
        assert!(
            matches!(classify_os_error(code), SnapshotError::Permanent(observed) if observed == code)
        );
    }
}
