//! Suggested rankings per kind of work (`provider.roles.get` → `suggested_by_role`): built
//! only from signed-in accounts and the models each one lists, best fit first by the shipped
//! rule table, the reviewer independent of the developer, and several accounts of one vendor
//! sharing the work. A suggestion never changes a saved ranking.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::setup::{AuthState, AuthStatus};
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
                secrets: None,
                providers_dir: dir.join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), dir.join("home").display().to_string()),
                    ("USERPROFILE".into(), dir.join("home").display().to_string()),
                ]),
                default_mcp_servers: Vec::new(),
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    (factory, hub)
}

fn add(factory: &ScriptedFactory, hub: &Arc<ProviderHub>, id: &str, driver: &str, models: &[&str]) {
    factory
        .account(id)
        .set_models(Ok(models.iter().map(|m| (*m).to_owned()).collect()));
    hub.register(spec(json!({
        "instance_id": id, "driver": driver, "account": id, "account_home": "isolated",
        "billing": "subscription", "models": models
    })))
    .unwrap();
    hub.models_refresh(id).unwrap();
}

fn view(hub: &ProviderHub) -> Value {
    hub.roles(spec(json!({})))
}

/// `(account, model)` of every entry suggested for `role`.
fn entries(view: &Value, role: &str) -> Vec<(String, String)> {
    view["suggested_by_role"][role]["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("{role}: {view}"))
        .iter()
        .map(|e| {
            (
                e["instance_id"].as_str().unwrap().to_owned(),
                e["model"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn first(view: &Value, role: &str) -> (String, String) {
    entries(view, role)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("{role} has a suggestion: {view}"))
}

/// The roles the shipped table suggests models for.
const ROLES: &[&str] = &[
    "orchestrator",
    "product_owner",
    "researcher",
    "developer",
    "devops",
    "tester",
    "architect",
    "reviewer",
    "pentester",
    "tech_writer",
    "ux_designer",
];

#[test]
fn with_only_claude_signed_in_every_suggestion_is_claude() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude",
        "claude",
        &["opus", "sonnet", "fable", "haiku"],
    );
    let v = view(&hub);
    for role in ROLES {
        let all = entries(&v, role);
        assert!(!all.is_empty(), "{role}: {v}");
        assert!(all.iter().all(|(a, _)| a == "claude"), "{role}: {v}");
        assert_eq!(
            v["suggested_by_role"][role]["specific"], true,
            "{role}: {v}"
        );
    }
    assert_eq!(first(&v, "developer"), ("claude".into(), "opus".into()));
    assert_eq!(v["suggested_by_role"]["developer"]["label"], "Opus 5.5");
    assert_eq!(
        v["suggested_by_role"]["developer"]["reason"],
        "Close behind Fable 5.2 at half the price"
    );
    assert_eq!(first(&v, "architect"), ("claude".into(), "fable".into()));
    assert_eq!(first(&v, "tester"), ("claude".into(), "sonnet".into()));
    // The reviewer is never the developer's account and model: another model of the account.
    assert_eq!(first(&v, "reviewer"), ("claude".into(), "fable".into()));
    assert!(!entries(&v, "reviewer").contains(&("claude".into(), "opus".into())));
    // Every listed model follows as a fallback, once.
    let dev = entries(&v, "developer");
    assert_eq!(dev.len(), 4, "{dev:?}");
    // Nothing is saved by suggesting.
    assert_eq!(v["needs_ranking"], true);
}

#[test]
fn with_claude_and_codex_the_reviewer_is_astra_while_the_developer_is_opus() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude",
        "claude",
        &["opus", "sonnet", "fable"],
    );
    add(
        &factory,
        &hub,
        "codex",
        "codex",
        &["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra"],
    );
    let v = view(&hub);
    assert_eq!(first(&v, "developer"), ("claude".into(), "opus".into()));
    assert_eq!(
        first(&v, "reviewer"),
        ("codex".into(), "gpt-6.2-astra".into())
    );
    assert_eq!(v["suggested_by_role"]["reviewer"]["label"], "gpt-6.2-astra");
    // Architect: Fable first, then astra (vendor preference), then Opus.
    let architect = entries(&v, "architect");
    assert_eq!(
        &architect[..3],
        &[
            ("claude".into(), "fable".into()),
            ("codex".into(), "gpt-6.2-astra".into()),
            ("claude".into(), "opus".into()),
        ]
    );
    // Writer: cheapest good fit first (terra $5 out before Sonnet $10 out).
    assert_eq!(
        first(&v, "tech_writer"),
        ("codex".into(), "gpt-6.1-terra".into())
    );
}

#[test]
fn a_provider_with_no_sign_in_never_appears() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&factory, &hub, "claude", "claude", &["opus", "sonnet"]);
    add(
        &factory,
        &hub,
        "codex",
        "codex",
        &["gpt-6.2-sol", "gpt-6.2-astra"],
    );
    factory
        .account("codex")
        .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    let v = view(&hub);
    for role in ROLES {
        assert!(
            entries(&v, role).iter().all(|(a, _)| a != "codex"),
            "{role}: {v}"
        );
    }
    assert!(v["suggested"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["instance_id"] != "codex"));
}

#[test]
fn a_model_the_account_does_not_list_is_never_suggested() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    // This account lists Sonnet only: Opus (the developer's first choice) is not suggested.
    add(&factory, &hub, "claude", "claude", &["sonnet"]);
    let v = view(&hub);
    for role in ROLES {
        for (account, model) in entries(&v, role) {
            assert_eq!(account, "claude");
            assert!(model == "sonnet" || model.is_empty(), "{role}: {model}");
        }
    }
    assert_eq!(first(&v, "tester"), ("claude".into(), "sonnet".into()));
    // Nothing in the developer's families is listed: the signed-in order, said so.
    assert_eq!(
        v["suggested_by_role"]["developer"]["specific"], false,
        "{v}"
    );
    assert_eq!(v["suggested_by_role"]["developer"]["reason"], Value::Null);
    assert_eq!(
        entries(&v, "developer"),
        [("claude".to_owned(), String::new())]
    );
}

#[test]
fn two_claude_accounts_put_the_developer_and_the_chat_on_different_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&factory, &hub, "claude", "claude", &["opus", "sonnet"]);
    add(&factory, &hub, "claude-msd", "claude", &["opus", "sonnet"]);
    let v = view(&hub);
    let (chat, _) = first(&v, "orchestrator");
    let (developer, model) = first(&v, "developer");
    assert_eq!(model, "opus");
    assert_ne!(chat, developer, "{v}");
    // Each role's fallbacks list the vendor's other account, on the same model first.
    let dev = entries(&v, "developer");
    let other = if developer == "claude" {
        "claude-msd"
    } else {
        "claude"
    };
    assert_eq!(dev[1], (other.to_owned(), "opus".to_owned()), "{dev:?}");
    // The roles are spread over both accounts.
    let used: std::collections::BTreeSet<String> = ROLES.iter().map(|r| first(&v, r).0).collect();
    assert_eq!(used.len(), 2, "{v}");
}

#[test]
fn a_saved_ranking_is_never_changed_by_a_suggestion() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&factory, &hub, "claude", "claude", &["opus", "sonnet"]);
    add(&factory, &hub, "codex", "codex", &["gpt-6.2-sol"]);
    let saved = json!([{"instance_id": "codex", "model": "gpt-6.2-sol"}]);
    // As on the Roles page: the view first (it checks who is signed in), then the save.
    let _ = view(&hub);
    hub.set_roles(spec(
        json!({"roles": [{"role": "developer", "entries": saved}]}),
    ))
    .unwrap();
    let v = view(&hub);
    let developer = v["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "developer")
        .unwrap();
    assert_eq!(developer["entries"], saved, "{v}");
    assert_eq!(developer["saved"], true);
    // The suggestion is still shown beside it, and differs.
    assert_eq!(first(&v, "developer"), ("claude".into(), "opus".into()));
    // Reading the view twice changes nothing.
    assert_eq!(view(&hub)["revision"], v["revision"]);
}

#[test]
fn each_account_carries_its_models_prices_from_the_price_table_never_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude",
        "claude",
        &["opus", "claude-fable-5-2", "my-own-model"],
    );
    let list = hub.list(false);
    let accounts = list["accounts"].as_array().or(list.as_array()).unwrap();
    let claude = accounts
        .iter()
        .find(|a| a["instance_id"] == "claude")
        .unwrap();
    let prices = &claude["model_prices"];
    // The alias resolves exactly as a turn's cost does.
    assert_eq!(
        prices["opus"],
        json!({"model": "claude-opus-5-5", "input": 4.0, "output": 20.0})
    );
    assert_eq!(prices["claude-fable-5-2"]["output"], 40.0);
    // No price: absent.
    assert!(prices.get("my-own-model").is_none(), "{prices}");
}

fn add_with_default(
    factory: &ScriptedFactory,
    hub: &Arc<ProviderHub>,
    id: &str,
    driver: &str,
    models: &[&str],
    default: &str,
) {
    factory
        .account(id)
        .set_models(Ok(models.iter().map(|m| (*m).to_owned()).collect()));
    hub.register(spec(json!({
        "instance_id": id, "driver": driver, "account": id, "account_home": "isolated",
        "billing": "subscription", "models": models
    })))
    .unwrap();
    hub.models_refresh(id).unwrap();
    hub.update(spec(json!({"instance_id": id, "default_model": default})))
        .unwrap();
}

/// Nothing fits the developer, so it falls back to the first signed-in account on its
/// default model; the reviewer is still checked against that developer.
#[test]
fn the_reviewer_differs_from_a_developer_that_fell_back_to_the_signed_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add_with_default(
        &factory,
        &hub,
        "claude",
        "claude",
        &["fable", "sonnet"],
        "fable",
    );
    add(&factory, &hub, "codex", "codex", &["gpt-6.2-astra"]);
    let v = view(&hub);
    assert_eq!(
        v["suggested_by_role"]["developer"]["specific"], false,
        "{v}"
    );
    assert_eq!(first(&v, "developer"), ("claude".into(), String::new()));
    assert_eq!(
        first(&v, "reviewer"),
        ("codex".into(), "gpt-6.2-astra".into()),
        "{v}"
    );
    // The developer's own account and model (Claude on its default, Fable) never reviews.
    assert!(!entries(&v, "reviewer").contains(&("claude".into(), "fable".into())));
}

/// A saved developer ranking is the developer the reviewer is suggested against.
#[test]
fn the_reviewer_suggestion_avoids_the_saved_developer() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = open(dir.path());
    add(&factory, &hub, "claude", "claude", &["opus", "fable"]);
    add(
        &factory,
        &hub,
        "codex",
        "codex",
        &["gpt-6.2-astra", "gpt-6.2-sol"],
    );
    let before = view(&hub);
    assert_eq!(
        first(&before, "reviewer"),
        ("codex".into(), "gpt-6.2-astra".into())
    );
    hub.set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
        {"instance_id": "codex", "model": "gpt-6.2-astra"}
    ]}]})))
    .unwrap();
    let v = view(&hub);
    let reviewer = entries(&v, "reviewer");
    assert!(
        !reviewer.contains(&("codex".into(), "gpt-6.2-astra".into())),
        "{reviewer:?}"
    );
    // Another vendor than the saved developer first.
    assert_eq!(reviewer[0].0, "claude", "{reviewer:?}");
}
