//! Settings credential variables: the value goes to the keychain, the account stores only a
//! reference, the launch environment carries it, and views show only "set" + last 4.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tamma_secrets::keychain::{KeychainProvider, MemoryKeychain};
use tamma_secrets::{SecretInput, SecretRegistry};

const MARKER: &str = "glm-env-marker-value-4321";

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn plain(v: &str) -> SecretInput {
    SecretInput::Plain(v.into())
}

#[test]
fn credential_variables_live_in_the_keychain_and_reach_only_the_launch() {
    let dir = tempfile::tempdir().unwrap();
    let mem = Arc::new(MemoryKeychain::default());
    let registry = Arc::new(
        SecretRegistry::new(vec![Arc::new(KeychainProvider::new(mem.clone(), "t"))]).unwrap(),
    );
    let envs = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    let factory = ScriptedFactory::new();
    let providers_dir = dir.path().join("providers");
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: providers_dir.clone(),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: Some(registry),
                env_secrets: envs.clone(),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(
        json!({"instance_id": "glm", "driver": "claude", "models": ["glm-5"]}),
    ))
    .unwrap();

    // Plain credential-looking values are still refused as ordinary overrides.
    let mut plain_env = std::collections::BTreeMap::new();
    plain_env.insert("GLM_API_KEY".to_owned(), "plain-text-value".to_owned());
    let err = tamma_providers::launch_env::validate_overrides(&plain_env).unwrap_err();
    assert!(err.message.contains("GLM_API_KEY"), "unexpected refusal");

    let status = hub
        .set_secret_env("glm", "GLM_API_KEY", &plain(MARKER))
        .unwrap();
    assert_eq!(status["vars"][0]["name"], "GLM_API_KEY");
    assert_eq!(status["vars"][0]["set"], true);
    assert_eq!(status["vars"][0]["last4"], "4321");
    assert!(!status.to_string().contains(MARKER));
    assert_eq!(envs.entry_names().len(), 1);

    // Nothing on disk and nothing in the ordinary account view carries the value.
    let mut on_disk = String::new();
    for e in walk(&providers_dir) {
        on_disk.push_str(&String::from_utf8_lossy(&std::fs::read(e).unwrap()));
    }
    assert!(!on_disk.contains(MARKER));
    // The account view names the variable as set (Settings' environment list), never its value.
    let listed = hub.list(true);
    assert!(!listed.to_string().contains(MARKER));

    // Launcher-owned and code-injection names are refused.
    for bad in [
        "LD_PRELOAD",
        "CLAUDE_CONFIG_DIR",
        "TAMMA_AGENT_SESSION",
        "TAMMA_X",
        "1BAD",
        "A-B",
    ] {
        assert!(
            hub.set_secret_env("glm", bad, &plain(MARKER)).is_err(),
            "{bad}"
        );
    }

    // The value is injected into that account's tool process at launch.
    hub.set_chain(spec(
        json!({"chain": {"id": "c", "scope": {"role": "coder"}, "entries": [
        {"instance_id": "glm", "model": "glm-5"}]}}),
    ))
    .unwrap();
    hub.run_turn(spec(
        json!({"workflow_id": "wf", "role": "coder", "task": "t", "input": "go"}),
    ))
    .unwrap();
    let env = factory.account("glm").env_seen();
    assert_eq!(
        env.last().unwrap().get("GLM_API_KEY").map(String::as_str),
        Some(MARKER)
    );

    // Replace keeps one entry; remove deletes it.
    let status = hub
        .set_secret_env("glm", "GLM_API_KEY", &plain("glm-env-replaced-0008"))
        .unwrap();
    assert_eq!(status["vars"][0]["last4"], "0008");
    assert_eq!(envs.entry_names().len(), 1);
    assert_eq!(status["vars"][0]["readable"], true);
    // A short key reads fine; it only has no last 4 to show.
    let status = hub
        .set_secret_env("glm", "GLM_API_KEY", &plain("gq7-k2zv"))
        .unwrap();
    assert_eq!(
        status["vars"][0]["readable"], true,
        "a short key is readable"
    );
    assert!(status["vars"][0]["last4"].is_null());
    assert!(!status.to_string().contains("gq7-k2zv"));
    let status = hub.remove_secret_env("glm", "GLM_API_KEY").unwrap();
    assert_eq!(status["vars"], json!([]));
    assert!(envs.entry_names().is_empty());
    assert!(
        mem.is_empty(),
        "plain values never reach the provider keychain"
    );
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
