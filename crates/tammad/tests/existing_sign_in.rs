//! "Use my existing sign-in" over IPC: Settings lists the sign-ins already on this computer,
//! an account can use one, the default folder chosen by path is the normal sign-in, and an
//! email never reaches an event or a saved file.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_providers::sign_ins::{claude_keychain_service, FakeKeychainItems};
use tammad::{Client, CODE_USER_SESSION_REQUIRED};

const EMAIL: &str = "person-canary@example.com";
const WORK_EMAIL: &str = "work-canary@example.com";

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
async fn settings_lists_existing_sign_ins_and_an_account_can_use_one() {
    let home = Home::new();
    // The person's home folder, outside Tamma's state folder; spelled as the system resolves
    // it (a temporary folder on macOS is reached through the `/var` link).
    let person = tempfile::tempdir().unwrap();
    let person_home = tamma_core::paths::canonicalize(person.path()).unwrap();
    std::fs::write(
        person_home.join(".claude.json"),
        format!(r#"{{"oauthAccount":{{"emailAddress":"{EMAIL}"}}}}"#),
    )
    .unwrap();
    std::fs::create_dir_all(person_home.join(".claude")).unwrap();
    let work = person_home.join(".claude-work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join(".claude.json"),
        format!(r#"{{"oauthAccount":{{"emailAddress":"{WORK_EMAIL}"}}}}"#),
    )
    .unwrap();
    std::fs::create_dir_all(person_home.join(".claude-old")).unwrap();

    let mut cfg = home.config();
    let mut ambient: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("HOME") && !k.eq_ignore_ascii_case("USERPROFILE"))
        .collect();
    ambient.push(("HOME".into(), person_home.display().to_string()));
    ambient.push(("USERPROFILE".into(), person_home.display().to_string()));
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(ambient);
    cfg.providers.sign_in_keychain = Arc::new(FakeKeychainItems::with(&[
        "Claude Code-credentials",
        &claude_keychain_service(Some(work.to_str().unwrap())),
    ]));
    let daemon = tammad::start(cfg).await.unwrap();
    let mut desktop = client(&daemon).await;

    // Only Settings may list them.
    let mut raw = Client::connect_and_hello(daemon.endpoint(), "untrusted-local")
        .await
        .unwrap();
    let err = raw
        .call("provider.signins.detect", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        err.rpc()
            .and_then(|e| e.data.as_ref())
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str),
        Some(CODE_USER_SESSION_REQUIRED)
    );
    assert!(!format!("{err:?}").contains("canary"));

    let found = desktop
        .call("provider.signins.detect", json!({}))
        .await
        .unwrap();
    let rows = found["sign_ins"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{found}");
    assert_eq!(rows[0]["account_home"], "system");
    assert_eq!(rows[0]["email"], EMAIL);
    assert_eq!(rows[0]["folder"], "~/.claude");
    assert_eq!(rows[0]["used_by"], Value::Null);
    assert_eq!(
        rows[1]["account_home"],
        json!({"custom": work.to_str().unwrap()})
    );
    assert_eq!(rows[1]["email"], WORK_EMAIL);
    assert_eq!(rows[1]["folder"], "~/.claude-work");

    // An account uses the work sign-in, spelled exactly as found.
    let view = desktop
        .call(
            "provider.account.register",
            json!({"instance_id": "work", "driver": "claude", "display_name": "Work", "account_home": rows[1]["account_home"]}),
        )
        .await
        .unwrap();
    assert!(!view.to_string().contains("canary"));
    let found = desktop
        .call("provider.signins.detect", json!({}))
        .await
        .unwrap();
    assert_eq!(
        found["sign_ins"][1]["used_by"],
        json!({"instance_id": "work", "display_name": "Work"})
    );
    assert_eq!(found["sign_ins"][0]["used_by"], Value::Null);

    // Claude through the agent catalog uses the same normal sign-in.
    desktop
        .call(
            "provider.account.register",
            json!({"instance_id": "acp", "driver": "acpRegistry:claude-acp", "display_name": "Catalog", "account_home": "system"}),
        )
        .await
        .unwrap();
    let found = desktop
        .call("provider.signins.detect", json!({}))
        .await
        .unwrap();
    assert_eq!(
        found["sign_ins"][0]["used_by"],
        json!({"instance_id": "acp", "display_name": "Catalog"})
    );
    desktop
        .call("provider.account.remove", json!({"instance_id": "acp"}))
        .await
        .unwrap();

    // The default folder chosen by its path is the normal sign-in.
    let view = desktop
        .call(
            "provider.account.register",
            json!({"instance_id": "main", "driver": "claude", "account_home": {"custom": "~/.claude/"}}),
        )
        .await
        .unwrap();
    assert_eq!(view["account_home"], "system", "{view}");
    let found = desktop
        .call("provider.signins.detect", json!({}))
        .await
        .unwrap();
    assert_eq!(found["sign_ins"][0]["used_by"]["instance_id"], "main");

    // Switching an account's sign-in needs Settings; from Settings it keeps the separate login.
    let err = raw
        .call(
            "provider.account.update",
            json!({"instance_id": "work", "account_home": "isolated"}),
        )
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(CODE_USER_SESSION_REQUIRED));
    let view = desktop
        .call(
            "provider.account.update",
            json!({"instance_id": "work", "account_home": "isolated"}),
        )
        .await
        .unwrap();
    assert_eq!(view["account_home"], "isolated", "{view}");
    // Nothing was written into the person's sign-in folder.
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 1);

    // No email in any event or in any file Tamma keeps.
    let events = all_events(&mut desktop).await;
    assert!(!Value::Array(events).to_string().contains("canary"));
    daemon.shutdown().await;
    for file in files(home.dir.path()) {
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(
            !bytes.windows(6).any(|w| w == b"canary"),
            "{} holds an email",
            file.display()
        );
    }
}
