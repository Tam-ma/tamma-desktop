//! Dry-run findings on v0.1.10:
//! - default stage routing must follow the Chat account and the user's saved order, never the
//!   account id order;
//! - the Claude built-in catalog lists the full model ids next to the aliases, and role rules
//!   accept them;
//! - an "independent" reviewer is a different signed-in identity, not just a different folder;
//! - a missing independent reviewer is detectable before any turn is spent.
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
                    (
                        "CODEX_HOME".into(),
                        dir.join("codex-home").display().to_string(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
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

fn reason(e: &tamma_providers::HubError) -> Option<&str> {
    e.data.as_ref()?.get("reason")?.as_str()
}

fn planner_turn(hub: &ProviderHub, wf: &str) -> Value {
    hub.run_turn(spec(json!({
        "workflow_id": wf, "role": "planner", "task": "plan", "input": "plan it"
    })))
    .unwrap()
}

#[test]
fn stages_without_an_order_follow_the_chat_account_not_id_order() {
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
    let out = planner_turn(&hub, "wf-chat-default");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
}

#[test]
fn stages_without_an_order_follow_the_saved_order_of_other_roles() {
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
    let out = planner_turn(&hub, "wf-saved-order");
    assert_eq!(out["selected"]["instance_id"], "codex-1", "{out}");
}

#[test]
fn with_no_saved_order_the_main_coding_tools_come_before_id_order() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = open(dir.path());
    add(&hub, "antigravity-1", "antigravity");
    add(&hub, "claude-1", "claude");
    let out = planner_turn(&hub, "wf-no-order");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
    let effective = hub.effective_chain(spec(json!({"role": "planner"})));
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
    let refreshed = hub.models_refresh("claude-1").unwrap();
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
            "{id} missing: {models:?} ({refreshed})"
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

fn review(hub: &ProviderHub, wf: &str, author: &str) -> Result<Value, tamma_providers::HubError> {
    hub.run_turn(spec(json!({
        "workflow_id": wf, "role": "reviewer", "task": "review", "input": "review it",
        "review_authors": [author]
    })))
}

#[test]
fn two_folders_signed_in_to_the_same_account_are_not_independent() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&hub, "claude-a", "claude");
    add(&hub, "claude-b", "claude");
    signed_in_as(&factory, "claude-a", "same@example.invalid");
    signed_in_as(&factory, "claude-b", "same@example.invalid");
    // The sign-in check records the identity on each account.
    hub.setup_check("claude-a").unwrap();
    hub.setup_check("claude-b").unwrap();
    let err = review(&hub, "wf-same", "claude-a").unwrap_err();
    assert_eq!(reason(&err), Some("workflow.review.no_second_account"));
    assert!(!hub.independent_reviewer_available(None, Some("planner")));
    // The identity is stored as a hash, never as the raw email.
    let listed = hub.list(false).to_string();
    assert!(!listed.contains("same@example.invalid"), "{listed}");

    // A different signed-in identity in the second folder is independent.
    signed_in_as(&factory, "claude-b", "other@example.invalid");
    hub.setup_check("claude-b").unwrap();
    let ok = review(&hub, "wf-other", "claude-a").unwrap();
    assert_eq!(ok["selected"]["instance_id"], "claude-b", "{ok}");
    assert!(hub.independent_reviewer_available(None, Some("planner")));
}

#[test]
fn unknown_identity_falls_back_to_a_different_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = open(dir.path());
    add(&hub, "claude-a", "claude");
    add(&hub, "claude-b", "claude");
    let ok = review(&hub, "wf-unknown", "claude-a").unwrap();
    assert_eq!(ok["selected"]["instance_id"], "claude-b", "{ok}");
}

#[test]
fn a_single_account_is_known_to_have_no_reviewer_before_any_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&hub, "claude-1", "claude");
    assert!(!hub.independent_reviewer_available(None, Some("planner")));
    assert!(!hub.independent_reviewer_available(None, None));
    assert_eq!(factory.account("claude-1").counters().turns, 0);
    add(&hub, "codex-1", "codex");
    assert!(hub.independent_reviewer_available(None, Some("planner")));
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
    let planner = |project: &str, wf: &str| {
        hub.run_turn(spec(json!({
            "workflow_id": wf, "project_id": project, "role": "planner", "task": "plan",
            "input": "plan it"
        })))
        .unwrap()
    };
    assert_eq!(
        planner("shop", "wf-shop")["selected"]["instance_id"],
        "antigravity-1"
    );
    assert_eq!(
        planner("blog", "wf-blog")["selected"]["instance_id"],
        "codex-1"
    );
    // Blog's Chat account is signed out: the next choice must not be the shop's.
    factory
        .account("codex-1")
        .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    let out = planner("blog", "wf-blog-2");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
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
