//! An account's own agent variables: secret values live only in the keychain, reach only that
//! account's agent, and are cleaned up with the account.
use super::*;
use crate::drivers::ScriptedFactory;
use crate::env_secrets::{EnvSecretStore, MemoryEnvSecrets};

const KEY: &str = "zai-canary-7f3a91";
const OTHER_KEY: &str = "zai-canary-replacement-22b";

struct Fixture {
    dir: tempfile::TempDir,
    store: Arc<MemoryEnvSecrets>,
    factory: Arc<ScriptedFactory>,
    events: Arc<Mutex<Vec<String>>>,
    hub: Arc<ProviderHub>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryEnvSecrets::default());
        let factory = ScriptedFactory::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let hub = open(dir.path(), store.clone(), factory.clone(), events.clone());
        Fixture {
            dir,
            store,
            factory,
            events,
            hub,
        }
    }

    /// The same saved state and keychain, opened again (a restart: nothing cached).
    fn reopen(&mut self) {
        self.hub = open(
            self.dir.path(),
            self.store.clone(),
            self.factory.clone(),
            self.events.clone(),
        );
    }

    fn add(&self, id: &str, driver: &str) -> u64 {
        let view = self
            .hub
            .register(
                serde_json::from_value(
                    json!({"instance_id": id, "driver": driver, "account_home": "isolated"}),
                )
                .unwrap(),
            )
            .unwrap();
        view["config_generation"].as_u64().unwrap()
    }

    fn set(&self, id: &str, name: &str, value: &str, secret: bool) -> Result<Value, HubError> {
        self.hub.set_env(EnvSetSpec {
            instance_id: id.into(),
            expected_generation: None,
            name: name.into(),
            value: value.into(),
            secret,
        })
    }

    fn account(&self, id: &str) -> ProviderInstance {
        self.hub.lock().state.registry.live(id).unwrap().clone()
    }

    fn launch_env(&self, id: &str) -> Result<LaunchEnv, HubError> {
        let inst = self.account(id);
        self.hub.context(&inst).map(|c| c.env)
    }

    fn state_file(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("providers/state.json")).unwrap()
    }

    fn events(&self) -> String {
        self.events.lock().unwrap().join("\n")
    }
}

fn open(
    dir: &std::path::Path,
    store: Arc<MemoryEnvSecrets>,
    factory: Arc<ScriptedFactory>,
    events: Arc<Mutex<Vec<String>>>,
) -> Arc<ProviderHub> {
    let mut config = HubConfig::new(dir.join("providers"));
    config.factory = factory;
    config.ambient = AmbientEnv::Fixed(vec![
        ("HOME".into(), dir.display().to_string()),
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("Z_AI_API_KEY".into(), "ambient-zai-value".into()),
        ("AMBIENT_OPENAI".into(), "ambient-openai-value".into()),
    ]);
    config.env_secrets = store;
    Arc::new(
        ProviderHub::open(
            config,
            Arc::new(move |e: ProviderEvent| {
                events
                    .lock()
                    .unwrap()
                    .push(format!("{} {} {:?}", e.event_type, e.payload, e.tags));
            }),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    )
}

#[test]
fn saved_settings_keep_names_never_values() {
    let mut f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    let view = f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    assert!(!view.to_string().contains(KEY));
    let view = f
        .set(
            "glm",
            "ACP_GLM_BASE_URL",
            "https://open.bigmodel.cn/api/coding/paas/v4",
            false,
        )
        .unwrap();

    // The answer to Settings: the name and "set", never the value.
    assert!(!view.to_string().contains(KEY));
    let env = view["environment"].as_array().unwrap();
    assert!(env
        .iter()
        .any(|r| r == &json!({"name": "Z_AI_API_KEY", "secret": true, "set": true})));
    assert!(env.iter().any(|r| r
        == &json!({"name": "ACP_GLM_BASE_URL", "secret": false, "value": "https://open.bigmodel.cn/api/coding/paas/v4"})));
    // Saved settings, the registry, events, listings and status: no value anywhere.
    let saved = f.state_file();
    assert!(saved.contains("Z_AI_API_KEY"));
    assert!(!saved.contains(KEY));
    assert!(!serde_json::to_string(&f.hub.lock().state.registry)
        .unwrap()
        .contains(KEY));
    assert!(!f.events().contains(KEY));
    assert!(!f.hub.list(true).to_string().contains(KEY));
    assert!(!f.hub.status("glm").unwrap().to_string().contains(KEY));
    // Diagnostics never print it.
    let spec = EnvSetSpec {
        instance_id: "glm".into(),
        expected_generation: None,
        name: "Z_AI_API_KEY".into(),
        value: KEY.into(),
        secret: true,
    };
    assert!(!format!("{spec:?}").contains(KEY));
    let env = f.launch_env("glm").unwrap();
    assert!(!format!("{env:?}").contains(KEY));
    assert!(env.is_secret("Z_AI_API_KEY"));
    // Only the keychain holds it.
    assert!(f.store.holds_value(KEY));

    // After a restart the account still has the variable, read back from the keychain.
    f.reopen();
    let back = f.account("glm");
    assert_eq!(back.secret_env.keys().collect::<Vec<_>>(), ["Z_AI_API_KEY"]);
    assert_eq!(f.launch_env("glm").unwrap().get("Z_AI_API_KEY"), Some(KEY));
}

#[test]
fn reserved_and_credential_shaped_names_are_refused() {
    let f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    for name in [
        "PATH",
        "Path",
        "HOME",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "NODE_OPTIONS",
        "TAMMA_AGENT_SESSION",
        "XDG_CONFIG_HOME",
    ] {
        for secret in [true, false] {
            let err = f.set("glm", name, "x", secret).unwrap_err();
            assert!(
                err.message.contains("can't be set here"),
                "{name}: {}",
                err.message
            );
        }
    }
    let err = f.set("glm", "Z_AI_API_KEY", KEY, false).unwrap_err();
    assert!(err.message.contains("Secret"), "{}", err.message);
    assert!(!err.message.contains(KEY));
    assert!(f.set("glm", "1BAD", "x", true).is_err());
    assert!(f.set("glm", "A-B", "x", true).is_err());
    // Nothing was saved, anywhere.
    assert!(f.account("glm").env.is_empty());
    assert!(f.account("glm").secret_env.is_empty());
    assert!(f.store.entry_names().is_empty());

    // At most 64 variables per account.
    for i in 0..64 {
        f.set("glm", &format!("FLAG_{i}"), "1", false).unwrap();
    }
    let err = f.set("glm", "ONE_MORE", "1", false).unwrap_err();
    assert!(err.message.contains("at most 64"));
    // Changing an existing one is still fine.
    f.set("glm", "FLAG_0", "2", false).unwrap();
}

#[test]
fn the_secret_reaches_only_that_accounts_agent_and_its_limits_check() {
    let f = Fixture::new();
    f.add("glm-a", "acpRegistry:glm-acp-agent");
    f.add("glm-b", "acpRegistry:glm-acp-agent");
    f.set("glm-a", "Z_AI_API_KEY", KEY, true).unwrap();
    f.set(
        "glm-a",
        "ACP_GLM_BASE_URL",
        "https://open.bigmodel.cn/api/coding/paas/v4",
        false,
    )
    .unwrap();

    f.hub.status("glm-a").unwrap();
    f.hub.status("glm-b").unwrap();
    let a = f.factory.account("glm-a").env_seen();
    let b = f.factory.account("glm-b").env_seen();
    assert!(a
        .last()
        .is_some_and(|env| env.get("Z_AI_API_KEY").map(String::as_str) == Some(KEY)));
    assert!(!b.is_empty());
    for env in &b {
        assert!(env.values().all(|v| !v.contains(KEY)), "glm-b saw the key");
        // The shell's own value never reaches an agent either.
        assert_eq!(env.get("Z_AI_API_KEY"), None);
    }

    // The limits check (`zai_plan`) gets the key and base URL from the account settings.
    let env = f.launch_env("glm-a").unwrap();
    let sent = Mutex::new(Vec::<(String, String)>::new());
    let get = |url: &str, auth: &str| {
        sent.lock().unwrap().push((url.to_owned(), auth.to_owned()));
        Err(crate::driver::ProviderError::unsupported("offline"))
    };
    let _ = crate::plan_sources::zai_plan(
        env.get("Z_AI_API_KEY"),
        None,
        env.get("ACP_GLM_BASE_URL"),
        0,
        &get,
    );
    assert_eq!(
        sent.into_inner().unwrap(),
        [(
            "https://open.bigmodel.cn/api/monitor/usage/quota/limit".to_owned(),
            KEY.to_owned()
        )]
    );
    // The other account has nothing to send.
    let other = f.launch_env("glm-b").unwrap();
    let err = crate::plan_sources::zai_plan(
        other.get("Z_AI_API_KEY"),
        None,
        None,
        0,
        &|_: &str, _: &str| panic!("glm-b must not send a key"),
    )
    .unwrap_err();
    assert!(err.message.contains("save a Z.ai key"));
}

#[test]
fn the_accounts_own_setting_wins_over_an_ambient_variable() {
    let f = Fixture::new();
    f.hub
        .register(
            serde_json::from_value(json!({
                "instance_id": "openai",
                "driver": "openaiApi",
                "credential": {"source": "env", "var": "AMBIENT_OPENAI"},
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(
        f.launch_env("openai").unwrap().get("OPENAI_API_KEY"),
        Some("ambient-openai-value")
    );
    f.set("openai", "OPENAI_API_KEY", KEY, true).unwrap();
    let env = f.launch_env("openai").unwrap();
    assert_eq!(env.get("OPENAI_API_KEY"), Some(KEY));
    assert!(env.is_secret("OPENAI_API_KEY"));
}

#[test]
fn replacing_a_value_moves_to_a_new_generation_and_deletes_the_old_entry() {
    let mut f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    let before = f.account("glm").credential_generation;
    f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    let first = f.account("glm");
    assert_eq!(first.credential_generation, before + 1);
    assert_eq!(f.store.entry_names().len(), 1);

    f.set("glm", "Z_AI_API_KEY", OTHER_KEY, true).unwrap();
    let second = f.account("glm");
    assert_eq!(second.credential_generation, before + 2);
    assert_eq!(second.secret_env["Z_AI_API_KEY"].generation, before + 2);
    assert!(!f.store.holds_value(KEY), "the replaced value is deleted");
    assert_eq!(f.store.entry_names().len(), 1);
    assert_eq!(
        f.launch_env("glm").unwrap().get("Z_AI_API_KEY"),
        Some(OTHER_KEY)
    );
    assert!(f.events().contains(ev::CREDENTIAL_REPLACED));

    // Turning a secret into a plain value (or removing it) deletes the keychain entry too.
    f.hub
        .remove_env(EnvRemoveSpec {
            instance_id: "glm".into(),
            expected_generation: None,
            name: "Z_AI_API_KEY".into(),
        })
        .unwrap();
    assert!(f.store.entry_names().is_empty());
    assert_eq!(f.account("glm").credential_generation, before + 3);
    assert_eq!(f.launch_env("glm").unwrap().get("Z_AI_API_KEY"), None);
    f.reopen();
    assert_eq!(f.launch_env("glm").unwrap().get("Z_AI_API_KEY"), None);

    // A stale settings page cannot overwrite a newer change.
    let err = f
        .hub
        .set_env(EnvSetSpec {
            instance_id: "glm".into(),
            expected_generation: Some(first.config_generation),
            name: "Z_AI_API_KEY".into(),
            value: KEY.into(),
            secret: true,
        })
        .unwrap_err();
    assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
    assert!(f.store.entry_names().is_empty());
}

#[test]
fn removing_the_account_deletes_its_entries_and_retries_until_it_can() {
    let mut f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    f.add("keep", "acpRegistry:glm-acp-agent");
    f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    f.set("keep", "Z_AI_API_KEY", OTHER_KEY, true).unwrap();

    // The keychain is locked when the account is removed: removal still succeeds, and the
    // deletion is owed (addresses only, never values).
    f.store.set_locked(true);
    f.hub.remove("glm", None).unwrap();
    assert!(f.hub.lock().state.registry.live("glm").is_err());
    assert_eq!(f.hub.lock().state.pending_secret_deletes.len(), 1);
    assert!(f.state_file().contains("pending_secret_deletes"));
    assert!(!f.state_file().contains(KEY));
    f.store.set_locked(false);
    assert!(f.store.holds_value(KEY));

    // The next start retries it; the other account's value is untouched.
    f.reopen();
    assert!(!f.store.holds_value(KEY));
    assert!(f.store.holds_value(OTHER_KEY));
    assert!(f.hub.lock().state.pending_secret_deletes.is_empty());

    // Adding an account under the same name starts clean.
    f.add("glm", "acpRegistry:glm-acp-agent");
    assert!(f.account("glm").secret_env.is_empty());
    assert_eq!(f.launch_env("glm").unwrap().get("Z_AI_API_KEY"), None);
    // Even if an old entry were still there, the new account never reads it: its address
    // (random account id, generation) is new.
    let old = f.account("keep").secret_key("Z_AI_API_KEY", 1);
    assert_ne!(
        f.account("glm").secret_key("Z_AI_API_KEY", 1).entry_name(),
        old.entry_name()
    );
}

#[test]
fn removal_cleans_up_right_away_when_the_keychain_is_open() {
    let f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    f.hub.remove("glm", None).unwrap();
    assert!(f.store.entry_names().is_empty());
    assert!(f.hub.lock().state.pending_secret_deletes.is_empty());
}

#[test]
fn without_a_keychain_secrets_are_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = HubConfig::new(dir.path().join("providers"));
    config.factory = ScriptedFactory::new();
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(
            json!({"instance_id": "glm", "driver": "acpRegistry:glm-acp-agent"}),
        )
        .unwrap(),
    )
    .unwrap();
    let err = hub
        .set_env(EnvSetSpec {
            instance_id: "glm".into(),
            expected_generation: None,
            name: "Z_AI_API_KEY".into(),
            value: KEY.into(),
            secret: true,
        })
        .unwrap_err();
    assert!(err.message.contains("keychain"), "{}", err.message);
    assert!(!err.message.contains(KEY));
    let saved = std::fs::read_to_string(dir.path().join("providers/state.json")).unwrap();
    assert!(!saved.contains(KEY));
    assert!(!saved.contains("Z_AI_API_KEY"));
    // Plain values still work.
    hub.set_env(EnvSetSpec {
        instance_id: "glm".into(),
        expected_generation: None,
        name: "ACP_GLM_BASE_URL".into(),
        value: "https://api.z.ai/api/coding/paas/v4".into(),
        secret: false,
    })
    .unwrap();
}

#[test]
fn a_value_missing_from_the_keychain_stops_the_launch_plainly() {
    let mut f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    let key = f.account("glm").secret_key(
        "Z_AI_API_KEY",
        f.account("glm").secret_env["Z_AI_API_KEY"].generation,
    );
    f.store.delete(&key).unwrap();
    f.reopen();
    let err = f.launch_env("glm").unwrap_err();
    assert!(
        err.message.contains("missing from the system keychain"),
        "{}",
        err.message
    );
    // Reads are cached: a second launch does not ask the keychain again.
    f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    let reads = f.store.reads();
    f.launch_env("glm").unwrap();
    f.launch_env("glm").unwrap();
    assert_eq!(f.store.reads(), reads);
}

/// A stand-in CLI that writes the environment it was given to `out`, then answers.
#[cfg(unix)]
fn env_dumping_cli(dir: &std::path::Path, out: &std::path::Path) -> std::path::PathBuf {
    let script = dir.join("dump-env-cli");
    tamma_core::spawn_retry::write_executable(
        &script,
        format!("#!/bin/sh\nenv >> '{}'\necho 2.1.0\n", out.display()),
    )
    .unwrap();
    script
}

#[cfg(unix)]
#[test]
fn detection_runs_a_named_program_without_any_secret_and_never_reads_the_keychain() {
    let mut f = Fixture::new();
    f.add("work", "claude");
    f.set("work", "MY_SERVICE_TOKEN", KEY, true).unwrap();
    // A fresh start (nothing cached) with the keychain locked: detection must not need it.
    f.reopen();
    f.store.set_locked(true);
    let reads = f.store.reads();
    let out = f.dir.path().join("seen-env");
    let cli = env_dumping_cli(f.dir.path(), &out);
    f.hub
        .detect(DetectSpec {
            instance_id: Some("work".into()),
            driver: None,
            binary: Some(cli.display().to_string()),
        })
        .unwrap();
    assert_eq!(f.store.reads(), reads, "detection read the keychain");
    let seen = std::fs::read_to_string(&out).unwrap();
    assert!(seen.contains("TAMMA_AGENT_SESSION=1"), "{seen}");
    assert!(!seen.contains(KEY));
    assert!(!seen.contains("MY_SERVICE_TOKEN"));
}

#[cfg(unix)]
#[test]
fn a_signed_out_cli_with_a_saved_api_key_says_it_uses_the_key_without_reading_it() {
    let mut f = Fixture::new();
    f.add("work", "claude");
    // Outside Tamma's folder: a program there is never run.
    let tools = tempfile::tempdir().unwrap();
    let cli = tools.path().join("signed-out-claude");
    tamma_core::spawn_retry::write_executable(
        &cli,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"2.3.4 (Claude Code)\"; exit 0; fi\n\
         if [ \"$1\" = \"auth\" ]; then echo '{\"loggedIn\":false}'; exit 1; fi\nexit 1\n",
    )
    .unwrap();
    f.hub
        .update(
            serde_json::from_value(
                json!({"instance_id": "work", "binary": cli.display().to_string()}),
            )
            .unwrap(),
        )
        .unwrap();
    let detect = |f: &Fixture| {
        f.hub
            .detect(DetectSpec {
                instance_id: Some("work".into()),
                driver: None,
                binary: None,
            })
            .unwrap()
    };
    let before = detect(&f);
    assert_eq!(before["auth_state"], "required", "{before}");
    assert!(before.get("uses_api_key").is_none());
    // A plain setting isn't a key.
    f.set("work", "MY_REGION", "eu", false).unwrap();
    assert!(detect(&f).get("uses_api_key").is_none());

    f.set("work", "ANTHROPIC_API_KEY", KEY, true).unwrap();
    f.reopen();
    f.store.set_locked(true);
    let reads = f.store.reads();
    let after = detect(&f);
    assert_eq!(after["auth_state"], "required");
    assert_eq!(after["uses_api_key"], true, "{after}");
    assert_eq!(f.store.reads(), reads, "detection read the keychain");
    assert!(!after.to_string().contains(KEY));
}

#[cfg(unix)]
#[test]
fn the_sign_in_terminal_never_gets_a_secret_and_works_with_a_locked_keychain() {
    let mut f = Fixture::new();
    f.add("work", "claude");
    f.set("work", "MY_SERVICE_TOKEN", KEY, true).unwrap();
    let tools = tempfile::tempdir().unwrap();
    let cli = env_dumping_cli(tools.path(), &f.dir.path().join("unused"));
    f.hub
        .update(
            serde_json::from_value(
                json!({"instance_id": "work", "binary": cli.display().to_string()}),
            )
            .unwrap(),
        )
        .unwrap();
    f.reopen();
    f.store.set_locked(true);
    let launch = f.hub.login_terminal_launch("work").unwrap();
    assert_eq!(f.store.reads(), 0);
    assert!(launch
        .env
        .iter()
        .all(|(k, v)| k != "MY_SERVICE_TOKEN" && !v.contains(KEY)));
}

#[cfg(unix)]
#[test]
fn removing_a_variable_keeps_it_when_the_settings_cannot_be_saved() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.add("glm", "acpRegistry:glm-acp-agent");
    f.set("glm", "Z_AI_API_KEY", KEY, true).unwrap();
    let providers = f.dir.path().join("providers");
    let before = std::fs::metadata(&providers).unwrap().permissions();
    std::fs::set_permissions(&providers, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = f.hub.remove_env(EnvRemoveSpec {
        instance_id: "glm".into(),
        expected_generation: None,
        name: "Z_AI_API_KEY".into(),
    });
    std::fs::set_permissions(&providers, before).unwrap();
    assert!(result.is_err(), "saving should have failed");
    // Nothing was deleted, nothing is owed, and the account still has its value.
    assert!(f.store.holds_value(KEY));
    assert!(f.hub.lock().state.pending_secret_deletes.is_empty());
    assert!(f.account("glm").secret_env.contains_key("Z_AI_API_KEY"));
    assert_eq!(f.launch_env("glm").unwrap().get("Z_AI_API_KEY"), Some(KEY));

    // Once it can be saved, removal saves first, then deletes the entry.
    f.hub
        .remove_env(EnvRemoveSpec {
            instance_id: "glm".into(),
            expected_generation: None,
            name: "Z_AI_API_KEY".into(),
        })
        .unwrap();
    assert!(!f.store.holds_value(KEY));
    assert!(!f.state_file().contains("Z_AI_API_KEY"));
}

#[test]
fn qwen_codes_base_url_and_model_are_plain_settings_that_reach_its_agent() {
    let f = Fixture::new();
    f.add("qwen", "acpRegistry:qwen-code");
    f.set(
        "qwen",
        "OPENAI_BASE_URL",
        "https://dashscope.example/v1",
        false,
    )
    .unwrap();
    f.set("qwen", "OPENAI_MODEL", "qwen3-coder-plus", false)
        .unwrap();
    f.set("qwen", "OPENAI_API_KEY", KEY, true).unwrap();
    assert!(f.set("qwen", "OPENAI_ORG_ID", "org", false).is_err());
    let env = f.launch_env("qwen").unwrap();
    assert_eq!(
        env.get("OPENAI_BASE_URL"),
        Some("https://dashscope.example/v1")
    );
    assert_eq!(env.get("OPENAI_MODEL"), Some("qwen3-coder-plus"));
    assert_eq!(env.get("OPENAI_API_KEY"), Some(KEY));
    assert!(f.state_file().contains("dashscope.example"));
    assert!(!f.state_file().contains(KEY));
}

/// The hub records the environment it launches the agent with on the turn's execution context
/// (`record_inherited_env`), for the turn's approval checks: an account's own variable is one
/// the agent's shell inherits, though this process does not have it.
#[test]
fn the_launch_environment_is_recorded_for_the_turns_approval_checks() {
    let f = Fixture::new();
    f.hub
        .register(
            serde_json::from_value(json!({
                "instance_id": "work", "driver": "claude", "account": "work",
                "account_home": "isolated", "models": ["m"]
            }))
            .unwrap(),
        )
        .unwrap();
    f.set("work", "LAUNCH_ONLY_SETTING", "launch", false)
        .unwrap();
    f.hub
        .set_chain(
            serde_json::from_value(json!({"chain": {
                "id": "brain", "scope": {"role": "implementer"},
                "entries": [{"instance_id": "work", "model": "m"}]
            }}))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(std::env::var_os("LAUNCH_ONLY_SETTING"), None);
    let slot = crate::driver::InheritedEnvSlot::default();
    let exec = TurnExecutionContext::new(Arc::new(crate::driver::CollectingSink::new()))
        .with_inherited_env_slot(slot.clone());
    let r = f
        .hub
        .run_turn_streaming(
            serde_json::from_value(
                json!({"workflow_id": "wf-env", "role": "implementer", "input": "go"}),
            )
            .unwrap(),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    let env = slot
        .lock()
        .unwrap()
        .clone()
        .expect("the launch recorded the agent's environment");
    assert!(env.candidates("PATH").is_some());
    assert_eq!(
        env.candidates("LAUNCH_ONLY_SETTING"),
        Some(vec![Some(std::ffi::OsStr::new("launch"))])
    );
}
