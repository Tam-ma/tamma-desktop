//! A newly signed-in account joins every saved role ranking as its last fallback (on the
//! model the role already uses with that vendor, else its default), once: a role whose rules
//! exclude it is skipped, and an account the person took out of a role is never added back.
//! An upgrade backfills signed-in accounts that are in no role yet, once. Nothing else in a
//! saved ranking changes.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

type Events = Arc<Mutex<Vec<(String, Value)>>>;

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn open_with(dir: &std::path::Path, factory: Arc<ScriptedFactory>) -> (Arc<ProviderHub>, Events) {
    let events: Events = Arc::default();
    let seen = events.clone();
    let sink: EventSink = Arc::new(move |e| {
        seen.lock()
            .unwrap()
            .push((e.event_type.to_owned(), e.payload));
    });
    (open_with_sink(dir, factory, sink), events)
}

fn open_with_sink(
    dir: &std::path::Path,
    factory: Arc<ScriptedFactory>,
    sink: EventSink,
) -> Arc<ProviderHub> {
    Arc::new(try_open(dir, factory, sink).unwrap())
}

fn try_open(
    dir: &std::path::Path,
    factory: Arc<ScriptedFactory>,
    sink: EventSink,
) -> Result<ProviderHub, tamma_providers::HubError> {
    ProviderHub::open(
        HubConfig {
            secrets: None,
            providers_dir: dir.join("providers"),
            factory,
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

/// Drops a hub once the background work it started (catalog refreshes after registering) is
/// done, so nothing writes its state file afterwards.
fn settle(hub: Arc<ProviderHub>) {
    wait_for_background(&hub);
}

/// Waits until the background work a hub started (catalog refreshes after registering) is
/// done, so nothing writes its state file meanwhile.
fn wait_for_background(hub: &Arc<ProviderHub>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while Arc::strong_count(hub) > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(Arc::strong_count(hub), 1, "background work finished");
}

const ROLES: &[&str] = &[
    "orchestrator",
    "product_owner",
    "developer",
    "devops",
    "sre",
    "tester",
    "architect",
    "reviewer",
    "pentester",
    "tech_writer",
    "ux_designer",
    "researcher",
    "dba",
    "scrum_master",
    "support",
];

fn save_all(hub: &ProviderHub, entries: Value, rules: &[(&str, Value)]) {
    let roles: Vec<Value> = ROLES
        .iter()
        .map(|r| {
            let mut v = json!({"role": r, "entries": entries});
            if let Some((_, rule)) = rules.iter().find(|(name, _)| name == r) {
                v["rules"] = rule.clone();
            }
            v
        })
        .collect();
    hub.set_roles(spec(json!({ "roles": roles }))).unwrap();
}

/// `(account, model)` of a role's saved ranking.
fn ranking(view: &Value, role: &str) -> Vec<(String, String)> {
    view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == role)
        .unwrap()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["instance_id"].as_str().unwrap().to_owned(),
                e["model"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn pair(a: &str, m: &str) -> (String, String) {
    (a.to_owned(), m.to_owned())
}

#[test]
fn a_new_signed_in_account_is_appended_to_every_saved_role_on_the_vendors_model() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, events) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude", "claude", &["opus", "sonnet"]);
    add(&factory, &hub, "codex", "codex", &["gpt-6.2-sol"]);
    save_all(
        &hub,
        json!([{"instance_id": "claude", "model": "opus"}, {"instance_id": "codex", "model": "gpt-6.2-sol"}]),
        &[],
    );
    let revision = hub.roles(spec(json!({})))["revision"].clone();

    // A third account: a second Claude.
    add(&factory, &hub, "hamza", "claude", &["opus", "sonnet"]);
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [
                pair("claude", "opus"),
                pair("codex", "gpt-6.2-sol"),
                pair("hamza", "opus")
            ],
            "{role}: appended last, on the model the role uses with Claude"
        );
    }
    assert_ne!(
        view["revision"], revision,
        "the revision moved so the page refreshes"
    );
    let appended = view["appended"].as_array().unwrap();
    assert_eq!(appended.len(), 1, "{view}");
    assert_eq!(appended[0]["instance_id"], "hamza");
    assert_eq!(
        appended[0]["work_roles"].as_array().unwrap().len(),
        ROLES.len()
    );
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|(t, p)| t == "PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED"
                && p["accountId"] == "hamza")
    );

    // Offered once: reading again appends nothing more.
    let again = hub.roles(spec(json!({})));
    assert_eq!(again["revision"], view["revision"]);
    assert_eq!(ranking(&again, "developer").len(), 3);
}

#[test]
fn a_role_whose_rules_exclude_the_account_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, _) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude", "claude", &["opus"]);
    save_all(
        &hub,
        json!([{"instance_id": "claude", "model": "opus"}]),
        &[("reviewer", json!({"allow": [], "deny": ["openai"]}))],
    );
    add(&factory, &hub, "codex", "codex", &["gpt-6.2-sol"]);
    let view = hub.roles(spec(json!({})));
    assert_eq!(
        ranking(&view, "reviewer"),
        [pair("claude", "opus")],
        "{view}"
    );
    // No Codex entry yet in other roles: it joins on its default model.
    assert_eq!(
        ranking(&view, "developer"),
        [pair("claude", "opus"), pair("codex", "")]
    );
}

#[test]
fn an_account_the_person_took_out_of_a_role_is_never_added_back() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, _) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude", "claude", &["opus"]);
    save_all(
        &hub,
        json!([{"instance_id": "claude", "model": "opus"}]),
        &[],
    );
    add(&factory, &hub, "hamza", "claude", &["opus"]);
    assert_eq!(ranking(&hub.roles(spec(json!({}))), "developer").len(), 2);

    // The person takes it out of Developer.
    hub.set_roles(spec(json!({"roles": [
        {"role": "developer", "entries": [{"instance_id": "claude", "model": "opus"}]}
    ]})))
    .unwrap();
    // Signing in again, refreshing, reading: it stays out.
    hub.models_refresh("hamza").unwrap();
    let view = hub.roles(spec(json!({})));
    assert_eq!(ranking(&view, "developer"), [pair("claude", "opus")]);
    assert_eq!(ranking(&view, "tester").len(), 2, "other roles keep it");
}

#[test]
fn an_upgrade_backfills_a_never_offered_signed_in_account_once() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    {
        let (hub, _) = open_with(dir.path(), factory.clone());
        add(&factory, &hub, "claude", "claude", &["opus"]);
        add(&factory, &hub, "claude-msd", "claude", &["opus"]);
        add(&factory, &hub, "hamza", "claude", &["opus"]);
        save_all(
            &hub,
            json!([{"instance_id": "claude", "model": "opus"}, {"instance_id": "claude-msd", "model": "opus"}]),
            &[],
        );
        settle(hub);
    }
    // The state an older version saved: no record of what each role was offered.
    let path = dir.path().join("providers/state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let chains = state["chains"].as_object_mut().unwrap();
    chains.remove("role_offers");
    chains.remove("role_offers_seeded");
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    let (hub, _) = open_with(dir.path(), factory.clone());
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [
                pair("claude", "opus"),
                pair("claude-msd", "opus"),
                pair("hamza", "opus")
            ],
            "{role}: the third Claude is backfilled as the last fallback"
        );
    }
    assert_eq!(view["appended"][0]["instance_id"], "hamza");

    // Once only: taken out of a role, it is not backfilled again, even after a restart.
    hub.set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
        {"instance_id": "claude", "model": "opus"}, {"instance_id": "claude-msd", "model": "opus"}
    ]}]})))
    .unwrap();
    settle(hub);
    let (hub, _) = open_with(dir.path(), factory.clone());
    let view = hub.roles(spec(json!({})));
    assert_eq!(ranking(&view, "developer").len(), 2, "{view}");
    assert_eq!(ranking(&view, "tester").len(), 3);
}

#[test]
fn an_account_in_some_role_before_the_upgrade_is_not_spread_to_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    {
        let (hub, _) = open_with(dir.path(), factory.clone());
        add(&factory, &hub, "claude", "claude", &["opus"]);
        add(&factory, &hub, "codex", "codex", &["gpt-6.2-sol"]);
        save_all(
            &hub,
            json!([{"instance_id": "claude", "model": "opus"}]),
            &[],
        );
        hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
            {"instance_id": "codex", "model": "gpt-6.2-sol"}
        ]}]})))
        .unwrap();
        settle(hub);
    }
    let path = dir.path().join("providers/state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let chains = state["chains"].as_object_mut().unwrap();
    chains.remove("role_offers");
    chains.remove("role_offers_seeded");
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();

    let (hub, _) = open_with(dir.path(), factory.clone());
    let view = hub.roles(spec(json!({})));
    assert_eq!(
        ranking(&view, "developer"),
        [pair("claude", "opus")],
        "{view}"
    );
    assert_eq!(ranking(&view, "reviewer"), [pair("codex", "gpt-6.2-sol")]);
    assert!(view["appended"].as_array().is_none_or(|a| a.is_empty()));
}

#[test]
fn removing_an_account_drops_it_from_every_ranking() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, _) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude", "claude", &["opus"]);
    save_all(
        &hub,
        json!([{"instance_id": "claude", "model": "opus"}]),
        &[],
    );
    add(&factory, &hub, "hamza", "claude", &["opus"]);
    assert_eq!(
        ranking(&hub.roles(spec(json!({}))), "orchestrator").len(),
        2
    );

    hub.remove("hamza", None).unwrap();
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(ranking(&view, role), [pair("claude", "opus")], "{role}");
    }
    assert!(
        view["appended"].as_array().is_none_or(|a| a.is_empty()),
        "{view}"
    );
}

/// The reviewer never gets the developer's own account and model, however it is spelled: an
/// empty model is the account's default, and an alias is the model it names.
#[test]
fn the_reviewer_never_gets_the_developers_account_and_model() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, events) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "codex", "codex", &["gpt-6.2-astra"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "codex", "model": "gpt-6.2-astra"}
    ]}]})))
    .unwrap();

    // Claude arrives; its default is Opus, and the developer is saved on Opus by its full id.
    add(&factory, &hub, "claude", "claude", &["opus", "sonnet"]);
    hub.update(spec(
        json!({"instance_id": "claude", "default_model": "opus"}),
    ))
    .unwrap();
    hub.set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
        {"instance_id": "claude", "model": "claude-opus-5-5"}
    ]}]})))
    .unwrap();

    let view = hub.roles(spec(json!({})));
    // Claude on "" (its default, Opus) would be the developer itself: not appended.
    assert_eq!(
        ranking(&view, "reviewer"),
        [pair("codex", "gpt-6.2-astra")],
        "{view}"
    );
    assert!(!events
        .lock()
        .unwrap()
        .iter()
        .any(|(t, p)| t == "PROVIDER_FAILOVER.ROLES.ACCOUNT_APPENDED"
            && p["accountId"] == "claude"
            && p.to_string().contains("reviewer")));
}

/// Saving Roles while an account is not signed in yet does not count as leaving it out: once
/// it signs in, it is appended.
#[test]
fn an_account_not_signed_in_when_roles_were_saved_is_appended_once_it_signs_in() {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, _events) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    add(&factory, &hub, "claude-2", "claude", &["opus", "sonnet"]);
    factory
        .account("claude-2")
        .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    // The Roles page reads the view (checking sign-ins), then the person saves.
    let _ = hub.roles(spec(json!({})));
    save_all(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        &[],
    );
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(ranking(&view, role), [pair("claude-1", "opus")], "{role}");
    }

    factory
        .account("claude-2")
        .set_auth(AuthStatus::new(AuthState::Authenticated, "signed in"));
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [pair("claude-1", "opus"), pair("claude-2", "opus")],
            "{role}: {view}"
        );
    }
}

/// An account found signed in once and signed out since is not known to be signed in: saving
/// Roles then does not count it as left out, and it is appended once it signs in again.
#[test]
fn an_account_signed_out_since_its_last_check_is_not_counted_as_offered() {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let (hub, _events) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    add(&factory, &hub, "claude-2", "claude", &["opus", "sonnet"]);
    // Both found signed in.
    let _ = hub.roles(spec(json!({})));
    // claude-2 signs out outside Tamma (its credentials are unchanged); a check sees it.
    factory
        .account("claude-2")
        .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    hub.setup_check("claude-2").unwrap();
    save_all(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        &[],
    );

    factory
        .account("claude-2")
        .set_auth(AuthStatus::new(AuthState::Authenticated, "signed in"));
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [pair("claude-1", "opus"), pair("claude-2", "opus")],
            "{role}: {view}"
        );
    }
}

/// Rankings and their offers reach disk in one save: when the app is told a ranking changed,
/// the saved file already says which accounts that role was offered. (Saved apart, a reader in
/// between saw a ranked role with no offers and counted every known account as offered.)
#[test]
fn a_roles_save_records_its_offers_in_the_same_save_as_its_rankings() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("providers").join("state.json");
    let on_disk: Events = Arc::default();
    let seen = on_disk.clone();
    // `emit` runs under the hub lock, so the file read here is what a racing reader would see.
    let sink: EventSink = Arc::new(move |e| {
        if e.event_type.contains("CHAIN") {
            let saved: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
            seen.lock().unwrap().push((e.event_type.to_owned(), saved));
        }
    });
    let factory = ScriptedFactory::new();
    let hub = open_with_sink(dir.path(), factory.clone(), sink);
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let _ = hub.roles(spec(json!({})));
    on_disk.lock().unwrap().clear();
    save_all(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        &[],
    );
    let seen = on_disk.lock().unwrap();
    assert!(!seen.is_empty());
    for (event, saved) in seen.iter() {
        assert!(
            saved["chains"]["role_offers"]["developer"].is_array(),
            "{event}: offers missing from the file: {}",
            saved["chains"]
        );
    }
}

/// Opens a hub with `claude-1` ranked in every role and `claude-2` / `claude-3` signed in
/// but never offered (they were signed out when Roles was saved). The Roles page checks
/// `claude-1` first (it is ranked), then `claude-2`, then `claude-3`.
///
/// Registering an account starts a catalog refresh in the background that offers the account
/// once it is known to be signed in. It is waited for here: one still running when a test's
/// Roles page has found `claude-2` signed in would offer it then, before the test changes it.
fn two_unoffered_accounts(dir: &std::path::Path) -> (Arc<ProviderHub>, Arc<ScriptedFactory>) {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let factory = ScriptedFactory::new();
    let (hub, _events) = open_with(dir, factory.clone());
    for id in ["claude-1", "claude-2", "claude-3"] {
        add(&factory, &hub, id, "claude", &["opus"]);
    }
    wait_for_background(&hub);
    for id in ["claude-2", "claude-3"] {
        factory
            .account(id)
            .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
    }
    let _ = hub.roles(spec(json!({})));
    save_all(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        &[],
    );
    for id in ["claude-2", "claude-3"] {
        factory
            .account(id)
            .set_auth(AuthStatus::new(AuthState::Authenticated, "signed in"));
    }
    (hub, factory)
}

/// Runs `race` while the Roles page's check of `claude-3` is out: after its check of
/// `claude-2` found it signed in, before anything is offered. Returns the view it reads.
fn roles_racing(
    hub: &Arc<ProviderHub>,
    factory: &ScriptedFactory,
    race: impl FnOnce() + Send + 'static,
) -> Value {
    let raced = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ran = raced.clone();
    factory.account("claude-3").during_next_auth_check(move || {
        race();
        ran.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let view = hub.roles(spec(json!({})));
    assert!(raced.load(std::sync::atomic::Ordering::SeqCst), "raced");
    view
}

/// The Roles page checks sign-ins without the hub lock. An account found signed in that signs
/// out before the page's offer is written (another check saw it) is not offered on the stale
/// check: it is appended once it signs in again.
#[test]
fn an_account_that_signs_out_while_the_roles_page_checks_is_offered_when_it_signs_in_again() {
    use tamma_providers::setup::{AuthState, AuthStatus};
    let dir = tempfile::tempdir().unwrap();
    let (hub, factory) = two_unoffered_accounts(dir.path());
    let (racer, scripted) = (hub.clone(), factory.clone());
    let view = roles_racing(&hub, &factory, move || {
        scripted
            .account("claude-2")
            .set_auth(AuthStatus::new(AuthState::Required, "signed out"));
        racer.setup_check("claude-2").unwrap();
    });
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [pair("claude-1", "opus"), pair("claude-3", "opus")],
            "{role}: claude-2 signed out before the offer: {view}"
        );
    }

    factory
        .account("claude-2")
        .set_auth(AuthStatus::new(AuthState::Authenticated, "signed in"));
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [
                pair("claude-1", "opus"),
                pair("claude-3", "opus"),
                pair("claude-2", "opus")
            ],
            "{role}: {view}"
        );
    }
}

/// An account found signed in that is disabled before the Roles page's offer is written is
/// not offered: it is appended once it is enabled again.
#[test]
fn an_account_disabled_while_the_roles_page_checks_is_offered_when_enabled_again() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, factory) = two_unoffered_accounts(dir.path());
    let racer = hub.clone();
    let view = roles_racing(&hub, &factory, move || {
        racer
            .update(spec(json!({"instance_id": "claude-2", "enabled": false})))
            .unwrap();
    });
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [pair("claude-1", "opus"), pair("claude-3", "opus")],
            "{role}: claude-2 was disabled before the offer: {view}"
        );
    }

    hub.update(spec(json!({"instance_id": "claude-2", "enabled": true})))
        .unwrap();
    let view = hub.roles(spec(json!({})));
    for role in ROLES {
        assert_eq!(
            ranking(&view, role),
            [
                pair("claude-1", "opus"),
                pair("claude-3", "opus"),
                pair("claude-2", "opus")
            ],
            "{role}: {view}"
        );
    }
}

/// A Roles save that asks for no role, too many, an unknown one, or one role twice is refused
/// with the reason, and saves nothing: the revision and the saved file stay as they were.
#[test]
fn an_invalid_roles_save_is_refused_and_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("providers").join("state.json");
    let factory = ScriptedFactory::new();
    let (hub, _events) = open_with(dir.path(), factory.clone());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let entries = json!([{"instance_id": "claude-1", "model": "opus"}]);
    save_all(&hub, entries.clone(), &[]);
    wait_for_background(&hub);
    let ranked = |role: &str| json!({"role": role, "entries": entries});
    let sixteen: Vec<Value> = ROLES
        .iter()
        .chain(&["developer"])
        .map(|r| ranked(r))
        .collect();
    let cases = [
        (json!([]), "choose a ranking for 1-15 roles"),
        (Value::from(sixteen), "choose a ranking for 1-15 roles"),
        (
            json!([ranked("developer"), ranked("astronaut")]),
            "unknown role `astronaut`",
        ),
        // Older names are read when routing, but a ranking is saved under a canonical role.
        (
            json!([ranked("developer"), ranked("triager")]),
            "unknown role `triager`",
        ),
        (
            json!([ranked("developer"), ranked("lead")]),
            "unknown role `lead`",
        ),
        (
            json!([ranked("developer"), ranked("tester"), ranked("developer")]),
            "each role can be ranked once",
        ),
    ];
    for (roles, message) in cases {
        let revision = hub.roles(spec(json!({})))["revision"].clone();
        let saved = std::fs::read(&state).unwrap();
        let error = hub.set_roles(spec(json!({ "roles": roles }))).unwrap_err();
        assert_eq!(error.code, tamma_core::ErrorCode::InvalidParams, "{roles}");
        assert_eq!(error.message, message, "{roles}");
        assert!(
            std::fs::read(&state).unwrap() == saved,
            "{roles}: nothing was saved"
        );
        assert_eq!(
            hub.roles(spec(json!({})))["revision"],
            revision,
            "{roles}: the revision did not move"
        );
    }
}

/// D15-1 upgrade: rankings an older version saved under `triager`, `planner`, `security`,
/// `implementer` and the `lead` group's `researcher` come back as canonical rankings with
/// nothing dropped, and `triager` is gone from the saved state.
#[test]
fn opening_rankings_saved_under_older_role_names_moves_them_to_canonical_roles() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    {
        let (hub, _) = open_with(dir.path(), factory.clone());
        add(&factory, &hub, "claude", "claude", &["opus"]);
        add(&factory, &hub, "codex", "codex", &["gpt-5"]);
        settle(hub);
    }
    let path = dir.path().join("providers/state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let chain = |role: &str, ids: &[&str]| {
        json!({
            "id": format!("desktop-{role}"),
            "scope": {"role": role},
            "entries": ids.iter().map(|a| json!({
                "instance_id": a, "model": if *a == "claude" { "opus" } else { "gpt-5" }
            })).collect::<Vec<_>>(),
            "policy": {}
        })
    };
    let older = [
        ("implementer", vec!["codex", "claude"]),
        ("debugger", vec!["claude", "codex"]),
        ("planner", vec!["claude"]),
        ("security", vec!["codex"]),
        ("triager", vec!["claude", "codex"]),
        ("researcher", vec!["claude"]),
        ("orchestrator", vec!["claude"]),
    ];
    let chains = state["chains"].as_object_mut().unwrap();
    chains.insert(
        "chains".into(),
        older
            .iter()
            .map(|(role, ids)| (format!("desktop-{role}"), chain(role, ids)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
    );
    chains.insert("roles_set_up".into(), json!(true));
    chains.insert("role_offers_seeded".into(), json!(true));
    chains.insert(
        "role_offers".into(),
        json!({"chat": ["claude", "codex"], "developer": ["claude", "codex"], "lead": ["claude", "codex"], "architect": ["claude", "codex"], "reviewer": ["claude", "codex"]}),
    );
    chains.remove("roles_canonical");
    let older_state = serde_json::to_vec(&state).unwrap();
    std::fs::write(&path, &older_state).unwrap();

    let (hub, _) = open_with(dir.path(), factory.clone());
    let view = hub.roles(spec(json!({})));
    let order_of =
        |role: &str| -> Vec<String> { ranking(&view, role).into_iter().map(|(a, _)| a).collect() };
    assert_eq!(order_of("developer"), ["codex", "claude"]);
    assert_eq!(
        order_of("devops"),
        ["codex", "claude"],
        "shared the developer's"
    );
    assert_eq!(order_of("architect"), ["claude"]);
    assert_eq!(order_of("pentester"), ["codex"]);
    assert_eq!(order_of("product_owner"), ["claude", "codex"]);
    assert_eq!(order_of("researcher"), ["claude"]);
    assert_eq!(order_of("orchestrator"), ["claude"]);
    // The implementer's and the debugger's orders became the developer's: the app shows both
    // as they were saved until the person saves their roles.
    let merged = view["merged"].as_array().unwrap();
    assert_eq!(merged.len(), 1, "{view}");
    assert_eq!(merged[0]["role"], "developer");
    let froms: Vec<&str> = merged[0]["orders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["from"].as_str().unwrap())
        .collect();
    assert_eq!(froms, ["implementer", "debugger"]);
    assert_eq!(
        merged[0]["orders"][1]["entries"][0]["instance_id"],
        "claude"
    );
    // The state as the older version saved it is kept beside it, once, so that version can
    // be restored.
    let backup = dir.path().join("providers/state.pre-roles-canonical.json");
    assert_eq!(std::fs::read(&backup).unwrap(), older_state);
    assert!(view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["id"] != "triager" && r["id"] != "lead" && r["id"] != "chat"));
    settle(hub);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("triager"), "{saved}");
    // Every saved ranking names a canonical role; an older name stays only in the merged
    // orders the app shows.
    let saved: Value = serde_json::from_str(&saved).unwrap();
    for c in saved["chains"]["chains"].as_object().unwrap().values() {
        let role = c["scope"]["role"].as_str().unwrap();
        assert!(
            tamma_core::roles::CanonicalRole::parse(role).is_some(),
            "{role}"
        );
    }
    // Opening again neither moves anything nor replaces the older version's copy.
    let (hub, _) = open_with(dir.path(), factory.clone());
    assert_eq!(
        hub.roles(spec(json!({})))["merged"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    settle(hub);
    assert_eq!(std::fs::read(&backup).unwrap(), older_state);
}

/// The copy of an older version's state is kept before its rankings move, or the hub does not
/// open: when the copy cannot be written (here, something that is not a kept copy occupies
/// its name), opening fails naming it, and the older state is left exactly as it was (nothing
/// moved, nothing saved), so the next open tries again.
#[test]
fn a_hub_that_cannot_keep_the_older_states_copy_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    {
        let (hub, _) = open_with(dir.path(), factory.clone());
        add(&factory, &hub, "claude", "claude", &["opus"]);
        settle(hub);
    }
    let providers = dir.path().join("providers");
    let path = providers.join("state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let chains = state["chains"].as_object_mut().unwrap();
    chains.insert(
        "chains".into(),
        json!({"desktop-implementer": {
            "id": "desktop-implementer",
            "scope": {"role": "implementer"},
            "entries": [{"instance_id": "claude", "model": "opus"}],
            "policy": {}
        }}),
    );
    chains.remove("roles_canonical");
    let older = serde_json::to_vec(&state).unwrap();
    std::fs::write(&path, &older).unwrap();
    let backup = providers.join(tamma_providers::hub::PRE_CANONICAL_BACKUP);
    // A folder with something in it: no copy can be written over it.
    std::fs::create_dir_all(backup.join("in-the-way")).unwrap();

    let Err(err) = try_open(dir.path(), factory.clone(), Arc::new(|_| {})) else {
        panic!("opened without keeping the older state's copy");
    };
    assert!(
        err.message
            .contains(tamma_providers::hub::PRE_CANONICAL_BACKUP),
        "{}",
        err.message
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        older,
        "the older state changed"
    );

    // Out of the way: the copy is kept and the rankings move.
    std::fs::remove_dir_all(&backup).unwrap();
    let (hub, _) = open_with(dir.path(), factory.clone());
    settle(hub);
    assert_eq!(std::fs::read(&backup).unwrap(), older);
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("\"implementer\""), "{saved}");
}
