#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::Fixture;
use tamma_store::{BlobLookup, Retention, StoreError};

#[test]
fn export_marks_missing_expendable_data_expired_in_the_restored_database() {
    let src = Fixture::new();
    let dest = Fixture::new();
    let store = src.open();
    let required = store.put_blob(b"keep", Retention::Required).unwrap();
    let expendable = store.put_blob(b"cache", Retention::Expendable).unwrap();
    let file = src
        .blobs()
        .join(&expendable.digest[..2])
        .join(&expendable.digest);
    std::fs::remove_file(file).unwrap();
    let manifest = store.backup_to(dest.path()).unwrap();
    assert_eq!(manifest.blobs.as_slice(), std::slice::from_ref(&required));
    let restored = dest.open();
    assert_eq!(
        restored.get_blob(&required.digest).unwrap(),
        BlobLookup::Present(b"keep".to_vec())
    );
    assert_eq!(
        restored.get_blob(&expendable.digest).unwrap(),
        BlobLookup::Expired
    );
    assert!(matches!(
        store.backup_to(dest.path()),
        Err(StoreError::Invalid(_))
    ));
    assert_eq!(
        store.get_blob(&expendable.digest).unwrap(),
        BlobLookup::Expired
    );
}

#[test]
fn missing_required_data_aborts_export_and_is_reported_on_reopen() {
    let src = Fixture::new();
    let dest = Fixture::new();
    let store = src.open();
    let required = store.put_blob(b"keep", Retention::Required).unwrap();
    std::fs::remove_file(
        src.blobs()
            .join(&required.digest[..2])
            .join(&required.digest),
    )
    .unwrap();
    assert!(
        matches!(store.backup_to(dest.path()),Err(StoreError::Corrupt(message)) if message.contains(&required.digest))
    );
    drop(store);
    let reopened = src.open();
    assert_eq!(
        reopened.reconcile_report().required_missing.as_slice(),
        std::slice::from_ref(&required.digest)
    );
    assert!(matches!(
        reopened.get_blob(&required.digest),
        Err(StoreError::Corrupt(_))
    ));
}

#[test]
fn each_checkpoint_mode_publishes_its_report_without_changing_the_event_head() {
    use tamma_store::CheckpointMode::*;
    let src = Fixture::new();
    let store = src.open();
    let head = common::append_one(
        &store,
        common::ev("THREAD.START.COMPLETED", serde_json::json!({}), &[]),
    );
    for mode in [Passive, Full, Restart, Truncate] {
        let name = match mode {
            Passive => "passive",
            Full => "full",
            Restart => "restart",
            Truncate => "truncate",
        };
        let report = store.checkpoint(mode).unwrap();
        let stats = store.telemetry().unwrap();
        assert_eq!(stats.head, head);
        assert_eq!(stats.event_count, 1);
        assert!(!report.busy);
        assert_eq!(report.mode, mode);
        assert_eq!(serde_json::to_value(&report).unwrap()["mode"], name);
        assert_eq!(stats.last_checkpoint, Some(report));
    }
}
