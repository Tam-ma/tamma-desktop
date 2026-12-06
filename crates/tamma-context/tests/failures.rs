//! B failing: a store that cannot open, and batches or seals that fail while it runs.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::*;
use serde_json::json;
use tamma_context::{ContextConfig, ContextError, ContextHandle, ContextStore};

#[tokio::test]
async fn a_store_that_cannot_open_answers_unavailable_and_warns() {
    let dir = tempfile::tempdir().unwrap();
    // `context` is a plain file, so B cannot make its folder.
    std::fs::write(ctx(&dir), b"in the way").unwrap();
    let handle = ContextHandle::open(&ctx(&dir), quick());
    assert!(handle.warning().is_some());
    let err = handle
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap_err();
    assert!(matches!(err, ContextError::Unavailable(_)));
    assert_eq!(err.code(), "unavailable");
    assert!(matches!(handle.store(), Err(ContextError::Unavailable(_))));
}

#[tokio::test]
async fn an_open_handle_writes_and_has_no_warning() {
    let dir = tempfile::tempdir().unwrap();
    let handle = ContextHandle::open(&ctx(&dir), quick());
    assert_eq!(handle.warning(), None);
    let r = handle
        .submit_turn_output(out("p", "t", json!({ "text": "ok" })))
        .await
        .unwrap();
    let rec = handle
        .store()
        .unwrap()
        .read(&r.context_ref())
        .await
        .unwrap();
    assert_eq!(rec.data["text"], "ok");
    // A drained daemon closes B: the lock is free at once and later writes are refused.
    handle.shutdown();
    let late = handle.submit_turn_output(out("p", "t", json!({}))).await;
    assert!(matches!(late, Err(ContextError::Unavailable(_))));
    drop(ContextStore::open_with(&ctx(&dir), quick()).unwrap());
}

#[tokio::test]
async fn a_failed_batch_answers_every_draft_and_the_next_open_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    store
        .submit_turn_output(out("p", "first", json!({})))
        .await
        .unwrap();
    // A new thread needs `live/<dir>`; make that path a file so the batch cannot write.
    let blocker = thread_path(&ctx(&dir), "p", "live", "second");
    std::fs::write(&blocker, b"x").unwrap();
    let a = store.submit_turn_output(out("p", "second", json!({})));
    let b = store.submit_turn_output(out("p", "second", json!({})));
    assert!(matches!(a.await, Err(ContextError::Unsafe(_))));
    assert!(matches!(b.await, Err(ContextError::Unsafe(_))));
    std::fs::remove_file(&blocker).unwrap();
    let r = store
        .submit_turn_output(out("p", "second", json!({ "text": "after" })))
        .await
        .unwrap();
    assert_eq!(r.seq, 1);
    assert_eq!(
        store.read(&r.context_ref()).await.unwrap().data["text"],
        "after"
    );
}

#[tokio::test]
async fn a_project_that_cannot_open_fails_its_drafts_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    std::fs::write(project_path(&ctx(&dir), "blocked"), b"x").unwrap();
    let blocked = store.submit_turn_output(out("blocked", "t", json!({})));
    let fine = store.submit_turn_output(out("fine", "t", json!({})));
    assert!(blocked.await.is_err());
    assert_eq!(fine.await.unwrap().seq, 1);
}

/// Makes thread `t`'s sealed folder a file, so every seal of it fails.
fn block_seals(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let sealed = thread_path(&ctx(dir), "p", "sealed", "t");
    std::fs::create_dir_all(sealed.parent().unwrap()).unwrap();
    std::fs::write(&sealed, b"x").unwrap();
    sealed
}

#[tokio::test]
async fn a_failed_size_seal_keeps_the_segment_live() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        seal_bytes: 1,
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    std::fs::create_dir_all(project_path(&ctx(&dir), "p")).unwrap();
    let sealed = block_seals(&dir);
    let r = store
        .submit_turn_output(out("p", "t", json!({ "text": "kept" })))
        .await
        .unwrap();
    settle(&store).await;
    assert!(live_seg(&ctx(&dir), "p", "t").exists());
    std::fs::remove_file(&sealed).unwrap();
    // The project was closed; reading reopens it and recovery keeps the live segment.
    assert_eq!(
        store.read(&r.context_ref()).await.unwrap().data["text"],
        "kept"
    );
}

#[tokio::test]
async fn a_failed_idle_seal_closes_the_project_until_its_next_use() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        idle_seal: Duration::from_millis(30),
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    std::fs::create_dir_all(project_path(&ctx(&dir), "p")).unwrap();
    let sealed = block_seals(&dir);
    let r = store
        .submit_turn_output(out("p", "t", json!({ "text": "idle" })))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seg = live_seg(&ctx(&dir), "p", "t");
    std::fs::remove_file(&sealed).unwrap();
    assert_eq!(
        store.read(&r.context_ref()).await.unwrap().data["text"],
        "idle"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while seg.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "never sealed after reopening"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_failed_seal_on_close_leaves_the_segment_for_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        max_open_projects: 1,
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    let r = store
        .submit_turn_output(out("p", "t", json!({ "text": "closing" })))
        .await
        .unwrap();
    let sealed = block_seals(&dir);
    store
        .submit_turn_output(out("q", "t", json!({})))
        .await
        .unwrap();
    assert!(live_seg(&ctx(&dir), "p", "t").exists());
    std::fs::remove_file(&sealed).unwrap();
    assert_eq!(
        store.read(&r.context_ref()).await.unwrap().data["text"],
        "closing"
    );
}
