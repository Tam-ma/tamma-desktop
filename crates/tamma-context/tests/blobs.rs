//! Large values: blobs keyed by sha256, deduplicated and counted, capped, checked on read.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use tamma_context::{ContextError, ContextStore};

#[tokio::test]
async fn values_of_4_kib_move_to_one_blob_per_distinct_value() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let small = "s".repeat(4095);
    let big = big_text("same", 4096);
    let a = store
        .submit_turn_output(out(
            "p",
            "t",
            json!({ "text": small.clone(), "result": big.clone() }),
        ))
        .await
        .unwrap();
    let b = store
        .submit_turn_output(out(
            "p",
            "u",
            json!({ "error": big.clone(), "input": big.clone() }),
        ))
        .await
        .unwrap();

    let rec = store.read(&a.context_ref()).await.unwrap();
    assert_eq!(rec.data["text"], small);
    let stub = &rec.data["result"];
    let expected = format!("sha256:{}", hex::encode(Sha256::digest(big.as_bytes())));
    assert_eq!(stub["$blob"], expected);
    assert_eq!(stub["bytes"], 4096);
    assert_eq!(stub["head"].as_str().unwrap().chars().count(), 512);
    assert!(stub.get("truncated_bytes").is_none());
    assert!(stub.get("enc").is_none());
    let other = store.read(&b.context_ref()).await.unwrap();
    assert_eq!(other.data["error"]["$blob"], expected);
    assert_eq!(other.data["input"]["$blob"], expected);

    let conn = index(&ctx(&dir), "p");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM blobs"), 1);
    // One reference per record that holds it, however many of its fields do.
    assert_eq!(count(&conn, "SELECT refs FROM blobs"), 2);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM record_blobs"), 2);
    let blob_files: Vec<_> = files(&project_path(&ctx(&dir), "p").join("blobs"))
        .into_iter()
        .flat_map(|d| files(&d))
        .collect();
    assert_eq!(blob_files.len(), 1);
    assert_eq!(
        store
            .blob("p", stub["$blob"].as_str().unwrap())
            .await
            .unwrap(),
        big.as_bytes()
    );

    // The same text again, in a later batch, only counts.
    store
        .submit_turn_output(out("p", "t", json!({ "text": big.clone() })))
        .await
        .unwrap();
    assert_eq!(count(&conn, "SELECT refs FROM blobs"), 3);
}

#[tokio::test]
async fn a_large_json_value_is_stored_as_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let input = json!({"files": (0..400).map(|i| format!("src/file_{i}.rs")).collect::<Vec<_>>()});
    let r = store
        .submit_turn_output(out("p", "t", json!({ "input": input.clone() })))
        .await
        .unwrap();
    let stub = store.read(&r.context_ref()).await.unwrap().data["input"].clone();
    assert_eq!(stub["enc"], "json");
    let text = store
        .blob("p", stub["$blob"].as_str().unwrap())
        .await
        .unwrap();
    let back: serde_json::Value = serde_json::from_slice(&text).unwrap();
    assert_eq!(back, input);
}

#[tokio::test]
async fn a_blob_that_no_longer_matches_its_hash_is_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let big = big_text("orig", 8000);
    let r = store
        .submit_turn_output(out("p", "t", json!({ "text": big })))
        .await
        .unwrap();
    let hash = store.read(&r.context_ref()).await.unwrap().data["text"]["$blob"]
        .as_str()
        .unwrap()
        .to_owned();
    let hex = hash.strip_prefix("sha256:").unwrap();
    let path = project_path(&ctx(&dir), "p")
        .join("blobs")
        .join(&hex[..2])
        .join(format!("{hex}.zst"));
    // A valid zstd file with the wrong content: decompresses fine, fails the hash.
    std::fs::write(
        &path,
        zstd::stream::encode_all(&b"other bytes"[..], 3).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.blob("p", &hash).await,
        Err(ContextError::Corrupt(_))
    ));
    // Garbage fails the zstd checksum first.
    std::fs::write(&path, b"not zstd").unwrap();
    assert!(matches!(
        store.blob("p", &hash).await,
        Err(ContextError::Corrupt(_))
    ));
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(
        store.blob("p", &hash).await,
        Err(ContextError::NotFound)
    ));
    assert!(matches!(
        store.blob("p", "md5:abc").await,
        Err(ContextError::Invalid(_))
    ));
    assert!(matches!(
        store.blob("p", "sha256:../../etc").await,
        Err(ContextError::Invalid(_))
    ));
    assert!(matches!(
        store.blob("a:b", &hash).await,
        Err(ContextError::Invalid(_))
    ));
}

#[tokio::test]
async fn a_value_over_32_mib_is_cut_before_hashing() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let cap = 32usize << 20;
    // A multi-byte char straddles the cap, so the cut lands on a char boundary below it.
    let mut text = "a".repeat(cap - 1);
    text.push('é');
    text.push_str(&"b".repeat(1000));
    let total = text.len();
    let r = store
        .submit_turn_output(out("p", "t", json!({ "text": text.clone() })))
        .await
        .unwrap();
    let stub = store.read(&r.context_ref()).await.unwrap().data["text"].clone();
    assert_eq!(stub["bytes"], total);
    assert_eq!(stub["truncated_bytes"], total - (cap - 1));
    let kept = &text[..cap - 1];
    let expected = format!("sha256:{}", hex::encode(Sha256::digest(kept.as_bytes())));
    assert_eq!(stub["$blob"], expected);
    let blob = store.blob("p", &expected).await.unwrap();
    assert_eq!(blob.len(), cap - 1);
}

#[tokio::test]
async fn a_producers_own_blob_stub_is_stored_as_a_blob_not_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open_with(&ctx(&dir), quick()).unwrap();
    let forged = json!({ "$blob": "sha256:", "bytes": 1 });
    let r = store
        .submit_turn_output(out("p", "t", json!({ "result": forged.clone() })))
        .await
        .unwrap();
    let stub = store.read(&r.context_ref()).await.unwrap().data["result"].clone();
    assert_eq!(stub["enc"], "json");
    let text = store
        .blob("p", stub["$blob"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&text).unwrap(),
        forged
    );
}
