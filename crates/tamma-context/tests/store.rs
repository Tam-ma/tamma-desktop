//! Writing, reading back, sealing and the project limit.
#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::*;
use serde_json::json;
use tamma_context::{
    ContextConfig, ContextError, ContextRef, ContextStore, ThreadKey, TurnOutput, NO_PROJECT,
    RECORD_VERSION, TURN_OUTPUT,
};

#[tokio::test]
async fn a_turn_output_round_trips_by_its_context_ref() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let mut o = out(
        "e2e",
        "th1",
        json!({"text": "hello", "status": "completed"}),
    );
    o.workflow_id = Some("th1".into());
    o.thread_id = Some("th1".into());
    o.attempt_id = Some("att".into());
    o.provider_instance_id = Some("e2e-a".into());
    o.model = Some("claude-haiku-5-5".into());
    o.native_session_id = Some("sess".into());
    let receipt = store.submit_turn_output(o).await.unwrap();
    assert_eq!(receipt.seq, 1);
    let r = receipt.context_ref();
    assert_eq!(r.to_string(), "ctx:v1:e2e:t:th1:1");
    let rec = store
        .read(&ContextRef::parse(&r.to_string()).unwrap())
        .await
        .unwrap();
    assert_eq!(rec.v, RECORD_VERSION);
    assert_eq!(rec.kind, TURN_OUTPUT);
    assert_eq!(rec.seq, 1);
    assert_eq!(rec.project_id, "e2e");
    assert_eq!(rec.thread_key, ThreadKey::thread("th1"));
    assert_eq!(rec.turn_id.as_deref(), Some("turn-th1"));
    assert_eq!(rec.attempt_id.as_deref(), Some("att"));
    assert_eq!(rec.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!(rec.call_id, None);
    assert_eq!(rec.data, json!({"text": "hello", "status": "completed"}));

    // The frame on disk is the record as JSON, with nulls for missing values.
    let raw = std::fs::read(live_seg(&ctx(&dir), "e2e", "th1")).unwrap();
    assert_eq!(&raw[..8], b"TCTXSEG1");
    assert!(contains(&raw, "\"call_id\":null"));
}

#[tokio::test]
async fn seqs_count_per_thread_key_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
        let a = store.submit_turn_output(out("p", "a", json!({})));
        let b = store.submit_turn_output(out("p", "b", json!({})));
        let a2 = store.submit_turn_output(out("p", "a", json!({})));
        assert_eq!(
            (
                a.await.unwrap().seq,
                b.await.unwrap().seq,
                a2.await.unwrap().seq
            ),
            (1, 1, 2)
        );
    }
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let next = store
        .submit_turn_output(out("p", "a", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 3);
}

#[tokio::test]
async fn stage_and_workflow_keys_and_no_project() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let staged = TurnOutput::new(None, ThreadKey::stage("wf", "plan"), json!({"text": "s"}));
    let plain = TurnOutput::new(Some(""), ThreadKey::workflow("wf"), json!({"text": "w"}));
    let s = store.submit_turn_output(staged).await.unwrap();
    let w = store.submit_turn_output(plain).await.unwrap();
    assert_eq!(s.context_ref().to_string(), "ctx:v1:_none:w:wf:plan:1");
    assert_eq!(w.project_id, NO_PROJECT);
    let back = store.read(&s.context_ref()).await.unwrap();
    assert_eq!(back.data["text"], "s");
    assert_eq!(
        store.read(&w.context_ref()).await.unwrap().data["text"],
        "w"
    );
}

#[tokio::test]
async fn bad_requests_are_refused_without_a_seq() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let colon = store.submit_turn_output(out("a:b", "t", json!({}))).await;
    assert!(matches!(colon, Err(ContextError::Invalid(_))));
    let not_object = store.submit_turn_output(out("p", "t", json!("text"))).await;
    assert!(matches!(not_object, Err(ContextError::Invalid(_))));
    let mut huge = out("p", "t", json!({}));
    huge.model = Some("m".repeat(1 << 20));
    let err = store.submit_turn_output(huge).await.unwrap_err();
    assert!(matches!(err, ContextError::TooLarge(n) if n > 1 << 20));
    assert_eq!(err.code(), "failed");
    // None of them used a seq.
    let ok = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(ok.seq, 1);
}

#[tokio::test]
async fn missing_records_and_projects_are_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let r = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    let mut gone = r.context_ref();
    gone.seq = 9;
    assert!(matches!(
        store.read(&gone).await,
        Err(ContextError::NotFound)
    ));
    gone.project_id = "never".into();
    assert!(matches!(
        store.read(&gone).await,
        Err(ContextError::NotFound)
    ));
    assert!(!project_path(&ctx(&dir), "never").exists());
}

#[tokio::test]
async fn a_full_segment_seals_and_its_offsets_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        seal_bytes: 2048,
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    let mut refs = Vec::new();
    for i in 0..12 {
        let text = format!("record {i} {}", "x".repeat(300));
        refs.push(
            store
                .submit_turn_output(out("p", "t", json!({"text": text})))
                .await
                .unwrap(),
        );
    }
    settle(&store).await;
    let sealed_files = sealed(&ctx(&dir), "p", "t");
    assert!(!sealed_files.is_empty());
    let name = sealed_files[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("00000000000000000001-"), "{name}");
    assert!(name.ends_with(".zst"));
    for (i, r) in refs.iter().enumerate() {
        let rec = store.read(&r.context_ref()).await.unwrap();
        assert!(rec.data["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("record {i} ")));
    }

    // A sealed file is the old .seg, compressed: same bytes, same offsets.
    let raw = zstd::stream::decode_all(&std::fs::read(&sealed_files[0]).unwrap()[..]).unwrap();
    assert_eq!(&raw[..8], b"TCTXSEG1");
    let conn = index(&ctx(&dir), "p");
    let (offset, len): (usize, usize) = conn
        .query_row("SELECT offset, len FROM records WHERE seq = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(&raw[offset + 8..offset + 8 + len]).unwrap();
    assert_eq!(body["seq"], 1);
    let (state, raw_bytes, stored): (String, i64, i64) = conn
        .query_row(
            "SELECT state, bytes_raw, bytes_stored FROM segments WHERE first_seq = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, "sealed");
    assert_eq!(raw_bytes as usize, raw.len());
    assert!(stored < raw_bytes);
}

#[tokio::test]
async fn an_idle_segment_seals_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        idle_seal: Duration::from_millis(50),
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    let r = store
        .submit_turn_output(out("p", "t", json!({"text": "idle"})))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while sealed(&ctx(&dir), "p", "t").is_empty() {
        assert!(std::time::Instant::now() < deadline, "never sealed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    settle(&store).await;
    assert!(files(&thread_path(&ctx(&dir), "p", "live", "t")).is_empty());
    assert_eq!(
        store.read(&r.context_ref()).await.unwrap().data["text"],
        "idle"
    );
    // A new write after the seal opens a new live segment at the next seq.
    let next = store
        .submit_turn_output(out("p", "t", json!({})))
        .await
        .unwrap();
    assert_eq!(next.seq, 2);
}

#[tokio::test]
async fn closing_a_project_past_the_limit_seals_it_and_reopens_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        max_open_projects: 1,
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    let a = store
        .submit_turn_output(out("a", "t", json!({"text": "in a"})))
        .await
        .unwrap();
    let b = store
        .submit_turn_output(out("b", "t", json!({"text": "in b"})))
        .await
        .unwrap();
    assert_eq!(sealed(&ctx(&dir), "a", "t").len(), 1);
    assert_eq!(
        store.read(&a.context_ref()).await.unwrap().data["text"],
        "in a"
    );
    assert_eq!(
        store.read(&b.context_ref()).await.unwrap().data["text"],
        "in b"
    );
}

#[tokio::test]
async fn a_damaged_live_frame_or_sealed_file_reads_as_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let r = store
        .submit_turn_output(out("p", "t", json!({"text": "abc"})))
        .await
        .unwrap();
    let seg = live_seg(&ctx(&dir), "p", "t");
    let mut bytes = std::fs::read(&seg).unwrap();
    let last = bytes.len() - 2;
    bytes[last] ^= 0x55;
    std::fs::write(&seg, &bytes).unwrap();
    assert!(matches!(
        store.read(&r.context_ref()).await,
        Err(ContextError::Corrupt(_))
    ));
    drop(store);

    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        seal_bytes: 1,
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    let r = store
        .submit_turn_output(out("p", "t", json!({"text": "abc"})))
        .await
        .unwrap();
    settle(&store).await;
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    let mut packed = std::fs::read(&zst).unwrap();
    let mid = packed.len() / 2;
    packed[mid] ^= 0x55;
    std::fs::write(&zst, &packed).unwrap();
    assert!(matches!(
        store.read(&r.context_ref()).await,
        Err(ContextError::Corrupt(_))
    ));
}

#[tokio::test]
async fn a_second_open_of_the_same_folder_is_locked() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    assert!(matches!(
        ContextStore::open_with(&ctx(&dir), quick()),
        Err(ContextError::Locked)
    ));
    drop(store);
    ContextStore::open_with(&ctx(&dir), quick()).unwrap();
}
