//! Roles: workflows name a kind of work, and each role resolves through its ranked accounts
//! and models, falling back down the list. Reviews pick the most independent reviewer that is
//! available — a different provider, else a different model, else the same model in a fresh
//! session — and never block for want of a second provider.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

type Events = Arc<Mutex<Vec<(String, Value)>>>;

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn open(dir: &std::path::Path) -> (Arc<ScriptedFactory>, Arc<ProviderHub>, Events) {
    let factory = ScriptedFactory::new();
    let events: Events = Arc::default();
    let seen = events.clone();
    let sink: EventSink = Arc::new(move |e| {
        seen.lock()
            .unwrap()
            .push((e.event_type.to_owned(), e.payload));
    });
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
    (factory, hub, events)
}

fn add(factory: &ScriptedFactory, hub: &Arc<ProviderHub>, id: &str, driver: &str, models: &[&str]) {
    // The tool reports exactly these models (no built-in list is merged in).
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

fn of_type(events: &Events, ty: &str) -> Vec<Value> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == ty)
        .map(|(_, p)| p.clone())
        .collect()
}

/// A real folder to name as a work turn's own: a turn that names none is advisory and never
/// resumes its session. The scripted driver never writes in it.
fn project_folder() -> std::path::PathBuf {
    tamma_core::paths::canonicalize(std::env::temp_dir()).unwrap()
}

/// `v` as a turn in [`project_folder`]. The folder is set on the spec, not sent: only the
/// owning subsystem names a turn's folder, never an IPC caller (`TurnSpec::cwd` is not read).
fn in_folder(v: Value) -> tamma_providers::hub::TurnSpec {
    let mut s: tamma_providers::hub::TurnSpec = spec(v);
    s.cwd = Some(project_folder());
    s
}

fn turn(hub: &ProviderHub, wf: &str, role: &str) -> Value {
    hub.run_turn(in_folder(json!({
        "workflow_id": wf, "run_id": wf, "role": role, "task": "work", "input": "do it"
    })))
    .unwrap()
}

fn review(hub: &ProviderHub, wf: &str, author: &str, model: &str) -> Value {
    hub.run_turn(in_folder(json!({
        "workflow_id": wf, "run_id": wf, "role": "reviewer", "task": "review",
        "input": "review it", "review_authors": [author], "review_author_models": [model]
    })))
    .expect("a review never fails for want of a second provider")
}

fn developer_ranking(hub: &ProviderHub, entries: Value) {
    hub.set_roles(spec(
        json!({"roles": [{"role": "developer", "entries": entries}]}),
    ))
    .unwrap();
}

#[test]
fn a_role_resolves_its_first_entry_then_falls_back_down_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    developer_ranking(
        &hub,
        json!([{"instance_id": "codex-1", "model": "gpt-5"}, {"instance_id": "claude-1", "model": "opus"}]),
    );

    // Every routing role of the work role follows the same ranking.
    for role in ["implementer", "debugger"] {
        let out = turn(&hub, &format!("wf-{role}"), role);
        assert_eq!(out["selected"]["instance_id"], "codex-1", "{out}");
    }

    // The first entry runs out of quota: the next one in the list takes the turn.
    factory
        .account("codex-1")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(4_102_444_800_000),
        ));
    let out = turn(&hub, "wf-fallback", "implementer");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
    assert_eq!(out["selected"]["model"], "opus");

    // Run history: role → account and models by kind, with its place in the ranking.
    let history: Vec<Value> = of_type(&events, "PROVIDER_RUN.ROLE.RESOLVED")
        .into_iter()
        .filter(|e| e["runId"] == "wf-fallback")
        .collect();
    assert_eq!(history.len(), 1, "{history:?}");
    let h = &history[0];
    assert_eq!(h["role"], "developer");
    assert!(h.get("workRole").is_none(), "{h}");
    assert!(h.get("routingRole").is_none(), "{h}");
    assert_eq!(h["accountId"], "claude-1");
    assert_eq!(h["provider"], "claude");
    assert_eq!(h["requestedModel"], "opus");
    assert_eq!(h["resolvedModel"], "opus");
    // The scripted tool reported no model: the model that ran is unknown.
    assert!(h["actualModel"].is_null(), "{h}");
    assert!(h.get("model").is_none(), "{h}");
    assert_eq!(h["rankPosition"], 1);
    assert_eq!(h["fellBack"], true);
    assert!(h["reviewer_independence"].is_null());
}

#[test]
fn saving_a_role_keeps_the_switching_policy_and_rules_already_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "haiku"]);
    // An older per-task order with an allow rule and a custom threshold.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-implementer", "scope": {"role": "implementer"},
        "entries": [{"instance_id": "claude-1", "model": "haiku"}],
        "policy": {"preemptive_threshold_pct": 80.0, "role_models": {"allow": ["claude"], "deny": []}}
    }})))
    .unwrap();
    let before = hub.roles(spec(json!({})));
    let developer = before["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "developer")
        .unwrap()
        .clone();
    // An order saved under an older name (`implementer`) is the developer's ranking.
    assert_eq!(developer["saved"], true);
    assert_eq!(developer["entries"][0]["model"], "haiku");
    assert_eq!(developer["rules"]["allow"], json!(["claude"]));

    developer_ranking(&hub, json!([{"instance_id": "claude-1", "model": "opus"}]));
    let chain = hub.effective_chain(spec(json!({"role": "implementer"})));
    assert_eq!(chain["chain"]["entries"][0]["model"], "opus");
    assert_eq!(chain["chain"]["policy"]["preemptive_threshold_pct"], 80.0);
    assert_eq!(
        chain["chain"]["policy"]["role_models"]["allow"],
        json!(["claude"])
    );
    let after = hub.roles(spec(json!({})));
    let developer = after["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "developer")
        .unwrap()
        .clone();
    assert_eq!(developer["entries"][0]["model"], "opus");
    assert_eq!(developer["saved"], true);
}

#[test]
fn with_no_ranking_the_roles_view_asks_for_one_and_suggests_the_chat_account_first() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let view = hub.roles(spec(json!({})));
    assert_eq!(view["needs_ranking"], true, "{view}");
    assert!(view["roles"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["saved"] == false));
    assert_eq!(
        view["roles"][0]["id"], "orchestrator",
        "the orchestrator comes first"
    );
    // #119 default: the main coding tools in a fixed order, never one account only.
    let suggested: Vec<&str> = view["suggested"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["instance_id"].as_str().unwrap())
        .collect();
    assert_eq!(suggested, ["claude-1", "codex-1"]);

    // With a Chat account chosen, it leads the suggestion.
    hub.set_roles(spec(json!({"roles": [
        {"role": "orchestrator", "entries": [{"instance_id": "codex-1", "model": ""}]}
    ]})))
    .unwrap();
    let view = hub.roles(spec(json!({})));
    assert_eq!(view["suggested"][0]["instance_id"], "codex-1", "{view}");
    assert_eq!(view["needs_ranking"], true, "other roles still have none");

    let all: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL[1..]
        .iter()
        .map(|r| json!({"role": r.as_str(), "entries": view["suggested"]}))
        .collect();
    hub.set_roles(spec(json!({"roles": all}))).unwrap();
    assert_eq!(hub.roles(spec(json!({})))["needs_ranking"], false);
}

#[test]
fn unknown_roles_and_stale_revisions_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let entry = json!([{"instance_id": "claude-1", "model": "opus"}]);
    assert!(hub
        .set_roles(spec(
            json!({"roles": [{"role": "pilot", "entries": entry}]})
        ))
        .is_err());
    assert!(hub
        .set_roles(spec(json!({"roles": [{"role": "tester", "entries": []}]})))
        .is_err());
    assert!(hub
        .set_roles(spec(
            json!({"roles": [{"role": "tester", "entries": entry}], "expected_revision": 9}),
        ))
        .is_err());
}

#[test]
fn several_providers_review_across_providers() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "haiku"]);
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "haiku"}, {"instance_id": "codex-1", "model": "gpt-5"}
    ]}]})))
    .unwrap();
    let out = review(&hub, "wf-cross", "claude-1", "opus");
    assert_eq!(out["selected"]["instance_id"], "codex-1", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_provider");
    let recorded = of_type(&events, "PROVIDER_RUN.ROLE.RESOLVED");
    let last = recorded.last().unwrap();
    assert_eq!(last["reviewer_independence"], "cross_provider");
    assert_eq!(last["role"], "reviewer");
    assert!(last.get("workRole").is_none(), "{last}");
    let done = of_type(&events, "PROVIDER_RUN.FINISH.SUCCEEDED");
    assert_eq!(
        done.last().unwrap()["reviewer_independence"],
        "cross_provider"
    );
}

#[test]
fn one_provider_with_several_models_reviews_with_another_model() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude-1",
        "claude",
        &["opus", "haiku", "sonnet"],
    );
    // The ranking only names the author's own model: another model is still found, one Tamma
    // suggests (Sonnet) before one it does not (Haiku), whatever the account lists first.
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "opus"}
    ]}]})))
    .unwrap();
    let out = review(&hub, "wf-model", "claude-1", "opus");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
    assert_eq!(out["selected"]["model"], "sonnet", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_model");
    assert_eq!(out["reviewer_model_listed"], true);
    let last = of_type(&events, "PROVIDER_RUN.ROLE.RESOLVED")
        .pop()
        .unwrap();
    assert_eq!(last["reviewer_independence"], "cross_model");
    assert_eq!(last["resolvedModel"], "sonnet");
    assert_eq!(last["reviewer_independence_basis"], "resolved");
    assert_eq!(last["reviewer_independence_failed"], false);
    assert_eq!(last["reviewer_model_listed"], true);
}

/// v0.1.42 benchmark: every role ran on Claude Opus, and the review went to OpenCode's
/// default (a 7B local model) only because it is another provider. A model Tamma does not
/// suggest never reviews while one it suggests can: here another Claude model.
#[test]
fn an_unknown_model_never_reviews_before_a_suggested_one_for_being_another_provider() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude-msd",
        "claude",
        &["claude-opus-5-5", "claude-haiku-5-5", "claude-sonnet-5-5"],
    );
    add(
        &factory,
        &hub,
        "opencode",
        "opencode",
        &["ollama/qwen2.5:7b"],
    );
    // As offered accounts join a role: the account's default, no model named.
    reviewer_ranking(
        &hub,
        json!([
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
            {"instance_id": "opencode", "model": ""}
        ]),
        None,
    );
    let out = review(&hub, "wf-bench", "claude-msd", "claude-opus-5-5");
    assert_eq!(out["selected"]["instance_id"], "claude-msd", "{out}");
    assert_eq!(out["selected"]["model"], "claude-sonnet-5-5", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_model");
    assert_eq!(out["reviewer_model_listed"], true);
    assert!(factory.account("opencode").requests().is_empty());

    // With the suggested models out of the ranking, the unknown model still reviews (a review
    // never blocks), and the run records that it is not a model Tamma suggests.
    reviewer_ranking(
        &hub,
        json!([{"instance_id": "opencode", "model": "ollama/qwen2.5:7b"}]),
        None,
    );
    let out = review(&hub, "wf-bench-only", "claude-msd", "claude-opus-5-5");
    assert_eq!(out["selected"]["instance_id"], "opencode", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_provider");
    assert_eq!(out["reviewer_model_listed"], false);
    let last = of_type(&events, "PROVIDER_RUN.ROLE.RESOLVED")
        .pop()
        .unwrap();
    assert_eq!(last["reviewer_model_listed"], false);
    assert_eq!(
        of_type(&events, "PROVIDER_RUN.FINISH.SUCCEEDED")
            .pop()
            .unwrap()["reviewer_model_listed"],
        false
    );
}

/// The author's own suggested model in a fresh session reviews before another model Tamma
/// does not suggest and nobody ranked (one the account lists, added for a second opinion).
#[test]
fn a_fresh_session_on_a_suggested_model_reviews_before_an_unknown_other_model() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "haiku"]);
    reviewer_ranking(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        None,
    );
    let out = review(&hub, "wf-fresh-listed", "claude-1", "opus");
    assert_eq!(out["selected"]["model"], "opus", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");
    assert_eq!(out["reviewer_model_listed"], true);
}

/// A reviewer the person ranked with a named model keeps its place, even a model Tamma does
/// not suggest (a local model chosen for privacy or cost): only an unnamed default or a model
/// Tamma added gives way to a suggested one. The run still says it is not a suggested model.
#[test]
fn a_ranked_unknown_model_named_by_the_person_still_reviews_first() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude-msd",
        "claude",
        &["claude-opus-5-5", "claude-sonnet-5-5"],
    );
    add(
        &factory,
        &hub,
        "opencode",
        "opencode",
        &["ollama/qwen2.5:7b"],
    );
    reviewer_ranking(
        &hub,
        json!([
            {"instance_id": "opencode", "model": "ollama/qwen2.5:7b"},
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"}
        ]),
        None,
    );
    let out = review(&hub, "wf-chosen", "claude-msd", "claude-opus-5-5");
    assert_eq!(out["selected"]["instance_id"], "opencode", "{out}");
    assert_eq!(out["selected"]["model"], "ollama/qwen2.5:7b", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_provider");
    assert_eq!(out["reviewer_model_listed"], false);
    assert!(factory.account("claude-msd").requests().is_empty());
}

#[test]
fn one_provider_with_one_model_reviews_in_a_fresh_session_without_the_authors_context() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let only = json!([{"instance_id": "claude-1", "model": "opus"}]);
    hub.set_roles(spec(json!({"roles": [
        {"role": "developer", "entries": only}, {"role": "reviewer", "entries": only}
    ]})))
    .unwrap();
    // The author works on the run's route: a native session and lineage now exist for it.
    let wf = "wf-fresh";
    let authored = turn(&hub, wf, "implementer");
    assert_eq!(authored["selected"]["instance_id"], "claude-1");
    let author_session = authored["native_thread_id"].as_str().unwrap().to_owned();
    turn(&hub, wf, "implementer");
    let resumed = factory.account("claude-1").requests();
    assert_eq!(
        resumed.last().unwrap().native_thread_id.as_deref(),
        Some(author_session.as_str()),
        "the author's own turns resume its session"
    );

    let out = review(&hub, wf, "claude-1", "opus");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");
    let request = factory.account("claude-1").requests().pop().unwrap();
    assert!(request.native_thread_id.is_none(), "fresh session");
    assert!(
        request.handoff.is_none(),
        "no handoff of the author's turns"
    );
    assert!(!request.input.contains("do it"), "{}", request.input);
    assert_ne!(out["native_thread_id"], json!(author_session));

    // The author's next turn resumes its own session, not the reviewer's.
    turn(&hub, wf, "implementer");
    let next = factory.account("claude-1").requests().pop().unwrap();
    assert_eq!(
        next.native_thread_id.as_deref(),
        Some(author_session.as_str())
    );

    let last = of_type(&events, "PROVIDER_RUN.ROLE.RESOLVED")
        .into_iter()
        .rfind(|e| e["role"] == "reviewer")
        .unwrap();
    assert_eq!(last["reviewer_independence"], "fresh_session");
}

#[test]
fn a_second_account_of_the_same_provider_and_model_reviews_before_the_authors_own() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    add(&factory, &hub, "claude-2", "claude", &["opus"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "opus"},
        {"instance_id": "claude-2", "model": "opus"}
    ]}]})))
    .unwrap();
    let out = review(&hub, "wf-second", "claude-1", "opus");
    assert_eq!(out["selected"]["instance_id"], "claude-2", "{out}");
    // Same provider and model: recorded honestly as a fresh session.
    assert_eq!(out["reviewer_independence"], "fresh_session");
}

#[test]
fn a_review_never_blocks_whatever_accounts_exist() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    // One account, the author model unknown.
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [{"instance_id": "claude-1", "model": ""}]}]})))
        .unwrap();
    let out = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-any", "role": "reviewer", "task": "review", "input": "review",
            "review_authors": ["claude-1"]
        })))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");
    // An author account that no longer exists: its provider is unknown, so the review can only
    // claim a fresh session (never "another provider").
    let out = review(&hub, "wf-gone", "removed-account", "opus");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");
}

fn review_by(hub: &ProviderHub, wf: &str, authors: &[(&str, &str)]) -> Value {
    let (ids, models): (Vec<&str>, Vec<&str>) = authors.iter().copied().unzip();
    hub.run_turn(in_folder(json!({
        "workflow_id": wf, "run_id": wf, "role": "reviewer", "task": "review",
        "input": "review it", "review_authors": ids, "review_author_models": models
    })))
    .expect("a review never fails for want of a second provider")
}

fn reviewer_ranking(hub: &ProviderHub, entries: Value, rules: Option<Value>) {
    hub.set_roles(spec(
        json!({"roles": [{"role": "reviewer", "entries": entries}]}),
    ))
    .unwrap();
    if let Some(rules) = rules {
        for (id, role) in [
            ("desktop-reviewer", "reviewer"),
            ("desktop-security", "security"),
        ] {
            hub.set_chain(spec(json!({"chain": {
                "id": id, "scope": {"role": role}, "entries": entries,
                "policy": {"role_models": rules}
            }})))
            .unwrap();
        }
    }
}

#[test]
fn every_model_an_author_wrote_with_is_avoided() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(
        &factory,
        &hub,
        "claude-1",
        "claude",
        &["opus", "sonnet", "haiku"],
    );
    reviewer_ranking(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        None,
    );
    // The same account wrote with two models: the review takes the third.
    let out = review_by(
        &hub,
        "wf-two-models",
        &[("claude-1", "opus"), ("CLAUDE-1", "haiku")],
    );
    assert_eq!(out["selected"]["model"], "sonnet", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_model");
    // Every model was used to write: a fresh session.
    let out = review_by(
        &hub,
        "wf-all-models",
        &[
            ("claude-1", "opus"),
            ("claude-1", "sonnet"),
            ("claude-1", "haiku"),
        ],
    );
    assert_eq!(out["reviewer_independence"], "fresh_session", "{out}");
    assert!(out["native_thread_id"].is_string());
}

#[test]
fn another_model_the_rules_deny_is_never_tried_and_the_review_runs_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "haiku"]);
    reviewer_ranking(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        Some(json!({"allow": [], "deny": ["claude/haiku", "anthropic/haiku"]})),
    );
    let out = review(&hub, "wf-denied", "claude-1", "opus");
    assert_eq!(out["selected"]["model"], "opus", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");
    let models: Vec<String> = factory
        .account("claude-1")
        .requests()
        .iter()
        .map(|r| r.model.clone())
        .collect();
    assert!(!models.iter().any(|m| m == "haiku"), "{models:?}");
}

#[test]
fn another_model_that_cannot_review_gives_way_to_a_fresh_session() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    reviewer_ranking(
        &hub,
        json!([{"instance_id": "claude-1", "model": "opus"}]),
        None,
    );
    factory
        .account("claude-1")
        .fail_next_turn(ProviderError::unsupported(
            "this model cannot take the review",
        ));
    let out = review(&hub, "wf-unsupported", "claude-1", "opus");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["selected"]["model"], "opus", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");
    let requests = factory.account("claude-1").requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].model, "sonnet", "another model was tried first");
    assert!(requests[1].native_thread_id.is_none(), "fresh session");
}

fn plan_review(hub: &ProviderHub, wf: &str) -> Value {
    hub.run_turn(spec(json!({
        "workflow_id": wf, "run_id": wf, "role": "reviewer", "task": "review",
        "input": "review the plan"
    })))
    .unwrap()
}

const UNAVAILABLE: &str = "Upstream request failed: Model is unavailable.";

fn failing(kind: ErrorKind, message: &str) -> ProviderError {
    ProviderError::new(kind, message)
}

/// Reviewers ranked as in the tabby-currency benchmark: an opencode local model, then Claude.
fn opencode_then_claude(dir: &std::path::Path) -> (Arc<ScriptedFactory>, Arc<ProviderHub>, Events) {
    let (factory, hub, events) = open(dir);
    add(
        &factory,
        &hub,
        "opencode",
        "opencode",
        &["ollama/qwen2.5:7b"],
    );
    add(&factory, &hub, "claude-1", "claude", &["sonnet", "opus"]);
    reviewer_ranking(
        &hub,
        json!([
            {"instance_id": "opencode", "model": "ollama/qwen2.5:7b"},
            {"instance_id": "claude-1", "model": "sonnet"}
        ]),
        None,
    );
    (factory, hub, events)
}

fn stored_route(dir: &std::path::Path, wf: &str) -> Value {
    let state: Value =
        serde_json::from_slice(&std::fs::read(dir.join("providers/state.json")).unwrap()).unwrap();
    state["routes"][wf].clone()
}

#[test]
fn a_reviewer_model_that_is_unavailable_gives_way_to_the_next_reviewer() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = opencode_then_claude(dir.path());
    // As opencode reports it: no kind the hub knows, only the upstream's words.
    factory
        .account("opencode")
        .fail_next_turn(failing(ErrorKind::Unknown, UNAVAILABLE));
    // Claude Opus wrote the work: the next reviewer is another Claude model.
    let out = review(&hub, "wf-plan-review", "claude-1", "opus");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
    assert_eq!(out["selected"]["model"], "sonnet", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_model", "{out}");
    assert_eq!(out["attempts"][0]["instance_id"], "opencode", "{out}");
    assert_eq!(out["attempts"][0]["outcome"], "failed", "{out}");
}

#[test]
fn when_every_reviewer_fails_the_review_says_no_reviewer_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = opencode_then_claude(dir.path());
    for id in ["opencode", "claude-1"] {
        factory
            .account(id)
            .fail_next_turn(failing(ErrorKind::Unknown, UNAVAILABLE));
    }
    let out = plan_review(&hub, "wf-no-reviewer");
    assert_eq!(out["status"], "failed", "{out}");
    assert_eq!(out["attempts"].as_array().map(Vec::len), Some(2), "{out}");
    assert_eq!(
        out["error"]["message"],
        "No reviewer is left to take the review; every ranked reviewer failed \
         (opencode: Upstream request failed: Model is unavailable.; \
         claude-1: Upstream request failed: Model is unavailable.).",
        "{out}"
    );
    // The turn, the stored route and the event log agree: a failed turn, not a suspension.
    assert!(out.get("suspension").is_none(), "{out}");
    assert!(
        stored_route(dir.path(), "wf-no-reviewer")["suspended"].is_null(),
        "{}",
        stored_route(dir.path(), "wf-no-reviewer")
    );
    let suspended = of_type(&events, tamma_providers::events::ROUTING_SUSPENDED);
    assert!(suspended.is_empty(), "{suspended:?}");
    assert!(of_type(&events, tamma_providers::events::BUDGET_DENIED).is_empty());
}

#[test]
fn a_pinned_review_left_with_no_reviewer_stores_no_route() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(
        &factory,
        &hub,
        "opencode",
        "opencode",
        &["ollama/qwen2.5:7b"],
    );
    reviewer_ranking(
        &hub,
        json!([{"instance_id": "opencode", "model": "ollama/qwen2.5:7b"}]),
        None,
    );
    factory
        .account("opencode")
        .fail_next_turn(failing(ErrorKind::Unknown, UNAVAILABLE));
    // Pinned from the message box: the pinned try never becomes the conversation's route, so
    // the fallback round that finds no reviewer left has no route to return to.
    let out = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-pinned", "run_id": "wf-pinned", "role": "reviewer",
            "task": "review", "input": "review the plan",
            "model": {"instance_id": "opencode", "model": "ollama/qwen2.5:7b"}
        })))
        .unwrap();
    assert_eq!(out["status"], "failed", "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("No reviewer is left"),
        "{out}"
    );
    assert!(stored_route(dir.path(), "wf-pinned").is_null());
    assert!(of_type(&events, tamma_providers::events::ROUTING_SUSPENDED).is_empty());
}

#[test]
fn a_signed_out_reviewer_still_asks_to_sign_in_again() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = opencode_then_claude(dir.path());
    factory
        .account("opencode")
        .fail_next_turn(failing(ErrorKind::Unknown, UNAVAILABLE));
    factory
        .account("claude-1")
        .fail_next_turn(failing(ErrorKind::AuthExpired, "sign in again"));
    let out = plan_review(&hub, "wf-signed-out");
    assert_eq!(out["status"], "suspended", "{out}");
    let claude = out["suspension"]["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["instance_id"] == "claude-1")
        .unwrap();
    assert_eq!(claude["exclusions"][0]["reason"], "auth_required", "{out}");
}

#[test]
fn a_reviewer_over_budget_keeps_the_budget_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = opencode_then_claude(dir.path());
    factory
        .account("opencode")
        .fail_next_turn(failing(ErrorKind::Unknown, UNAVAILABLE));
    factory
        .account("claude-1")
        .fail_next_turn(failing(ErrorKind::BudgetExceeded, "spend cap reached"));
    let out = plan_review(&hub, "wf-budget");
    assert_eq!(out["status"], "suspended", "{out}");
    assert_eq!(
        out["suspension"]["reason"], "all_candidates_unavailable",
        "{out}"
    );
}

#[test]
fn a_request_the_provider_refuses_as_invalid_never_goes_to_another_reviewer() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = opencode_then_claude(dir.path());
    factory.account("opencode").fail_next_turn(failing(
        ErrorKind::InvalidRequest,
        "HTTP 400: messages: field required",
    ));
    let out = plan_review(&hub, "wf-bad-request");
    assert_eq!(out["status"], "failed", "{out}");
    assert_eq!(out["error"]["kind"], "invalid_request", "{out}");
    assert_eq!(out["attempts"].as_array().map(Vec::len), Some(1), "{out}");
    assert!(factory.account("claude-1").requests().is_empty());
}

#[test]
fn the_no_reviewer_left_message_stays_short() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    // Six reviewers, each of its own provider (accounts of one vendor hold each other back).
    let reviewers = [
        ("r1", "claude"),
        ("r2", "codex"),
        ("r3", "opencode"),
        ("r4", "antigravity"),
        ("r5", "ollama"),
        ("r6", "acpRegistry:kimi-code"),
    ];
    for (id, driver) in reviewers {
        add(&factory, &hub, id, driver, &["m"]);
        factory
            .account(id)
            .fail_next_turn(failing(ErrorKind::Unknown, &"x".repeat(2_000)));
    }
    let ids = reviewers.map(|(id, _)| id);
    let entries: Vec<Value> = ids
        .iter()
        .map(|id| json!({"instance_id": id, "model": "m"}))
        .collect();
    reviewer_ranking(&hub, json!(entries), None);
    let out = plan_review(&hub, "wf-long");
    assert_eq!(out["status"], "failed", "{out}");
    let message = out["error"]["message"].as_str().unwrap();
    assert!(message.chars().count() <= 600, "{}", message.len());
    assert!(message.contains("r1: x"), "{message}");
    assert!(message.contains("and 2 more"), "{message}");
}

#[test]
fn a_reviewer_turn_never_resumes_an_authors_session_even_unnamed() {
    // Tamma AI and other callers may not say who wrote the work: a reviewer turn on the same
    // run still starts a fresh session with none of the author's conversation.
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let only = json!([{"instance_id": "claude-1", "model": "opus"}]);
    hub.set_roles(spec(json!({"roles": [
        {"role": "architect", "entries": only}, {"role": "reviewer", "entries": only}
    ]})))
    .unwrap();
    let wf = "wf-tamma-ai";
    let authored = turn(&hub, wf, "planner");
    let author_session = authored["native_thread_id"].as_str().unwrap().to_owned();
    let out = hub
        .run_turn(in_folder(json!({
            "workflow_id": wf, "run_id": wf, "role": "reviewer", "task": "review",
            "input": "review it"
        })))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    let request = factory.account("claude-1").requests().pop().unwrap();
    assert!(request.native_thread_id.is_none(), "fresh session");
    assert!(
        request.handoff.is_none(),
        "no handoff of the author's turns"
    );
    assert_ne!(out["native_thread_id"], json!(author_session));
    // The planner's next turn still resumes its own session.
    turn(&hub, wf, "planner");
    let request = factory.account("claude-1").requests().pop().unwrap();
    assert_eq!(
        request.native_thread_id.as_deref(),
        Some(author_session.as_str())
    );
}

#[test]
fn switching_back_after_recovery_keeps_avoiding_the_authors_model() {
    use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow};
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    // The author wrote with claude-1 on haiku; claude-1's default model is opus.
    add(&factory, &hub, "claude-1", "claude", &["opus", "haiku"]);
    // A pay-per-use account of the same provider, so the run may move back off it.
    factory
        .account("claude-2")
        .set_models(Ok(vec!["haiku".to_owned()]));
    hub.register(spec(json!({
        "instance_id": "claude-2", "driver": "claude", "account": "claude-2",
        "account_home": "isolated", "billing": "api", "models": ["haiku"]
    })))
    .unwrap();
    hub.update(spec(
        json!({"instance_id": "claude-1", "default_model": "opus"}),
    ))
    .unwrap();
    let entries = json!([{"instance_id": "claude-2", "model": "haiku"}, {"instance_id": "claude-1", "model": "opus"}]);
    for (id, role) in [
        ("desktop-reviewer", "reviewer"),
        ("desktop-security", "security"),
    ] {
        hub.set_chain(spec(json!({"chain": {
            "id": id, "scope": {"role": role}, "entries": entries,
            "policy": {"auto_return_on_recovery": true}
        }})))
        .unwrap();
    }
    let now = || {
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
    };
    // Another model (claude-1 on opus) reviews first; it runs out, so claude-2 (the author's
    // model, in a fresh session) takes over.
    factory
        .account("claude-1")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(now() + 86_400_000),
        ));
    let wf = "wf-recover";
    let out = review_by(&hub, wf, &[("claude-1", "haiku")]);
    assert_eq!(out["selected"]["instance_id"], "claude-2", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session");

    // claude-1 recovers while the run is idle: the run switches back to it on opus, which
    // the author never used. (Forgetting the author's model would treat opus — the account
    // default — as the author's and keep the review on haiku.)
    events.lock().unwrap().clear();
    factory.account("claude-1").set_probe(Ok(UsageSnapshot {
        checked_at_ms: now(),
        full: true,
        windows: vec![UsageWindow {
            id: "weekly".into(),
            kind: WindowKind::Weekly,
            label: "weekly".into(),
            used_percent: 5.0,
            resets_at_ms: Some(now() + 86_400_000),
            window_duration_mins: Some(10_080),
            model_scope: None,
            group: None,
            provenance: Provenance::UpstreamProbe,
        }],
        reset_credits: Vec::new(),
        zero_spend_cap: None,
        source: Provenance::UpstreamProbe,
        runtime: None,
        renewal: None,
    }));
    assert_eq!(hub.probe("claude-1").unwrap()["recovered"], true);
    let back = of_type(&events, "PROVIDER.SWITCHBACK.COMPLETED");
    let back = back
        .iter()
        .find(|e| e["workflowId"] == wf)
        .unwrap_or_else(|| panic!("no switch-back: {events:?}"));
    assert_eq!(back["to"], "claude-1", "{back}");
    assert_eq!(back["model"], "opus", "{back}");
}

#[test]
fn saving_a_threshold_leaves_every_ranking_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "haiku"]);
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    let developer = json!([{"instance_id": "codex-1", "model": "gpt-5"}, {"instance_id": "claude-1", "model": "opus"}]);
    let reviewer = json!([{"instance_id": "claude-1", "model": "haiku"}]);
    hub.set_roles(spec(json!({"roles": [
        {"role": "developer", "entries": developer},
        {"role": "reviewer", "entries": reviewer, "rules": {"allow": ["claude"], "deny": []}}
    ]})))
    .unwrap();
    let before = hub.roles(spec(json!({})));

    hub.set_switching(spec(json!({
        "mode": "auto_any_in_chain", "preemptive_threshold_pct": 70.0, "auto_return_on_recovery": false
    })))
    .unwrap();
    let after = hub.roles(spec(json!({})));
    for role in ["developer", "reviewer"] {
        let find = |v: &Value| {
            v["roles"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == role)
                .unwrap()
                .clone()
        };
        let (b, a) = (find(&before), find(&after));
        assert_eq!(
            a["entries"], b["entries"],
            "{role}: the ranking never changes"
        );
        assert_eq!(a["rules"], b["rules"], "{role}: the rules never change");
    }
    // Every ranked role got the new policy, whichever name a step routes it by.
    for routing in [
        "developer",
        "implementer",
        "debugger",
        "repairer",
        "reviewer",
    ] {
        let chain = hub.effective_chain(spec(json!({"role": routing})));
        assert_eq!(
            chain["chain"]["policy"]["preemptive_threshold_pct"], 70.0,
            "{routing}"
        );
        assert_eq!(
            chain["chain"]["policy"]["mode"], "auto_any_in_chain",
            "{routing}"
        );
        assert_eq!(
            chain["chain"]["policy"]["auto_return_on_recovery"], false,
            "{routing}"
        );
    }

    // Rules change on their own: the ranking stays, every step of the role gets them.
    hub.set_roles(spec(json!({"roles": [
        {"role": "reviewer", "entries": reviewer, "rules": {"allow": [], "deny": ["codex"]}}
    ]})))
    .unwrap();
    for routing in ["reviewer", "reviewer-security"] {
        let chain = hub.effective_chain(spec(json!({"role": routing})));
        assert_eq!(
            chain["chain"]["policy"]["role_models"]["deny"],
            json!(["codex"]),
            "{routing}"
        );
        assert_eq!(
            chain["chain"]["policy"]["preemptive_threshold_pct"], 70.0,
            "{routing}"
        );
        assert_eq!(chain["chain"]["entries"][0]["model"], "haiku", "{routing}");
        assert_eq!(
            chain["chain"]["entries"].as_array().unwrap().len(),
            1,
            "{routing}"
        );
    }
    // Empty rules clear them.
    hub.set_roles(spec(json!({"roles": [
        {"role": "reviewer", "entries": reviewer, "rules": {"allow": [], "deny": []}}
    ]})))
    .unwrap();
    let chain = hub.effective_chain(spec(json!({"role": "security"})));
    assert!(chain["chain"]["policy"]["role_models"].is_null());
    // A bad threshold is refused.
    assert!(hub
        .set_switching(spec(json!({
            "mode": "auto_within_tier", "preemptive_threshold_pct": 0.0, "auto_return_on_recovery": true
        })))
        .is_err());
}

/// "When one runs out" is saved even before anything is ranked, and every ranking saved later
/// starts with it (it used to be dropped until a role was ranked). Rankings never carry it.
#[test]
fn switching_saved_before_any_ranking_applies_to_later_rankings() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let saved = hub
        .set_switching(spec(json!({
            "mode": "auto_within_tier", "preemptive_threshold_pct": 70.0, "auto_return_on_recovery": false
        })))
        .unwrap();
    assert_eq!(saved["policy"]["preemptive_threshold_pct"], 70.0, "{saved}");
    // Nothing is ranked yet, yet the setting is kept (shown for unranked work too).
    let unranked = hub.effective_chain(spec(json!({"role": "implementer"})));
    assert_eq!(unranked["automatic"], true);
    assert_eq!(
        unranked["chain"]["policy"]["preemptive_threshold_pct"], 70.0,
        "{unranked}"
    );

    hub.set_roles(spec(json!({"roles": [
        {"role": "developer", "entries": [{"instance_id": "claude-1", "model": "opus"}]}
    ]})))
    .unwrap();
    for routing in ["developer", "implementer", "debugger", "repairer"] {
        let chain = hub.effective_chain(spec(json!({"role": routing})));
        assert_eq!(chain["automatic"], false, "{routing}");
        assert_eq!(
            chain["chain"]["policy"]["preemptive_threshold_pct"], 70.0,
            "{routing}"
        );
        assert_eq!(
            chain["chain"]["policy"]["auto_return_on_recovery"], false,
            "{routing}"
        );
    }
    // Switching rides only on its own method.
    let mixed: Result<tamma_providers::hub::RolesSetSpec, _> = serde_json::from_value(json!({
        "roles": [], "switching": {"preemptive_threshold_pct": 70.0}
    }));
    assert!(mixed.is_err());
}

fn needs_ranking_roles(e: tamma_providers::HubError) -> Value {
    let data = e.data.expect("refusal data");
    assert_eq!(data["code"], "ROLES.NEEDS_RANKING", "{data}");
    data["roles"].clone()
}

/// "Ranked" means one thing everywhere: a chain saved for the kind of work itself. A chain
/// without a role (global or a project's) still routes nothing on the person's behalf: the
/// Roles view, the start check and the turn all ask.
#[test]
fn a_chain_without_a_role_is_never_a_ranking() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    for (id, scope) in [("global", json!({})), ("shop", json!({"project": "shop"}))] {
        hub.set_chain(spec(json!({"chain": {
            "id": id, "scope": scope, "entries": [{"instance_id": "claude-1", "model": "opus"}]
        }})))
        .unwrap();
    }
    let view = hub.roles(spec(json!({"project_id": "shop"})));
    assert_eq!(view["needs_ranking"], true, "{view}");
    let missing = hub.missing_rankings(Some("shop"), None);
    assert_eq!(
        missing.len(),
        tamma_providers::roles::CanonicalRole::ALL.len()
    );
    assert!(hub.require_rankings(Some("shop"), None).is_err());
    let err = hub
        .run_turn(spec(json!({
            "workflow_id": "wf", "project_id": "shop", "role": "implementer", "task": "t", "input": "go"
        })))
        .unwrap_err();
    assert_eq!(needs_ranking_roles(err), json!(["developer"]));
    // A role name of the same kind of work is ranked with it.
    hub.set_roles(spec(json!({"roles": [
        {"role": "developer", "entries": [{"instance_id": "claude-1", "model": "opus"}]}
    ]})))
    .unwrap();
    assert!(hub
        .missing_rankings(Some("shop"), Some(&["developer"]))
        .is_empty());
    assert_eq!(turn(&hub, "wf-coder", "coder")["status"], "completed");
}

/// An account that bills per use is never picked unasked either: the turn asks for a ranking
/// (it used to say no provider was ready), exactly like a subscription account.
#[test]
fn an_unranked_pay_per_use_account_asks_for_a_ranking() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    factory
        .account("api-1")
        .set_models(Ok(vec!["opus".to_owned()]));
    hub.register(spec(json!({
        "instance_id": "api-1", "driver": "claude", "account": "api-1",
        "account_home": "isolated", "billing": "api", "models": ["opus"]
    })))
    .unwrap();
    let err = hub
        .run_turn(spec(
            json!({"workflow_id": "wf", "role": "implementer", "task": "t", "input": "go"}),
        ))
        .unwrap_err();
    assert_eq!(needs_ranking_roles(err), json!(["developer"]));
    // With no account at all, nothing is ready (and work that spends money says so up front).
    let empty = tempfile::tempdir().unwrap();
    let (_, bare, _) = open(empty.path());
    let err = bare
        .run_turn(spec(
            json!({"workflow_id": "wf", "role": "implementer", "task": "t", "input": "go"}),
        ))
        .unwrap_err();
    assert_eq!(
        err.data.unwrap()["reason"],
        "provider_turn.no_ready_provider"
    );
    let err = bare.require_ready(Some("shop"), None).unwrap_err();
    assert_eq!(
        err.data.unwrap()["reason"],
        "provider_turn.no_ready_provider"
    );
    assert!(
        bare.require_rankings(Some("shop"), None).is_ok(),
        "chat explains it itself"
    );
}

/// A person's pick (`provider.routing.select`) is one of the role's ranked entries and does
/// the next turn only; an unranked role is refused even with an explicit target.
#[test]
fn a_picked_account_does_one_turn_then_the_ranking_decides() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    let err = hub
        .select(spec(json!({
            "workflow_id": "wf", "role": "implementer", "target_instance_id": "codex-1", "target_model": "gpt-5"
        })))
        .unwrap_err();
    assert_eq!(needs_ranking_roles(err), json!(["developer"]));

    hub.set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
        {"instance_id": "claude-1", "model": "opus"}, {"instance_id": "codex-1", "model": "gpt-5"}
    ]}]})))
    .unwrap();
    assert_eq!(
        turn(&hub, "wf", "implementer")["selected"]["instance_id"],
        "claude-1"
    );
    let picked = hub
        .select(spec(json!({
            "workflow_id": "wf", "role": "implementer", "target_instance_id": "codex-1", "target_model": "gpt-5"
        })))
        .unwrap();
    assert_eq!(picked["switch"]["reason"], "manual", "{picked}");
    assert_eq!(
        turn(&hub, "wf", "implementer")["selected"]["instance_id"],
        "codex-1"
    );
    assert_eq!(
        turn(&hub, "wf", "implementer")["selected"]["instance_id"],
        "claude-1",
        "the pick is never pinned"
    );
    // An account outside the ranking cannot be picked.
    add(&factory, &hub, "gemini-1", "gemini", &["pro"]);
    assert!(hub
        .select(spec(
            json!({"workflow_id": "wf", "role": "implementer", "target_instance_id": "gemini-1"})
        ))
        .is_err());
}

/// A chain without a role never outranks a role's ranking, even scoped to the project: the
/// Roles view, turns, `chain.get` and a pick all see the same ranking.
#[test]
fn a_chain_without_a_role_never_outranks_a_ranking() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "acct-a", "claude", &["opus"]);
    add(&factory, &hub, "acct-b", "codex", &["gpt"]);
    // As on the Roles page: the view (which checks who is signed in), then the save. Both
    // accounts were offered; acct-b was left out of Chat on purpose.
    let _ = hub.roles(spec(json!({})));
    hub.set_roles(spec(json!({"roles": [
        {"role": "orchestrator", "entries": [{"instance_id": "acct-a", "model": "opus"}]}
    ]})))
    .unwrap();
    hub.set_chain(spec(json!({"chain": {
        "id": "shop-everything", "scope": {"project": "shop"},
        "entries": [{"instance_id": "acct-b", "model": "gpt"}]
    }})))
    .unwrap();
    let view = hub.roles(spec(json!({"project_id": "shop"})));
    assert_eq!(
        view["roles"][0]["entries"][0]["instance_id"], "acct-a",
        "{view}"
    );
    let route = json!({"project_id": "shop", "role": "orchestrator"});
    let effective = hub.effective_chain(spec(route.clone()));
    assert_eq!(
        effective["chain"]["entries"][0]["instance_id"], "acct-a",
        "{effective}"
    );
    assert_eq!(effective["automatic"], false);
    let ran = hub
        .run_turn(spec(json!({
            "workflow_id": "wf-shop", "project_id": "shop", "role": "orchestrator", "task": "t", "input": "hi"
        })))
        .unwrap();
    assert_eq!(ran["selected"]["instance_id"], "acct-a", "{ran}");
    // A pick can name only the ranking's accounts.
    let mut pick = route.clone();
    pick["workflow_id"] = json!("wf-pick");
    pick["target_instance_id"] = json!("acct-b");
    assert!(hub.select(spec(pick.clone())).is_err());
    pick["target_instance_id"] = json!("acct-a");
    hub.select(spec(pick)).unwrap();
}

/// D15-1: a completed turn reports the canonical role its dispatch was admitted as
/// (`executed_role`), read at admission and again on every failover attempt, whatever older
/// name the caller routed it by.
#[test]
fn a_turn_reports_the_role_its_dispatch_was_admitted_as_through_failover() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    for role in ["developer", "product_owner", "orchestrator"] {
        hub.set_roles(spec(json!({"roles": [{"role": role, "entries": [
            {"instance_id": "codex-1", "model": "gpt-5"},
            {"instance_id": "claude-1", "model": "opus"}
        ]}]})))
        .unwrap();
    }
    let out = turn(&hub, "wf-po", "product_owner");
    assert_eq!(out["executed_role"], "product_owner", "{out}");
    assert_eq!(out["selected"]["instance_id"], "codex-1");

    // The first account runs out: the second one runs the turn, admitted as the same role.
    factory
        .account("codex-1")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(4_102_444_800_000),
        ));
    let out = turn(&hub, "wf-failover", "implementer");
    assert_eq!(out["selected"]["instance_id"], "claude-1", "{out}");
    assert_eq!(out["executed_role"], "developer", "{out}");

    // A turn without a role is the orchestrator's.
    let plain = hub
        .run_turn(spec(
            json!({"workflow_id": "wf-plain", "task": "t", "input": "hi"}),
        ))
        .unwrap();
    assert_eq!(plain["executed_role"], "orchestrator", "{plain}");
}

#[path = "roles_routing/remove_chain.rs"]
mod remove_chain;

/// A scripted turn whose tool reports `model` as the model it ran.
fn reports(factory: &ScriptedFactory, id: &str, model: &str) {
    factory
        .account(id)
        .next_turn(tamma_providers::driver::TurnOutcome {
            output: "done".into(),
            native_thread_id: None,
            usage: Default::default(),
            reported_cost_micros: None,
            reported_cost_is_incremental: false,
            headers: Vec::new(),
            usage_id: None,
            model: Some(model.to_owned()),
            launched_model: None,
            aux_models: Vec::new(),
            model_usage: Vec::new(),
            usage_reported: None,
            usage_from_session_log: false,
            single_request: false,
            tool_activity: false,
        });
}

fn reported_review(
    hub: &ProviderHub,
    wf: &str,
    author: &str,
    resolved: &str,
    reported: &str,
) -> Value {
    hub.run_turn(spec(json!({
        "workflow_id": wf, "run_id": wf, "role": "reviewer", "task": "review",
        "input": "review it", "review_authors": [author], "review_author_models": [resolved],
        "review_author_reported_models": [reported]
    })))
    .unwrap()
}

/// Both sides reported their models: the check compares those and says so.
#[test]
fn independence_is_judged_on_reported_models_when_both_sides_report() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "sonnet"}
    ]}]})))
    .unwrap();
    reports(&factory, "claude-1", "claude-sonnet-4-5");
    let out = reported_review(&hub, "wf-rep", "claude-1", "opus", "claude-opus-4-1");
    assert_eq!(out["model_resolved"], "sonnet", "{out}");
    assert_eq!(out["model_reported"], "claude-sonnet-4-5", "{out}");
    assert_eq!(out["reviewer_independence"], "cross_model", "{out}");
    assert_eq!(out["reviewer_independence_basis"], "reported", "{out}");
    assert_eq!(out["reviewer_independence_failed"], false, "{out}");
    let finish = of_type(&events, "PROVIDER_RUN.FINISH.SUCCEEDED")
        .pop()
        .unwrap();
    assert_eq!(
        finish["reviewer_independence_basis"], "reported",
        "{finish}"
    );
    assert_eq!(finish["actualModel"], "claude-sonnet-4-5", "{finish}");
    assert_eq!(finish["resolvedModel"], "sonnet", "{finish}");
}

/// A report from one side is still evidence: the author reported nothing, but the reviewer
/// reported running the author's resolved model, so the review was not independent after all.
#[test]
fn a_one_sided_report_is_compared_and_a_collision_it_shows_is_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "sonnet"}
    ]}]})))
    .unwrap();
    reports(&factory, "claude-1", "claude-opus-4-1");
    let out = reported_review(&hub, "wf-res", "claude-1", "opus", "");
    assert_eq!(out["reviewer_independence"], "fresh_session", "{out}");
    assert_eq!(out["reviewer_independence_basis"], "mixed", "{out}");
    assert_eq!(out["reviewer_independence_failed"], true, "{out}");
    // A one-sided report that shows another model keeps the independence the resolved models
    // claimed.
    reports(&factory, "claude-1", "claude-sonnet-4-5");
    let out = reported_review(&hub, "wf-res-1", "claude-1", "opus", "");
    assert_eq!(out["reviewer_independence"], "cross_model", "{out}");
    assert_eq!(out["reviewer_independence_basis"], "mixed", "{out}");
    assert_eq!(out["reviewer_independence_failed"], false, "{out}");
    // Nothing reported on either side: resolved models.
    let out = review(&hub, "wf-res-2", "claude-1", "opus");
    assert_eq!(out["reviewer_independence"], "cross_model", "{out}");
    assert_eq!(out["reviewer_independence_basis"], "resolved", "{out}");
    assert_eq!(out["reviewer_independence_failed"], false, "{out}");
    assert!(out["model_reported"].is_null(), "{out}");
}

/// An author stored before the kinds of model were named has no known model. It is never
/// taken to be the account's default, so a same-provider reviewer is at best a fresh session.
#[test]
fn an_author_with_an_unknown_model_never_earns_more_than_a_fresh_session() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    hub.update(spec(
        json!({"instance_id": "claude-1", "default_model": "opus"}),
    ))
    .unwrap();
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "sonnet"}
    ]}]})))
    .unwrap();
    let out = review(&hub, "wf-old", "claude-1", "");
    assert_eq!(out["reviewer_independence"], "fresh_session", "{out}");
    assert_eq!(out["reviewer_independence_basis"], "resolved", "{out}");
    assert_eq!(out["reviewer_independence_failed"], false, "{out}");
}

/// The resolved models looked independent, but the reported ones show the reviewer ran on the
/// author's model after all: recorded as a failure, not hidden behind the resolved value.
#[test]
fn a_reported_collision_is_surfaced_as_an_independence_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus", "sonnet"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "claude-1", "model": "sonnet"}
    ]}]})))
    .unwrap();
    reports(&factory, "claude-1", "claude-opus-4-1");
    let out = reported_review(&hub, "wf-hit", "claude-1", "opus", "claude-opus-4-1");
    assert_eq!(out["model_resolved"], "sonnet", "{out}");
    assert_eq!(out["reviewer_independence"], "fresh_session", "{out}");
    assert_eq!(out["reviewer_independence_basis"], "reported", "{out}");
    assert_eq!(out["reviewer_independence_failed"], true, "{out}");
    let finish = of_type(&events, "PROVIDER_RUN.FINISH.SUCCEEDED")
        .pop()
        .unwrap();
    assert_eq!(finish["reviewer_independence"], "fresh_session", "{finish}");
    assert_eq!(finish["reviewer_independence_failed"], true, "{finish}");
    let history = of_type(&events, "PROVIDER_RUN.ROLE.RESOLVED")
        .pop()
        .unwrap();
    assert_eq!(history["reviewer_independence_failed"], true, "{history}");
    assert_eq!(history["actualModel"], "claude-opus-4-1", "{history}");
}

/// The reviewer's account is removed while its review runs: the attempt is fenced, so no
/// review result is recorded without the reviewer's account to judge it on.
#[test]
fn a_reviewer_removed_mid_turn_records_no_review() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    add(&factory, &hub, "codex-1", "codex", &["gpt-5"]);
    hub.set_roles(spec(json!({"roles": [{"role": "reviewer", "entries": [
        {"instance_id": "codex-1", "model": "gpt-5"}
    ]}]})))
    .unwrap();
    let removing = hub.clone();
    factory.account("codex-1").during_next_turn(move || {
        let _ = removing.remove("codex-1", None);
    });
    let out = hub.run_turn(spec(json!({
        "workflow_id": "wf-gone", "run_id": "wf-gone", "role": "reviewer", "task": "review",
        "input": "review it", "review_authors": ["claude-1"], "review_author_models": ["opus"]
    })));
    assert!(out.is_err(), "{out:?}");
    assert!(of_type(&events, "PROVIDER_RUN.FINISH.SUCCEEDED").is_empty());
}

/// A workflow step's prompt carries all its inputs: on a route whose session already holds
/// earlier steps, a turn that asks for a fresh session starts one with none of their
/// conversation, so its own inputs are never compacted away under theirs. A follow-up that
/// names the session the fresh turn made still resumes it.
#[test]
fn a_turn_that_asks_for_a_fresh_session_never_resumes_the_routes_session() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    add(&factory, &hub, "claude-1", "claude", &["opus"]);
    let only = json!([{"instance_id": "claude-1", "model": "opus"}]);
    hub.set_roles(spec(json!({"roles": [
        {"role": "architect", "entries": only}, {"role": "developer", "entries": only}
    ]})))
    .unwrap();
    let wf = "wf-steps";
    let fresh = |role: &str, input: &str| {
        let mut s = in_folder(json!({
            "workflow_id": wf, "run_id": wf, "role": role, "task": "step", "input": input
        }));
        s.fresh_session = true;
        hub.run_turn(s).unwrap()
    };
    let planned = fresh("planner", "plan it");
    let planner_session = planned["native_thread_id"].as_str().unwrap().to_owned();
    let built = fresh("implementer", "build it");
    let request = factory.account("claude-1").requests().pop().unwrap();
    assert!(request.native_thread_id.is_none(), "fresh session");
    assert!(
        request.handoff.is_none(),
        "no handoff of the planner's turn"
    );
    assert!(!request.input.contains("plan it"), "{}", request.input);
    let built_session = built["native_thread_id"].as_str().unwrap().to_owned();
    assert_ne!(built_session, planner_session);

    // The implementer's report follow-up names the session it made and resumes it.
    let mut follow_up = in_folder(json!({
        "workflow_id": wf, "run_id": wf, "role": "implementer", "task": "report",
        "input": "report"
    }));
    follow_up.required_session = Some(("claude-1".into(), built_session.clone()));
    let out = hub.run_turn(follow_up).unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    let request = factory.account("claude-1").requests().pop().unwrap();
    assert_eq!(
        request.native_thread_id.as_deref(),
        Some(built_session.as_str())
    );
}

#[test]
fn the_local_test_server_off_switch_is_kept_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let (_, hub, _) = open(dir.path());
    // On by default; a hub without a verified sandbox has nothing to give.
    assert_eq!(
        hub.local_test_server(),
        json!({"enabled": true, "reach": "none"})
    );
    assert_eq!(
        hub.set_local_test_server(false).unwrap(),
        json!({"enabled": false, "reach": "none"})
    );
    drop(hub);
    let (_, hub, _) = open(dir.path());
    assert_eq!(hub.local_test_server()["enabled"], json!(false));
    hub.set_local_test_server(true).unwrap();
    drop(hub);
    let (_, hub, _) = open(dir.path());
    assert_eq!(hub.local_test_server()["enabled"], json!(true));
}

#[test]
fn blank_entry_launches_account_default_model_and_records_model_unavailable_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub, _events) = open(dir.path());
    factory.account("agy").set_models(Ok(vec![
        "gemini-4-neon-medium".into(),
        "claude-opus-5-5-medium".into(),
    ]));
    hub.register(spec(json!({
        "instance_id": "agy",
        "driver": "antigravity",
        "account": "agy",
        "account_home": "system",
        "billing": "subscription",
        "models": ["gemini-4-neon-medium", "claude-opus-5-5-medium"]
    })))
    .unwrap();
    hub.models_refresh("agy").unwrap();
    hub.update(spec(json!({
        "instance_id": "agy",
        "default_model": "gemini-4-neon-medium"
    })))
    .unwrap();
    add(&factory, &hub, "claude-2", "claude", &["opus"]);

    hub.set_roles(spec(json!({"roles": [{
        "role": "developer",
        "entries": [
            {"instance_id": "agy", "model": ""},
            {"instance_id": "claude-2", "model": "opus"}
        ]
    }]})))
    .unwrap();

    // 1. Blank entry resolves to `default_model` in `TurnRequest.model` so launch matches routing.
    let out = turn(&hub, "wf-default-launch", "implementer");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["selected"]["instance_id"], "agy", "{out}");
    let req = factory.account("agy").requests().pop().unwrap();
    assert_eq!(
        req.model, "gemini-4-neon-medium",
        "blank chain entry must pass the resolved account default_model in TurnRequest.model"
    );

    // 2. When `agy` fails with `ModelUnavailable`, the cooldown is recorded under the resolved
    //    default model, rotating this turn AND excluding `agy` on the next turn.
    factory.account("agy").fail_next_turn(ProviderError::new(
        ErrorKind::ModelUnavailable,
        "model gone",
    ));
    let rotated = turn(&hub, "wf-default-unavail-1", "implementer");
    assert_eq!(rotated["status"], "completed", "{rotated}");
    assert_eq!(rotated["selected"]["instance_id"], "claude-2");

    let next = turn(&hub, "wf-default-unavail-2", "implementer");
    assert_eq!(next["status"], "completed", "{next}");
    assert_eq!(
        next["selected"]["instance_id"], "claude-2",
        "just-failed default model must not be re-offered on the next turn: {next}"
    );
}
