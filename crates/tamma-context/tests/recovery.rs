//! Crash recovery when B opens: each case built on disk the way a crash would leave it.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use serde_json::json;
use tamma_context::{ContextConfig, ContextError, ContextStore, Receipt};

async fn write_n(store: &ContextStore, project: &str, thread: &str, n: usize) -> Vec<Receipt> {
    let mut out_refs = Vec::new();
    for i in 0..n {
        let text = format!("entry {i}");
        out_refs.push(
            store
                .submit_turn_output(out(project, thread, json!({ "text": text })))
                .await
                .unwrap(),
        );
    }
    out_refs
}

#[tokio::test]
async fn a_torn_last_frame_is_truncated_and_its_rows_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 3).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let full = std::fs::metadata(&seg).unwrap().len();
    // Lose half of the last frame, as a disk that dropped unsynced bytes would. Its index row
    // was committed, so it now points past the end.
    let file = std::fs::OpenOptions::new().write(true).open(&seg).unwrap();
    file.set_len(full - 5).unwrap();
    drop(file);

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let conn = index(&ctx(&dir), "p");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM records"), 2);
    let end: u64 = conn
        .query_row("SELECT bytes_raw FROM segments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(std::fs::metadata(&seg).unwrap().len(), end);
    assert!(end < full - 5);
    assert_eq!(
        store.read(&refs[1].context_ref()).await.unwrap().data["text"],
        "entry 1"
    );
    assert!(matches!(
        store.read(&refs[2].context_ref()).await,
        Err(ContextError::NotFound)
    ));
    // Seq 3 may already be on an A event: it is never handed out again.
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4);
}

#[tokio::test]
async fn frames_synced_but_never_committed_are_reindexed() {
    let dir = tempfile::tempdir().unwrap();
    let big = big_text("uncommitted", 5000);
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        let mut refs = write_n(&store, "p", "t", 2).await;
        refs.push(
            store
                .submit_turn_output(out("p", "t", json!({ "text": big.clone() })))
                .await
                .unwrap(),
        );
        refs
    };
    // The crash came after fdatasync and before the commit: the last two rows, the blob row
    // and the thread's counter never reached the index.
    let conn = index(&ctx(&dir), "p");
    conn.execute_batch(
        "DELETE FROM records WHERE seq >= 2; DELETE FROM record_blobs; DELETE FROM blobs;
         UPDATE threads SET next_seq = 2;",
    )
    .unwrap();
    drop(conn);

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let conn = index(&ctx(&dir), "p");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM records"), 3);
    assert_eq!(count(&conn, "SELECT refs FROM blobs"), 1);
    let rec = store.read(&refs[2].context_ref()).await.unwrap();
    let hash = rec.data["text"]["$blob"].as_str().unwrap().to_owned();
    assert_eq!(rec.data["text"]["bytes"], 5000);
    assert_eq!(store.blob("p", &hash).await.unwrap(), big.as_bytes());
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4);
}

#[tokio::test]
async fn a_seal_that_reached_its_rename_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 3).await
    };
    // Stopped after the rename, before the index update and the .seg delete.
    let seg = live_seg(&ctx(&dir), "p", "t");
    let packed = zstd::stream::encode_all(&std::fs::read(&seg).unwrap()[..], 3).unwrap();
    let sealed_dir = thread_path(&ctx(&dir), "p", "sealed", "t");
    std::fs::create_dir_all(&sealed_dir).unwrap();
    std::fs::write(
        sealed_dir.join("00000000000000000001-00000000000000000003.zst"),
        packed,
    )
    .unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(!seg.exists());
    let conn = index(&ctx(&dir), "p");
    let (state, last): (String, i64) = conn
        .query_row("SELECT state, last_seq FROM segments", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((state.as_str(), last), ("sealed", 3));
    for (i, r) in refs.iter().enumerate() {
        let rec = store.read(&r.context_ref()).await.unwrap();
        assert_eq!(rec.data["text"], format!("entry {i}"));
    }
}

#[tokio::test]
async fn a_seal_cut_short_is_undone() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let packed = zstd::stream::encode_all(&std::fs::read(&seg).unwrap()[..], 3).unwrap();
    let sealed_dir = thread_path(&ctx(&dir), "p", "sealed", "t");
    std::fs::create_dir_all(&sealed_dir).unwrap();
    let zst = sealed_dir.join("00000000000000000001-00000000000000000002.zst");
    std::fs::write(&zst, &packed[..packed.len() / 2]).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(!zst.exists());
    assert!(seg.exists());
    assert_eq!(
        store.read(&refs[1].context_ref()).await.unwrap().data["text"],
        "entry 1"
    );
}

#[tokio::test]
async fn tmp_is_cleared_and_strays_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 1).await;
    }
    let project = project_path(&ctx(&dir), "p");
    std::fs::write(project.join("tmp").join("7.part"), b"half a blob").unwrap();
    let stray = thread_path(&ctx(&dir), "p", "live", "t").join("notes.txt");
    std::fs::write(&stray, b"not a segment").unwrap();
    // A project folder that crashed before its index, and one whose index never got its id.
    std::fs::create_dir(ctx(&dir).join("0000000000000000")).unwrap();
    let empty = ctx(&dir).join("1111111111111111");
    std::fs::create_dir(&empty).unwrap();
    std::fs::write(empty.join("index.sqlite"), b"").unwrap();

    let _store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(files(&project.join("tmp")).is_empty());
    assert!(stray.exists());
}

#[tokio::test]
async fn a_new_segment_with_a_torn_header_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        seal_bytes: 1,
        ..quick()
    };
    {
        let store = ContextStore::open_with(&ctx(&dir), config.clone()).unwrap();
        write_n(&store, "p", "t", 1).await;
    }
    // Seq 1 is sealed; the crash came while seq 2's new segment had 5 header bytes, and its
    // row had already been committed by a disk that then lost the bytes.
    let live = thread_path(&ctx(&dir), "p", "live", "t");
    std::fs::create_dir_all(&live).unwrap();
    let torn = live.join("00000000000000000002.seg");
    std::fs::write(&torn, b"TCTXS").unwrap();
    let conn = index(&ctx(&dir), "p");
    conn.execute_batch(
        "INSERT INTO segments VALUES ('t:t', 2, NULL, 'live', 60, 60);
         INSERT INTO records VALUES ('t:t', 2, 'turn_output', 0, NULL, NULL, NULL, 2, 16, 40);
         UPDATE threads SET next_seq = 3;",
    )
    .unwrap();
    drop(conn);
    // And a brand-new thread whose first segment is only a header.
    let fresh = thread_path(&ctx(&dir), "p", "live", "fresh");
    std::fs::create_dir_all(&fresh).unwrap();
    let mut header = b"TCTXSEG1".to_vec();
    header.extend_from_slice(&1u32.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    std::fs::write(fresh.join("00000000000000000001.seg"), header).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    assert!(!torn.exists());
    assert!(files(&fresh).is_empty());
    let conn = index(&ctx(&dir), "p");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM records"), 1);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM segments"), 1);
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 3);
}

#[tokio::test]
async fn rows_past_a_truncation_give_back_their_blob_refs() {
    let dir = tempfile::tempdir().unwrap();
    let big = big_text("shared", 6000);
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        for _ in 0..2 {
            store
                .submit_turn_output(out("p", "t", json!({ "text": big.clone() })))
                .await
                .unwrap();
        }
    }
    assert_eq!(count(&index(&ctx(&dir), "p"), "SELECT refs FROM blobs"), 2);
    let seg = live_seg(&ctx(&dir), "p", "t");
    let len = std::fs::metadata(&seg).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&seg)
        .unwrap()
        .set_len(len - 1)
        .unwrap();
    let _store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let conn = index(&ctx(&dir), "p");
    assert_eq!(count(&conn, "SELECT refs FROM blobs"), 1);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM record_blobs"), 1);
}

#[tokio::test]
async fn a_frame_with_a_malformed_blob_reference_reindexes_without_it() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 1).await;
    }
    // A segment the writer never made (a tampered disk): its stubs name no real blob, one of
    // them too short to cut a folder name from.
    let body = serde_json::to_vec(&json!({
        "v": 1, "seq": 1, "at_ms": 1, "kind": "turn_output", "project_id": "p",
        "thread_key": "t:forged",
        "data": { "text": { "$blob": "sha256:" }, "result": { "$blob": "sha256:../x" } },
    }))
    .unwrap();
    let mut seg = b"TCTXSEG1".to_vec();
    seg.extend_from_slice(&1u32.to_le_bytes());
    seg.extend_from_slice(&0u32.to_le_bytes());
    seg.extend_from_slice(&(body.len() as u32).to_le_bytes());
    seg.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    seg.extend_from_slice(&body);
    let live = thread_path(&ctx(&dir), "p", "live", "forged");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("00000000000000000001.seg"), seg).unwrap();

    let _store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let conn = index(&ctx(&dir), "p");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM records"), 2);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM blobs"), 0);
}
