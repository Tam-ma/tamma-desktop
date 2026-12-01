//! Folder identity is validated through the public hub, including settings edits.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    sync::Arc,
};
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

#[test]
fn claude_folders_are_unique_and_persist_across_restarts() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let binary = home.join("claude");
    fs::write(
        &binary,
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 1.0; exit 0; fi
if [ -f "$CLAUDE_CONFIG_DIR/signed-in" ]; then
    echo '{"loggedIn":true}'
else
    echo '{"loggedIn":false}'
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let open = || {
        let mut config = HubConfig::new(home.join(".tamma/providers"));
        config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
        ProviderHub::open(config, Arc::new(|_| {})).unwrap()
    };
    let hub = open();
    let register = |id: &str, mode: Value| {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id, "driver": "claude", "account_home": mode,
                "config": {"binary": binary}
            }))
            .unwrap(),
        )
    };
    register("default", json!("system")).unwrap();
    assert!(register("duplicate", json!("system")).is_err());
    assert!(register("duplicate", json!({"custom": "~/.claude"})).is_err());

    for id in ["work", "personal"] {
        let input = format!("~/.claude-{id}");
        let result = register(id, json!({"custom": input})).unwrap();
        assert_eq!(result["account_folder"], input);
        assert!(home.join(format!(".claude-{id}")).is_dir());
    }
    assert!(register("duplicate", json!({"custom": "~/.claude-work"})).is_err());
    assert!(register("inside", json!({"custom": "~/.tamma/providers/work/other"})).is_err());
    assert!(!home.join(".tamma/providers/work/other").exists());
    fs::create_dir_all(home.join("repo/.git")).unwrap();
    assert!(register("repo", json!({"custom": "~/repo/nested"})).is_err());
    assert!(register("state", json!({"custom": "~/.tamma/nested"})).is_err());
    assert!(register("default", json!({"custom": "~/unused"})).is_err());
    assert!(!home.join("unused").exists());
    assert!(!home.join("repo/nested").exists());
    assert!(!home.join(".tamma/nested").exists());
    fs::write(home.join("file"), b"").unwrap();
    assert!(register("invalid", json!({"custom": "~/file"})).is_err());
    symlink(home.join(".claude-work"), home.join("alias")).unwrap();
    assert!(register("alias", json!({"custom": "~/alias/subdir"})).is_err());
    assert!(!home.join(".claude-work/subdir").exists());
    assert!(hub
        .update(
            serde_json::from_value(json!({
                "instance_id":"personal", "account_home":{"custom":"~/.claude-work"}
            }))
            .unwrap()
        )
        .is_err());
    hub.update(
        serde_json::from_value(json!({
            "instance_id":"personal", "account_home":{"custom":"~/.claude-second"}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(home.join(".claude-work/signed-in"), b"").unwrap();
    drop(hub);
    let hub = open();
    for (id, folder) in [("work", ".claude-work"), ("personal", ".claude-second")] {
        let status = hub
            .detect(serde_json::from_value(json!({"instance_id": id})).unwrap())
            .unwrap();
        assert_eq!(
            status["auth_state"],
            if id == "work" {
                "authenticated"
            } else {
                "required"
            }
        );
        let launch = hub.login_terminal_launch(id).unwrap();
        assert_eq!(
            launch
                .env
                .iter()
                .find(|(key, _)| key == "CLAUDE_CONFIG_DIR")
                .unwrap()
                .1,
            home.join(folder).display().to_string()
        );
    }
}

#[test]
fn relative_ambient_account_folder_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = HubConfig::new(temp.path().join("providers"));
    config.ambient = AmbientEnv::Fixed(vec![("CLAUDE_CONFIG_DIR".into(), "account".into())]);
    let hub = ProviderHub::open(config, Arc::new(|_| {})).unwrap();
    let error = hub
        .register(
            serde_json::from_value(json!({
                "instance_id": "work", "driver": "claude", "account_home": "system"
            }))
            .unwrap(),
        )
        .unwrap_err();
    assert!(error
        .message
        .contains("CLAUDE_CONFIG_DIR must contain an absolute folder path"));
}
