//! A turn pinned from the message box (`TurnSpec::model`) runs on that account for that turn
//! only, follows the configured order when the account cannot run, and names only a model the
//! account discovered.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// A hub whose `first` and `second` accounts sit in that order for the `chat` route.
fn pinned_hub(dir: &std::path::Path, models: &[&str]) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    pinned_hub_with(ScriptedFactory::new(), dir, "claude", models)
}

/// The same hub over a factory and a driver kind prepared in advance (a failed discovery on a
/// kind without a built-in catalog).
fn pinned_hub_with(
    factory: Arc<ScriptedFactory>,
    dir: &std::path::Path,
    driver: &str,
    models: &[&str],
) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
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
    for id in ["first", "second"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": driver, "account": id, "account_home": "isolated",
            "display_name": "Tool", "models": models,
            "credential": {"source": "inline", "value": "test-token"},
        })))
        .unwrap();
    }
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "m"}, {"instance_id": "second", "model": "m"}]
    }})))
    .unwrap();
    (factory, hub)
}

fn chat(wf: &str, pin: Option<Value>) -> tamma_providers::hub::TurnSpec {
    spec(json!({
        "workflow_id": wf, "role": "orchestrator", "task_type": "chat", "input": "hello",
        "model": pin,
    }))
}

/// Out of usage until well after the test (a passed reset time is re-checked right away).
fn quota() -> ProviderError {
    ProviderError::quota("weekly", WindowKind::Weekly, Some(i64::MAX / 2))
}

#[test]
fn a_pinned_turn_runs_on_its_account_and_never_becomes_the_route() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = pinned_hub(dir.path(), &["m"]);
    let baseline = hub.run_turn(chat("a", None)).unwrap();
    assert_eq!(baseline["selected"]["instance_id"], "first");

    // Pinned to the account the order already lists second: this turn runs there...
    let pinned = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "second", "model": "m"})),
        ))
        .unwrap();
    assert_eq!(pinned["selected"]["instance_id"], "second");
    assert_eq!(pinned["selected"]["model"], "m");
    assert_eq!(factory.account("second").counters().turns, 1);
    assert!(pinned.get("pin_fallback").is_none());
    // ...and the next unpinned turn starts from the configured order again.
    let after = hub.run_turn(chat("a", None)).unwrap();
    assert_eq!(after["selected"]["instance_id"], "first", "{after}");
    assert_eq!(factory.account("first").counters().turns, 2);

    // Pinned to an account outside the order (inserted for the turn only).
    hub.register(spec(json!({
        "instance_id": "third", "driver": "claude", "account": "third", "account_home": "isolated",
        "display_name": "Tool", "models": ["m"],
    })))
    .unwrap();
    let pinned = hub
        .run_turn(chat(
            "b",
            Some(json!({"instance_id": "third", "model": "m"})),
        ))
        .unwrap();
    assert_eq!(pinned["selected"]["instance_id"], "third");
    let after = hub.run_turn(chat("b", None)).unwrap();
    assert_eq!(after["selected"]["instance_id"], "first", "{after}");

    // The project default from the message box: no pin at all, the order answers.
    let default = hub.run_turn(chat("c", None)).unwrap();
    assert_eq!(default["selected"]["instance_id"], "first");
    assert!(default.get("pin_fallback").is_none());
}

#[test]
fn an_exhausted_pinned_account_falls_back_to_the_order_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = pinned_hub(dir.path(), &["m"]);

    // Out of quota mid-turn: the retry follows the order and the reply explains it.
    factory.account("second").fail_next_turn(quota());
    let r = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "second", "model": "m"})),
        ))
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "first", "{r}");
    assert_eq!(factory.account("first").counters().turns, 1);
    let fallback = &r["pin_fallback"];
    assert_eq!(fallback["instance_id"], "second");
    assert_eq!(fallback["reason"], "quota_exhausted");
    assert_eq!(
        fallback["note"],
        "Your chosen account Tool (second) is out of quota; switched to Tool (first) m instead."
    );
    // Already blocked by that failure: a later pin to the same account falls back at admission.
    let r = hub
        .run_turn(chat(
            "b",
            Some(json!({"instance_id": "second", "model": "m"})),
        ))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "first", "{r}");
    assert_eq!(r["pin_fallback"]["reason"], "quota_exhausted");
    assert_eq!(factory.account("second").counters().turns, 1);

    // Signed out mid-turn.
    let (factory, hub) = pinned_hub(&dir.path().join("auth"), &["m"]);
    factory
        .account("second")
        .fail_next_turn(ProviderError::new(ErrorKind::AuthExpired, "sign in"));
    let r = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "second", "model": "m"})),
        ))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "first", "{r}");
    assert_eq!(r["pin_fallback"]["reason"], "auth_required");
    assert!(r["pin_fallback"]["note"]
        .as_str()
        .unwrap()
        .contains("needs to sign in again"));

    // Over budget mid-turn.
    let (factory, hub) = pinned_hub(&dir.path().join("budget"), &["m"]);
    factory
        .account("second")
        .fail_next_turn(ProviderError::new(ErrorKind::BudgetExceeded, "cap"));
    let r = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "second", "model": "m"})),
        ))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "first", "{r}");
    assert_eq!(r["pin_fallback"]["reason"], "budget_denied");
    assert!(r["pin_fallback"]["note"]
        .as_str()
        .unwrap()
        .contains("over its budget"));
}

#[test]
fn a_pin_names_only_a_model_the_account_discovered() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = pinned_hub(dir.path(), &["sonnet", "opus"]);
    // A built-in catalog is not a free pass.
    let err = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "first", "model": "not-discovered"})),
        ))
        .unwrap_err();
    assert!(err.message.contains("not a model of account"), "{err}");
    // An empty model is the account's own default.
    hub.update(spec(
        json!({"instance_id": "first", "default_model": "opus"}),
    ))
    .unwrap();
    let r = hub
        .run_turn(chat(
            "b",
            Some(json!({"instance_id": "first", "model": ""})),
        ))
        .unwrap();
    assert_eq!(r["selected"]["model"], "opus");
    // With a failed discovery an account without a built-in catalog lists nothing, so only its
    // default can be asked for.
    let factory = ScriptedFactory::new();
    factory
        .account("first")
        .set_models(Err(ProviderError::unsupported("no catalog")));
    factory
        .account("second")
        .set_models(Err(ProviderError::unsupported("no catalog")));
    let (_factory, hub) = pinned_hub_with(factory, &dir.path().join("empty"), "openaiApi", &[]);
    let err = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "first", "model": "sonnet"})),
        ))
        .unwrap_err();
    assert!(err.message.contains("not a model of account"), "{err}");
    // A model the person added by hand counts as discovered.
    hub.update(spec(json!({"instance_id": "first", "models": ["mine"]})))
        .unwrap();
    let r = hub
        .run_turn(chat(
            "a",
            Some(json!({"instance_id": "first", "model": "mine"})),
        ))
        .unwrap();
    assert_eq!(r["selected"]["model"], "mine");
}

#[test]
fn the_account_list_advertises_options_per_model() {
    let dir = tempfile::tempdir().unwrap();
    let (_factory, hub) = pinned_hub(dir.path(), &["sonnet", "opus", "haiku"]);
    let accounts = hub.list(false);
    let account = accounts["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["instance_id"] == "first")
        .unwrap();
    let options = &account["model_options"];
    let effort = |model: &str| {
        options[model]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == "reasoning_effort")
            .cloned()
    };
    let sonnet = effort("sonnet").unwrap();
    assert_eq!(sonnet["choices"][1]["id"], "medium");
    assert!(sonnet["choices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "high" && c["is_default"] == true));
    assert!(
        !options["sonnet"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["id"] == "fast_mode"),
        "sonnet has no fast mode"
    );
    assert!(options["opus"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == "fast_mode"));
    assert_eq!(
        effort("opus").unwrap()["choices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["is_default"] == true)
            .unwrap()["id"],
        "medium"
    );
    assert!(!options["haiku"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == "fast_mode"));
    // The account default row is offered only what the named default supports.
    assert!(options.get("").is_none());
    hub.update(spec(
        json!({"instance_id": "first", "default_model": "opus"}),
    ))
    .unwrap();
    let accounts = hub.list(false);
    let account = accounts["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["instance_id"] == "first")
        .unwrap();
    assert!(account["model_options"][""]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == "fast_mode"));
    // Nothing is offered for a model the catalog does not name.
    hub.update(spec(
        json!({"instance_id": "first", "models": ["sonnet", "claude-3-opus-20240229"]}),
    ))
    .unwrap();
    let accounts = hub.list(false);
    let account = accounts["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["instance_id"] == "first")
        .unwrap();
    assert!(account["model_options"]
        .get("claude-3-opus-20240229")
        .is_none());
}

/// Options the fallback model does not support are dropped and named, never held against the turn.
fn chat_with_options(wf: &str, pin: Value, fast_mode: bool) -> tamma_providers::hub::TurnSpec {
    spec(json!({
        "workflow_id": wf, "role": "orchestrator", "task_type": "chat", "input": "hello",
        "model": pin, "options": {"fast_mode": fast_mode},
    }))
}

#[test]
fn a_fallback_drops_options_its_model_lacks_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (factory, hub) = pinned_hub(dir.path(), &["sonnet", "opus"]);
    // Opus (second) has Fast mode; the account it falls back to runs Sonnet, which has not.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "sonnet"}, {"instance_id": "second", "model": "opus"}]
    }})))
    .unwrap();

    // During the turn: the pinned account runs out of quota after it was asked.
    factory.account("second").fail_next_turn(quota());
    let r = hub
        .run_turn(chat_with_options(
            "a",
            json!({"instance_id": "second", "model": "opus"}),
            false,
        ))
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "first");
    assert_eq!(r["selected"]["model"], "sonnet");
    assert_eq!(r["pin_fallback"]["dropped_options"], json!(["Fast mode"]));
    assert_eq!(
        r["pin_fallback"]["note"],
        "Your chosen account Tool (second) is out of quota; switched to Tool (first) sonnet instead; Fast mode isn't available there."
    );
    // Opus was asked with the explicit Off; Sonnet was asked with no option at all.
    let second_requests = factory.account("second").requests();
    assert_eq!(second_requests.len(), 1);
    assert_eq!(
        second_requests[0].options.as_ref().unwrap().fast_mode,
        Some(false)
    );
    let first_requests = factory.account("first").requests();
    assert_eq!(first_requests.len(), 1);
    assert!(
        first_requests[0].options.is_none(),
        "{:?}",
        first_requests[0].options
    );

    // Before the turn: the account is already blocked, so admission falls back at once.
    let r = hub
        .run_turn(chat_with_options(
            "b",
            json!({"instance_id": "second", "model": "opus"}),
            true,
        ))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "first");
    assert_eq!(r["selected"]["model"], "sonnet");
    assert_eq!(r["pin_fallback"]["dropped_options"], json!(["Fast mode"]));
    assert!(r["pin_fallback"]["note"]
        .as_str()
        .unwrap()
        .ends_with("Fast mode isn't available there."));
    // A pinned turn that stays on its model keeps its options: Opus is asked for Fast mode.
    let (_factory, hub) = pinned_hub(&dir.path().join("fresh"), &["sonnet", "opus"]);
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "sonnet"}, {"instance_id": "second", "model": "opus"}]
    }})))
    .unwrap();
    let r = hub
        .run_turn(chat_with_options(
            "c",
            json!({"instance_id": "second", "model": "opus"}),
            true,
        ))
        .unwrap();
    assert_eq!(r["selected"]["instance_id"], "second");
    assert!(r.get("pin_fallback").is_none());
    // The pin itself still has to be an option the pinned model supports.
    let err = hub
        .run_turn(chat_with_options(
            "d",
            json!({"instance_id": "first", "model": "sonnet"}),
            true,
        ))
        .unwrap_err();
    assert!(err.message.contains("not an option of this model"), "{err}");
}

/// A hub with `first` and `second` (models `m` and `m2`) and the given Orchestrator chain and
/// decision engine.
fn hub_with(
    dir: &std::path::Path,
    chain: Value,
    decisions: Option<Arc<dyn tamma_decide::DecisionEngine>>,
) -> Arc<ProviderHub> {
    let sink: EventSink = Arc::new(|_| {});
    let mut hub = ProviderHub::open(
        HubConfig {
            secrets: None,
            providers_dir: dir.join("providers"),
            factory: ScriptedFactory::new(),
            clock: Arc::new(SystemClock),
            ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
            default_mcp_servers: Vec::new(),
            env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
            sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
        },
        sink,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    )
    .unwrap();
    if let Some(d) = decisions {
        hub.decisions = d;
    }
    let hub = Arc::new(hub);
    for id in ["first", "second"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": id, "account_home": "isolated",
            "display_name": "Tool", "models": ["m", "m2"],
            "credential": {"source": "inline", "value": "test-token"},
        })))
        .unwrap();
    }
    hub.set_chain(spec(json!({ "chain": chain }))).unwrap();
    hub
}

fn strict(wf: &str, instance: &str, model: &str) -> tamma_providers::hub::TurnSpec {
    let mut s = chat(wf, Some(json!({"instance_id": instance, "model": model})));
    s.strict_pin = true;
    s
}

/// A strict pin (a settle vote) runs on its account and model even when the Orchestrator
/// chain's role policy would not admit them: no other role's chain filters it.
#[test]
fn a_strict_pin_is_not_filtered_by_the_orchestrator_chain() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub_with(
        dir.path(),
        json!({
            "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
            "policy": {"role_models": {"allow": [], "deny": ["claude/m2"]}},
            "entries": [{"instance_id": "first", "model": "m"}]
        }),
        None,
    );
    // Without strict, the policy keeps the turn off `second/m2`.
    let loose = hub.run_turn(chat(
        "loose",
        Some(json!({"instance_id": "second", "model": "m2"})),
    ));
    assert!(
        loose
            .as_ref()
            .map_or(true, |v| v["selected"]["model"] != "m2"),
        "{loose:?}"
    );
    let v = hub.run_turn(strict("vote", "second", "m2")).unwrap();
    assert_eq!(
        (&v["selected"]["instance_id"], &v["selected"]["model"]),
        (&json!("second"), &json!("m2")),
        "{v}"
    );
}

/// P3 model sizing in Act mode: Jev always judges the task small.
#[derive(Debug)]
struct SizesSmall;

impl tamma_decide::DecisionEngine for SizesSmall {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        if point.id == "P3" {
            point.mode = tamma_decide::DecisionMode::Act;
            point.thresholds = [("small".into(), 0.9), ("large".into(), 0.9)].into();
        }
    }

    fn role_model_pair(&self, role: &str) -> Option<(String, String)> {
        (role == "orchestrator").then(|| ("m".into(), "m2".into()))
    }

    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        let small = 0.99;
        let mut result = tamma_decide::RulesEngine.evaluate(point, state);
        result.answers.insert(
            "complexity".into(),
            tamma_decide::Answer::Score {
                score: 1.0 - small,
                confidence: small,
                probabilities: [("0".into(), small), ("1".into(), 1.0 - small)].into(),
            },
        );
        let candidate = point.map_action.unwrap()(point, &result.answers).unwrap();
        result.engine = "jev".into();
        result.fallback_reason = None;
        result.chosen_action = candidate.action;
        result
    }
}

/// Model sizing never moves a pinned turn off its model: a strict pin to `m2` stays on `m2`
/// while the same unpinned turn is sized down to `m`.
#[test]
fn model_sizing_never_swaps_a_pinned_model() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub_with(
        dir.path(),
        json!({
            "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
            "entries": [{"instance_id": "first", "model": "m2"}, {"instance_id": "first", "model": "m"}]
        }),
        Some(Arc::new(SizesSmall)),
    );
    let sized = hub.run_turn(chat("sized", None)).unwrap();
    assert_eq!(sized["selected"]["model"], "m", "sizing is active: {sized}");
    let v = hub.run_turn(strict("vote", "first", "m2")).unwrap();
    assert_eq!(
        (&v["selected"]["instance_id"], &v["selected"]["model"]),
        (&json!("first"), &json!("m2")),
        "{v}"
    );
    // A message-box pin (not strict) keeps its model too.
    let v = hub
        .run_turn(chat(
            "picked",
            Some(json!({"instance_id": "first", "model": "m2"})),
        ))
        .unwrap();
    assert_eq!(v["selected"]["model"], "m2", "{v}");
}
