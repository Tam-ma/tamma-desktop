#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn a_full_writer_queue_can_be_retried_after_committed_work_drains() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &dir.path().join("store.db"),
        &dir.path().join("blobs"),
        StoreConfig {
            writer_queue: 1,
            ..Default::default()
        },
    )
    .unwrap();
    let (entered, running) = mpsc::sync_channel(0);
    let (resume, resumed) = mpsc::channel();
    let (drained, done) = mpsc::channel();
    store
        .submit(Box::new(move |_| {
            entered.send(()).unwrap();
            let _ = resumed.recv();
        }))
        .unwrap();
    running.recv().unwrap();
    store
        .submit(Box::new(move |_| {
            drained.send(()).unwrap();
        }))
        .unwrap();
    let overload = store.checkpoint(CheckpointMode::Passive);
    // Release the worker before checking the reply, including on assertion failure.
    resume.send(()).unwrap();
    done.recv().unwrap();
    assert!(matches!(overload, Err(StoreError::Overloaded)));
    assert!(store.checkpoint(CheckpointMode::Passive).is_ok());
}

#[test]
fn interrupted_reader_pool_access_preserves_the_durable_head() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &dir.path().join("store.db"),
        &dir.path().join("blobs"),
        Default::default(),
    )
    .unwrap();
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = store.inner.readers.lock().unwrap();
        panic!("interrupted while returning a reader");
    }));
    assert!(interrupted.is_err());
    let event = tamma_core::NewEvent::new(
        "LOG.WRITE.COMPLETED".parse().unwrap(),
        serde_json::json!({}),
    );
    let outcome = store.append(AppendRequest::events(vec![event])).unwrap();
    assert_eq!(store.head().unwrap(), outcome.events[0].seq);
    assert_eq!(store.snapshot().unwrap().head, outcome.events[0].seq);
}
