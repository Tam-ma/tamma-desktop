//! Pins the `thread.read` reply a paired phone receives to the fixture the Android decoder tests
//! read, so a change to the server's field types fails here before it silently breaks a client.
//! Regenerate after an intended wire change with `TAMMA_BLESS_FIXTURES=1 cargo test -p tammad
//! thread_read_reply_matches_the_mobile_fixture`.

use serde_json::{json, Value};
use std::path::PathBuf;

const FIXED_TIME: &str = "2026-01-01T00:00:00.000Z";

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../apps/android/core/domain/src/test/resources/fixtures/saqr/thread_read_reply.json",
    )
}

/// Replaces generated ids and timestamps with stable text while keeping every value's JSON type,
/// which is what the clients decode against.
fn stabilize(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                match v {
                    Value::String(s) if key.ends_with("_at") => *s = FIXED_TIME.into(),
                    Value::String(s) if key.ends_with("_id") => *s = format!("<{key}>"),
                    _ => stabilize(v),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(stabilize),
        _ => {}
    }
}

#[tokio::test]
async fn thread_read_reply_matches_the_mobile_fixture() {
    use super::super::{ServerState, StoreExecutor};
    use std::sync::{Arc, OnceLock};
    use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};

    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut state = ServerState::new(
        store.clone(),
        root.clone(),
        tokio_util::sync::CancellationToken::new(),
        std::time::Duration::from_secs(1),
    );
    let mut config = crate::DaemonConfig::new(root.clone()).providers;
    let factory = tamma_providers::drivers::ScriptedFactory::new();
    config.factory = factory.clone();
    config.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
    config.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    config.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let hub = Arc::new(
        tamma_providers::ProviderHub::open(
            config,
            tamma_providers::events::null_sink(),
            state.agent_pids.clone(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({"instance_id":"fixture","driver":"claude","account_home":"isolated","models":["opus"]}))
            .unwrap(),
    )
    .unwrap();
    hub.set_roles(
        serde_json::from_value(
            json!({"roles":[{"role":"orchestrator","entries":[{"instance_id":"fixture","model":"opus"}]}]}),
        )
        .unwrap(),
    )
    .unwrap();
    let mut threads_config = tamma_threads::ThreadsConfig::for_state_root(&root);
    threads_config.providers = Arc::new(tamma_threads::HubProviders::new(hub));
    threads_config.auto_drive = false;
    let threads =
        Arc::new(tamma_threads::Threads::open(threads_config, tamma_threads::null_sink()).unwrap());
    state.threads = Some(threads.clone());
    let state = Arc::new(state);
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store, cell);

    let thread_id = threads
        .call(
            "thread.create",
            "desktop",
            json!({"title":"Fixture thread"}),
        )
        .unwrap()["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    threads
        .call(
            "thread.send",
            "desktop",
            json!({"thread_id":thread_id, "text":"Run the tests"}),
        )
        .unwrap();
    // A finished turn whose reply carries a verdict records a `summary` and a `review` output.
    factory.account("fixture").next_turn(
        serde_json::from_value(json!({
            "output": r#"Tests passed {"verdict":"approve","findings":[]}"#,
            "usage": {"input_tokens": 12, "output_tokens": 34}
        }))
        .unwrap(),
    );
    threads.drive(&thread_id).unwrap();

    let mut reply = executor
        .execute(&RemoteCommand {
            device_id: "fixture-device".into(),
            device_label: "Fixture phone".into(),
            command_id: tamma_core::CommandId::generate().to_string(),
            method: "thread.read".into(),
            params: json!({"thread_id":thread_id}),
            origin: Origin::Held,
            generation: 1,
        })
        .unwrap();
    // The bug this guards: the database row id goes out as a JSON number, not a string.
    let kinds: Vec<_> = reply["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            assert!(o["output_id"].is_u64(), "{reply}");
            o["kind"].as_str().unwrap()
        })
        .collect();
    assert_eq!(kinds, ["summary", "review"], "{reply}");
    stabilize(&mut reply);

    let path = fixture_path();
    let rendered = serde_json::to_string_pretty(&reply).unwrap() + "\n";
    if std::env::var_os("TAMMA_BLESS_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &rendered).unwrap();
    }
    let pinned: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        reply,
        pinned,
        "thread.read changed shape; if intended, rerun with TAMMA_BLESS_FIXTURES=1 and update the mobile decoders"
    );
}

#[tokio::test]
async fn thread_read_reply_keeps_reported_and_requested_models_separate() {
    use super::super::{ServerState, StoreExecutor};
    use std::sync::{Arc, OnceLock};
    use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};

    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut state = ServerState::new(
        store.clone(),
        root.clone(),
        tokio_util::sync::CancellationToken::new(),
        std::time::Duration::from_secs(1),
    );
    let mut config = crate::DaemonConfig::new(root.clone()).providers;
    let factory = tamma_providers::drivers::ScriptedFactory::new();
    config.factory = factory.clone();
    config.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
    config.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    config.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let hub = Arc::new(
        tamma_providers::ProviderHub::open(
            config,
            tamma_providers::events::null_sink(),
            state.agent_pids.clone(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({"instance_id":"fixture","driver":"claude","account_home":"isolated","models":["opus"]}))
            .unwrap(),
    )
    .unwrap();
    hub.set_roles(
        serde_json::from_value(
            json!({"roles":[{"role":"orchestrator","entries":[{"instance_id":"fixture","model":"opus"}]}]}),
        )
        .unwrap(),
    )
    .unwrap();
    let mut threads_config = tamma_threads::ThreadsConfig::for_state_root(&root);
    threads_config.providers = Arc::new(tamma_threads::HubProviders::new(hub));
    threads_config.auto_drive = false;
    let threads =
        Arc::new(tamma_threads::Threads::open(threads_config, tamma_threads::null_sink()).unwrap());
    state.threads = Some(threads.clone());
    let state = Arc::new(state);
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store, cell);

    let thread_id = threads
        .call(
            "thread.create",
            "desktop",
            json!({"title":"Reported model"}),
        )
        .unwrap()["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    threads
        .call(
            "thread.send",
            "desktop",
            json!({"thread_id":thread_id, "text":"Check model"}),
        )
        .unwrap();
    factory.account("fixture").next_turn(
        serde_json::from_value(json!({
            "output": "Done",
            "model": "claude-sonnet-4-6",
            "usage": {"input_tokens": 12, "output_tokens": 34}
        }))
        .unwrap(),
    );
    threads.drive(&thread_id).unwrap();

    let reply = executor
        .execute(&RemoteCommand {
            device_id: "fixture-device".into(),
            device_label: "Fixture phone".into(),
            command_id: tamma_core::CommandId::generate().to_string(),
            method: "thread.read".into(),
            params: json!({"thread_id":thread_id}),
            origin: Origin::Held,
            generation: 1,
        })
        .unwrap();
    let attempt = &reply["attempts"][0];
    assert_eq!(attempt["model_id"], "claude-sonnet-4-6", "{reply}");
    assert_eq!(attempt["requested_model"], "opus", "{reply}");
    assert_eq!(reply["thread"]["model_id"], "claude-sonnet-4-6", "{reply}");
}
