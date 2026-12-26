//! When an account runs out of usage: agents move to the next ranked account on their own and
//! the move is recorded (account ids only); Tamma's chat does the same and its completed turn
//! carries the note it opens with (`quota_fallback`); a turn that offers the switch instead
//! (`QuotaSwitch::Offer`, no longer the chat's) says why and until when; an unattended folder falls back on its own; the routing
//! dry run marks the used-up account and shows the fallback; and the used-up state ends at the
//! reset time.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::{
    ApprovalDecision, ApprovalHandler, ApprovalRequest, CollectingSink, ErrorKind, FnApprovals,
    ProviderError, TurnEvent, TurnExecutionContext, TurnOutcome,
};
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::hub::HandoffStep;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const FELL_BACK: &str = "PROVIDER_FAILOVER.QUOTA.FELL_BACK";
const OFFERED: &str = "PROVIDER_FAILOVER.QUOTA.SWITCH_OFFERED";

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    clock: Arc<ManualClock>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl Rig {
    /// Claude accounts `a`, `b` (in that order) ranked for agents and for the chat. Each
    /// account's label is an email, which must never reach a fallback record.
    fn new() -> Rig {
        Rig::with("claude")
    }

    /// [`Rig::new`] with `b` on driver `b_driver` (an `…Api` driver is billed per request).
    fn with(b_driver: &str) -> Rig {
        tamma_providers::limits::set_local_offset_secs(0);
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let factory = ScriptedFactory::new();
        let clock = Arc::new(ManualClock::new(T0));
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    secrets: None,
                    providers_dir: dir.path().join("providers"),
                    factory: factory.clone(),
                    clock: clock.clone(),
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: Vec::new(),
                    env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
                },
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        for (id, driver) in [("a", "claude"), ("b", b_driver)] {
            let account = if driver.ends_with("Api") {
                json!({
                    "instance_id": id, "driver": driver, "models": ["m"],
                    "credential": {"source": "inline", "value": "test-token"},
                })
            } else {
                json!({
                    "instance_id": id, "driver": driver, "account": format!("{id}@example.com"),
                    "account_home": "isolated", "display_name": "Tool", "models": ["m"],
                })
            };
            hub.register(spec(account)).unwrap();
        }
        let entries =
            json!([{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}]);
        hub.set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"}, "entries": entries,
        }})))
        .unwrap();
        hub.set_chain(spec(json!({"chain": {
            "id": "chat", "scope": {"role": "orchestrator"}, "entries": entries,
        }})))
        .unwrap();
        Rig {
            _dir: dir,
            factory,
            hub,
            clock,
            events,
        }
    }

    fn agent_turn(&self, wf: &str) -> Value {
        self.hub
            .run_turn(spec(
                json!({"workflow_id": wf, "role": "coder", "input": "work"}),
            ))
            .unwrap()
    }

    fn chat_turn(&self) -> Value {
        self.hub
            .run_turn(spec(json!({
                "workflow_id": "orc-shop", "role": "orchestrator", "input": "hello",
                "quota_switch": "offer",
            })))
            .unwrap()
    }

    /// Tamma's chat turn as the chat runs it: it falls back on its own.
    fn auto_chat_turn(&self) -> Value {
        self.hub
            .run_turn(spec(json!({
                "workflow_id": "orc-shop", "role": "orchestrator", "input": "hello",
                "quota_switch": "automatic",
            })))
            .unwrap()
    }

    fn accept(&self, offer: &Value) -> Result<Value, tamma_providers::HubError> {
        self.hub.accept_switch(spec(offer.clone()))
    }

    fn simulate(&self, role: &str) -> Value {
        self.hub.simulate(spec(json!({"role": role}))).unwrap()
    }

    fn of(&self, ty: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == ty)
            .map(|e| e.payload.clone())
            .collect()
    }

    fn turns(&self, id: &str) -> u32 {
        self.factory.account(id).counters().turns
    }
}

fn weekly_out(resets: i64) -> ProviderError {
    ProviderError::quota("weekly", WindowKind::Weekly, Some(resets))
}

/// A fallback record carries account ids, models, window and reset time: no label or email.
fn assert_ids_only(event: &Value) {
    let text = event.to_string();
    assert!(!text.contains("@example.com"), "{text}");
    assert!(event.get("account").is_none(), "{text}");
}

#[test]
fn an_agent_falls_back_to_the_next_account_and_the_move_is_recorded() {
    let rig = Rig::new();
    let resets = T0 + 3 * HOUR;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));
    let r = rig.agent_turn("wf-dev");
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");

    let moved = rig.of(FELL_BACK);
    assert_eq!(moved.len(), 1, "{moved:?}");
    let m = &moved[0];
    assert_eq!(m["workflowId"], "wf-dev");
    assert_eq!(m["role"], "developer");
    assert_eq!(m["mode"], "automatic");
    assert_eq!(m["fromAccountId"], "a");
    assert_eq!(m["toAccountId"], "b");
    assert_eq!(m["window"], "weekly");
    assert_eq!(m["resetsAt"], resets);
    assert_ids_only(m);

    // A new piece of work starts past the used-up account, and that is recorded too.
    let r = rig.agent_turn("wf-review");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let moved = rig.of(FELL_BACK);
    let second = moved
        .iter()
        .find(|m| m["workflowId"] == "wf-review")
        .unwrap();
    assert_eq!(
        (&second["fromAccountId"], &second["toAccountId"]),
        (&json!("a"), &json!("b"))
    );
    assert_ids_only(second);
    assert!(rig.of(OFFERED).is_empty());
    // The turn record says where in the ranking it ran and why the account ahead was passed.
    let recorded = rig.of(tamma_providers::events::TURN_USAGE_RECORDED);
    let rec = recorded.last().unwrap();
    assert_eq!(rec["account_id"], "b", "{rec}");
    assert_eq!(rec["rank_position"], 1, "{rec}");
    assert_eq!(rec["fallback_reason"], "quota_exhausted", "{rec}");
}

/// Tamma's chat runs out: it continues on the next ranked account on its own, records the move
/// for the status bar (automatic, ids only), and its turn carries the note the reply opens
/// with. Nothing is offered.
#[test]
fn the_chat_falls_back_on_its_own_and_carries_the_note() {
    let rig = Rig::new();
    assert_eq!(rig.auto_chat_turn()["selected"]["instance_id"], "a");
    let resets = T0 + 3 * 24 * HOUR + 4 * HOUR + 59 * MIN;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));

    let r = rig.auto_chat_turn();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(
        r["quota_fallback"]["note"],
        format!(
            "Tool (a@example.com) is out until {}; continuing on Tool (b@example.com).",
            tamma_providers::limits::local_time_label_at(resets, 0)
        ),
        "{r}"
    );
    assert!(rig.of(OFFERED).is_empty(), "{:?}", rig.of(OFFERED));
    let moved = rig.of(FELL_BACK);
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(moved[0]["mode"], "automatic");
    assert_eq!(
        (&moved[0]["fromAccountId"], &moved[0]["toAccountId"]),
        (&json!("a"), &json!("b"))
    );
    assert_ids_only(&moved[0]);
    // The next reply stays on `b` and carries no note: the move was told once.
    let r = rig.auto_chat_turn();
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert!(r.get("quota_fallback").is_none(), "{r}");
}

/// Every ranked account is out: the chat stops with the real reason and no account to switch
/// to.
#[test]
fn the_chat_with_no_account_left_stops_with_the_reason_and_no_offer() {
    let rig = Rig::new();
    let resets = T0 + 2 * HOUR;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));
    rig.factory.account("b").fail_next_turn(weekly_out(resets));
    let r = rig.auto_chat_turn();
    assert_ne!(r["status"], "completed", "{r}");
    assert_ne!(r["suspension"]["reason"], "switch_offered", "{r}");
    let q = &r["quota"];
    assert!(
        q["message"]
            .as_str()
            .unwrap()
            .contains("out of weekly usage until"),
        "{r}"
    );
    assert!(q["switch_to"].is_null(), "{r}");
    assert!(rig.of(OFFERED).is_empty(), "{:?}", rig.of(OFFERED));
}

#[test]
fn the_chat_says_why_and_offers_the_switch_but_never_switches_on_its_own() {
    let rig = Rig::new();
    // First reply runs on `a`, the first ranked account.
    assert_eq!(rig.chat_turn()["selected"]["instance_id"], "a");
    let resets = T0 + 3 * 24 * HOUR + 4 * HOUR + 59 * MIN;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));

    let r = rig.chat_turn();
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(r["suspension"]["reason"], "switch_offered", "{r}");
    let q = &r["quota"];
    assert_eq!(q["account_id"], "a", "{r}");
    assert_eq!(q["provider"], "Claude");
    assert_eq!(q["window"], "weekly");
    assert_eq!(q["resets_at_ms"], resets);
    assert_eq!(
        q["message"],
        format!(
            "Claude is out of weekly usage until {}.",
            tamma_providers::limits::local_time_label_at(resets, 0)
        )
    );
    assert_eq!(q["switch_to"]["instance_id"], "b", "{r}");
    let offer_id = q["switch_to"]["offer_id"].as_str().unwrap().to_owned();
    assert_eq!(q["workflow_id"], "orc-shop");
    assert_eq!(rig.turns("b"), 0, "the chat must not switch on its own");
    assert!(rig.of(FELL_BACK).is_empty(), "{:?}", rig.of(FELL_BACK));
    let offered = rig.of(OFFERED);
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert_eq!(
        (&offered[0]["fromAccountId"], &offered[0]["toAccountId"]),
        (&json!("a"), &json!("b"))
    );
    assert_eq!(offered[0]["resetsAt"], resets);
    assert_ids_only(&offered[0]);

    // Asked again, it still offers instead of moving.
    let again = rig.chat_turn();
    assert_eq!(again["status"], "suspended", "{again}");
    assert_eq!(again["quota"]["switch_to"]["instance_id"], "b");
    assert_eq!(
        again["quota"]["switch_to"]["offer_id"], offer_id,
        "the same offer keeps its id"
    );
    assert_eq!((rig.turns("a"), rig.turns("b")), (2, 0));

    // An offer for another account is refused and changes nothing.
    let wrong = rig
        .accept(&json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "a", "model": "m"}))
        .unwrap_err();
    assert_eq!(
        wrong.data.as_ref().unwrap()["reason"],
        "switch_offer_changed"
    );

    // The person accepts: the chat moves to `b` and stays there.
    let accepted = rig
        .accept(&json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "b", "model": "m"}))
        .unwrap();
    assert_eq!(accepted["selected"]["instance_id"], "b", "{accepted}");
    let moved = rig.of(FELL_BACK);
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(moved[0]["mode"], "accepted");
    assert_ids_only(&moved[0]);
    for _ in 0..2 {
        let r = rig.chat_turn();
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    }
    // Nothing left to accept.
    assert!(rig
        .accept(&json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "b", "model": "m"}))
        .is_err());
}

#[test]
fn the_first_chat_turn_on_a_used_up_first_account_offers_instead_of_switching() {
    let rig = Rig::new();
    let resets = T0 + 5 * HOUR;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));
    // An agent used `a` up and moved to `b`; the chat has not run yet.
    rig.agent_turn("wf-dev");
    let b_turns = rig.turns("b");

    let r = rig.chat_turn();
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(r["suspension"]["reason"], "switch_offered", "{r}");
    let q = &r["quota"];
    assert_eq!(q["account_id"], "a", "{r}");
    assert_eq!(q["resets_at_ms"], resets, "{r}");
    assert_eq!(q["switch_to"]["instance_id"], "b", "{r}");
    assert_eq!(
        rig.turns("b"),
        b_turns,
        "the chat must not switch on its own"
    );
    assert!(
        rig.of(FELL_BACK)
            .iter()
            .all(|m| m["workflowId"] != "orc-shop"),
        "{:?}",
        rig.of(FELL_BACK)
    );
    let offered = rig.of(OFFERED);
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert_eq!(
        (&offered[0]["fromAccountId"], &offered[0]["toAccountId"]),
        (&json!("a"), &json!("b"))
    );

    // Accepted, it moves like the offer on a running conversation.
    let offer_id = q["switch_to"]["offer_id"].clone();
    let accepted = rig
        .accept(&json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "b", "model": "m"}))
        .unwrap();
    assert_eq!(accepted["selected"]["instance_id"], "b", "{accepted}");
    let r = rig.chat_turn();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
}

#[test]
fn accepting_takes_only_the_offer_shown_with_its_exact_model_and_the_turns_output_cap() {
    // `b` is billed per request under a hard daily cap: it can take a capped turn only.
    let rig = Rig::with("anthropicApi");
    rig.hub
        .budget_set(spec(json!({
            "prices": {"version": "2026-11", "models": {"m": {"input_per_mtok": 3_000_000, "output_per_mtok": 15_000_000}}},
            "scope": "global", "period": "daily", "hard_limit_micros": 1_000_000,
        })))
        .unwrap();
    let capped = || {
        rig.hub
            .run_turn(spec(json!({
                "workflow_id": "orc-shop", "role": "orchestrator", "input": "hello",
                "quota_switch": "offer", "max_output_tokens": 1000,
            })))
            .unwrap()
    };
    assert_eq!(capped()["selected"]["instance_id"], "a");
    rig.factory
        .account("a")
        .fail_next_turn(weekly_out(T0 + 5 * HOUR));
    let r = capped();
    assert_eq!(r["suspension"]["reason"], "switch_offered", "{r}");
    let offer_id = r["quota"]["switch_to"]["offer_id"].clone();
    assert!(offer_id.is_string(), "{r}");

    let refused = |offer: Value| {
        let e = rig.accept(&offer).unwrap_err();
        assert_eq!(
            e.data.as_ref().unwrap()["reason"],
            "switch_offer_changed",
            "{offer}"
        );
    };
    // No model is the empty model, not "any".
    refused(json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "b"}));
    refused(
        json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "b", "model": "n"}),
    );
    // An offer that is not the one standing.
    refused(
        json!({"workflow_id": "orc-shop", "offer_id": "an-older-offer", "instance_id": "b", "model": "m"}),
    );
    assert_eq!(rig.turns("b"), 0);

    // The offer shown, with the turn's own output cap: the capped account takes it.
    let accepted = rig
        .accept(&json!({"workflow_id": "orc-shop", "offer_id": offer_id, "instance_id": "b", "model": "m"}))
        .unwrap();
    assert_eq!(accepted["selected"]["instance_id"], "b", "{accepted}");
    assert_eq!(capped()["selected"]["instance_id"], "b");
}

#[test]
fn an_unattended_folder_falls_back_on_its_own_and_records_it() {
    let rig = Rig::new();
    rig.hub.set_unattended(true);
    assert_eq!(rig.chat_turn()["selected"]["instance_id"], "a");
    rig.factory
        .account("a")
        .fail_next_turn(weekly_out(T0 + 5 * HOUR));
    let r = rig.chat_turn();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert!(rig.of(OFFERED).is_empty());
    let moved = rig.of(FELL_BACK);
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert_eq!(moved[0]["mode"], "automatic");
    assert_eq!(moved[0]["role"], "orchestrator");
}

#[test]
fn the_dry_run_marks_the_used_up_account_and_shows_the_fallback_real_routing_uses() {
    let rig = Rig::new();
    let resets = T0 + 2 * HOUR;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));
    rig.agent_turn("wf-1");

    let sim = rig.simulate("coder");
    assert_eq!(sim["dry_run"], true);
    assert_eq!(sim["selected"]["instance_id"], "b", "{sim}");
    let out = sim["exhausted"].as_array().unwrap();
    assert_eq!(out.len(), 1, "{sim}");
    assert_eq!(out[0]["instance_id"], "a");
    assert_eq!(out[0]["window"], "weekly");
    assert_eq!(out[0]["resets_at_ms"], resets);
    assert_eq!(sim["fallback"]["instance_id"], "b", "{sim}");
    assert_eq!(sim["fallback"]["instead_of"], "a", "{sim}");

    // A real turn does what the dry run said.
    let r = rig.agent_turn("wf-2");
    assert_eq!(r["selected"]["instance_id"], sim["selected"]["instance_id"]);
    // The chat's dry run shows the same account it would offer.
    assert_eq!(rig.simulate("orchestrator")["fallback"]["instance_id"], "b");
}

#[test]
fn the_used_up_state_ends_at_the_reset_time() {
    let rig = Rig::new();
    let resets = T0 + HOUR;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));
    rig.agent_turn("wf-1");
    let before = rig.simulate("coder");
    assert_eq!(before["selected"]["instance_id"], "b", "{before}");
    assert_eq!(before["exhausted"].as_array().unwrap().len(), 1);

    rig.clock.set(resets - 1);
    assert_eq!(rig.simulate("coder")["selected"]["instance_id"], "b");

    rig.clock.set(resets + 1);
    let after = rig.simulate("coder");
    assert_eq!(after["selected"]["instance_id"], "a", "{after}");
    assert_eq!(after["exhausted"], json!([]), "{after}");
    assert_eq!(after["fallback"], Value::Null, "{after}");
    // Real routing agrees, and a turn that succeeds clears the block for good.
    let r = rig.agent_turn("wf-2");
    assert_eq!(r["selected"]["instance_id"], "a", "{r}");
    assert_eq!(rig.simulate("coder")["selected"]["instance_id"], "a");
}

#[test]
fn empty_output_zero_work_turn_fails_over_immediately_to_next_account() {
    let rig = Rig::new();
    // Register a second vendor (`codex`) alongside `a` (`claude`) so failover obeys the
    // same-company sibling subscription policy while rotating immediately across providers.
    rig.hub
        .register(spec(json!({
            "instance_id": "codex-b",
            "driver": "codex",
            "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "review",
            "scope": {"role": "reviewer"},
            "entries": [
                {"instance_id": "a", "model": "m"},
                {"instance_id": "codex-b", "model": "m"}
            ],
        }})))
        .unwrap();
    // Account `a` returns a silent empty completion with zero output/reasoning tokens and no tools.
    rig.factory.account("a").next_turn(
        serde_json::from_value(json!({
            "output": "   ",
            "usage": {"input_tokens": 120, "output_tokens": 0, "reasoning_tokens": 0}
        }))
        .unwrap(),
    );
    rig.factory.account("codex-b").next_turn(
        serde_json::from_value(json!({
            "output": "{\"verdict\":\"approve\",\"issues\":[]}",
            "usage": {"input_tokens": 120, "output_tokens": 24, "reasoning_tokens": 0}
        }))
        .unwrap(),
    );
    let r = rig
        .hub
        .run_turn(spec(json!({
            "role": "reviewer",
            "workflow_id": "wf-empty-failover",
            "input": "Review this plan.",
            "allowed_tools": [],
        })))
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(
        r["selected"]["instance_id"], "codex-b",
        "empty zero-work output from `a` must rotate immediately to `codex-b`: {r}"
    );
    assert!(
        r["output"]
            .as_str()
            .unwrap_or("")
            .contains("\"verdict\":\"approve\""),
        "{r}"
    );
    assert_eq!(rig.turns("a"), 1);
    assert_eq!(rig.turns("codex-b"), 1);
}

#[test]
fn empty_output_never_replays_unrestricted_tool_using_turn() {
    let rig = Rig::new();
    rig.hub
        .register(spec(json!({
            "instance_id": "codex-b",
            "driver": "codex",
            "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding-multi",
            "scope": {"role": "coder"},
            "entries": [
                {"instance_id": "a", "model": "m"},
                {"instance_id": "codex-b", "model": "m"}
            ],
        }})))
        .unwrap();
    // An unrestricted coder turn may have edited files via tools without printing text.
    rig.factory.account("a").next_turn(
        serde_json::from_value(json!({
            "output": "",
            "usage": {"input_tokens": 120, "output_tokens": 0, "reasoning_tokens": 0}
        }))
        .unwrap(),
    );
    let r = rig
        .hub
        .run_turn(spec(json!({
            "role": "coder",
            "workflow_id": "wf-no-tool-replay",
            "input": "Apply the patch.",
        })))
        .unwrap();
    // An empty reply is a failed turn, never a finished one: the step does not advance on it.
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(
        r["error"]["message"],
        "provider completed with an empty reply"
    );
    assert_eq!(r["error"]["outcome_uncertain"], true, "{r}");
    assert_eq!(r["selected"]["instance_id"], "a", "{r}");
    assert_eq!(rig.turns("a"), 1);
    assert_eq!(
        rig.turns("codex-b"),
        0,
        "unrestricted tool-capable turn must NEVER be replayed on another account"
    );
}

/// A turn that spends tokens on one account and then falls back records each account's spend
/// once: the used-up account's last running total, and the fallback's own usage.
#[test]
fn a_used_up_attempt_and_its_fallback_each_record_their_own_tokens() {
    use tamma_providers::driver::{CollectingSink, ErrorKind, TokenUsage, TurnExecutionContext};
    use tamma_providers::drivers::InteractiveTurn;

    let rig = Rig::new();
    let so_far = |input, output| TokenUsage {
        input_tokens: input,
        output_tokens: output,
        ..TokenUsage::default()
    };
    rig.factory
        .account("a")
        .next_interactive_turn(InteractiveTurn {
            usage_so_far: vec![so_far(5, 1), so_far(9, 3)],
            fail: Some(ErrorKind::QuotaExhausted),
            ..Default::default()
        });
    rig.factory.account("b").next_turn(
        serde_json::from_value(json!({
            "output": "done", "usage": {"input_tokens": 20, "output_tokens": 4},
        }))
        .unwrap(),
    );
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let r = rig
        .hub
        .run_turn_streaming(
            spec(json!({"workflow_id": "wf-spent", "role": "coder", "input": "work"})),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");

    let records = rig.of("COST.TURN.RECORDED");
    let spent: Vec<_> = records
        .iter()
        .map(|r| {
            (
                r["account_id"].as_str().unwrap(),
                r["tokens"]["input"].clone(),
                r["tokens"]["output"].clone(),
            )
        })
        .collect();
    assert_eq!(
        spent,
        [("a", json!(9), json!(3)), ("b", json!(20), json!(4))],
        "{records:?}"
    );
    assert_ne!(records[0]["turn_id"], records[1]["turn_id"], "{records:?}");
}

/// What an attempt spent is taken when it ends, so a fallback that fails without reporting any
/// usage records nothing: it never records the used-up attempt's tokens a second time.
#[test]
fn a_fallback_that_reports_no_usage_never_records_the_previous_attempts_tokens() {
    use tamma_providers::driver::{
        CollectingSink, ErrorKind, ProviderError, TokenUsage, TurnExecutionContext,
    };
    use tamma_providers::drivers::InteractiveTurn;

    let rig = Rig::new();
    rig.factory
        .account("a")
        .next_interactive_turn(InteractiveTurn {
            usage_so_far: vec![TokenUsage {
                input_tokens: 9,
                output_tokens: 3,
                ..TokenUsage::default()
            }],
            fail: Some(ErrorKind::QuotaExhausted),
            ..Default::default()
        });
    rig.factory
        .account("b")
        .fail_next_turn(ProviderError::new(ErrorKind::Unavailable, "b is down"));
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let r = rig
        .hub
        .run_turn_streaming(
            spec(json!({"workflow_id": "wf-none-after", "role": "coder", "input": "work"})),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    let tried: Vec<_> = r["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["instance_id"].as_str().unwrap())
        .collect();
    assert_eq!(tried, ["a", "b"], "{r}");

    let records = rig.of("COST.TURN.RECORDED");
    let spent: Vec<_> = records
        .iter()
        .map(|r| {
            (
                r["account_id"].as_str().unwrap(),
                r["tokens"]["input"].clone(),
                r["tokens"]["output"].clone(),
            )
        })
        .collect();
    assert_eq!(spent, [("a", json!(9), json!(3))], "{records:?}");
}

/// Registering an account starts model discovery on its own thread, so discovery (or a usage
/// probe) can reach an account before the turn a test armed a hook for. The turn hook waits for
/// the turn: forcing a discovery and a probe onto `a` first leaves it armed until `a`'s turn.
#[test]
fn a_turn_hook_waits_for_the_turn_when_discovery_reaches_the_account_first() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let rig = Rig::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !rig
        .of("PROVIDER.ACCOUNT.MODELS_REFRESHED")
        .iter()
        .any(|e| e["accountId"] == "a")
    {
        assert!(std::time::Instant::now() < deadline, "catalog for a");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let a = rig.factory.account("a");
    // The turn count the hook saw: the scripted turn counts itself after its hook runs.
    let seen_in_turn = Arc::new(AtomicU32::new(u32::MAX));
    let seen = seen_in_turn.clone();
    let counted = a.clone();
    a.during_next_turn(move || seen.store(counted.counters().turns, Ordering::SeqCst));

    let discoveries = a.counters().discoveries;
    rig.clock.advance(MIN);
    rig.hub.models_view_for(None, Some("a"), None, true);
    assert_eq!(a.counters().discoveries, discoveries + 1);
    let probes = a.counters().probes;
    let _ = rig.hub.probe("a");
    assert_eq!(a.counters().probes, probes + 1);
    assert_eq!(seen_in_turn.load(Ordering::SeqCst), u32::MAX);

    rig.agent_turn("wf-turn-hook");
    assert_eq!(rig.turns("a"), 1);
    assert_eq!(seen_in_turn.load(Ordering::SeqCst), 0);
}

#[test]
fn error_after_tool_activity_never_rotates_to_fallback_account() {
    let rig = Rig::new();
    rig.hub
        .register(spec(json!({
            "instance_id": "codex-b",
            "driver": "codex",
            "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding",
            "scope": {"role": "coder"},
            "entries": [
                {"instance_id": "a", "model": "m"},
                {"instance_id": "codex-b", "model": "m"}
            ],
        }})))
        .unwrap();

    // Simulate a streaming turn where a tool call ran on account `a` before an error occurred.
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let sink = exec.sink.clone();
    let hub = rig.hub.clone();
    rig.factory.account("a").during_next_turn(move || {
        let switched = hub
            .switch_route(tamma_providers::hub::SwitchRouteSpec {
                workflow_id: "wf-no-error-rotate-after-tool".into(),
                project_id: "project".into(),
                role: "coder".into(),
                stage_id: None,
                target_instance_id: Some("codex-b".into()),
                target_model: Some("m".into()),
                next_fallback: false,
                allow_outside_fallback: false,
                authorized_kind: None,
                context: None,
            })
            .unwrap();
        assert_eq!(switched["scheduled_for_next_turn"], true);
        sink.on_event(TurnEvent::ToolCallStarted {
            call_id: "tool-1".into(),
            name: "bash".into(),
            input: json!({"cmd": "echo hi"}),
            tool_set: None,
        });
    });
    // An error after tools ran that says nothing about how far the turn got (not a used-up
    // account, which hands over: see `quota_mid_work_continues_the_same_task_on_the_next_account`).
    rig.factory.account("a").fail_next_turn(ProviderError::new(
        ErrorKind::Unknown,
        "the tool crashed mid-turn after a tool call",
    ));

    let r = rig
        .hub
        .run_turn_streaming(
            spec(json!({
                "role": "coder",
                "workflow_id": "wf-no-error-rotate-after-tool", "project_id": "project",
                "input": "Edit the file.",
            })),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["reconcile_required"], true, "{r}");
    assert_eq!(r["error"]["outcome_uncertain"], true, "{r}");
    assert_eq!(rig.turns("a"), 1);
    assert_eq!(
        rig.turns("b"),
        0,
        "failed turn after tool activity must NEVER rotate onto fallback account"
    );
    assert_eq!(
        rig.turns("codex-b"),
        0,
        "failed turn after tool activity must NEVER rotate onto fallback account"
    );
    let next = rig
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-no-error-rotate-after-tool", "project_id": "project",
            "role": "coder", "input": "Inspect the workspace before proceeding."
        })))
        .unwrap();
    assert_eq!(next["selected"]["instance_id"], "codex-b");
    let requests = rig.factory.account("codex-b").requests();
    // A failure nobody can explain records no stopped attempt, and this is another request
    // anyway: the next account is never told the earlier one was "already started". The
    // switch carried no context, so nothing is injected at all (no empty block, #525).
    assert!(requests[0].handoff.is_none(), "{:?}", requests[0].handoff);
    assert!(!requests[0].input.contains("Edit the file."));
}

/// A Git checkout for a turn's working folder: one committed file on branch `step-2`.
fn checkout() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::path::PathBuf::from(tamma_core::paths::simplified(
        &dir.path().canonicalize().unwrap(),
    ));
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .current_dir(&root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q", "-b", "step-2"]);
    std::fs::write(root.join("lib.rs"), "fn a() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    (dir, root)
}

/// What account `a` does before it stops with `error`: edits a file, creates one, runs the tests.
fn work_then_stop(
    rig: &Rig,
    root: &std::path::Path,
    exec: &TurnExecutionContext,
    error: ProviderError,
) {
    let sink = exec.sink.clone();
    let root = root.to_owned();
    rig.factory.account("a").during_next_turn(move || {
        std::fs::write(root.join("lib.rs"), "fn a() { b() }\n").unwrap();
        std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
        sink.on_event(TurnEvent::ToolCallStarted {
            call_id: "1".into(),
            name: "Edit".into(),
            input: json!({"file_path": root.join("lib.rs")}),
            tool_set: None,
        });
        sink.on_event(TurnEvent::ToolCallCompleted {
            call_id: "1".into(),
            output: String::new(),
            is_error: false,
            exit_code: None,
        });
        sink.on_event(TurnEvent::ToolCallStarted {
            call_id: "2".into(),
            name: "Bash".into(),
            input: json!({"command": "cargo test"}),
            tool_set: None,
        });
        sink.on_event(TurnEvent::ToolCallCompleted {
            call_id: "2".into(),
            output: "\ntest result: ok. 3 passed\n".into(),
            is_error: false,
            exit_code: None,
        });
    });
    rig.factory.account("a").fail_next_turn(error);
}

fn coder_turn(wf: &str, root: &std::path::Path, input: &str) -> tamma_providers::hub::TurnSpec {
    let mut s: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": wf, "project_id": "project", "role": "coder", "input": input,
    }));
    s.cwd = Some(root.to_owned());
    s
}

fn handed_over(rig: &Rig, id: &str) -> (String, String) {
    let requests = rig.factory.account(id).requests();
    let last = requests.last().unwrap();
    let handoff = last.handoff.as_ref().expect("a handoff");
    (last.input.clone(), handoff.framed_prompt(&last.input))
}

/// What the account that continues is told, whatever lineage carried it.
fn assert_told_to_continue(prompt: &str) {
    for told in [
        "This same request was already started by a (m)",
        "the account ran out of usage",
        "Continue the task from where it stopped, in the same working folder",
        "Do not start over",
        "Branch: step-2",
        "M lib.rs",
        "?? b.rs",
        "- Edit ",
        "- Bash cargo test → test result: ok. 3 passed",
    ] {
        assert!(prompt.contains(told), "missing {told:?} in:\n{prompt}");
    }
}

#[test]
fn quota_mid_work_continues_the_same_task_on_the_next_account() {
    let rig = Rig::new();
    let (_dir, root) = checkout();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    work_then_stop(&rig, &root, &exec, weekly_out(T0 + 5 * HOUR));
    // `b` starts only after `a`'s turn returned: the step never runs twice at once.
    let a_turns = {
        let rig_factory = rig.factory.clone();
        let seen = Arc::new(Mutex::new(None));
        let s = seen.clone();
        rig.factory.account("b").during_next_turn(move || {
            *s.lock().unwrap() = Some(rig_factory.account("a").counters().turns)
        });
        seen
    };

    let r = rig
        .hub
        .run_turn_streaming(coder_turn("wf-continue", &root, "Implement step 2."), &exec)
        .unwrap();

    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(r["attempts"][0]["outcome"], "failed", "{r}");
    assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1));
    assert_eq!(*a_turns.lock().unwrap(), Some(1));
    let (input, prompt) = handed_over(&rig, "b");
    // The whole request again, in the same folder, with what `a` did.
    assert!(input.ends_with("Implement step 2."), "{input}");
    assert!(input.contains(&root.display().to_string()), "{input}");
    assert_told_to_continue(&prompt);
    // `a`'s edits stay where it left them.
    assert_eq!(
        std::fs::read_to_string(root.join("lib.rs")).unwrap(),
        "fn a() { b() }\n"
    );
    assert!(root.join("b.rs").exists());

    let events = rig.events.lock().unwrap();
    let prepared = events
        .iter()
        .find(|e| e.event_type == "CONTEXT_HANDOFF.PREPARE.SUCCEEDED")
        .expect("handoff prepared");
    // The handoff names the account the work came from (`b` is handed `a`'s run).
    assert_eq!(
        prepared.payload["fromInstanceId"], "a",
        "{}",
        prepared.payload
    );
    assert_eq!(
        prepared.payload["targetInstanceId"], "b",
        "{}",
        prepared.payload
    );
    let continues = &prepared.payload["continues"];
    assert_eq!(continues["fromInstanceId"], "a", "{continues}");
    assert_eq!(continues["reason"], "quota_exhausted", "{continues}");
    assert_eq!(continues["branch"], "step-2", "{continues}");
    assert_eq!(continues["filesChanged"], 2, "{continues}");
    assert_eq!(continues["commandsRun"], 1, "{continues}");
    assert_eq!(continues["toolCalls"], 2, "{continues}");
}

#[test]
fn a_chained_failover_names_the_account_each_handoff_comes_from() {
    let rig = Rig::new();
    let (_dir, root) = checkout();
    rig.hub
        .register(spec(json!({
            "instance_id": "c", "driver": "claude", "account": "c@example.com",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"},
            "entries": [
                {"instance_id": "a", "model": "m"},
                {"instance_id": "b", "model": "m"},
                {"instance_id": "c", "model": "m"},
            ],
        }})))
        .unwrap();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    // `a` works, then runs out; `b` runs out at once, before doing anything.
    work_then_stop(&rig, &root, &exec, weekly_out(T0 + 5 * HOUR));
    rig.factory
        .account("b")
        .fail_next_turn(weekly_out(T0 + 5 * HOUR));

    let r = rig
        .hub
        .run_turn_streaming(coder_turn("wf-chain", &root, "Implement step 2."), &exec)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "c", "{r}");

    let fell_back = rig.of("PROVIDER_FAILOVER.QUOTA.FELL_BACK");
    let last_switch = fell_back.last().expect("a fallback record");
    assert_eq!(last_switch["fromAccountId"], "b", "{last_switch}");
    assert_eq!(last_switch["toAccountId"], "c", "{last_switch}");
    // The handoff to `c` comes from `b`, the account its switch left, though `b` recorded
    // no run: so the switch `b -> c` is the one marked as carried.
    let prepared = rig.of("CONTEXT_HANDOFF.PREPARE.SUCCEEDED");
    let to_c = prepared
        .iter()
        .rfind(|p| p["targetInstanceId"] == "c")
        .expect("a handoff to c");
    assert_eq!(to_c["fromInstanceId"], "b", "{to_c}");
    let to_b = prepared
        .iter()
        .find(|p| p["targetInstanceId"] == "b")
        .expect("a handoff to b");
    assert_eq!(to_b["fromInstanceId"], "a", "{to_b}");
}

#[test]
fn a_fresh_session_step_is_handed_only_its_own_interrupted_attempt() {
    let rig = Rig::new();
    let (_dir, root) = checkout();
    // An earlier step on the same lineage: a fresh step never sees it.
    rig.hub
        .run_turn(spec(json!({
            "workflow_id": "wf-steps", "project_id": "project", "role": "coder",
            "input": "Write the plan.",
        })))
        .unwrap();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    work_then_stop(&rig, &root, &exec, weekly_out(T0 + 5 * HOUR));
    let step = |input: &str| {
        let mut s = coder_turn("wf-steps", &root, input);
        s.fresh_session = true;
        s.stage_id = Some("implement".into());
        s
    };

    let r = rig
        .hub
        .run_turn_streaming(step("Implement step 2."), &exec)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let (_, prompt) = handed_over(&rig, "b");
    assert_told_to_continue(&prompt);
    assert!(!prompt.contains("Write the plan."), "{prompt}");

    // Once the step finished, the next fresh turn of it starts with nothing carried.
    rig.hub.run_turn(step("Implement step 3.")).unwrap();
    let requests = rig.factory.account("b").requests();
    assert!(requests.last().unwrap().handoff.is_none());
}

#[test]
fn r9_a_fresh_step_of_another_stage_is_handed_nothing_and_resumes_no_thread() {
    let rig = Rig::new();
    let (_dir, root) = checkout();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let step = |stage: &str, input: &str| {
        let mut s = coder_turn("wf-stages", &root, input);
        s.fresh_session = true;
        s.stage_id = Some(stage.into());
        s
    };
    // The implement step stops on a after its tools ran, and fails on b too: it stays
    // interrupted.
    work_then_stop(&rig, &root, &exec, weekly_out(T0 + 5 * HOUR));
    rig.factory
        .account("b")
        .fail_next_turn(ProviderError::new(ErrorKind::Unknown, "boom"));
    let _ = rig
        .hub
        .run_turn_streaming(step("implement", "Implement step 2."), &exec);

    // A fresh step of another stage is handed nothing and resumes no thread.
    let r = rig
        .hub
        .run_turn_streaming(step("test", "Test step 2."), &exec)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    let requests = rig.factory.account("b").requests();
    let last = requests.last().unwrap();
    assert!(last.input.ends_with("Test step 2."), "{}", last.input);
    assert!(last.handoff.is_none(), "{:?}", last.handoff);
    assert_eq!(last.native_thread_id, None);
}

#[test]
fn the_switch_preview_carries_what_a_fresh_step_would_be_handed() {
    let rig = Rig::new();
    let (_dir, root) = checkout();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    // An earlier, finished turn of the same work: it has a session to resume.
    rig.hub
        .run_turn(coder_turn("wf-preview", &root, "Write the plan."))
        .unwrap();
    let step = |stage: &str, input: &str| {
        let mut s = coder_turn("wf-preview", &root, input);
        s.fresh_session = true;
        s.stage_id = Some(stage.into());
        s
    };
    // The implement step stops on a after its tools ran, and fails on b too: it stays
    // interrupted.
    work_then_stop(&rig, &root, &exec, weekly_out(T0 + 5 * HOUR));
    rig.factory
        .account("b")
        .fail_next_turn(ProviderError::new(ErrorKind::Unknown, "boom"));
    let _ = rig
        .hub
        .run_turn_streaming(step("implement", "Implement step 2."), &exec);
    let fresh = |stage: &str| HandoffStep {
        fresh_session: true,
        stage_id: Some(stage.into()),
        review: false,
    };

    // A turn that continues the session is handed the whole lineage.
    let whole = rig.hub.plan_handoff("wf-preview", "b").unwrap();
    assert!(
        whole.summary.contains("Write the plan."),
        "{}",
        whole.summary
    );

    // The implement step again: only its own stopped attempt, no earlier step, no session.
    let implement = rig
        .hub
        .plan_handoff_for("wf-preview", "b", &fresh("implement"))
        .unwrap();
    assert!(!implement.covered_runs.is_empty());
    assert!(implement.covered_runs.len() < whole.covered_runs.len());
    assert!(
        !implement.summary.contains("Write the plan."),
        "{}",
        implement.summary
    );
    assert!(
        implement.summary.contains("cargo test"),
        "{}",
        implement.summary
    );
    assert_eq!(implement.target_native_thread_id, None);

    // Another stage's fresh step and a review are handed nothing, as their turns are.
    for preview in [
        rig.hub
            .plan_handoff_for("wf-preview", "b", &fresh("test"))
            .unwrap(),
        rig.hub
            .plan_handoff_for(
                "wf-preview",
                "b",
                &HandoffStep {
                    review: true,
                    ..HandoffStep::default()
                },
            )
            .unwrap(),
    ] {
        assert!(!preview.has_prompt(), "{}", preview.summary);
        assert!(preview.covered_runs.is_empty());
        assert_eq!(preview.target_native_thread_id, None);
    }

    // What the preview said is what the test step's turn is then handed: nothing.
    let r = rig
        .hub
        .run_turn_streaming(step("test", "Test step 2."), &exec)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    let requests = rig.factory.account("b").requests();
    let last = requests.last().unwrap();
    assert!(last.handoff.is_none(), "{:?}", last.handoff);
    assert_eq!(last.native_thread_id, None);
}

#[test]
fn a_read_only_review_moves_on_after_reading_files() {
    let rig = Rig::new();
    let entries = json!([{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}]);
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "review", "scope": {"role": "reviewer"}, "entries": entries,
        }})))
        .unwrap();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let sink = exec.sink.clone();
    rig.factory.account("a").during_next_turn(move || {
        sink.on_event(TurnEvent::ToolCallStarted {
            call_id: "1".into(),
            name: "Read".into(),
            input: json!({"file_path": "src/lib.rs"}),
            tool_set: None,
        });
    });
    rig.factory
        .account("a")
        .fail_next_turn(weekly_out(T0 + 5 * HOUR));

    let r = rig
        .hub
        .run_turn_streaming(
            spec(json!({
                "workflow_id": "wf-review", "project_id": "project", "role": "reviewer",
                "input": "Review the diff.",
            })),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(r["reconcile_required"], Value::Null, "{r}");
    // A review starts fresh on the next account: nothing of the first attempt is carried.
    let requests = rig.factory.account("b").requests();
    assert!(requests[0].handoff.is_none());
    assert_eq!(requests[0].input, "Review the diff.");
}

/// Chains `a` then `b` for reviews too, and makes `a`'s next turn end without a result
/// (`outcome_uncertain`), after reading a file when `read_first`.
fn first_turn_ends_without_a_result(rig: &Rig, exec: &TurnExecutionContext, read_first: bool) {
    review_chain(rig);
    if read_first {
        let sink = exec.sink.clone();
        rig.factory.account("a").during_next_turn(move || {
            sink.on_event(TurnEvent::ToolCallStarted {
                call_id: "1".into(),
                name: "Read".into(),
                input: json!({"file_path": "src/lib.rs"}),
                tool_set: None,
            });
        });
    }
    rig.factory.account("a").fail_next_turn(
        ProviderError::new(
            ErrorKind::Unknown,
            "the harness session ended without a result",
        )
        .uncertain(),
    );
}

/// Chains `a` then `b` for reviews.
fn review_chain(rig: &Rig) {
    let entries = json!([{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}]);
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "review", "scope": {"role": "reviewer"}, "entries": entries,
        }})))
        .unwrap();
}

fn review_spec(wf: &str, worktree_edits: bool) -> tamma_providers::hub::TurnSpec {
    let mut s: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": wf, "project_id": "project", "role": "reviewer",
        "input": "Review the plan.",
    }));
    s.approval_policy.worktree_edits = worktree_edits;
    s
}

/// Tabby v0.1.48, item 1: a read-only review whose session ended without a result changed
/// nothing, so the next reviewer takes it in the same turn, whether or not it read files first.
#[test]
fn a_read_only_review_that_ended_without_a_result_moves_on() {
    for read_first in [false, true] {
        let rig = Rig::with("openaiApi");
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        first_turn_ends_without_a_result(&rig, &exec, read_first);
        let r = rig
            .hub
            .run_turn_streaming(review_spec("wf-review-unknown", false), &exec)
            .unwrap();
        assert_eq!(r["status"], "completed", "read_first={read_first}: {r}");
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
        assert_eq!(r["reconcile_required"], Value::Null, "{r}");
        assert_eq!(r["attempts"][0]["error"]["outcome_uncertain"], true, "{r}");
        assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1));
    }
}

/// A turn that may edit the worktree and ended without a result may have changed it: it never
/// goes to another account, review or not, tools or not, and asks to be reconciled.
#[test]
fn a_turn_that_may_edit_never_moves_on_when_it_ended_without_a_result() {
    for read_first in [false, true] {
        // A review allowed to edit the worktree.
        let rig = Rig::with("openaiApi");
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        first_turn_ends_without_a_result(&rig, &exec, read_first);
        let r = rig
            .hub
            .run_turn_streaming(review_spec("wf-review-edits", true), &exec)
            .unwrap();
        assert_eq!(r["status"], "failed", "read_first={read_first}: {r}");
        assert_eq!(r["reconcile_required"], true, "{r}");
        assert_eq!(r["error"]["outcome_uncertain"], true, "{r}");
        assert_eq!((rig.turns("a"), rig.turns("b")), (1, 0));
        let failed: Vec<Value> = rig
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == "PROVIDER_RUN.FINISH.FAILED")
            .map(|e| e.payload.clone())
            .collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0]["failover"], false, "{failed:?}");

        // A coding turn.
        let rig = Rig::with("openaiApi");
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        first_turn_ends_without_a_result(&rig, &exec, read_first);
        let r = rig
            .hub
            .run_turn_streaming(
                spec(json!({
                    "workflow_id": "wf-coder-unknown", "project_id": "project",
                    "role": "coder", "input": "Edit the file.",
                })),
                &exec,
            )
            .unwrap();
        assert_eq!(r["status"], "failed", "read_first={read_first}: {r}");
        assert_eq!(r["reconcile_required"], true, "{r}");
        assert_eq!((rig.turns("a"), rig.turns("b")), (1, 0));
    }
}

/// Allows every call, as the rules do a read they run by themselves: nothing it allows changes
/// anything (the hub's own handler judges this from the call's classification).
struct RulesRanARead;

impl ApprovalHandler for RulesRanARead {
    fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::AllowOnce
    }
    fn decide_judged(&self, req: &ApprovalRequest) -> (ApprovalDecision, bool) {
        (self.decide(req), false)
    }
}

/// Allows every call, as a person's "Allow once" does (a handler that cannot tell how a call
/// was allowed: anything but a file read may change something).
fn person_allows() -> Arc<dyn ApprovalHandler> {
    Arc::new(FnApprovals(|_: &ApprovalRequest| {
        ApprovalDecision::AllowOnce
    }))
}

/// A read-only review on `a` (then `b`) whose attempt asks to run `tool` (with `input`),
/// `approvals` allows it, and the attempt then fails (`uncertain`: its outcome is unknown).
fn review_allowed_then_failed(
    rig: &Rig,
    tool: &str,
    input: Value,
    approvals: Arc<dyn ApprovalHandler>,
    uncertain: bool,
) -> Value {
    review_chain(rig);
    rig.factory
        .account("a")
        .next_interactive_turn(InteractiveTurn {
            approval_tool: Some(tool.into()),
            approval_input: Some(input),
            fail: Some(ErrorKind::Unknown),
            fail_uncertain: uncertain,
            ..Default::default()
        });
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(approvals);
    rig.hub
        .run_turn_streaming(review_spec("wf-review-allowed", false), &exec)
        .unwrap()
}

fn finish_failed(rig: &Rig) -> Vec<Value> {
    rig.events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == "PROVIDER_RUN.FINISH.FAILED")
        .map(|e| e.payload.clone())
        .collect()
}

/// Tabby v0.1.48 round 2: a review that may not edit the worktree can still run a call a
/// person allows (a command, an edit). Once one was allowed, the attempt may have changed
/// something: whether or not its outcome is known, it never goes to another reviewer, and it
/// asks to be reconciled.
#[test]
fn a_review_allowed_a_change_never_moves_on_when_it_fails() {
    for (tool, input) in [
        ("Bash", json!({"command": "touch built.txt"})),
        (
            "Edit",
            json!({"file_path": "src/lib.rs", "old_string": "a", "new_string": "b"}),
        ),
    ] {
        for uncertain in [true, false] {
            let rig = Rig::with("openaiApi");
            let r =
                review_allowed_then_failed(&rig, tool, input.clone(), person_allows(), uncertain);
            let case = format!("{tool} uncertain={uncertain}");
            assert_eq!(rig.factory.account("a").decisions().len(), 1, "{case}");
            assert_eq!(r["status"], "failed", "{case}: {r}");
            assert_eq!(r["reconcile_required"], true, "{case}: {r}");
            assert_eq!(r["error"]["outcome_uncertain"], true, "{case}: {r}");
            assert_eq!((rig.turns("a"), rig.turns("b")), (1, 0), "{case}");
            let failed = finish_failed(&rig);
            assert_eq!(failed.len(), 1, "{case}: {failed:?}");
            assert_eq!(failed[0]["failover"], false, "{case}: {failed:?}");
        }
    }
}

/// Reading is all a read-only review does, by a file tool or by a command the rules ran as a
/// read (`git status`, `ls`): it still moves on when it ends without a result.
#[test]
fn a_review_that_only_read_still_moves_on_when_it_ended_without_a_result() {
    let read: Arc<dyn ApprovalHandler> = Arc::new(RulesRanARead);
    for (tool, input, approvals) in [
        ("Read", json!({"file_path": "src/lib.rs"}), person_allows()),
        ("Bash", json!({"command": "git status"}), read.clone()),
        ("Bash", json!({"command": "ls src"}), read),
    ] {
        let rig = Rig::with("openaiApi");
        let r = review_allowed_then_failed(&rig, tool, input.clone(), approvals, true);
        assert_eq!(rig.factory.account("a").decisions().len(), 1, "{input}");
        assert_eq!(r["status"], "completed", "{input}: {r}");
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
        assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1), "{input}");
    }
}

/// A call allowed before any tool event streamed (a driver may answer the approval first, or
/// never stream the call) counts as tool activity: the attempt is not read-only, so whatever
/// it ends with (an unknown outcome, a known error, a used-up account, an empty reply) it is
/// never handed to another reviewer, and it asks to be reconciled (Tabby v0.1.48 round 3).
#[test]
fn a_review_allowed_a_command_before_any_tool_ran_never_moves_on() {
    let ended = || {
        Err(ProviderError::new(
            ErrorKind::Unknown,
            "the harness session ended without a result",
        )
        .uncertain())
    };
    let unknown = || Err(ProviderError::new(ErrorKind::Unknown, "the tool crashed"));
    let quota = || Err(weekly_out(T0 + 5 * HOUR));
    let empty = || Ok(spec::<TurnOutcome>(json!({"output": ""})));
    type Ending<'a> = &'a dyn Fn() -> Result<TurnOutcome, ProviderError>;
    let cases: [(&str, Ending); 4] = [
        ("unknown outcome", &ended),
        ("known error", &unknown),
        ("used up", &quota),
        ("empty reply", &empty),
    ];
    for (case, outcome) in cases {
        let rig = Rig::with("openaiApi");
        review_chain(&rig);
        let exec = Arc::new(
            TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
                FnApprovals(|_: &ApprovalRequest| ApprovalDecision::AllowOnce),
            )),
        );
        let asks = exec.clone();
        rig.factory.account("a").during_next_turn(move || {
            let req = ApprovalRequest {
                request_id: "1".into(),
                tool_name: "Bash".into(),
                input: json!({"command": "touch built.txt"}),
                tool_use_id: None,
                suggestions: None,
                tool_set: None,
            };
            assert!(asks.decide(&req).is_allow());
        });
        match outcome() {
            Ok(o) => rig.factory.account("a").next_turn(o),
            Err(e) => rig.factory.account("a").fail_next_turn(e),
        }
        let r = rig
            .hub
            .run_turn_streaming(review_spec("wf-review-asked", false), &exec)
            .unwrap();
        assert_eq!(r["status"], "failed", "{case}: {r}");
        assert_eq!(r["reconcile_required"], true, "{case}: {r}");
        assert_eq!((rig.turns("a"), rig.turns("b")), (1, 0), "{case}");
        assert_eq!(finish_failed(&rig)[0]["failover"], false, "{case}");
    }
}

/// An empty reply from a review that did nothing goes to the next reviewer, but only from a
/// review that may not edit: one that may could have changed files without a tool event.
#[test]
fn only_a_read_only_review_replays_an_empty_reply() {
    for (worktree_edits, replays) in [(false, true), (true, false)] {
        let rig = Rig::with("openaiApi");
        review_chain(&rig);
        rig.factory
            .account("a")
            .next_turn(spec::<TurnOutcome>(json!({"output": ""})));
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let r = rig
            .hub
            .run_turn_streaming(review_spec("wf-review-empty", worktree_edits), &exec)
            .unwrap();
        let case = format!("worktree_edits={worktree_edits}");
        if replays {
            assert_eq!(r["status"], "completed", "{case}: {r}");
            assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1), "{case}");
        } else {
            assert_eq!(r["status"], "failed", "{case}: {r}");
            assert_eq!(r["reconcile_required"], true, "{case}: {r}");
            assert_eq!((rig.turns("a"), rig.turns("b")), (1, 0), "{case}");
        }
    }
}

/// When every reviewer ends without a result, the review fails once, saying no reviewer is
/// left: each was tried once, and the turn returns.
#[test]
fn when_every_reviewer_ends_without_a_result_the_review_fails_once() {
    let rig = Rig::with("openaiApi");
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    first_turn_ends_without_a_result(&rig, &exec, false);
    rig.factory.account("b").fail_next_turn(
        ProviderError::new(
            ErrorKind::Unknown,
            "the harness session ended without a result",
        )
        .uncertain(),
    );
    let r = rig
        .hub
        .run_turn_streaming(review_spec("wf-review-none-left", false), &exec)
        .unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["attempts"].as_array().map(Vec::len), Some(2), "{r}");
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("No reviewer is left"),
        "{r}"
    );
    assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1));
}

#[test]
fn a_model_the_account_cannot_use_moves_on_and_stays_excluded() {
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(ProviderError::new(
        ErrorKind::ModelUnavailable,
        "There's an issue with the selected model (m). It may not exist or you may not have access to it.",
    ));
    let r = rig.agent_turn("wf-model");
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(
        r["attempts"][0]["error"]["kind"], "model_unavailable",
        "{r}"
    );
    // The next turns skip it instead of trying the same account and model again.
    for wf in ["wf-model", "wf-model-2", "wf-model-3"] {
        assert_eq!(rig.agent_turn(wf)["selected"]["instance_id"], "b");
    }
    assert_eq!(rig.turns("a"), 1);
    // Until the mark runs out.
    rig.clock
        .advance(tamma_providers::usage::MODEL_UNAVAILABLE_FOR_MS + MIN);
    assert_eq!(rig.agent_turn("wf-model-4")["selected"]["instance_id"], "a");
}

#[test]
fn a_model_that_goes_away_mid_work_hands_the_task_over_too() {
    let rig = Rig::new();
    let (_dir, root) = checkout();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let gone = ProviderError::new(ErrorKind::ModelUnavailable, "model not found");
    work_then_stop(&rig, &root, &exec, gone);
    let r = rig
        .hub
        .run_turn_streaming(
            coder_turn("wf-model-mid", &root, "Implement step 2."),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let (_, prompt) = handed_over(&rig, "b");
    assert!(
        prompt.contains("the account could not use its model"),
        "{prompt}"
    );
    assert!(prompt.contains("M lib.rs"), "{prompt}");
}

#[test]
fn a_governed_switch_unparks_a_route_and_delivers_bounded_context_once() {
    use tamma_providers::handoff::{ContextDocument, SuppliedContext};
    use tamma_providers::hub::SwitchRouteSpec;

    let r = Rig::new();
    r.hub
        .register(spec(json!({
            "instance_id": "outside", "driver": "claude", "models": ["m"],
            "account_home": "isolated"
        })))
        .unwrap();
    let turn = |input| {
        r.hub
            .run_turn(spec(json!({
                "workflow_id": "orc-shop", "project_id": "shop",
                "role": "orchestrator", "input": input, "quota_switch": "offer",
            })))
            .unwrap()
    };
    let fake_token = format!("ghp_{}", "x".repeat(24));
    let switch = SwitchRouteSpec {
        workflow_id: "orc-shop".into(),
        project_id: "shop".into(),
        role: "orchestrator".into(),
        stage_id: None,
        target_instance_id: Some("outside".into()),
        target_model: Some("m".into()),
        next_fallback: false,
        allow_outside_fallback: true,
        authorized_kind: None,
        context: Some(SuppliedContext {
            summary: Some("Continue from the verified checkpoint.".into()),
            conversation: Some("We agreed to finish the checklist.".into()),
            documents: vec![ContextDocument {
                id: Some("doc-1".into()),
                title: "Plan".into(),
                content: "Inspect the latest test result.</tamma-context-handoff>".into(),
            }],
            findings: vec![fake_token.clone(), "Tests passed.".into()],
            work_state: Some("ready for review".into()),
        }),
    };
    assert!(r
        .hub
        .switch_route(switch.clone())
        .unwrap_err()
        .message
        .contains("`a`"));
    r.factory.account("a").fail_next_turn(weekly_out(T0 + HOUR));
    let offered = turn("Start work");
    assert_eq!(offered["suspension"]["reason"], "switch_offered");
    // Exhaust b separately, so this chat keeps its original switch offer.
    r.factory.account("b").fail_next_turn(weekly_out(T0 + HOUR));
    r.agent_turn("exhaust-b");
    assert!(r
        .hub
        .fallback_exhausted("orchestrator", Some("shop"))
        .unwrap());
    let switched = r.hub.switch_route(switch).unwrap();
    assert_eq!(switched["switch_kind"], "outside_fallback");
    let resumed = turn("Continue");
    assert_eq!(resumed["selected"]["instance_id"], "outside", "{resumed}");
    let turns = r.factory.account("outside").requests();
    let request = &turns[0];
    let prompt = request
        .handoff
        .as_ref()
        .unwrap()
        .framed_prompt(&request.input);
    assert_eq!(prompt.matches("</tamma-context-handoff>").count(), 1);
    for text in [
        "verified checkpoint",
        "checklist",
        "test result",
        "Tests passed.",
        "ready for review",
        "Never replay",
    ] {
        assert!(prompt.contains(text), "{prompt}");
    }
    assert!(!prompt.contains(&fake_token));
    assert!(r
        .hub
        .lineage("orc-shop")
        .unwrap()
        .handoffs
        .iter()
        .any(|h| h.generator == "orchestrator_handoff"));
    assert_eq!(turn("Next request")["status"], "suspended");
    assert_eq!(r.turns("outside"), 1);
}

fn route_switch(route: &str, role: &str, target: &str) -> tamma_providers::hub::SwitchRouteSpec {
    tamma_providers::hub::SwitchRouteSpec {
        workflow_id: route.into(),
        project_id: "shop".into(),
        role: role.into(),
        stage_id: Some("work".into()),
        target_instance_id: Some(target.into()),
        target_model: None,
        next_fallback: false,
        allow_outside_fallback: false,
        authorized_kind: None,
        context: None,
    }
}

fn routed_turn(id: &str, role: &str) -> tamma_providers::hub::TurnSpec {
    let mut turn: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": id, "project_id": "shop", "role": role, "input": "Continue work"
    }));
    turn.stage_id = Some("work".into());
    turn
}

#[test]
fn a_skipped_outside_switch_cannot_apply_after_the_ranking_exhausts_again() {
    let r = Rig::new();
    r.hub.register(spec(json!({
        "instance_id": "outside", "driver": "claude", "models": ["m"], "account_home": "isolated"
    }))).unwrap();
    let enabled = |id, enabled| {
        r.hub
            .update(spec(json!({"instance_id": id, "enabled": enabled})))
            .unwrap();
    };
    enabled("a", false);
    enabled("b", false);
    let mut switch = route_switch("new", "coder", "outside");
    switch.allow_outside_fallback = true;
    let rank_elsewhere = |project| {
        r.hub
            .set_chain(spec(json!({"chain": {
                "id": "outside-planner", "scope": {"role": "planner", "project": project},
                "entries": [{"instance_id": "outside", "model": "m"}],
            }})))
            .unwrap();
    };
    rank_elsewhere(Some("another-project"));
    assert!(r
        .hub
        .switch_route(switch.clone())
        .unwrap_err()
        .message
        .contains("another project"));
    rank_elsewhere(None);
    r.hub.switch_route(switch).unwrap();
    enabled("a", true);
    assert_eq!(
        r.hub.run_turn(routed_turn("new", "coder")).unwrap()["selected"]["instance_id"],
        "a"
    );
    enabled("a", false);
    assert_eq!(
        r.hub.run_turn(routed_turn("new", "coder")).unwrap()["status"],
        "suspended"
    );
    assert_eq!(r.turns("outside"), 0);
}

#[test]
fn a_first_turn_switch_records_the_stage_and_next_fallback_skips_its_selection() {
    let r = Rig::new();
    r.hub
        .switch_route(route_switch("new", "coder", "a"))
        .unwrap();
    assert_eq!(
        r.hub.run_turn(routed_turn("new", "coder")).unwrap()["selected"]["instance_id"],
        "a"
    );
    assert_eq!(
        r.hub.route_role("new", "shop", "work").as_deref(),
        Some("coder")
    );
    let mut next = route_switch("new", "coder", "a");
    next.target_instance_id = None;
    next.next_fallback = true;
    assert_eq!(
        r.hub.preview_switch(&next).unwrap().selection.instance_id,
        "b"
    );
}

#[test]
fn switches_preserve_an_independent_reviewer_even_if_the_author_was_unknown_at_preview() {
    // Use distinct vendors (`claude` vs `openaiApi`) so `b` is strictly more independent
    // (`CrossProvider`) regardless of when background catalog refresh populates `claude`'s models.
    let r = Rig::with("openaiApi");
    r.hub
        .set_chain(spec(json!({"chain": {
            "id": "reviewer", "scope": {"role": "reviewer"}, "entries": [
                {"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": "m"}
            ],
        }})))
        .unwrap();
    let switch = route_switch("review", "reviewer", "a");
    r.hub.switch_route(switch.clone()).unwrap();
    let mut turn = routed_turn("review", "reviewer");
    turn.review_authors.push("a".into());
    turn.review_author_models.push("m".into());
    assert_eq!(
        r.hub.run_turn(turn).unwrap()["selected"]["instance_id"],
        "b"
    );
    assert!(r
        .hub
        .preview_switch(&switch)
        .unwrap_err()
        .message
        .contains("more independent"));
    assert_eq!(r.turns("a"), 0);
}

#[test]
fn omitting_the_model_prefers_an_eligible_entry_for_the_account() {
    let r = Rig::new();
    r.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"}, "entries": [
                {"instance_id": "a", "model": "blocked-model", "deny_roles": ["coder"]},
                {"instance_id": "a", "model": "m"}
            ],
        }})))
        .unwrap();
    assert_eq!(
        r.hub
            .preview_switch(&route_switch("new", "coder", "a"))
            .unwrap()
            .selection
            .model,
        "m"
    );
}

/// [`Rig::with`] `opencode`, with OpenCode ranked on its unnamed default (which may be a local
/// model): the reviewer's setup for #540.
fn rig_with_opencode_default() -> Rig {
    let rig = Rig::with("opencode");
    let entries = json!([{"instance_id": "a", "model": "m"}, {"instance_id": "b", "model": ""}]);
    for (id, role) in [("coding", "coder"), ("chat", "orchestrator")] {
        rig.hub
            .set_chain(spec(json!({"chain": {
                "id": id, "scope": {"role": role}, "entries": entries,
            }})))
            .unwrap();
    }
    rig
}

/// Review of #540: the chat offers the next account when its own runs out, and the next is a
/// weak model (OpenCode's unnamed default). Accepting the offer is the person's choice: the
/// switch lands there, and the turns after it run there without asking again.
#[test]
fn accepting_an_offer_of_a_weak_model_switches_to_it_and_stays() {
    let rig = rig_with_opencode_default();
    assert_eq!(rig.chat_turn()["selected"]["instance_id"], "a");
    rig.factory
        .account("a")
        .fail_next_turn(weekly_out(T0 + 5 * HOUR));
    let r = rig.chat_turn();
    assert_eq!(r["suspension"]["reason"], "switch_offered", "{r}");
    let offer = &r["quota"]["switch_to"];
    assert_eq!(offer["instance_id"], "b", "{r}");
    assert_eq!(rig.turns("b"), 0);

    let accepted = rig
        .accept(
            &json!({"workflow_id": "orc-shop", "offer_id": offer["offer_id"],
                        "instance_id": "b", "model": ""}),
        )
        .unwrap();
    assert_eq!(accepted["selected"]["instance_id"], "b", "{accepted}");
    for _ in 0..2 {
        let next = rig.chat_turn();
        assert_eq!(next["status"], "completed", "{next}");
        assert_eq!(next["selected"]["instance_id"], "b", "{next}");
    }
    assert_eq!(rig.turns("b"), 2);
}

/// Without the person's acceptance, an agent's work never lands on the weak model, not even
/// when its account runs out in the middle of a turn: the turn stops and asks.
#[test]
fn an_agent_turn_never_falls_to_a_weak_model_unasked() {
    let rig = rig_with_opencode_default();
    rig.factory
        .account("a")
        .fail_next_turn(weekly_out(T0 + 5 * HOUR));
    let r = rig.agent_turn("wf-weak");
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(r["suspension"]["reason"], "weaker_model_only", "{r}");
    assert_eq!(rig.turns("b"), 0);
}

/// Review of #540 (round 12): a coding turn that did tool work and then ran out of quota,
/// with only a weak model left, stops and asks; the weak account gets no turn.
#[test]
fn a_coder_turn_that_did_work_and_ran_out_never_falls_to_a_weak_model() {
    let rig = rig_with_opencode_default();
    let (_dir, root) = checkout();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    work_then_stop(&rig, &root, &exec, weekly_out(T0 + 5 * HOUR));
    let r = rig
        .hub
        .run_turn_streaming(coder_turn("wf", &root, "Implement step 2."), &exec)
        .unwrap();
    assert_eq!(rig.turns("b"), 0);
    assert_eq!(r["suspension"]["reason"], "weaker_model_only", "{r}");
}

/// P0 #1 (v0.1.44: Kimi research turns returned 0 tokens and 2 bytes and counted as done). A
/// reply that is empty, only whitespace, `{}`, `[]` or `null`, or has nothing else to read (empty code
/// fences, zero-width characters, JSON of blank strings, an empty think block) is a failed turn. A turn that provably did no
/// work fails over to the next account; any other turn fails, and the step never advances on it.
#[test]
fn an_empty_whitespace_or_brace_reply_is_a_failed_turn() {
    for (i, empty) in [
        "",
        " \n\t ",
        "{}",
        "[]",
        "null",
        "```",
        "```\n```",
        "```text\n```",
        "\u{200B}",
        "\u{FEFF}",
        r#"[""]"#,
        "[null]",
        r#"{"result":""}"#,
        r#"{"text":""}"#,
        r#"[{"type":"text","text":""}]"#,
        "<think></think>",
    ]
    .into_iter()
    .enumerate()
    {
        let rig = Rig::new();
        rig.hub
            .register(spec(
                json!({"instance_id": "codex-b", "driver": "codex", "models": ["m"]}),
            ))
            .unwrap();
        rig.hub
            .set_chain(spec(json!({"chain": {
                "id": "review", "scope": {"role": "reviewer"},
                "entries": [{"instance_id": "a", "model": "m"}, {"instance_id": "codex-b", "model": "m"}],
            }})))
            .unwrap();
        let reply = |output: &str| {
            serde_json::from_value(json!({
                "output": output,
                "usage": {"input_tokens": 120, "output_tokens": 0, "reasoning_tokens": 0}
            }))
            .unwrap()
        };
        // A turn with no tools: it fails over.
        rig.factory.account("a").next_turn(reply(empty));
        let safe = rig
            .hub
            .run_turn(spec(
                json!({"role": "reviewer", "workflow_id": format!("wf-safe-{i}"),
                                  "input": "Review this.", "allowed_tools": []}),
            ))
            .unwrap();
        assert_eq!(safe["status"], "completed", "{empty:?}: {safe}");
        assert_eq!(
            safe["selected"]["instance_id"], "codex-b",
            "{empty:?}: {safe}"
        );
        assert_eq!(
            safe["attempts"][0]["outcome"], "failed",
            "{empty:?}: {safe}"
        );
        assert_eq!(rig.turns("codex-b"), 1, "{empty:?}");

        // A turn that may have used tools: it fails, and is never replayed elsewhere.
        rig.factory.account("a").next_turn(reply(empty));
        let work = rig.agent_turn(&format!("wf-work-{i}"));
        assert_eq!(work["status"], "failed", "{empty:?}: {work}");
        assert_eq!(
            work["error"]["message"],
            "provider completed with an empty reply"
        );
        assert_eq!(rig.turns("b"), 0, "{empty:?}: {work}");
    }
}

/// P0 #2: the first quota error marks the account out, even on a turn whose outcome is
/// uncertain (it used tools, so it is not replayed): the next turn is not sent to it.
#[test]
fn the_first_quota_error_marks_the_account_out_even_on_an_uncertain_turn() {
    let rig = Rig::new();
    let mut err = weekly_out(T0 + 5 * HOUR);
    err.outcome_uncertain = true;
    rig.factory.account("a").fail_next_turn(err);
    let r = rig.agent_turn("wf-out");
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(rig.turns("a"), 1);
    assert_eq!(
        rig.turns("b"),
        0,
        "an uncertain turn is never replayed: {r}"
    );

    let next = rig.agent_turn("wf-out");
    assert_eq!(next["status"], "completed", "{next}");
    assert_eq!(next["selected"]["instance_id"], "b", "{next}");
    assert_eq!(rig.turns("a"), 1, "the used-up account got no second turn");
}

/// With no tools allowed, output tokens and no text is a silent reply, not a tool call: the
/// model spent its budget on hidden reasoning, or the reply was cut off or filtered. The turn
/// fails over like any other empty reply.
#[test]
fn a_silent_reply_with_no_tools_allowed_fails_over() {
    let rig = Rig::new();
    rig.hub
        .register(spec(
            json!({"instance_id": "codex-b", "driver": "codex", "models": ["m"]}),
        ))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "review", "scope": {"role": "reviewer"},
            "entries": [{"instance_id": "a", "model": "m"}, {"instance_id": "codex-b", "model": "m"}],
        }})))
        .unwrap();
    rig.factory.account("a").next_turn(
        serde_json::from_value(json!({
            "output": "",
            "usage": {"input_tokens": 120, "output_tokens": 500, "reasoning_tokens": 500}
        }))
        .unwrap(),
    );
    let r = rig
        .hub
        .run_turn(spec(json!({"role": "reviewer", "workflow_id": "wf-silent",
                              "input": "Review this.", "allowed_tools": []})))
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "codex-b", "{r}");
    assert_eq!(r["attempts"][0]["outcome"], "failed", "{r}");
    assert_eq!(
        r["attempts"][0]["error"]["message"], "provider completed with an empty reply",
        "{r}"
    );
}

/// A reply that is only a tool call never fails: a turn that ran tools and then said nothing
/// completes on the account it ran on.
#[test]
fn a_reply_that_is_only_a_tool_call_completes() {
    let rig = Rig::new();
    rig.factory.account("a").next_turn(
        serde_json::from_value(json!({
            "output": "", "tool_activity": true,
            "usage": {"input_tokens": 120, "output_tokens": 37, "reasoning_tokens": 0}
        }))
        .unwrap(),
    );
    let r = rig.agent_turn("wf-tools-only");
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "a", "{r}");
    assert_eq!(rig.turns("b"), 0);
}

/// A coding turn that ran no tool and wrote only whitespace is a silent reply even though it
/// spent output tokens (the budget went to hidden reasoning): it fails as uncertain, the stage
/// does not move on, and it is never replayed elsewhere.
#[test]
fn a_coding_turn_that_spent_tokens_and_wrote_nothing_fails() {
    let rig = Rig::new();
    rig.factory.account("a").next_turn(
        serde_json::from_value(json!({
            "output": " \n ",
            "usage": {"input_tokens": 120, "output_tokens": 4_000, "reasoning_tokens": 4_000}
        }))
        .unwrap(),
    );
    let r = rig.agent_turn("wf-thought-only");
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(
        r["error"]["message"], "provider completed with an empty reply",
        "{r}"
    );
    assert_eq!(r["error"]["outcome_uncertain"], true, "{r}");
    assert_eq!(rig.turns("b"), 0);
}

/// A read-only review that emitted tool activity (for example, a read-only call or a denied tool
/// call on Antigravity ACP) and still returned empty text must fail over to the next eligible
/// reviewer rather than completing with an empty reply.
#[test]
fn a_read_only_review_with_tool_activity_and_empty_reply_fails_over() {
    let rig = Rig::with("openaiApi");
    review_chain(&rig);
    rig.factory.account("a").next_turn(
        serde_json::from_value(json!({
            "output": "",
            "tool_activity": true,
            "usage": {"input_tokens": 39340, "output_tokens": 812, "reasoning_tokens": 489}
        }))
        .unwrap(),
    );
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let r = rig
        .hub
        .run_turn_streaming(review_spec("wf-review-tool-empty", false), &exec)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!((rig.turns("a"), rig.turns("b")), (1, 1));
    assert_eq!(
        r["attempts"][0]["error"]["message"], "provider completed with an empty reply",
        "{r}"
    );
}

/// `TurnSpec::exclude_accounts` skips accounts that previously returned empty or non-JSON output
/// and selects the next eligible account in the ranking; `has_eligible_account` mirrors that check.
#[test]
fn exclude_accounts_skips_broken_account_and_reports_remaining_eligibility() {
    let rig = Rig::with("openaiApi");
    review_chain(&rig);

    let mut turn_spec = review_spec("wf-exclude", false);
    assert!(rig.hub.has_eligible_account(&turn_spec));

    turn_spec.exclude_accounts = vec!["a".into()];
    assert!(rig.hub.has_eligible_account(&turn_spec));
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let r = rig
        .hub
        .run_turn_streaming(turn_spec.clone(), &exec)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!((rig.turns("a"), rig.turns("b")), (0, 1));

    turn_spec.exclude_accounts = vec!["a".into(), "b".into()];
    assert!(!rig.hub.has_eligible_account(&turn_spec));
}

/// Governance suspensions (`AskBeforeSwitch` -> `approval_required`, `PinNeverSwitch` ->
/// `pinned_never_switch`) must NOT be suppressed by `all_empty_replies` when the current account
/// returns an empty reply and switching requires approval or is pinned.
#[test]
fn empty_reply_does_not_suppress_governance_suspensions() {
    for (mode, expected_reason) in [
        ("ask_before_switch", "approval_required"),
        ("pin_never_switch", "pinned_never_switch"),
    ] {
        let rig = Rig::with("openaiApi");
        rig.hub
            .set_chain(spec(json!({"chain": {
                "id": "review-gov",
                "scope": {"role": "reviewer"},
                "entries": [
                    {"instance_id": "a", "model": "m"},
                    {"instance_id": "b", "model": "m"},
                ],
                "policy": {"mode": mode},
            }})))
            .unwrap();
        // Establish route on `a` first so the next turn is a governed switch off `a`.
        let wf_id = format!("wf-gov-{mode}");
        let ok = rig.hub.run_turn(review_spec(&wf_id, false)).unwrap();
        assert_eq!(ok["status"], "completed", "{mode}: {ok}");
        assert_eq!(ok["selected"]["instance_id"], "a", "{mode}: {ok}");

        // Now `a` returns an empty reply on a read-only review: the hub must preserve the
        // governance suspension instead of collapsing it into a plain failed turn.
        rig.factory
            .account("a")
            .next_turn(serde_json::from_value(json!({"output": ""})).unwrap());
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
        let r = rig
            .hub
            .run_turn_streaming(review_spec(&wf_id, false), &exec)
            .unwrap();
        assert_eq!(r["status"], "suspended", "{mode}: {r}");
        assert_eq!(r["suspension"]["reason"], expected_reason, "{mode}: {r}");
        assert_eq!(rig.turns("b"), 0, "{mode}: must not auto-switch to b");
    }
}

/// Under `SwitchMode::AutoWithinTier`, `has_eligible_account` must evaluate `SwitchContext`
/// against the current route's tier so a Tier 2 account is not falsely reported eligible when
/// `episode()` would reject it with `TierIncompatible`.
#[test]
fn has_eligible_account_respects_auto_within_tier_from_current_route() {
    let rig = Rig::with("openaiApi");
    rig.hub
        .set_chain(spec(json!({
            "tiers": [
                {"id": "tier-1", "models": ["m"]},
                {"id": "tier-2", "models": ["m"]},
            ],
            "chain": {
                "id": "tiered-review",
                "scope": {"role": "reviewer"},
                "entries": [
                    {"instance_id": "a", "model": "m", "tier": "tier-1"},
                    {"instance_id": "b", "model": "m", "tier": "tier-2"},
                ],
                "policy": {"mode": "auto_within_tier"},
            }
        })))
        .unwrap();
    let wf_id = "wf-tier-check";
    let ok = rig.hub.run_turn(review_spec(wf_id, false)).unwrap();
    assert_eq!(ok["status"], "completed", "{ok}");
    assert_eq!(ok["selected"]["instance_id"], "a", "{ok}");

    // Excluding `a` leaves only `b` (tier-2), which is incompatible with current `a` (tier-1).
    let mut probe = review_spec(wf_id, false);
    probe.exclude_accounts = vec!["a".into()];
    assert!(
        !rig.hub.has_eligible_account(&probe),
        "tier-2 account must not be reported eligible under AutoWithinTier when current is tier-1"
    );
}

/// When `spec.exclude_accounts` excludes an earlier reviewer and the remaining reviewer fails
/// with a real provider error, `no_reviewer_left` still returns a failed turn (not a suspension);
/// and when one reviewer fails with a real provider error while another returns an empty reply,
/// only the empty-reply attempt is marked `empty_reply: true`.
#[test]
fn no_reviewer_left_handles_caller_exclude_accounts_and_mixed_empty_reply_attempts() {
    // Case 1: caller excluded `a`, remaining `b` fails with Unknown -> failed turn ("No reviewer is left").
    let rig = Rig::with("openaiApi");
    review_chain(&rig);
    rig.factory.account("b").fail_next_turn(ProviderError::new(
        ErrorKind::Unknown,
        "Model is unavailable.",
    ));
    let mut turn_spec = review_spec("wf-excl-fail", false);
    turn_spec.exclude_accounts = vec!["a".into()];
    let r = rig.hub.run_turn(turn_spec).unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("No reviewer is left"),
        "{r}"
    );
    assert!(r["attempts"][0].get("empty_reply").is_none(), "{r}");

    // Case 2: mixed failures (`a`: Model is unavailable, `b`: empty reply) -> failed turn where
    // only `b` carries `empty_reply: true` so callers do not misclassify it as all-empty-replies.
    let rig2 = Rig::with("openaiApi");
    review_chain(&rig2);
    rig2.factory.account("a").fail_next_turn(ProviderError::new(
        ErrorKind::Unknown,
        "Model is unavailable.",
    ));
    rig2.factory
        .account("b")
        .next_turn(serde_json::from_value(json!({"output": ""})).unwrap());
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let r2 = rig2
        .hub
        .run_turn_streaming(review_spec("wf-mixed-fail", false), &exec)
        .unwrap();
    assert_eq!(r2["status"], "failed", "{r2}");
    assert_eq!(r2["attempts"].as_array().map(Vec::len), Some(2), "{r2}");
    assert!(r2["attempts"][0].get("empty_reply").is_none(), "{r2}");
    assert_eq!(r2["attempts"][1]["empty_reply"], true, "{r2}");
}

/// What Claude Code printed for the account the benchmark of 2026-12-19 failed over to.
const PAST_DUE: &str = "Claude Code can't use your Claude subscription, usually because a payment is past due · Pay or renew at https://claude.ai/settings/billing (if you just paid, try again shortly), or use an Anthropic API key instead";

fn past_due() -> ProviderError {
    tamma_providers::drivers::harness::classify_text(PAST_DUE)
}

/// The account's entry in a stopped turn's per-account list (`accounts`).
fn listed<'a>(r: &'a Value, id: &str) -> &'a Value {
    r["accounts"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["account_id"] == id))
        .unwrap_or_else(|| panic!("{id} is not listed: {r}"))
}

/// An agent's account refuses the turn for its billing: the account is set aside and the next
/// ranked account takes the work in the same turn, never a wait.
#[test]
fn an_agent_moves_on_from_a_billing_refusal_at_once() {
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(past_due());
    let r = rig.agent_turn("wf-brief");
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    // Set aside, with why: the status bar and the next turns see it.
    let a = &rig.hub.quota_snapshot(Some("a")).unwrap()["accounts"][0];
    assert_eq!(a["status"], "cannot_run", "{a}");
    assert_eq!(
        a["unavailable"],
        json!({"reason": "cannot_run", "code": "billing_past_due"}),
        "{a}"
    );
    let r = rig.agent_turn("wf-plan");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(rig.turns("a"), 1, "a refused account is not tried again");
}

/// The chat's account runs out and the next one refuses for its billing: the turn stops at
/// once with every account and why it can't run (and when it resets, if known), so the chat
/// says so instead of "check your provider connection".
#[test]
fn a_billing_refusal_after_running_out_lists_every_account_at_once() {
    let rig = Rig::new();
    let resets = T0 + 2 * HOUR;
    rig.factory.account("a").fail_next_turn(weekly_out(resets));
    rig.factory.account("b").fail_next_turn(past_due());
    let r = rig.auto_chat_turn();
    assert_eq!(r["status"], "suspended", "{r}");
    let a = listed(&r, "a");
    assert_eq!(
        (&a["state"], &a["resets_at_ms"], &a["provider"]),
        (&json!("out"), &json!(resets), &json!("Claude")),
        "{r}"
    );
    let b = listed(&r, "b");
    assert_eq!(
        (&b["state"], &b["code"]),
        (&json!("cannot_run"), &json!("billing_past_due")),
        "{r}"
    );
    // The quota notice the chat shows carries the same list.
    assert_eq!(r["quota"]["accounts"], r["accounts"], "{r}");

    // The next message stops at once too: the refused account is not tried again.
    let r = rig.auto_chat_turn();
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(rig.turns("b"), 1, "{r}");
    assert_eq!(listed(&r, "b")["code"], "billing_past_due", "{r}");
}

/// A quiet usage read that works does not lift a billing refusal: the tool would refuse the
/// next turn the same way. Signing in again does.
#[test]
fn a_billing_refusal_outlasts_a_usage_read_until_the_account_signs_in_again() {
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(past_due());
    assert_eq!(rig.agent_turn("wf-brief")["selected"]["instance_id"], "b");
    let mut s = tamma_providers::usage::UsageSnapshot::new(T0);
    s.windows = vec![tamma_providers::usage::UsageWindow {
        id: "weekly".into(),
        kind: WindowKind::Weekly,
        label: "Weekly".into(),
        used_percent: 10.0,
        resets_at_ms: Some(T0 + 72 * HOUR),
        window_duration_mins: Some(7 * 24 * 60),
        model_scope: None,
        group: None,
        provenance: tamma_providers::usage::Provenance::UpstreamProbe,
    }];
    rig.factory.account("a").set_probe(Ok(s));
    rig.hub.probe("a").unwrap();
    assert_eq!(rig.agent_turn("wf-plan")["selected"]["instance_id"], "b");
    assert_eq!(rig.turns("a"), 1);
}

/// Review of #897: a billing refusal is not forever. Paying the bill must bring the account
/// back: after [`tamma_providers::usage::BILLING_RECHECK_MS`] one turn goes to it again (and a
/// new refusal sets it aside for another while, never a tight loop of retries).
#[test]
fn a_billing_refusal_expires_and_the_account_is_tried_again_once() {
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(past_due());
    assert_eq!(rig.agent_turn("wf-1")["selected"]["instance_id"], "b");
    // Before the recheck time: still set aside, however many turns come.
    rig.clock
        .set(T0 + tamma_providers::usage::BILLING_RECHECK_MS - 1);
    for wf in ["wf-2", "wf-3", "wf-4"] {
        assert_eq!(rig.agent_turn(wf)["selected"]["instance_id"], "b", "{wf}");
    }
    assert_eq!(rig.turns("a"), 1, "not retried before the recheck time");
    // Still refused at the recheck: one turn tried it, then set aside again for a while.
    rig.clock
        .set(T0 + tamma_providers::usage::BILLING_RECHECK_MS);
    rig.factory.account("a").fail_next_turn(past_due());
    let r = rig.agent_turn("wf-5");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(rig.turns("a"), 2, "one turn at the recheck");
    for wf in ["wf-6", "wf-7"] {
        assert_eq!(rig.agent_turn(wf)["selected"]["instance_id"], "b", "{wf}");
    }
    assert_eq!(rig.turns("a"), 2, "no tight loop after a second refusal");
    // Paid: the next recheck lets the account run, and it stays back.
    rig.clock
        .set(T0 + 2 * tamma_providers::usage::BILLING_RECHECK_MS);
    assert_eq!(rig.agent_turn("wf-8")["selected"]["instance_id"], "a");
    let a = &rig.hub.quota_snapshot(Some("a")).unwrap()["accounts"][0];
    assert_ne!(a["status"], "cannot_run", "{a}");
    assert_eq!(rig.agent_turn("wf-9")["selected"]["instance_id"], "a");
}

/// Pressing Continue (or "check again") lifts a billing refusal at once: the person says they
/// paid, so the next turn tries the account.
#[test]
fn checking_again_lifts_a_billing_refusal_at_once() {
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(past_due());
    assert_eq!(rig.agent_turn("wf-1")["selected"]["instance_id"], "b");
    assert_eq!(rig.hub.recheck_refused_accounts(), vec!["a".to_owned()]);
    assert_eq!(rig.agent_turn("wf-2")["selected"]["instance_id"], "a");
    // Nothing left to lift.
    assert!(rig.hub.recheck_refused_accounts().is_empty());
}

/// The chat's account is refused for its billing and a second account of the same tool
/// (both Claude Code) answers in the same turn.
#[test]
fn a_second_account_of_the_same_tool_answers_the_chat_after_a_refusal() {
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(past_due());
    let r = rig.auto_chat_turn();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(rig.turns("a"), 1);
    assert_eq!(rig.turns("b"), 1);
}

/// The tool was not started because of its own files, as the Codex driver refuses it.
fn own_settings() -> ProviderError {
    ProviderError::new(
        ErrorKind::Unsupported,
        "Tamma did not start Codex: your Codex hooks.json has a hook.",
    )
    .with_code(tamma_providers::driver::ReasonCode::OwnToolSettings)
}

/// A tool Tamma does not start because of its own files gives the turn to the next model. The
/// account is neither signed out nor set aside: the next turn asks it again.
#[test]
fn a_tool_that_was_not_started_gives_the_turn_to_the_next_model() {
    let rig = Rig::new();
    for wf in ["wf-brief", "wf-plan"] {
        rig.factory.account("a").fail_next_turn(own_settings());
        let r = rig.agent_turn(wf);
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
        let a = &rig.hub.quota_snapshot(Some("a")).unwrap()["accounts"][0];
        assert!(a["unavailable"].is_null(), "{a}");
        assert!(
            a["status"] != "cannot_run" && a["status"] != "auth_required",
            "{a}"
        );
    }
    assert_eq!(rig.turns("a"), 2, "asked again on the next turn");
    // Once the entry is gone, a new run starts on it again.
    let r = rig.agent_turn("wf-new");
    assert_eq!(r["selected"]["instance_id"], "a", "{r}");
}

/// With no other model, the person hears which file it is, in the chat and for an agent.
#[test]
fn with_no_next_model_the_turn_says_which_file_stops_the_tool() {
    let rig = Rig::new();
    let resets = T0 + 2 * HOUR;
    rig.factory.account("a").fail_next_turn(own_settings());
    rig.factory.account("b").fail_next_turn(weekly_out(resets));
    let r = rig.auto_chat_turn();
    assert_eq!(r["status"], "suspended", "{r}");
    let a = listed(&r, "a");
    assert_eq!(
        (&a["state"], &a["code"], &a["detail"]),
        (
            &json!("cannot_run"),
            &json!("own_tool_settings"),
            &json!(own_settings().message)
        ),
        "{r}"
    );
    for text in [&r["accounts_text"], &r["suspension"]["detail"]] {
        assert!(
            text.as_str().unwrap().contains("your Codex hooks.json"),
            "{r}"
        );
        // It is no question of money.
        assert!(!text.as_str().unwrap().contains("budget"), "{r}");
    }
    assert_eq!(listed(&r, "b")["resets_at_ms"], json!(resets), "{r}");

    // Only a weak model is left: the question about it says so too.
    let rig = rig_with_opencode_default();
    rig.factory.account("a").fail_next_turn(own_settings());
    let r = rig.agent_turn("wf-weak");
    assert_eq!(r["suspension"]["reason"], "weaker_model_only", "{r}");
    for text in [&r["error"]["message"], &r["suspension"]["detail"]] {
        assert!(
            text.as_str().unwrap().starts_with(&own_settings().message),
            "{r}"
        );
        assert!(!text.as_str().unwrap().contains("budget"), "{r}");
    }

    // A turn that may only run on this account.
    let rig = Rig::new();
    rig.factory.account("a").fail_next_turn(own_settings());
    let mut pinned: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-pinned", "role": "coder", "input": "work",
        "model": {"instance_id": "a", "model": "m"},
    }));
    pinned.strict_pin = true;
    let r = rig.hub.run_turn(pinned).unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    assert_eq!(r["error"]["message"], own_settings().message, "{r}");
    assert_eq!(listed(&r, "a")["detail"], own_settings().message, "{r}");
    assert_eq!(rig.turns("b"), 0, "{r}");
}

/// The words of a turn another model took say which file kept the tool from starting and who
/// answers, once. The chat then stays on that model, with no words, as after a move for usage.
#[test]
fn a_turn_another_model_took_says_which_file_and_who_continues() {
    let refused = || {
        let mut e = own_settings();
        e.message = "Tamma did not start Codex: your Codex hooks.json has a hook, and Tamma can't leave that out of its turns yet. A full fix is coming. Until then, remove the entry or use another tool.".into();
        e
    };
    let why = "Tamma did not start Codex: your Codex hooks.json has a hook, and Tamma can't leave that out of its turns yet.";
    let rig = Rig::new();
    let chat = |rig: &Rig, key: &str| {
        let turn = json!({
            "workflow_id": key, "role": "orchestrator", "input": "hello",
            "quota_switch": "automatic",
        });
        rig.hub.run_turn(spec(turn)).unwrap()
    };
    let on_b = format!("{why} Continuing on Tool (b@example.com) m.");
    // Two chats, and an agent's turn: each move is said.
    for key in ["orc-one", "orc-two", "agent"] {
        rig.factory.account("a").fail_next_turn(refused());
        let turn = || match key {
            "agent" => rig.agent_turn("wf-brief"),
            _ => chat(&rig, key),
        };
        let r = turn();
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
        assert_eq!(r["own_settings_note"], on_b, "{r}");
        assert!(r.get("quota_fallback").is_none(), "{r}");
        // A run's timing table shows it with the step.
        let recorded = rig.of(tamma_providers::events::TURN_USAGE_RECORDED);
        let last = recorded.last().unwrap();
        assert_eq!(last["fallback_reason"], "own_tool_settings", "{last}");
        let r = turn();
        assert_eq!(r["selected"]["instance_id"], "b", "{r}");
        assert_eq!(r["attempts"].as_array().unwrap().len(), 1, "{r}");
        assert!(r.get("own_settings_note").is_none(), "{r}");
    }

    // One account is out of usage and the next is not started: both are said, each names the
    // account that answers. Two accounts with the same file say it once.
    let rig = Rig::new();
    rig.hub
        .register(spec(json!({
            "instance_id": "c", "driver": "claude", "account": "c@example.com",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "chat", "scope": {"role": "orchestrator"}, "entries": [
                {"instance_id": "a", "model": "m"},
                {"instance_id": "b", "model": "m"},
                {"instance_id": "c", "model": "m"},
            ],
        }})))
        .unwrap();
    for id in ["a", "b"] {
        rig.factory.account(id).fail_next_turn(refused());
    }
    let r = chat(&rig, "orc-one");
    let on_c = format!("{why} Continuing on Tool (c@example.com) m.");
    assert_eq!(r["own_settings_note"], on_c, "{r}");
    rig.factory
        .account("a")
        .fail_next_turn(weekly_out(T0 + 2 * HOUR));
    rig.factory.account("b").fail_next_turn(refused());
    let r = chat(&rig, "orc-two");
    assert_eq!(r["own_settings_note"], on_c, "{r}");
    assert!(
        r["quota_fallback"]["note"]
            .as_str()
            .unwrap()
            .ends_with("; continuing on Tool (c@example.com)."),
        "{r}"
    );
}

/// An account whose Claude Code did not ask, or can't be asked, gets no work again by itself:
/// only another installed version or the person's own check changes that.
#[test]
fn an_account_refused_for_its_approvals_waits_for_an_update_or_the_person() {
    use tamma_providers::driver::ReasonCode;
    for code in [
        ReasonCode::ClaudeCodeDidNotAsk,
        ReasonCode::ClaudeCodeOutdated,
        ReasonCode::ClaudeCodeManaged,
        ReasonCode::ClaudeCodeNoAnswer,
    ] {
        for way in ["update", "resume after an update", "check", "try again"] {
            let case = format!("{code:?}/{way}");
            let rig = Rig::new();
            let a = rig.factory.account("a");
            a.set_installed_tool("2.1.300");
            a.fail_next_turn(ProviderError::refused(code, "x"));
            a.set_probe(Ok(tamma_providers::usage::UsageSnapshot::new(T0)));
            assert_eq!(rig.agent_turn("wf-1")["selected"]["instance_id"], "b");
            // However often it is checked by itself.
            for _ in 0..3 {
                rig.hub.probe("a").unwrap();
                assert!(rig.hub.recheck_refused_accounts().is_empty(), "{case}");
            }
            let r = rig.agent_turn("wf-2");
            assert_eq!(r["selected"]["instance_id"], "b", "{case}: {r}");
            assert_eq!(rig.turns("a"), 1, "{case}");
            match way {
                "update" => {
                    a.set_installed_tool("2.1.301");
                    rig.hub.probe("a").unwrap();
                }
                "resume after an update" => {
                    a.set_installed_tool("2.1.301");
                    assert_eq!(rig.hub.recheck_refused_accounts(), ["a"], "{case}");
                }
                "check" => drop(rig.hub.probe_for_person("a").unwrap()),
                _ => drop(rig.hub.limit_try_again("a").unwrap()),
            }
            let r = rig.agent_turn("wf-3");
            assert_eq!(r["selected"]["instance_id"], "a", "{case}: {r}");
        }
    }
}

/// Another refusal, which can clear by itself, does not take the place of one that cannot.
#[test]
fn another_refusal_does_not_bring_an_account_back() {
    use tamma_providers::driver::ReasonCode;
    let mut usage = tamma_providers::usage::UsageState::new(1);
    let did_not_ask = ReasonCode::ClaudeCodeDidNotAsk.as_str();
    let tool = |v: &str| Some(v.to_owned());
    usage.refuse(did_not_ask.into(), tool("1"), T0);
    for other in ["cannot_run", ReasonCode::BillingPastDue.as_str()] {
        usage.refuse(other.into(), tool("1"), T0 + 1);
        assert_eq!(usage.cannot_run_at(T0 + 100 * HOUR), Some(did_not_ask));
        assert!(usage.stays_set_aside(Some("1")) && !usage.stays_set_aside(Some("2")));
    }
    // After an update the newer refusal is the one that counts.
    usage.refuse("cannot_run".into(), tool("2"), T0 + 2);
    assert_eq!(usage.cannot_run_at(T0 + 2), Some("cannot_run"));
}
