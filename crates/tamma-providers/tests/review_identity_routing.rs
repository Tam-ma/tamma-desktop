//! Dry-run findings on v0.1.10:
//! - a stage with no saved order is never routed for the person (it asks: `ROLES.NEEDS_RANKING`);
//!   the order it suggests follows the Chat account and the user's saved order, never the
//!   account id order;
//! - the Claude built-in catalog lists the full model ids next to the aliases, and role rules
//!   accept them;
//! - the signed-in identity is stored only as a salted hash.
//!
//! Who reviews whom is covered in `roles_routing.rs` (a review never blocks).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn open(dir: &std::path::Path) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), dir.join("home").display().to_string()),
                    ("USERPROFILE".into(), dir.join("home").display().to_string()),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    (factory, hub)
}

fn add(hub: &Arc<ProviderHub>, id: &str, driver: &str) {
    hub.register(spec(json!({
        "instance_id": id, "driver": driver, "account": id, "account_home": "isolated",
        "billing": "subscription", "models": ["m"]
    })))
    .unwrap();
}

fn planner_turn(hub: &ProviderHub, wf: &str) -> Value {
    hub.run_turn(spec(json!({
        "workflow_id": wf, "role": "planner", "task": "plan", "input": "plan it"
    })))
    .unwrap()
}

/// A planner turn with no saved ranking is refused: Tamma asks instead of choosing.
fn refused(hub: &ProviderHub, wf: &str, project: Option<&str>) {
    let err = hub
        .run_turn(spec(json!({
            "workflow_id": wf, "project_id": project, "role": "planner", "task": "plan",
            "input": "plan it"
        })))
        .expect_err("no ranking: never routed for the person");
    let data = err.data.unwrap();
    assert_eq!(
        data["code"],
        tamma_providers::roles::NEEDS_RANKING,
        "{data}"
    );
    assert_eq!(data["roles"], json!(["architect"]), "{data}");
    assert_eq!(data["project_id"], json!(project), "{data}");
}

/// The order the Roles page and the first-run question suggest.
fn suggested(hub: &ProviderHub, project: Option<&str>) -> Vec<String> {
    hub.roles(spec(json!({"project_id": project})))["suggested"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["instance_id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn stages_without_an_order_ask_and_suggest_the_chat_account_not_id_order() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = open(dir.path());
    // "antigravity-1" sorts before "claude-1"; the user picked Claude for Chat.
    add(&hub, "antigravity-1", "antigravity");
    add(&hub, "claude-1", "claude");
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "claude-1", "model": ""}]
    }})))
    .unwrap();
    refused(&hub, "wf-chat-default", None);
    assert_eq!(suggested(&hub, None)[0], "claude-1");
}

#[test]
fn stages_without_an_order_suggest_the_saved_order_of_other_roles() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = open(dir.path());
    add(&hub, "antigravity-1", "antigravity");
    add(&hub, "codex-1", "codex");
    // No Chat order, but the user ordered another role: Codex first.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-researcher", "scope": {"role": "researcher"},
        "entries": [{"instance_id": "codex-1", "model": ""}, {"instance_id": "antigravity-1", "model": ""}]
    }})))
    .unwrap();
    refused(&hub, "wf-saved-order", None);
    assert_eq!(suggested(&hub, None), ["codex-1", "antigravity-1"]);
}

#[test]
fn with_no_saved_order_the_main_coding_tools_are_suggested_before_id_order() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = open(dir.path());
    add(&hub, "antigravity-1", "antigravity");
    add(&hub, "claude-1", "claude");
    refused(&hub, "wf-no-order", None);
    assert_eq!(suggested(&hub, None), ["claude-1", "antigravity-1"]);
    // The effective-order view shows the same suggestion, marked automatic.
    let effective = hub.effective_chain(spec(json!({"role": "planner"})));
    assert_eq!(effective["automatic"], true);
    let order: Vec<&str> = effective["chain"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["instance_id"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["claude-1", "antigravity-1"]);
}

#[test]
fn claude_builtin_catalog_lists_full_model_ids_next_to_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = open(dir.path());
    add(&hub, "claude-1", "claude");
    assert!(
        hub.models_refresh("claude-1").is_ok(),
        "the model catalog refresh failed"
    );
    let models: Vec<String> = hub.list(false)["accounts"][0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap().to_owned())
        .collect();
    for id in [
        "sonnet",
        "opus",
        "haiku",
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ] {
        assert!(
            models.iter().any(|m| m == id),
            "expected model {id} missing"
        );
    }
    // A role rule naming a full id (`claude/claude-fable-5-2`) admits that model.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-planner", "scope": {"role": "planner"},
        "entries": [{"instance_id": "claude-1", "model": "claude-fable-5-2"}],
        "policy": {"role_models": {"allow": ["claude/claude-fable-5-2"], "deny": []}}
    }})))
    .unwrap();
    let out = planner_turn(&hub, "wf-fable");
    assert_eq!(out["selected"]["model"], "claude-fable-5-2", "{out}");
    // …and a deny rule on the full id excludes it.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-planner", "scope": {"role": "planner"},
        "entries": [{"instance_id": "claude-1", "model": "claude-fable-5-2"}],
        "policy": {"role_models": {"allow": [], "deny": ["claude/claude-fable-5-2"]}}
    }})))
    .unwrap();
    let denied = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-fable-denied", "role": "planner", "task": "plan", "input": "x"
        })))
        .unwrap();
    assert_eq!(denied["status"], "suspended", "{denied}");
    assert_eq!(
        denied["decisions"][0]["exclusions"][0]["reason"], "role_denied",
        "{denied}"
    );
}

fn signed_in_as(factory: &ScriptedFactory, id: &str, identity: &str) {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let mut status = AuthStatus::new(AuthState::Authenticated, "signed in");
    status.identity = tamma_providers::setup::identity_key(Some(identity), None);
    factory.account(id).set_auth(status);
}

#[test]
fn status_output_identity_ignores_the_organization_and_prefers_the_user_id() {
    use tamma_providers::setup::interpret_status;
    let status = |json: &str| interpret_status(true, false, json, "").identity;
    let a = status(r#"{"loggedIn":true,"email":"Dev@Example.invalid","orgId":"org-1"}"#);
    let b = status(r#"{"loggedIn":true,"email":"dev@example.invalid ","orgId":"org-1"}"#);
    // The same person in another organization is the same reviewer.
    let c = status(r#"{"loggedIn":true,"email":"dev@example.invalid","orgId":"org-2"}"#);
    assert!(a.is_some());
    assert_eq!(a, b);
    assert_eq!(a, c);
    // A user id wins over the email.
    let u1 = status(r#"{"loggedIn":true,"email":"a@example.invalid","accountUuid":"u-1"}"#);
    let u2 = status(r#"{"loggedIn":true,"email":"b@example.invalid","accountUuid":"u-1"}"#);
    assert_eq!(u1, u2);
    assert_ne!(u1, a);
    // Never printable.
    assert!(!format!("{a:?}").contains('@'), "{a:?}");
    assert_eq!(status(r#"{"loggedIn":true}"#), None);
}

#[test]
fn stored_identity_is_salted_per_install_and_survives_an_unknown_check() {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let stored = |dir: &std::path::Path| -> String {
        let state: Value =
            serde_json::from_slice(&std::fs::read(dir.join("providers/state.json")).unwrap())
                .unwrap();
        state
            .pointer("/registry/instances/claude-a/auth_identity/hash")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("no stored identity: {state}"))
    };
    let mut hashes = Vec::new();
    for _ in 0..2 {
        let dir = tempfile::tempdir().unwrap();
        let (factory, hub) = open(dir.path());
        add(&hub, "claude-a", "claude");
        signed_in_as(&factory, "claude-a", "same@example.invalid");
        hub.setup_check("claude-a").unwrap();
        let hash = stored(dir.path());
        assert!(!hash.contains('@'));
        // An inconclusive check keeps the last known identity.
        factory
            .account("claude-a")
            .set_auth(AuthStatus::new(AuthState::Unknown, "timed out"));
        hub.setup_check("claude-a").unwrap();
        assert_eq!(stored(dir.path()), hash);
        // Reopening the same install keeps the same salt.
        drop(hub);
        let (factory, hub) = open(dir.path());
        signed_in_as(&factory, "claude-a", "same@example.invalid");
        hub.setup_check("claude-a").unwrap();
        assert_eq!(stored(dir.path()), hash);
        hashes.push(hash);
    }
    assert_ne!(hashes[0], hashes[1], "each install has its own salt");
}

#[test]
fn another_projects_chat_account_never_leaks_into_this_projects_order() {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&hub, "antigravity-1", "antigravity");
    add(&hub, "claude-1", "claude");
    add(&hub, "codex-1", "codex");
    for (project, account) in [("shop", "antigravity-1"), ("blog", "codex-1")] {
        hub.set_chain(spec(json!({"chain": {
            "id": format!("desktop-orchestrator@{project}"),
            "scope": {"role": "orchestrator", "project": project},
            "entries": [{"instance_id": account, "model": ""}]
        }})))
        .unwrap();
    }
    refused(&hub, "wf-shop", Some("shop"));
    assert_eq!(suggested(&hub, Some("shop"))[0], "antigravity-1");
    assert_eq!(suggested(&hub, Some("blog"))[0], "codex-1");
    // Blog's Chat account is signed out: the next choice must not be the shop's.
    factory
        .account("codex-1")
        .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    assert_eq!(suggested(&hub, Some("blog")), ["claude-1", "antigravity-1"]);
    let order: Vec<String> = hub
        .effective_chain(spec(json!({"role": "planner", "project_id": "blog"})))["chain"]
        ["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["instance_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(order, ["claude-1", "antigravity-1"]);
}
