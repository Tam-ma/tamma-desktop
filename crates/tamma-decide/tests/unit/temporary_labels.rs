#![allow(clippy::unwrap_used)]
use super::write_temporary_labels;
use std::fs::{self, File};

#[test]
fn failure_to_open_or_write_the_temporary_label_file_reaches_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let error = File::open(&missing).unwrap_err().to_string();
    assert_eq!(
        write_temporary_labels(File::open(&missing), b"new"),
        Err(error)
    );
    let file = dir.path().join("labels");
    fs::write(&file, b"previous").unwrap();
    assert!(write_temporary_labels(File::open(&file), b"new").is_err());
    assert_eq!(fs::read(&file).unwrap(), b"previous");
}

#[cfg(unix)]
#[test]
fn a_successful_write_that_cannot_be_synced_reports_a_persistence_failure() {
    use std::{io::Read, os::fd::OwnedFd};
    let (mut reader, writer) = std::io::pipe().unwrap();
    let output = File::from(OwnedFd::from(writer));
    let sync_error = output
        .try_clone()
        .unwrap()
        .sync_all()
        .unwrap_err()
        .to_string();
    let result = write_temporary_labels(Ok(output), b"project");
    let mut written = String::new();
    reader.read_to_string(&mut written).unwrap();
    assert_eq!(written, "project");
    assert_eq!(result, Err(sync_error));
}
