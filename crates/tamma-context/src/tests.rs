//! Tests that need to hold the writer still: a full queue and a stopped writer.

use std::sync::mpsc;

use serde_json::json;

use super::*;

fn out(text: &str) -> TurnOutput {
    TurnOutput::new(Some("p"), ThreadKey::thread("t1"), json!({ "text": text }))
}

/// Holds the writer until the returned sender is dropped.
fn hold(store: &ContextStore) -> mpsc::Sender<()> {
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    store
        .tx
        .send(Msg::Control(Control::Hold {
            held: held_tx,
            release: release_rx,
        }))
        .unwrap();
    held_rx.recv().unwrap();
    release_tx
}

#[tokio::test]
async fn a_full_queue_answers_busy_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        queue_capacity: 2,
        ..Default::default()
    };
    let store = ContextStore::open_with(&dir.path().join("context"), config).unwrap();
    let release = hold(&store);
    let first = store.submit_turn_output(out("a"));
    let second = store.submit_turn_output(out("b"));
    let third = store.submit_turn_output(out("c"));
    let err = third.await.unwrap_err();
    assert!(matches!(err, ContextError::Busy));
    assert_eq!(err.code(), "busy");
    drop(release);
    assert_eq!(first.await.unwrap().seq, 1);
    assert_eq!(second.await.unwrap().seq, 2);
}

#[tokio::test]
async fn a_queue_over_its_byte_budget_answers_busy() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        queue_bytes: 64 << 10,
        ..Default::default()
    };
    let store = ContextStore::open_with(&dir.path().join("context"), config).unwrap();
    let release = hold(&store);
    let big = "x".repeat(40 << 10);
    // The first output always goes in, even alone over the budget.
    let first = store.submit_turn_output(out(&"y".repeat(100 << 10)));
    let second = store.submit_turn_output(out(&big));
    assert!(matches!(second.await, Err(ContextError::Busy)));
    drop(release);
    assert_eq!(first.await.unwrap().seq, 1);
    // Its bytes were given back once written, so the budget is free again.
    assert_eq!(store.queued.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(store.submit_turn_output(out(&big)).await.unwrap().seq, 2);
}

#[tokio::test]
async fn a_stopped_writer_answers_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open(&dir.path().join("context")).unwrap();
    let release = hold(&store);
    store.tx.send(Msg::Control(Control::Shutdown)).unwrap();
    // Queued behind the stop: its answer is dropped with the writer.
    let queued = store.submit_turn_output(out("a"));
    drop(release);
    let err = queued.await.unwrap_err();
    assert!(matches!(err, ContextError::Unavailable(_)));
    assert_eq!(err.code(), "unavailable");
    // Once the writer has exited, the queue itself is closed.
    store.shutdown();
    let late = store.submit_turn_output(out("b")).await;
    assert!(matches!(late, Err(ContextError::Unavailable(_))));
}
