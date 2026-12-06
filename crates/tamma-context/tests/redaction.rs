//! Redaction runs in the writer before anything reaches a file: no fake token is found in the
//! raw `.seg`, the decompressed sealed segment, or the decompressed blob. The token-shaped
//! values are built at runtime so no literal secret shape sits in the source.
#![allow(clippy::unwrap_used)]

mod common;

use common::*;
use serde_json::json;
use tamma_context::{ContextConfig, ContextStore};

fn fake_tokens() -> Vec<String> {
    let body = |seed: &str, n: usize| seed.repeat(n / seed.len() + 1)[..n].to_owned();
    vec![
        ["sk", "-", "ant", "-", "api03-", &body("Kq7Zp2Lm", 48)].concat(),
        ["gh", "p_", &body("Vt5Rw8Yx", 36)].concat(),
        ["AK", "IA", &body("QWERTYUIOPASDFGH", 16)].concat(),
        ["hunter", "-", &body("pw", 10)].concat(),
    ]
}

fn assert_clean(bytes: &[u8], tokens: &[String], what: &str) {
    for t in tokens {
        assert!(!contains(bytes, t), "{what} holds a token");
    }
}

#[tokio::test]
async fn no_token_reaches_a_segment_a_sealed_file_or_a_blob() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = fake_tokens();
    let [anthropic, github, aws, password] = &tokens[..] else {
        unreachable!()
    };
    let small = format!("said {anthropic} and {github} and {aws}");
    let large = format!(
        "{}\n{anthropic} {github} {aws}\n{}",
        big_text("pre", 3000),
        big_text("post", 3000)
    );
    let data = json!({
        "text": small,
        "result": large,
        "args": { "password": password, "note": format!("\"password\": \"{password}\"") },
    });
    let config = ContextConfig {
        seal_bytes: u64::MAX,
        ..quick()
    };
    let refs = {
        let store = ContextStore::open_with(&ctx(&dir), config.clone()).unwrap();
        let mut o = out("p", "t", data);
        o.native_session_id = Some(github.clone());
        let r = store.submit_turn_output(o).await.unwrap();
        let rec = store.read(&r.context_ref()).await.unwrap();
        (r, rec)
    };
    let (receipt, rec) = refs;
    assert!(rec.data["text"].as_str().unwrap().contains("[REDACTED]"));
    assert_eq!(rec.data["args"]["password"], "[REDACTED]");

    let seg = live_seg(&ctx(&dir), "p", "t");
    let raw = std::fs::read(&seg).unwrap();
    assert_clean(&raw, &tokens, "the live segment");

    let hash = rec.data["result"]["$blob"]
        .as_str()
        .unwrap()
        .strip_prefix("sha256:")
        .unwrap()
        .to_owned();
    let blob_path = project_path(&ctx(&dir), "p")
        .join("blobs")
        .join(&hash[..2])
        .join(format!("{hash}.zst"));
    let blob = zstd::stream::decode_all(&std::fs::read(&blob_path).unwrap()[..]).unwrap();
    assert!(blob.len() >= 4096);
    assert_clean(&blob, &tokens, "the blob");

    // Seal it, then search the decompressed sealed segment.
    let config = ContextConfig {
        seal_bytes: 1,
        ..quick()
    };
    let store = ContextStore::open_with(&ctx(&dir), config).unwrap();
    store
        .submit_turn_output(out("p", "t", json!({ "text": format!("again {aws}") })))
        .await
        .unwrap();
    settle(&store).await;
    let zst = sealed(&ctx(&dir), "p", "t").remove(0);
    let unsealed = zstd::stream::decode_all(&std::fs::read(&zst).unwrap()[..]).unwrap();
    assert!(unsealed.starts_with(b"TCTXSEG1"));
    assert_clean(&unsealed, &tokens, "the sealed segment");
    assert_eq!(store.read(&receipt.context_ref()).await.unwrap(), rec);
}
