//! An account's agent variables over IPC: only Tamma Desktop may change them, and a secret
//! value never comes back in an answer, an event or a saved file.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_providers::env_secrets::MemoryEnvSecrets;
use tammad::{Client, CODE_USER_SESSION_REQUIRED};

const KEY: &str = "zai-ipc-canary-5c81";

async fn all_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

/// Every file under `dir` (saved settings, databases, logs).
fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_set_in_settings_never_comes_back() {
    let home = Home::new();
    let mut cfg = home.config();
    let store = Arc::new(MemoryEnvSecrets::default());
    cfg.providers.env_secrets = store.clone();
    let daemon = tammad::start(cfg).await.unwrap();
    let mut desktop = client(&daemon).await;
    desktop
        .call(
            "provider.account.register",
            json!({"instance_id": "glm", "driver": "acpRegistry:glm-acp-agent", "account_home": "isolated"}),
        )
        .await
        .unwrap();

    // Without the Desktop session: refused, and nothing is saved.
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    let err = raw
        .call(
            "provider.account.env.set",
            json!({"instance_id": "glm", "name": "Z_AI_API_KEY", "value": KEY, "secret": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.rpc()
            .and_then(|e| e.data.as_ref())
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    assert!(!format!("{err:?}").contains(KEY));
    assert!(store.entry_names().is_empty());

    // From Settings: saved in the keychain; the answer says only that it is set.
    let view = desktop
        .call(
            "provider.account.env.set",
            json!({"instance_id": "glm", "name": "Z_AI_API_KEY", "value": KEY, "secret": true}),
        )
        .await
        .unwrap();
    assert!(!view.to_string().contains(KEY));
    assert_eq!(
        view["environment"],
        json!([{"name": "Z_AI_API_KEY", "secret": true, "set": true}])
    );
    assert!(store.holds_value(KEY));
    desktop
        .call(
            "provider.account.env.set",
            json!({"instance_id": "glm", "name": "ACP_GLM_BASE_URL", "value": "https://api.z.ai/api/coding/paas/v4"}),
        )
        .await
        .unwrap();

    // A refused name gets a plain-English answer.
    let err = desktop
        .call(
            "provider.account.env.set",
            json!({"instance_id": "glm", "name": "LD_PRELOAD", "value": "/x.so", "secret": true}),
        )
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains("can't be set here"));

    // Nothing anyone can read back holds the value: listings, status, events, saved files.
    let list = raw.call("provider.account.list", json!({})).await.unwrap();
    assert!(list.to_string().contains("Z_AI_API_KEY"));
    assert!(!list.to_string().contains(KEY));
    let status = raw
        .call("provider.account.status", json!({"instance_id": "glm"}))
        .await
        .unwrap();
    assert!(!status.to_string().contains(KEY));
    let events = all_events(&mut desktop).await;
    assert!(!events.is_empty());
    assert!(!Value::Array(events).to_string().contains(KEY));

    // Removed: the keychain entry goes with the account.
    desktop
        .call("provider.account.remove", json!({"instance_id": "glm"}))
        .await
        .unwrap();
    assert!(store.entry_names().is_empty());
    daemon.shutdown().await;

    for file in files(home.dir.path()) {
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(
            !bytes.windows(KEY.len()).any(|w| w == KEY.as_bytes()),
            "{} holds the value",
            file.display()
        );
    }
}
