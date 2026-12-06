//! Exercise the local executable through registration, lookup, routing and ACP stdio.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use serde_json::json;
use std::{os::unix::fs::PermissionsExt, sync::Arc};
use tamma_providers::{hub::TurnSpec, AmbientEnv, HubConfig, ProviderHub};

fn fixture() -> (tempfile::TempDir, Arc<ProviderHub>) {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("kimi");
    std::fs::write(&bin, include_str!("fixtures/fake_acp.py")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Tamma's folder beside the programs, not around them: a program in it is never run.
    let mut cfg = HubConfig::new(tmp.path().join("tamma").join("providers"));
    let mut env = vec![(
        "PATH".into(),
        format!("{}:/usr/bin:/bin", tmp.path().display()),
    )];
    env.extend(
        ["HOME", "USERPROFILE", "CODEX_HOME", "GEMINI_HOME"]
            .map(|k| (k.into(), tmp.path().join(k).display().to_string())),
    );
    cfg.ambient = AmbientEnv::Fixed(env);
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    let driver = "acpRegistry:kimi-code";
    let detected = hub
        .detect(serde_json::from_value(json!({"driver":driver})).unwrap())
        .unwrap();
    assert_eq!(detected["installed"], true);
    assert!(detected["version"].as_str().unwrap().contains("2.8.1"));
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "kimi-work", "driver": driver, "models": ["kimi"],
            "account_home": "isolated",
        }))
        .unwrap(),
    )
    .unwrap();
    (tmp, hub)
}

fn rank_developer(hub: &ProviderHub) {
    hub.set_chain(
        serde_json::from_value(json!({"chain": {
            "id": "desktop-implementer", "scope": {"role": "implementer"},
            "entries": [{"instance_id": "kimi-work", "model": ""}]
        }}))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn registry_agent_runs_in_the_project() {
    let (tmp, hub) = fixture();
    let bin = tmp.path().join("kimi");
    let login = hub.login_terminal_launch("kimi-work").unwrap();
    assert_eq!(login.argv, [bin.to_string_lossy().as_ref(), "login"]);
    assert!(login
        .env
        .iter()
        .any(|(key, path)| key == "KIMI_CODE_HOME" && std::path::Path::new(path).is_dir()));
    hub.verify_acp_session("kimi-work").unwrap();
    let status = hub
        .detect(serde_json::from_value(json!({"instance_id":"kimi-work"})).unwrap())
        .unwrap();
    assert_eq!(status["auth_state"], "authenticated");
    // The person ranked this account for developer work.
    rank_developer(&hub);
    let project = tmp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let mut turn: TurnSpec =
        serde_json::from_value(json!({"workflow_id":"wf","input":"hello","role":"implementer"}))
            .unwrap();
    turn.cwd = Some(project.canonicalize().unwrap());
    let outcome = hub.run_turn(turn).unwrap();
    assert_eq!(outcome["status"], "completed", "{outcome}");
    assert!(std::fs::read_to_string(project.join("reply.txt"))
        .unwrap()
        .contains("hello"));
}

#[test]
fn custom_folder_is_used_for_login_and_turns() {
    let (tmp, hub) = fixture();
    hub.verify_acp_session("kimi-work").unwrap();
    let folders = tempfile::tempdir().unwrap();
    let custom = folders.path().canonicalize().unwrap().join("work");
    hub.update(
        serde_json::from_value(json!({
            "instance_id":"kimi-work", "account_home":{"custom":custom}
        }))
        .unwrap(),
    )
    .unwrap();
    let status = hub
        .detect(serde_json::from_value(json!({"instance_id":"kimi-work"})).unwrap())
        .unwrap();
    assert_ne!(status["auth_state"], "authenticated");
    let env = hub.login_terminal_launch("kimi-work").unwrap().env;
    assert!(env.contains(&("KIMI_CODE_HOME".into(), custom.display().to_string())));
    for key in ["HOME", "USERPROFILE"] {
        assert!(env.contains(&(key.into(), tmp.path().join(key).display().to_string())));
    }
    hub.verify_acp_session("kimi-work").unwrap();
    rank_developer(&hub);
    let project = tmp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let mut turn: TurnSpec =
        serde_json::from_value(json!({"workflow_id":"wf","input":"hello","role":"implementer"}))
            .unwrap();
    turn.cwd = Some(project.canonicalize().unwrap());
    assert_eq!(hub.run_turn(turn).unwrap()["status"], "completed");
    assert_eq!(
        std::fs::read_to_string(project.join("account-folder.txt")).unwrap(),
        custom.to_str().unwrap()
    );
}

#[test]
fn registry_isolation_preserves_real_home() {
    let (tmp, hub) = fixture();
    let env = hub.login_terminal_launch("kimi-work").unwrap().env;
    for key in ["HOME", "USERPROFILE"] {
        assert!(env.contains(&(key.into(), tmp.path().join(key).display().to_string())));
    }
}

#[test]
fn registry_aliases_keep_native_profile() {
    use tamma_providers::{
        ids::DriverKind,
        launch_env::LaunchEnv,
        profiles::ProfileLayout,
        registry::{InstanceSpec, Registry},
    };
    let tmp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(tmp.path().into()).unwrap();
    let mut registry = Registry::default();
    for (slug, var) in [("codex-acp", "CODEX_HOME"), ("gemini", "GEMINI_HOME")] {
        let driver = DriverKind::AcpRegistry(slug.into());
        let inst = registry
            .create(
                InstanceSpec {
                    instance_id: slug.into(),
                    driver: driver.wire(),
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let profile = layout.ensure(&inst.instance_id, &driver).unwrap();
        let env = LaunchEnv::build(
            inst,
            &profile,
            &[(var.into(), "/custom/account".into())],
            None,
        );
        // Normal sign-in never inherits a tool folder: the tool uses its own default.
        assert_eq!(env.get(var), None);
    }
}

#[test]
fn model_edits_keep_verified_login() {
    let (_tmp, hub) = fixture();
    hub.verify_acp_session("kimi-work").unwrap();
    hub.update(
        serde_json::from_value(
            json!({"instance_id":"kimi-work","display_name":"New name","models":["new"]}),
        )
        .unwrap(),
    )
    .unwrap();
    let status = hub
        .detect(serde_json::from_value(json!({"instance_id":"kimi-work"})).unwrap())
        .unwrap();
    assert_eq!(status["auth_state"], "authenticated");
}

#[test]
fn setup_recognizes_verified_login() {
    let (_tmp, hub) = fixture();
    hub.verify_acp_session("kimi-work").unwrap();
    let report = hub.setup_check("kimi-work").unwrap();
    assert_eq!(report["auth"]["state"], "authenticated");
    assert_eq!(report["ready"], true);
}

#[test]
fn missing_install_retains_agent_binary_name() {
    let (tmp, hub) = fixture();
    std::fs::remove_file(tmp.path().join("kimi")).unwrap();
    let status = hub
        .detect(serde_json::from_value(json!({"instance_id":"kimi-work"})).unwrap())
        .unwrap();
    assert_eq!(status["binary_name"], "kimi");
}

#[test]
fn stale_login_cannot_verify_replacement() {
    let (tmp, hub) = fixture();
    let wait = tmp.path().join("pause-login");
    std::fs::write(&wait, "").unwrap();
    let replacement = tmp.path().join("replacement/kimi");
    std::fs::create_dir(replacement.parent().unwrap()).unwrap();
    std::fs::copy(tmp.path().join("kimi"), &replacement).unwrap();
    hub.login_start("kimi-work").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !tmp.path().join("verifying").exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    hub.update(
        serde_json::from_value(json!({"instance_id":"kimi-work","binary":replacement})).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(wait).unwrap();
    loop {
        let login = hub.login_status(None, Some("kimi-work")).unwrap();
        if login["login"]["status"] != "pending" {
            assert_eq!(login["login"]["status"], "failed");
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn quota_probe_marks_acp_agent_without_quota_method_unsupported() {
    let (_tmp, hub) = fixture();
    hub.verify_acp_session("kimi-work").unwrap();
    let probed = hub.probe("kimi-work").unwrap();
    assert_eq!(probed["usage"]["probe_supported"], false);
    assert_eq!(probed["usage"]["unavailable"]["reason"], "unsupported");
    assert!(probed["usage"]["checked_at_ms"].as_i64().is_some());
    let snap = hub.quota_snapshot(Some("kimi-work")).unwrap();
    assert_eq!(snap["accounts"][0]["probe_supported"], false);
    assert_eq!(snap["accounts"][0]["unavailable"]["reason"], "unsupported");
    let limits = hub.limits_view_for(Some("project"));
    let account = &limits["accounts"][0];
    assert_eq!(account["accountId"], "kimi-work");
    assert_eq!(account["driver"], "acpRegistry:kimi-code");
    assert_eq!(account["inFallbackList"], false);
    assert_eq!(account["state"], "unknown");
}

#[test]
fn acp_model_discovery_uses_local_bundled_recipe_and_preserves_account_default() {
    let (_tmp, hub) = fixture();
    hub.models_refresh("kimi-work").unwrap();
    let list = hub.list(false);
    let account = &list["accounts"][0];
    assert!(account["discovered_at_ms"].as_i64().is_some());
    assert_eq!(account["catalog_builtin"], true);
    assert_eq!(
        account["discovery_error"],
        "the tool does not provide a model list"
    );
    let updated = hub
        .update(
            serde_json::from_value(json!({
                "instance_id": "kimi-work",
                "default_model": "kimi-k2",
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(updated["default_model"], "kimi-k2");
    assert_eq!(updated["custom_models"], json!(["kimi", "kimi-k2"]));
}

#[path = "acp_registry_turn/terminal_methods.rs"]
mod terminal_methods;
