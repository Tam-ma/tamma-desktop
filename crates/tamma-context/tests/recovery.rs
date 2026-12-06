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
    // Its row was committed, so these were acknowledged bytes: a copy is kept.
    let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
    assert_eq!(copies.len(), 1);
    assert_eq!(std::fs::read(&copies[0]).unwrap().len() as u64, full - 5);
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
    // Seq 1 is sealed; the crash came while seq 2's new segment had 11 header bytes, and its
    // row had already been committed by a disk that then lost the bytes.
    let live = thread_path(&ctx(&dir), "p", "live", "t");
    std::fs::create_dir_all(&live).unwrap();
    let torn = live.join("00000000000000000002.seg");
    std::fs::write(&torn, b"TCTXSEG1\x01\0\0").unwrap();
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
    // A header cut short holds no record: nothing to keep a copy of.
    assert!(!thread_path(&ctx(&dir), "p", "quarantine", "t").exists());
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

/// Copies a closed project's index (SQLite has folded its WAL in on close).
fn snapshot_index(dir: &tempfile::TempDir) -> Vec<u8> {
    std::fs::read(project_path(&ctx(dir), "p").join("index.sqlite")).unwrap()
}

fn restore_index(dir: &tempfile::TempDir, bytes: &[u8]) {
    let project = project_path(&ctx(dir), "p");
    for name in ["index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    std::fs::write(project.join("index.sqlite"), bytes).unwrap();
}

fn sealing() -> ContextConfig {
    ContextConfig {
        idle_seal: std::time::Duration::from_millis(1),
        ..quick()
    }
}

#[tokio::test]
async fn an_index_that_lost_a_seal_points_back_at_the_sealed_file() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 3).await
    };
    let before_seal = snapshot_index(&dir);
    {
        // Opening with a 1 ms idle limit seals the idle segment at once.
        let store = ContextStore::open_with(&ctx(&dir), sealing()).unwrap();
        settle(&store).await;
    }
    assert_eq!(sealed(&ctx(&dir), "p", "t").len(), 1);
    assert!(files(&thread_path(&ctx(&dir), "p", "live", "t")).is_empty());
    // The unlink survived a power loss; the index update did not.
    restore_index(&dir, &before_seal);

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    for (i, r) in refs.iter().enumerate() {
        let rec = store.read(&r.context_ref()).await.unwrap();
        assert_eq!(rec.data["text"], format!("entry {i}"));
    }
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4);
}

#[tokio::test]
async fn a_live_row_with_no_bytes_anywhere_is_dropped_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    std::fs::remove_file(live_seg(&ctx(&dir), "p", "t")).unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        store.read(&refs[0].context_ref()).await,
        Err(ContextError::NotFound)
    ));
    // The committed counter still stands: seqs 1 and 2 are never handed out again.
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 3);
}

/// Seqs 1-3 of `p/t` sealed into one file.
async fn sealed_three(dir: &tempfile::TempDir) -> Vec<Receipt> {
    let refs = {
        let store = ContextStore::open_with(&ctx(dir), quick()).unwrap();
        write_n(&store, "p", "t", 3).await
    };
    let store = ContextStore::open_with(&ctx(dir), sealing()).unwrap();
    settle(&store).await;
    drop(store);
    let files = sealed(&ctx(dir), "p", "t");
    assert_eq!(files.len(), 1);
    assert!(files[0]
        .to_string_lossy()
        .ends_with(&format!("{:020}-{:020}.zst", 1, 3)));
    refs
}

#[tokio::test]
async fn a_lost_index_never_hands_out_a_sealed_seq_again() {
    let dir = tempfile::tempdir().unwrap();
    let refs = sealed_three(&dir).await;
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4);
    // The sealed records were indexed again from the file, so their refs still resolve.
    let rec = store.read(&refs[1].context_ref()).await.unwrap();
    assert_eq!(rec.data["text"], "entry 1");
}

#[tokio::test]
async fn a_sealed_file_that_does_not_decode_still_sets_the_floor() {
    let dir = tempfile::tempdir().unwrap();
    let refs = sealed_three(&dir).await;
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    std::fs::write(&zst, b"no longer zstd").unwrap();
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        store.read(&refs[0].context_ref()).await,
        Err(ContextError::NotFound)
    ));
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(
        next.seq, 4,
        "the name 1-3 of the unreadable file still counts"
    );
    assert!(zst.exists(), "an unreadable sealed file is kept");
    drop(store);
    assert_one_sealed_copy(&dir, b"no longer zstd").await;
}

/// One quarantine copy of the sealed file's stored bytes, made once: a reopen that recovers
/// the project again copies nothing more.
async fn assert_one_sealed_copy(dir: &tempfile::TempDir, stored: &[u8]) {
    for _ in 0..2 {
        let copies = files(&thread_path(&ctx(dir), "p", "quarantine", "t"));
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).unwrap(), stored);
        let store = ContextStore::open_with(&ctx(dir), quick()).unwrap();
        store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn damage_in_the_middle_quarantines_and_keeps_the_intact_records() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 5).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let mut bytes = std::fs::read(&seg).unwrap();
    let original = bytes.clone();
    // Flip one byte inside record 1's body (just past the header and its frame head).
    bytes[16 + 8 + 4] ^= 0x20;
    std::fs::write(&seg, &bytes).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        store.read(&refs[0].context_ref()).await,
        Err(ContextError::NotFound)
    ));
    for (i, r) in refs.iter().enumerate().skip(1) {
        let rec = store.read(&r.context_ref()).await.unwrap();
        assert_eq!(rec.data["text"], format!("entry {i}"));
    }
    let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
    assert_eq!(copies.len(), 1);
    assert_eq!(std::fs::read(&copies[0]).unwrap().len(), original.len());
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 6);
}

#[tokio::test]
async fn a_segment_with_no_frame_left_is_kept_aside_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let bytes = vec![b'X'; std::fs::metadata(&seg).unwrap().len() as usize];
    std::fs::write(&seg, &bytes).unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(!seg.exists());
    let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
    assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
    assert!(matches!(
        store.read(&refs[1].context_ref()).await,
        Err(ContextError::NotFound)
    ));
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 3);
}

#[tokio::test]
async fn a_damaged_project_index_leaves_the_others_working() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 1).await;
        write_n(&store, "q", "t", 1).await;
    }
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    std::fs::write(project.join("index.sqlite"), vec![0x5a; 8192]).unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let fine = store
        .submit_turn_output(out("q", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(fine.seq, 2);
    assert!(store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .is_err());
}

#[tokio::test]
async fn a_read_checks_the_record_is_the_one_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    // Point seq 2's row at seq 1's bytes: the CRC holds, the identity does not.
    index(&ctx(&dir), "p")
        .execute_batch(
            "UPDATE records SET (offset, len) =
               (SELECT offset, len FROM records WHERE seq = 1) WHERE seq = 2",
        )
        .unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        store.read(&refs[1].context_ref()).await,
        Err(ContextError::Corrupt(_))
    ));
}

/// Where each frame of a whole segment starts.
fn frame_offsets(bytes: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut pos = 16;
    while pos + 8 <= bytes.len() {
        out.push(pos);
        let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 8 + len;
    }
    out
}

#[tokio::test]
async fn a_damaged_length_in_the_middle_is_not_taken_for_a_torn_tail() {
    for byte in [2, 3] {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 5).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        // Record 2's length now reaches past the end of the file.
        let at = frame_offsets(&bytes)[1] + byte;
        bytes[at] ^= 0x01;
        std::fs::write(&seg, &bytes).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        assert!(matches!(
            store.read(&refs[1].context_ref()).await,
            Err(ContextError::NotFound)
        ));
        for i in [0, 2, 3, 4] {
            let rec = store.read(&refs[i].context_ref()).await.unwrap();
            assert_eq!(rec.data["text"], format!("entry {i}"), "length byte {byte}");
        }
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 6);
    }
}

#[tokio::test]
async fn a_cut_longer_than_one_frame_keeps_a_copy_of_what_goes() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let mut bytes = std::fs::read(&seg).unwrap();
    let whole = bytes.len() as u64;
    bytes.extend(std::iter::repeat_n(b'x', (1 << 20) + 64));
    std::fs::write(&seg, &bytes).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert_eq!(std::fs::metadata(&seg).unwrap().len(), whole);
    let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
    assert_eq!(copies.len(), 1);
    assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
    assert_eq!(
        store.read(&refs[1].context_ref()).await.unwrap().data["text"],
        "entry 1"
    );
}

#[tokio::test]
async fn quarantine_keeps_only_the_newest_copies() {
    let dir = tempfile::tempdir().unwrap();
    let mut made = Vec::new();
    for round in 0..6 {
        {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await;
        }
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        bytes[16 + 8 + 4] ^= 0x20;
        std::fs::write(&seg, &bytes).unwrap();
        made.push(bytes);
        drop(ContextStore::open_with(&ctx(&dir), quick()).unwrap());
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(copies.len(), (round + 1).min(4), "round {round}");
    }
    let mut copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
    copies.sort();
    let kept: Vec<Vec<u8>> = copies.iter().map(|c| std::fs::read(c).unwrap()).collect();
    assert_eq!(kept, made[2..]);
}

#[tokio::test]
async fn a_read_after_a_lost_index_recovers_without_waiting_for_a_write() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert_eq!(
        store.read(&refs[1].context_ref()).await.unwrap().data["text"],
        "entry 1"
    );
    // A project that was never written stays absent: a read makes no folder.
    let ghost = tamma_context::ContextRef {
        project_id: "ghost".into(),
        thread_key: tamma_context::ThreadKey::thread("t"),
        seq: 1,
    };
    assert!(matches!(
        store.read(&ghost).await,
        Err(ContextError::NotFound)
    ));
    assert!(!project_path(&ctx(&dir), "ghost").exists());
}

#[tokio::test]
async fn a_rolled_back_index_that_knows_the_thread_still_skips_sealed_seqs() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 1).await;
    }
    // The index as it stood at seq 1: it knows the thread, with next_seq 2.
    let at_one = snapshot_index(&dir);
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await;
    }
    {
        let store = ContextStore::open_with(&ctx(&dir), sealing()).unwrap();
        settle(&store).await;
    }
    let zst = sealed(&ctx(&dir), "p", "t");
    assert_eq!(zst.len(), 1);
    std::fs::write(&zst[0], b"no longer zstd").unwrap();
    restore_index(&dir, &at_one);

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4, "seqs 2 and 3 are named by the sealed file");
}

#[tokio::test]
async fn a_damaged_header_keeps_every_record() {
    // Bytes 9-11 are the high bytes of the version: a flip there names a version newer than
    // this build, which is refused instead (see `a_segment_from_a_newer_format_is_left_alone`).
    for byte in (0..16).filter(|b| !(9..12).contains(b)) {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        let original = bytes.clone();
        bytes[byte] ^= 0x01;
        std::fs::write(&seg, &bytes).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        for (i, r) in refs.iter().enumerate() {
            let rec = store.read(&r.context_ref()).await.unwrap();
            assert_eq!(rec.data["text"], format!("entry {i}"), "header byte {byte}");
        }
        // Rebuilt with a good header: the same bytes as before the damage.
        assert_eq!(std::fs::read(&seg).unwrap(), original, "header byte {byte}");
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 4, "header byte {byte}");
    }
}

#[tokio::test]
async fn zero_fill_after_the_last_record_is_cut_away() {
    for zeros in [8, 40, 4096] {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        let whole = bytes.len() as u64;
        bytes.extend(vec![0u8; zeros]);
        std::fs::write(&seg, &bytes).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        assert_eq!(
            std::fs::metadata(&seg).unwrap().len(),
            whole,
            "{zeros} zeros"
        );
        // A clean cut, not damage: nothing to keep a copy of.
        assert!(!thread_path(&ctx(&dir), "p", "quarantine", "t").exists());
        for (i, r) in refs.iter().enumerate() {
            let rec = store.read(&r.context_ref()).await.unwrap();
            assert_eq!(rec.data["text"], format!("entry {i}"), "{zeros} zeros");
        }
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 4, "{zeros} zeros");
        let again = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(again.seq, 5, "{zeros} zeros");
    }
}

#[tokio::test]
async fn zero_fill_in_the_middle_keeps_every_record() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 4).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let bytes = std::fs::read(&seg).unwrap();
    let at = frame_offsets(&bytes)[2];
    let mut damaged = bytes[..at].to_vec();
    damaged.extend([0u8; 40]);
    damaged.extend_from_slice(&bytes[at..]);
    std::fs::write(&seg, &damaged).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    for (i, r) in refs.iter().enumerate() {
        let rec = store.read(&r.context_ref()).await.unwrap();
        assert_eq!(rec.data["text"], format!("entry {i}"));
    }
    assert_eq!(
        std::fs::read(&seg).unwrap(),
        bytes,
        "rebuilt without the zeros"
    );
    assert_eq!(
        files(&thread_path(&ctx(&dir), "p", "quarantine", "t")).len(),
        1
    );
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 5);
}

/// Names segment format v2 in a segment's header.
fn as_newer(bytes: &mut [u8]) {
    bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
}

#[tokio::test]
async fn a_segment_from_a_newer_format_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 2).await
    };
    let seg = live_seg(&ctx(&dir), "p", "t");
    let mut bytes = std::fs::read(&seg).unwrap();
    as_newer(&mut bytes);
    bytes.extend(b"newer layout");
    std::fs::write(&seg, &bytes).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        store.read(&refs[0].context_ref()).await,
        Err(ContextError::Unavailable(_))
    ));
    assert!(matches!(
        store.submit_turn_output(out("p", "t", json!({}))).await,
        Err(ContextError::Unavailable(_))
    ));
    // Other projects are not held up.
    assert_eq!(write_n(&store, "q", "t", 1).await[0].seq, 1);
    assert_eq!(std::fs::read(&seg).unwrap(), bytes, "never rewritten");
    assert!(!thread_path(&ctx(&dir), "p", "quarantine", "t").exists());
}

#[tokio::test]
async fn a_half_sealed_segment_from_a_newer_format_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    sealed_three(&dir).await;
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    let mut raw = zstd::stream::decode_all(&std::fs::read(&zst).unwrap()[..]).unwrap();
    as_newer(&mut raw);
    let stored = zstd::stream::encode_all(&raw[..], 3).unwrap();
    std::fs::write(&zst, &stored).unwrap();
    // The seal had renamed its file but not yet removed the live one.
    let seg = thread_path(&ctx(&dir), "p", "live", "t").join(format!("{:020}.seg", 1));
    std::fs::create_dir_all(seg.parent().unwrap()).unwrap();
    std::fs::write(&seg, &raw).unwrap();

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .is_err());
    assert_eq!(
        std::fs::read(&zst).unwrap(),
        stored,
        "the sealed file is kept"
    );
    assert_eq!(std::fs::read(&seg).unwrap(), raw, "the live file is kept");
}

/// Four records of `p/t` whose frames after the first all have a body length with low byte
/// 0x7B, `{`: zeros before one of them read as an empty frame followed by `{`.
async fn brace_lengths(dir: &tempfile::TempDir) -> (Vec<Receipt>, Vec<u8>) {
    let store = ContextStore::open_with(&ctx(dir), quick()).unwrap();
    let mut refs = write_n(&store, "p", "t", 1).await;
    let bytes = std::fs::read(live_seg(&ctx(dir), "p", "t")).unwrap();
    // `entry 0` is 7 chars; seqs 2-4 have as many digits as seq 1.
    let first_len = bytes.len() - 16 - 8;
    let pad = (0x7B + 256 - (first_len - 7) % 256) % 256;
    for _ in 0..3 {
        let text = "x".repeat(pad);
        refs.push(
            store
                .submit_turn_output(out("p", "t", json!({ "text": text })))
                .await
                .unwrap(),
        );
    }
    drop(store);
    let bytes = std::fs::read(live_seg(&ctx(dir), "p", "t")).unwrap();
    for at in &frame_offsets(&bytes)[1..] {
        assert_eq!(bytes[*at], 0x7B, "length low byte at {at}");
    }
    (refs, bytes)
}

#[tokio::test]
async fn zero_fill_before_a_frame_whose_length_starts_with_a_brace_keeps_the_project() {
    // (frame the zeros go before, whether they replace the frame before it)
    for (case, (before, in_place)) in [(3, false), (2, false), (2, true)].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let (refs, bytes) = brace_lengths(&dir).await;
        let offsets = frame_offsets(&bytes);
        let at = offsets[before];
        let damaged = if in_place {
            // The frame before is zeroed where it lies.
            let mut d = bytes.clone();
            d[offsets[before - 1]..at].fill(0);
            d
        } else {
            [&bytes[..at], &[0u8; 8][..], &bytes[at..]].concat()
        };
        std::fs::write(live_seg(&ctx(&dir), "p", "t"), &damaged).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        for (i, r) in refs.iter().enumerate() {
            let read = store.read(&r.context_ref()).await;
            if in_place && i == before - 1 {
                assert!(matches!(read, Err(ContextError::NotFound)), "case {case}");
            } else {
                assert_eq!(
                    read.unwrap().data["text"],
                    refs_text(i, &bytes),
                    "case {case}"
                );
            }
        }
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 5, "case {case}");
        drop(store);
        // And it stays usable across a reopen.
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        assert_eq!(
            store.read(&next.context_ref()).await.unwrap().seq,
            5,
            "case {case}"
        );
    }
}

/// The text record `i` of [`brace_lengths`] was written with.
fn refs_text(i: usize, bytes: &[u8]) -> String {
    if i == 0 {
        return "entry 0".into();
    }
    let first_len = frame_offsets(bytes)[1] - 16 - 8;
    "x".repeat((0x7B + 256 - (first_len - 7) % 256) % 256)
}

/// A frame with a valid CRC whose body is JSON but not a record.
fn not_a_record() -> Vec<u8> {
    let body = br#"{"not":"a record"}"#;
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend(crc32fast::hash(body).to_le_bytes());
    frame.extend(body);
    frame
}

#[tokio::test]
async fn a_valid_frame_that_is_not_a_record_is_quarantined_not_fatal() {
    for (case, middle) in [true, false].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let bytes = std::fs::read(&seg).unwrap();
        let at = if middle {
            frame_offsets(&bytes)[1]
        } else {
            bytes.len()
        };
        let damaged = [&bytes[..at], &not_a_record()[..], &bytes[at..]].concat();
        std::fs::write(&seg, &damaged).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        for (i, r) in refs.iter().enumerate() {
            let rec = store.read(&r.context_ref()).await.unwrap();
            assert_eq!(rec.data["text"], format!("entry {i}"), "case {case}");
        }
        assert_eq!(std::fs::read(&seg).unwrap(), bytes, "case {case}");
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(std::fs::read(&copies[0]).unwrap(), damaged, "case {case}");
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 4, "case {case}");
    }
}

#[tokio::test]
async fn a_tail_of_more_than_one_cut_frame_keeps_a_copy() {
    // The last two or three records damaged, or plain garbage appended.
    for (case, bad_last) in [2usize, 3, 0].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 5).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        let offsets = frame_offsets(&bytes);
        for at in &offsets[5 - bad_last..] {
            bytes[at + 8 + 4] ^= 0x20;
        }
        if bad_last == 0 {
            bytes.extend(std::iter::repeat_n(b'x', 1000));
        }
        std::fs::write(&seg, &bytes).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(copies.len(), 1, "case {case}");
        assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes, "case {case}");
        let kept = 5 - bad_last;
        assert_eq!(
            std::fs::metadata(&seg).unwrap().len() as usize,
            offsets.get(kept).copied().unwrap_or(bytes.len() - 1000),
            "case {case}"
        );
        for (i, r) in refs.iter().enumerate() {
            let read = store.read(&r.context_ref()).await;
            if i < kept {
                assert_eq!(
                    read.unwrap().data["text"],
                    format!("entry {i}"),
                    "case {case}"
                );
            } else {
                assert!(matches!(read, Err(ContextError::NotFound)), "case {case}");
            }
        }
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 6, "case {case}");
    }
}

#[tokio::test]
async fn a_whole_last_frame_that_fails_its_crc_keeps_a_copy() {
    // One body bit flipped, or the last 20 bytes zeroed: the frame is whole but damaged.
    for (case, zero_end) in [false, true].into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        let last = frame_offsets(&bytes)[2];
        if zero_end {
            let end = bytes.len();
            bytes[end - 20..].fill(0);
        } else {
            bytes[last + 8 + 4] ^= 0x01;
        }
        std::fs::write(&seg, &bytes).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(copies.len(), 1, "case {case}");
        assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes, "case {case}");
        assert_eq!(
            std::fs::metadata(&seg).unwrap().len() as usize,
            last,
            "case {case}"
        );
        assert!(matches!(
            store.read(&refs[2].context_ref()).await,
            Err(ContextError::NotFound)
        ));
        assert_eq!(
            store.read(&refs[1].context_ref()).await.unwrap().data["text"],
            "entry 1"
        );
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 4, "case {case}");
    }
}

/// Seqs 1-3 of `p/t` sealed, with a valid frame that is not a record appended to the sealed
/// bytes. Returns the refs, the sealed file and the decompressed bytes.
async fn sealed_with_a_stranger(
    dir: &tempfile::TempDir,
) -> (Vec<Receipt>, std::path::PathBuf, Vec<u8>) {
    let refs = sealed_three(dir).await;
    let zst = sealed(&ctx(dir), "p", "t").remove(0);
    let mut raw = zstd::stream::decode_all(&std::fs::read(&zst).unwrap()[..]).unwrap();
    raw.extend(not_a_record());
    std::fs::write(&zst, zstd::stream::encode_all(&raw[..], 3).unwrap()).unwrap();
    (refs, zst, raw)
}

async fn assert_sealed_reads(dir: &tempfile::TempDir, refs: &[Receipt], raw: &[u8], case: &str) {
    let store = ContextStore::open_with(&ctx(dir), quick()).unwrap();
    for (i, r) in refs.iter().enumerate() {
        let rec = store.read(&r.context_ref()).await.unwrap();
        assert_eq!(rec.data["text"], format!("entry {i}"), "{case}");
    }
    let copies = files(&thread_path(&ctx(dir), "p", "quarantine", "t"));
    assert_eq!(copies.len(), 1, "{case}");
    assert_eq!(std::fs::read(&copies[0]).unwrap(), raw, "{case}");
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4, "{case}");
    drop(store);
    // Indexed once: a reopen makes no second copy.
    drop(ContextStore::open_with(&ctx(dir), quick()).unwrap());
    let copies = files(&thread_path(&ctx(dir), "p", "quarantine", "t"));
    assert_eq!(copies.len(), 1, "{case} after a reopen");
}

#[tokio::test]
async fn a_sealed_file_the_index_lost_skips_a_frame_that_is_not_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let (refs, zst, raw) = sealed_with_a_stranger(&dir).await;
    let stored = std::fs::read(&zst).unwrap();
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    assert_sealed_reads(&dir, &refs, &raw, "lost index").await;
    assert_eq!(std::fs::read(&zst).unwrap(), stored, "never rewritten");
}

#[tokio::test]
async fn finishing_a_seal_skips_a_frame_that_is_not_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let (refs, zst, raw) = sealed_with_a_stranger(&dir).await;
    let stored = std::fs::read(&zst).unwrap();
    // The seal had renamed its file but not yet removed the live one.
    let seg = thread_path(&ctx(&dir), "p", "live", "t").join(format!("{:020}.seg", 1));
    std::fs::create_dir_all(seg.parent().unwrap()).unwrap();
    std::fs::write(&seg, &raw).unwrap();
    assert_sealed_reads(&dir, &refs, &raw, "half-done seal").await;
    assert!(!seg.exists());
    assert_eq!(std::fs::read(&zst).unwrap(), stored, "never rewritten");
}

#[tokio::test]
async fn a_sealed_file_with_no_record_is_copied_once_and_left_for_its_floor() {
    let dir = tempfile::tempdir().unwrap();
    sealed_three(&dir).await;
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    let raw = [&SEGMENT_HEADER[..], &not_a_record()[..]].concat();
    let stored = zstd::stream::encode_all(&raw[..], 3).unwrap();
    std::fs::write(&zst, &stored).unwrap();
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 4, "the name 1-3 still counts");
    drop(store);
    assert_one_sealed_copy(&dir, &stored).await;
    assert_eq!(std::fs::read(&zst).unwrap(), stored);
}

/// A version-1 segment header.
const SEGMENT_HEADER: [u8; 16] = *b"TCTXSEG1\x01\0\0\0\0\0\0\0";

#[tokio::test]
async fn a_flipped_length_bit_in_the_last_frame_keeps_a_copy() {
    for bit in 0..32 {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await
        };
        let seg = live_seg(&ctx(&dir), "p", "t");
        let mut bytes = std::fs::read(&seg).unwrap();
        let last = frame_offsets(&bytes)[2];
        bytes[last + bit / 8] ^= 1 << (bit % 8);
        std::fs::write(&seg, &bytes).unwrap();

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        let copies = files(&thread_path(&ctx(&dir), "p", "quarantine", "t"));
        assert_eq!(copies.len(), 1, "length bit {bit}");
        assert_eq!(
            std::fs::read(&copies[0]).unwrap(),
            bytes,
            "length bit {bit}"
        );
        assert_eq!(
            store.read(&refs[1].context_ref()).await.unwrap().data["text"],
            "entry 1"
        );
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 4, "length bit {bit}");
    }
}

#[tokio::test]
async fn a_torn_write_that_never_committed_goes_without_a_copy() {
    for cut in 1..40u64 {
        let dir = tempfile::tempdir().unwrap();
        let refs = {
            let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
            write_n(&store, "p", "t", 3).await
        };
        // Seq 3's frame was being written when the power went: its commit never happened.
        index(&ctx(&dir), "p")
            .execute_batch("DELETE FROM records WHERE seq = 3; UPDATE threads SET next_seq = 3;")
            .unwrap();
        let seg = live_seg(&ctx(&dir), "p", "t");
        let full = std::fs::metadata(&seg).unwrap().len();
        let file = std::fs::OpenOptions::new().write(true).open(&seg).unwrap();
        file.set_len(full - cut).unwrap();
        drop(file);

        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        assert!(
            !thread_path(&ctx(&dir), "p", "quarantine", "t").exists(),
            "cut {cut}"
        );
        assert_eq!(
            store.read(&refs[1].context_ref()).await.unwrap().data["text"],
            "entry 1"
        );
        let next = store
            .submit_turn_output(out("p", "t", json!({})))
            .await
            .unwrap();
        assert_eq!(next.seq, 3, "cut {cut}: seq 3 was never handed out");
    }
}

#[tokio::test]
async fn a_sealed_file_from_a_newer_format_refuses_the_project() {
    let dir = tempfile::tempdir().unwrap();
    sealed_three(&dir).await;
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    let mut raw = zstd::stream::decode_all(&std::fs::read(&zst).unwrap()[..]).unwrap();
    as_newer(&mut raw);
    let stored = zstd::stream::encode_all(&raw[..], 3).unwrap();
    std::fs::write(&zst, &stored).unwrap();
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        store.submit_turn_output(out("p", "t", json!({}))).await,
        Err(ContextError::Unavailable(_))
    ));
    assert_eq!(std::fs::read(&zst).unwrap(), stored, "never rewritten");
    assert!(!thread_path(&ctx(&dir), "p", "quarantine", "t").exists());
}

#[tokio::test]
async fn a_deleted_half_done_seal_still_sets_the_floor() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        write_n(&store, "p", "t", 3).await;
    }
    let live = std::fs::read(live_seg(&ctx(&dir), "p", "t")).unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), sealing()).unwrap();
        settle(&store).await;
    }
    // The seal of seqs 1-3 got as far as its rename but its bytes never reached the disk, and
    // the live segment kept only seq 1; the index is gone too.
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    std::fs::write(&zst, b"never written").unwrap();
    let seg = thread_path(&ctx(&dir), "p", "live", "t").join(format!("{:020}.seg", 1));
    std::fs::create_dir_all(seg.parent().unwrap()).unwrap();
    std::fs::write(&seg, &live[..frame_offsets(&live)[1]]).unwrap();
    let project = project_path(&ctx(&dir), "p");
    for name in ["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"] {
        let _ = std::fs::remove_file(project.join(name));
    }

    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert!(!zst.exists());
    assert_eq!(next.seq, 4, "seqs 2 and 3 may already be on A events");
}
