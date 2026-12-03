//! When an account runs out of usage: agents move to the next ranked account on their own and
//! the move is recorded (account ids only); Tamma's chat says why, until when, and offers the
//! next account without switching; an unattended folder falls back on its own; the routing
//! dry run marks the used-up account and shows the fallback; and the used-up state ends at the
//! reset time.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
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
        for id in ["a", "b"] {
            hub.register(spec(json!({
                "instance_id": id, "driver": "claude", "account": format!("{id}@example.com"),
                "account_home": "isolated", "display_name": "Tool", "models": ["m"],
            })))
            .unwrap();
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
    assert_eq!(m["role"], "coder");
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
    assert_eq!((rig.turns("a"), rig.turns("b")), (2, 0));

    // An offer for another account is refused and changes nothing.
    let wrong = rig
        .hub
        .accept_switch(spec(json!({"workflow_id": "orc-shop", "instance_id": "a"})))
        .unwrap_err();
    assert_eq!(
        wrong.data.as_ref().unwrap()["reason"],
        "switch_offer_changed"
    );

    // The person accepts: the chat moves to `b` and stays there.
    let accepted = rig
        .hub
        .accept_switch(spec(
            json!({"workflow_id": "orc-shop", "instance_id": "b", "model": "m"}),
        ))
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
        .hub
        .accept_switch(spec(json!({"workflow_id": "orc-shop", "instance_id": "b"})))
        .is_err());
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
