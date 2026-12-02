//! `HubChat` runs one chat reply on the model the message box pinned, and opens the reply with
//! the hub's sentence when that account could not answer and another one did.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::json;
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::hub::ModelPin;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};
use tamma_workflows::ports::{ChatModel, ChatRequest, HubChat};

fn spec<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn chat() -> (Arc<ScriptedFactory>, HubChat) {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["first", "second"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": id, "account_home": "isolated",
            "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    }
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "m"}, {"instance_id": "second", "model": "m"}]
    }})))
    .unwrap();
    let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
        |_| {},
    )));
    (factory, HubChat::new(hub, turns))
}

fn request(pin: Option<ModelPin>) -> ChatRequest {
    ChatRequest {
        approval_policy: Default::default(),
        cwd: None,
        message_id: "m-1".into(),
        project_id: "shop".into(),
        prompt: "hello".into(),
        text: "hello".into(),
        allowed_tools: None,
        workflow_id: None,
        run_id: None,
        model: pin,
        options: None,
    }
}

#[test]
fn a_pinned_reply_runs_on_its_model_and_keeps_the_next_turn_on_the_order() {
    let (factory, chat) = chat();
    let reply = chat
        .reply(&request(Some(ModelPin {
            instance_id: "second".into(),
            model: "m".into(),
        })))
        .unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
    assert!(reply.text.starts_with("[second:m]"), "{}", reply.text);
    let reply = chat.reply(&request(None)).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("first"));
    assert_eq!(factory.account("first").counters().turns, 1);
    assert_eq!(factory.account("second").counters().turns, 1);
}

#[test]
fn a_reply_that_fell_back_opens_with_the_reason() {
    let (factory, chat) = chat();
    factory
        .account("second")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    let reply = chat
        .reply(&request(Some(ModelPin {
            instance_id: "second".into(),
            model: "m".into(),
        })))
        .unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("first"));
    assert_eq!(
        reply.text,
        "Your chosen account Tool (second) is out of quota; used Tool (first) m instead.\n\n[first:m] done: hello"
    );
}

#[test]
fn a_fallback_reply_names_the_options_it_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["first", "second"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": id, "account_home": "isolated",
            "display_name": "Tool", "models": ["sonnet", "opus"],
        })))
        .unwrap();
    }
    // Opus has Fast mode; the Sonnet account it falls back to has not.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "sonnet"}, {"instance_id": "second", "model": "opus"}]
    }})))
    .unwrap();
    let chat = HubChat::new(
        hub,
        Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
            |_| {},
        ))),
    );
    factory
        .account("second")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    let mut req = request(Some(ModelPin {
        instance_id: "second".into(),
        model: "opus".into(),
    }));
    req.options = Some(tamma_providers::driver::TurnOptions {
        reasoning_effort: None,
        fast_mode: Some(false),
    });
    let reply = chat.reply(&req).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("first"));
    assert_eq!(
        reply.text,
        "Your chosen account Tool (second) is out of quota; used Tool (first) sonnet instead; Fast mode isn't available there.\n\n[first:sonnet] done: hello"
    );
}
