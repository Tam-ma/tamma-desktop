//! A private CLI folder must still have access to the user's home and keychain.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_providers::{
    launch_env::LaunchEnv,
    profiles::ProfileLayout,
    registry::{AccountHome, InstanceSpec, Registry},
};

#[test]
fn separate_claude_keeps_host_home() {
    let temp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(temp.path().join("providers")).unwrap();
    let mut registry = Registry::default();
    let instance = registry
        .create(
            InstanceSpec {
                driver: "claude".into(),
                instance_id: "work".into(),
                account_home: AccountHome::Isolated,
                ..Default::default()
            },
            0,
        )
        .unwrap();
    let profile = layout
        .ensure(&instance.instance_id, &instance.driver)
        .unwrap();
    let home = temp.path().join("user");
    let custom = temp.path().join(".claude-work");
    for (mode, expected) in [
        (AccountHome::Isolated, profile.driver_home.clone().unwrap()),
        (AccountHome::Custom(custom.clone()), custom),
    ] {
        let mut account = instance.clone();
        account.account_home = mode;
        let env = LaunchEnv::build(
            &account,
            &profile,
            &[
                ("HOME".into(), home.display().to_string()),
                ("USERPROFILE".into(), home.display().to_string()),
                ("claude_code_host_session_id".into(), "inherited".into()),
                ("CLAUDE_CODE_MESSAGING_SOCKET".into(), "inherited".into()),
            ],
            None,
        );
        assert_eq!(
            env.get("HOME"),
            home.to_str(),
            "CLI must keep the user's HOME"
        );
        assert_eq!(env.get("USERPROFILE"), home.to_str());
        assert_eq!(env.get("CLAUDE_CONFIG_DIR"), expected.to_str());
        assert!(env.vars().keys().all(|k| !k.starts_with("CLAUDE_CODE_")));
    }
}

#[test]
fn custom_antigravity_keeps_its_login_in_the_selected_folder() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("signed-in");
    let layout = ProfileLayout::new(temp.path().join("providers")).unwrap();
    let mut registry = Registry::default();
    let instance = registry
        .create(
            InstanceSpec {
                driver: "antigravity".into(),
                instance_id: "work".into(),
                account_home: AccountHome::Custom(folder.clone()),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    let profile = layout
        .ensure(&instance.instance_id, &instance.driver)
        .unwrap();
    let env = LaunchEnv::build(instance, &profile, &[], None);
    assert_eq!(env.get("GEMINI_HOME"), folder.to_str());
    assert_eq!(env.get("AGY_ACP_FORCE_FILE_STORAGE"), Some("1"));
}

#[test]
fn managed_registry_accounts_use_each_agents_directory_variable() {
    let temp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(temp.path().join("providers")).unwrap();
    let mut registry = Registry::default();
    for (slug, var) in [
        ("kimi-code", "KIMI_CODE_HOME"),
        ("kimi", "KIMI_SHARE_DIR"),
        ("goose", "GOOSE_PATH_ROOT"),
        ("glm-acp-agent", "XDG_CONFIG_HOME"),
        ("qwen-code", "QWEN_HOME"),
        ("codex-acp", "CODEX_HOME"),
        ("gemini", "GEMINI_HOME"),
    ] {
        let instance = registry
            .create(
                InstanceSpec {
                    instance_id: slug.into(),
                    driver: format!("acpRegistry:{slug}"),
                    account_home: AccountHome::Isolated,
                    ..Default::default()
                },
                0,
            )
            .unwrap();
        let profile = layout
            .ensure(&instance.instance_id, &instance.driver)
            .unwrap();
        let env = LaunchEnv::build(instance, &profile, &[(var.into(), "host".into())], None);
        assert_eq!(env.get(var), profile.driver_home.as_ref().unwrap().to_str());
        if slug == "goose" {
            assert_eq!(env.get("GOOSE_DISABLE_KEYRING"), Some("1"));
        }
    }
}
