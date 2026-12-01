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
        Arc::new(
            ProviderHub::open(
                config,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        )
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
fn usage_probe_follows_folder_changes_and_keeps_host_home() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let binary = home.join("claude");
    fs::write(
        &binary,
        r#"#!/bin/sh
[ "$0" = "$HOME/claude" ] || exit 1
if [ "$1" = auth ]; then echo '{"loggedIn":true}'; exit 0; fi
IFS= read -r request || exit 1
case "$request" in *'"subtype":"get_usage"'*) ;; *) exit 1 ;; esac
cat "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/limits.json"
"#,
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = HubConfig::new(home.join(".tamma/providers"));
    config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id":"work", "driver":"claude", "account_home":"system", "config":{"binary":binary}
        }))
        .unwrap(),
    )
    .unwrap();

    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/claude-get-usage.json")).unwrap();
    for (mode, folder, percent) in [
        (json!("system"), ".claude", 12),
        (json!("isolated"), ".tamma/providers/work/driver-home", 42),
        (json!({"custom":"~/personal"}), "personal", 72),
    ] {
        hub.update(
            serde_json::from_value(json!({"instance_id":"work","account_home":mode})).unwrap(),
        )
        .unwrap();
        assert!(
            hub.quota_snapshot(Some("work")).unwrap()["accounts"][0]["checked_at_ms"].is_null()
        );
        let path = home.join(folder);
        fs::create_dir_all(&path).unwrap();
        let mut response = fixture.clone();
        response["response"]["response"]["rate_limits"]["five_hour"]["utilization"] =
            json!(percent);
        fs::write(path.join("limits.json"), response.to_string()).unwrap();
        let result = hub.probe("work").unwrap();
        assert_eq!(
            result["usage"]["windows"][0]["used_percent"].as_f64(),
            Some(f64::from(percent))
        );
    }
}

#[test]
fn inherited_tool_folder_is_ignored_and_relative_xdg_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = HubConfig::new(temp.path().join("providers"));
    config.ambient = AmbientEnv::Fixed(vec![
        ("HOME".into(), temp.path().display().to_string()),
        ("CLAUDE_CONFIG_DIR".into(), "account".into()),
        ("XDG_DATA_HOME".into(), "data".into()),
    ]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    // Normal sign-in is the tool's default folder, whatever Tamma was launched with.
    let claude = hub
        .register(
            serde_json::from_value(json!({
                "instance_id": "work", "driver": "claude", "account_home": "system"
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(claude["account_folder"], "~/.claude");
    // Generic session folders are still honoured, so a relative one is still refused.
    let error = hub
        .register(
            serde_json::from_value(json!({
                "instance_id": "oc", "driver": "opencode", "account_home": "system"
            }))
            .unwrap(),
        )
        .unwrap_err();
    assert!(error
        .message
        .contains("XDG_DATA_HOME must contain an absolute folder path"));
}

#[test]
fn normal_folders_name_the_real_folder_and_any_session_redirect() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let mut config = HubConfig::new(temp.path().join("providers"));
    config.ambient = AmbientEnv::Fixed(vec![
        ("HOME".into(), home.display().to_string()),
        (
            "CLAUDE_CONFIG_DIR".into(),
            home.join(".claude_other").display().to_string(),
        ),
        (
            "XDG_DATA_HOME".into(),
            home.join("data").display().to_string(),
        ),
        (
            "XDG_CONFIG_HOME".into(),
            home.join("conf").display().to_string(),
        ),
    ]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    let normal = &hub.list(false)["normal_folders"];
    assert_eq!(
        normal["claudeAgent"],
        json!({"folder": "~/.claude", "source": null})
    );
    assert_eq!(
        normal["codex"],
        json!({"folder": "~/.codex", "source": null})
    );
    assert_eq!(
        normal["opencode"],
        json!({"folder": "~/data/opencode", "source": "XDG_DATA_HOME"})
    );
    assert_eq!(
        normal["acpRegistry:glm-acp-agent"],
        json!({"folder": "~/conf", "source": "XDG_CONFIG_HOME"})
    );
}
