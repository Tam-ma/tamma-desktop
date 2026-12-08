//! Folder identity is validated through the public hub, including settings edits.
#![allow(clippy::disallowed_types)]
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

/// agy 1.5.22 and later keep the sign-in in the system keyring unless told to use a file. A
/// separate account (or one on an existing folder) keeps its own sign-in file instead: agy is
/// asked its version and nothing else (`agy models` and `agy usage` would answer as this
/// computer's account), the account is signed in exactly when its own file is in place, it
/// signs in with a pasted code rather than a terminal, and its limits fall back to what its
/// turns report. The normal sign-in is unaffected, and 1.5.21 still works as before.
#[test]
fn a_separate_antigravity_account_keeps_its_own_sign_in_on_agy_1_5_22() {
    use tamma_providers::drivers::antigravity_layout::{TAMMA_APP_DATA_DIR, TOKEN_FILE_NAME};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let binary = home.join("agy");
    let runs = home.join("runs.log");
    // Every run is logged with the folder it was given. `models` succeeds for the computer's own
    // sign-in, or when the account's folder has one.
    let write = |version: Option<&str>, padding: &str| {
        let version = version.map_or_else(|| "exit 3".to_owned(), |v| format!("echo {v}; exit 0"));
        fs::write(
            &binary,
            format!(
                r#"#!/bin/sh
# {padding}
echo "${{GEMINI_HOME:--}} $*" >> '{runs}'
if [ "$1" = --version ]; then {version}; fi
if [ "$1" = models ]; then
    if [ -z "$GEMINI_HOME" ] || [ -f "$GEMINI_HOME/signed-in" ]; then
        printf 'gemini-test\tTest\n'; exit 0
    fi
    echo 'Please sign in.' >&2; exit 1
fi
exit 1
"#,
                runs = runs.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    };
    let mut config = HubConfig::new(home.join(".tamma/providers"));
    config.ambient = AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
    let (refreshed, done) = std::sync::mpsc::channel();
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(move |event| {
                if event.event_type == tamma_providers::events::ACCOUNT_MODELS_REFRESHED {
                    let _ = refreshed.send(event.payload["provider_instance_id"].clone());
                }
            }),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    write(Some("1.5.22"), "");
    for (id, mode) in [
        ("agy-normal", json!("system")),
        ("agy-separate", json!("isolated")),
        ("agy-folder", json!({"custom": "~/.gemini-work"})),
    ] {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id, "driver": "antigravity", "account_home": mode,
                "config": {"binary": binary}
            }))
            .unwrap(),
        )
        .unwrap();
        // Registration refreshes the catalog on a worker. Finish that operation before
        // isolating the version probes issued by the explicit checks below.
        assert_eq!(
            done.recv_timeout(std::time::Duration::from_secs(15))
                .unwrap(),
            id
        );
    }
    let detect = |id: &str| {
        hub.detect(serde_json::from_value(json!({"instance_id": id})).unwrap())
            .unwrap()
    };
    // What the separate accounts ran (the normal one runs with no folder: `-`).
    let separate_runs = || -> Vec<String> {
        fs::read_to_string(&runs)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.starts_with("- "))
            .map(|l| l.split_once(' ').map_or("", |(_, args)| args).to_owned())
            .collect()
    };

    let normal = detect("agy-normal");
    assert_eq!(normal["auth_state"], "authenticated");
    assert!(normal.get("login_flow").is_none());
    assert!(hub.login_terminal_launch("agy-normal").is_ok());
    for version in [Some("1.5.22"), None] {
        write(version, if version.is_some() { "" } else { "unreadable" });
        let _ = fs::remove_file(&runs);
        for id in ["agy-separate", "agy-folder"] {
            let status = detect(id);
            assert_eq!(status["auth_state"], "required", "{id} {version:?}");
            assert_eq!(status["login_flow"], "code");
            assert!(status.get("auth_reason").is_none());
            assert!(status.get("login_command").is_none());
            // Never a terminal: the code flow runs instead.
            assert!(hub.prepare_login_terminal(id).unwrap().is_none());
            let setup = hub.setup_check(id).unwrap();
            assert_eq!(setup["auth"]["state"], "required");
            // No limits reading from agy: it would be this computer's account.
            hub.probe(id).unwrap();
            let usage = &hub.quota_snapshot(Some(id)).unwrap()["accounts"][0];
            assert_ne!(usage["status"], "cannot_run");
        }
        let ran = separate_runs();
        assert!(!ran.is_empty());
        assert!(ran.iter().all(|args| args == "--version"), "{ran:?}");
    }
    // Its own sign-in file (private, not a link) is what makes it signed in. Never read.
    let folder = home.join(".gemini-work").join(TAMMA_APP_DATA_DIR);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(TOKEN_FILE_NAME), "not looked at").unwrap();
    fs::set_permissions(
        folder.join(TOKEN_FILE_NAME),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(detect("agy-folder")["auth_state"], "authenticated");
    assert_eq!(detect("agy-separate")["auth_state"], "required");
    assert_eq!(
        hub.quota_snapshot(Some("agy-normal")).unwrap()["accounts"][0]["status"],
        "standby"
    );

    // agy 1.5.21: the separate account has its own (empty) sign-in, and signs in in a terminal.
    write(Some("1.5.21"), "downgraded");
    let status = detect("agy-separate");
    assert_eq!(status["auth_state"], "required");
    assert!(status.get("login_flow").is_none());
    let launch = hub.login_terminal_launch("agy-separate").unwrap();
    assert!(launch.env.iter().any(|(k, _)| k == "GEMINI_HOME"));
    assert_eq!(&launch.argv[1..], ["acp", "--login"]);
}
