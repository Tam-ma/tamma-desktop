//! A removed account frees its name. A new account under that name starts clean, and a hidden
//! history (never in any payload) still tells the two apart.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const SECRET: &str = "sk-fake-history-key-0123456789";

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

struct Fixture {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    events: Arc<std::sync::Mutex<Vec<ProviderEvent>>>,
}

fn open_at(dir: tempfile::TempDir) -> Fixture {
    let clock = Arc::new(ManualClock::new(1_000));
    let factory = ScriptedFactory::new();
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = events.clone();
    let sink: EventSink = Arc::new(move |e| seen.lock().unwrap().push(e));
    let home = dir.path().join("home").display().to_string();
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                secrets: None,
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: clock.clone(),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), home.clone()),
                    ("USERPROFILE".into(), home),
                ]),
                default_mcp_servers: Vec::new(),
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    Fixture {
        dir,
        clock,
        factory,
        hub,
        events,
    }
}

fn open() -> Fixture {
    open_at(tempfile::tempdir().unwrap())
}

impl Fixture {
    fn add(&self, id: &str, driver: &str) -> Value {
        self.hub
            .register(spec(json!({
                "instance_id": id, "driver": driver, "account_home": "isolated",
                "billing": "subscription", "models": ["m"]
            })))
            .unwrap()
    }

    fn sign_in(&self, id: &str, email: &str) {
        use tamma_providers::setup::{AuthState, AuthStatus};
        let mut status = AuthStatus::new(AuthState::Authenticated, "signed in");
        status.identity = tamma_providers::setup::identity_key(Some(email), None);
        self.factory.account(id).set_auth(status);
        self.hub.setup_check(id).unwrap();
    }

    fn state(&self) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.dir.path().join("providers/state.json")).unwrap(),
        )
        .unwrap()
    }

    fn key(&self, id: &str) -> Option<String> {
        self.state()
            .pointer(&format!("/registry/instances/{id}/account_key"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn remove(&self, id: &str) {
        self.hub.remove(id, None).unwrap();
    }
}

#[test]
fn a_removed_name_can_be_used_again_and_the_new_account_starts_clean() {
    let f = open();
    let first = f.add("claude", "claude");
    f.sign_in("claude", "me@example.invalid");
    f.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [{"instance_id": "claude", "model": "m"}]}]})))
        .unwrap();
    assert!(f.state().pointer("/usage/claude").is_some());

    f.clock.advance(1_000);
    f.remove("claude");
    let state = f.state();
    assert!(
        state.pointer("/usage/claude").is_none(),
        "usage and limits are dropped"
    );
    assert!(
        !state["chains"].to_string().contains("\"claude\""),
        "rankings no longer name it: {}",
        state["chains"]
    );

    f.clock.advance(1_000);
    let again = f.add("claude", "claude");
    assert!(again["config_generation"].as_u64() > first["config_generation"].as_u64());
    let usage = &f.state()["usage"]["claude"];
    assert_eq!(
        usage["credential_generation"],
        again["credential_generation"]
    );
    assert!(usage["hard_block"].is_null());
    // Nothing about the history key reaches any payload.
    for payload in [again, f.hub.list(true), f.hub.quota_snapshot(None).unwrap()] {
        let text = payload.to_string();
        assert!(
            !text.contains("account_key") && !text.contains("instance_nonce"),
            "{text}"
        );
    }
}

#[test]
fn the_same_login_at_the_same_provider_is_the_same_account_in_history() {
    let f = open();
    f.add("claude", "claude");
    f.sign_in("claude", "me@example.invalid");
    let key = f.key("claude").expect("key once the login is known");
    assert!(!key.contains('@'));

    f.remove("claude");
    f.add("claude", "claude");
    assert_eq!(f.key("claude"), None, "unknown until the login is seen");
    f.sign_in("claude", "me@example.invalid");
    assert_eq!(
        f.key("claude"),
        Some(key.clone()),
        "same login, same account"
    );

    // Another login on the same account is a different account from then on.
    f.sign_in("claude", "other@example.invalid");
    let other = f.key("claude").unwrap();
    assert_ne!(other, key);

    // The same email at another provider is a different account.
    f.add("codex", "codex");
    f.sign_in("codex", "me@example.invalid");
    assert_ne!(f.key("codex").unwrap(), key);
}

#[test]
fn events_that_name_only_the_account_are_attributed_by_time() {
    let f = open();
    f.add("claude", "claude"); // t = 1000
    f.sign_in("claude", "old@example.invalid");
    let old_key = f.key("claude");
    f.clock.set(2_000);
    f.remove("claude");
    f.clock.set(3_000);
    f.add("claude", "claude");
    f.clock.set(3_500);
    f.sign_in("claude", "new@example.invalid");
    let new_key = f.key("claude");

    let old = f.hub.account_at("claude", 1_500).unwrap();
    assert!(old.removed);
    assert_eq!(old.account_key, old_key);
    assert!(
        f.hub.account_at("claude", 2_500).is_none(),
        "no account then"
    );
    let before_login = f.hub.account_at("claude", 3_200).unwrap();
    assert!(!before_login.removed);
    assert_eq!(before_login.account_key, None, "login not known yet");
    let now = f.hub.account_at("claude", 3_600).unwrap();
    assert_eq!(now.account_key, new_key);
    assert_ne!(now.instance_nonce, old.instance_nonce);

    // Events carry the name only; the key never leaves this machine's history.
    let events = format!("{:?}", f.events.lock().unwrap());
    for key in [old_key.unwrap(), new_key.unwrap()] {
        assert!(!events.contains(&key));
    }
}

#[test]
fn an_api_key_account_is_keyed_by_a_fingerprint_and_the_key_is_never_stored() {
    let f = open();
    for id in ["api-a", "api-b"] {
        f.hub
            .register(spec(json!({
                "instance_id": id, "driver": "anthropicApi",
                "credential": {"source": "inline", "value": SECRET}
            })))
            .unwrap();
    }
    let key = f.key("api-a").unwrap();
    assert_eq!(
        f.key("api-b"),
        Some(key.clone()),
        "the same key is the same account"
    );
    let state = std::fs::read_to_string(f.dir.path().join("providers/state.json")).unwrap();
    assert!(!state.contains(SECRET));
    assert!(!format!("{:?}", f.events.lock().unwrap()).contains(SECRET));
    assert!(!f.hub.list(false).to_string().contains(&key));
}

#[test]
fn a_tool_that_reports_no_login_gets_a_random_history_key() {
    let f = open();
    f.hub
        .register(spec(json!({
            "instance_id": "local", "driver": "ollama", "config": {"base_url": "http://127.0.0.1:9"}
        })))
        .unwrap();
    let key = f.key("local").unwrap();
    assert!(key.starts_with("random:"), "{key}");
}

#[test]
fn upgrading_turns_tombstones_into_history_and_frees_their_names() {
    let first = open();
    first.add("claude", "claude");
    first.add("codex", "codex");
    let dir = first.dir;
    // Background catalog refreshes hold the hub and may still save; wait for them to finish
    // so nothing overwrites the old-format file written below.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while Arc::strong_count(&first.hub) > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(Arc::strong_count(&first.hub), 1);
    drop(first.hub);
    // Saved state from before this change: version 1, with a tombstone for `claude`.
    let path = dir.path().join("providers/state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["version"] = json!(1);
    let claude = &mut state["registry"]["instances"]["claude"];
    claude["state"] = json!("removed");
    claude["removed_at_ms"] = json!(1_500);
    claude["enabled"] = json!(false);
    claude["config_generation"] = json!(7);
    claude.as_object_mut().unwrap().remove("instance_nonce");
    state["registry"]["instances"]["codex"]
        .as_object_mut()
        .unwrap()
        .remove("instance_nonce");
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    let f = open_at(dir);
    let saved = f.state();
    assert_eq!(saved["version"], 2);
    assert!(
        saved.pointer("/registry/instances/claude").is_none(),
        "{}",
        saved["registry"]
    );
    assert!(!saved["registry"]["instances"]["codex"]["instance_nonce"]
        .as_str()
        .unwrap()
        .is_empty());
    let past = f.hub.account_at("claude", 1_200).unwrap();
    assert!(past.removed);
    f.clock.set(5_000);
    let again = f.add("claude", "claude");
    assert!(again["config_generation"].as_u64().unwrap() > 7);
}

#[test]
fn data_saved_by_a_newer_version_is_refused_in_plain_english() {
    let dir = tempfile::tempdir().unwrap();
    let providers = dir.path().join("providers");
    std::fs::create_dir_all(&providers).unwrap();
    std::fs::write(
        providers.join("state.json"),
        serde_json::to_vec(&json!({"version": 3, "registry": {"instances": {}}})).unwrap(),
    )
    .unwrap();
    let Err(error) = ProviderHub::open(
        HubConfig::new(providers),
        Arc::new(|_| {}),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    ) else {
        panic!("a newer version's data is refused");
    };
    assert_eq!(
        error.message,
        "This data was saved by a newer version of Tamma. Update Tamma to open it."
    );
}
