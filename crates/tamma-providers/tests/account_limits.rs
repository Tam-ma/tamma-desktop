//! Knowing when each account runs out and when it comes back: routing skips an exhausted
//! account and says why, avoids a nearly-used-up account for long work, re-checks stale or
//! expired readings (and detects early and on-schedule resets), waits when the only account is
//! out, and posts each "out" / "back" notice once.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    clock: Arc<ManualClock>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
}

impl Rig {
    fn new(ids: &[&str]) -> Rig {
        let with: Vec<(&str, &str)> = ids.iter().map(|id| (*id, "claude")).collect();
        Rig::with(&with)
    }

    /// Accounts `(id, driver)` in routing order.
    fn with(accounts: &[(&str, &str)]) -> Rig {
        let ids: Vec<&str> = accounts.iter().map(|(id, _)| *id).collect();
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
                    env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: std::sync::Arc::new(
                        tamma_providers::sign_ins::NoKeychainItems,
                    ),
                },
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        for (id, driver) in accounts {
            let account = if *driver == "claude" {
                json!({
                    "instance_id": id, "driver": driver, "account": id,
                    "account_home": "isolated", "display_name": "Tool", "models": ["m"],
                })
            } else if !driver.ends_with("Api") {
                json!({"instance_id": id, "driver": driver, "account": id, "models": ["m"]})
            } else {
                json!({
                    "instance_id": id, "driver": driver, "models": ["m"],
                    "credential": {"source": "inline", "value": "test-token"},
                })
            };
            hub.register(spec(account)).unwrap();
        }
        let entries: Vec<Value> = ids
            .iter()
            .map(|id| json!({"instance_id": id, "model": "m"}))
            .collect();
        hub.set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"}, "entries": entries,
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

    fn now(&self) -> i64 {
        tamma_providers::clock::Clock::now_ms(&*self.clock)
    }

    fn turn(&self, wf: &str, long_task: bool) -> Value {
        self.hub
            .run_turn(spec(json!({
                "workflow_id": wf, "role": "coder", "input": "work", "long_task": long_task,
            })))
            .unwrap()
    }

    /// The account's quiet usage read reports one 5-hour window.
    fn reads(&self, id: &str, pct: f64, resets: i64) {
        self.factory
            .account(id)
            .set_probe(Ok(session(self.now(), pct, resets)));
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

    fn notices(&self, account: &str, notice: &str) -> usize {
        self.of("PROVIDER.LIMIT.NOTICE")
            .iter()
            .filter(|p| p["accountId"] == account && p["notice"] == notice)
            .count()
    }

    fn probes(&self, id: &str) -> u64 {
        self.factory.account(id).counters().probes as u64
    }
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn session(at: i64, pct: f64, resets: i64) -> UsageSnapshot {
    let mut s = UsageSnapshot::new(at);
    s.windows = vec![UsageWindow {
        id: "session".into(),
        kind: WindowKind::Session,
        label: "5-hour".into(),
        used_percent: pct,
        resets_at_ms: Some(resets),
        window_duration_mins: Some(300),
        model_scope: None,
        group: None,
        provenance: Provenance::UpstreamProbe,
    }];
    s
}

fn out_of_usage(resets: Option<i64>) -> ProviderError {
    ProviderError::quota("session", WindowKind::Session, resets)
}

#[test]
fn routing_skips_an_exhausted_account_records_why_and_says_so_once() {
    let rig = Rig::new(&["a", "b"]);
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + 3 * HOUR)));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");

    // A later run starts on `b` and its selection event names the skipped account and why.
    let r = rig.turn("wf-2", false);
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    let selected = rig.of("PROVIDER_FAILOVER.SELECT.SUCCEEDED");
    let wf2 = selected.iter().find(|p| p["workflowId"] == "wf-2").unwrap();
    assert_eq!(
        wf2["skipped"],
        json!([{"accountId": "a", "reason": "out_of_usage", "window": "session", "resetsAt": T0 + 3 * HOUR}])
    );
    assert_eq!(rig.factory.account("a").counters().turns, 1);

    // "Out" is said once for this account and window, with metadata only.
    rig.turn("wf-3", false);
    assert_eq!(rig.notices("a", "out"), 1);
    let notice = &rig.of("PROVIDER.LIMIT.NOTICE")[0];
    assert_eq!(notice["window"], "5h");
    assert_eq!(notice["resetsAt"], T0 + 3 * HOUR);
    assert_eq!(notice["resetSource"], "exact");
    assert!(notice.get("message").is_none() && notice.get("error").is_none());

    // The read-only limits view tells the same story.
    let view = rig.hub.limits_view();
    let a = view["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["accountId"] == "a")
        .unwrap();
    assert_eq!(a["state"], "out");
    assert_eq!(a["resetsAtMs"], T0 + 3 * HOUR);
    assert_eq!(a["window"], "5h");
    assert_eq!(a["resetSource"], "exact");
    let b = view["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["accountId"] == "b")
        .unwrap();
    assert_eq!(b["state"], "unknown");
    assert_eq!(b["resetSource"], "unknown");
}

#[test]
fn a_limit_error_without_a_reset_time_uses_the_stored_window() {
    let rig = Rig::new(&["a", "b"]);
    rig.reads("a", 97.0, T0 + 2 * HOUR);
    rig.hub.probe("a").unwrap();
    // The sibling is nearly used up too, so `a`, ranked first, still takes the turn.
    rig.reads("b", 97.0, T0 + 2 * HOUR);
    rig.hub.probe("b").unwrap();
    // e.g. "Your quota will reset in the next cycle": no time in the message.
    rig.factory.account("a").fail_next_turn(out_of_usage(None));
    rig.turn("wf-1", false);
    let view = rig.hub.limits_view();
    let a = &view["accounts"][0];
    assert_eq!(a["state"], "out");
    assert_eq!(a["resetsAtMs"], T0 + 2 * HOUR);
    // The window the error names was read exactly by the provider.
    assert_eq!(a["resetSource"], "exact");

    // An error naming no window: the fullest window's reset is a guess, said as such.
    let rig = Rig::new(&["a", "b"]);
    rig.reads("a", 97.0, T0 + 2 * HOUR);
    rig.hub.probe("a").unwrap();
    // The sibling is nearly used up too, so `a`, ranked first, still takes the turn.
    rig.reads("b", 97.0, T0 + 2 * HOUR);
    rig.hub.probe("b").unwrap();
    let mut unnamed = ProviderError::new(ErrorKind::QuotaExhausted, "quota exceeded");
    unnamed.window_kind = Some(WindowKind::Other);
    rig.factory.account("a").fail_next_turn(unnamed);
    rig.turn("wf-1", false);
    let a = &rig.hub.limits_view()["accounts"][0];
    assert_eq!(a["resetsAtMs"], T0 + 2 * HOUR);
    assert_eq!(a["resetSource"], "estimated");
}

#[test]
fn an_estimate_from_error_text_never_replaces_the_providers_exact_time() {
    let rig = Rig::new(&["a", "b"]);
    rig.reads("a", 97.0, T0 + 2 * HOUR);
    rig.hub.probe("a").unwrap();
    // The sibling is nearly used up too, so `a`, ranked first, still takes the turn.
    rig.reads("b", 97.0, T0 + 2 * HOUR);
    rig.hub.probe("b").unwrap();
    let mut guessed = out_of_usage(Some(T0 + 30 * MIN));
    guessed.reset_source = Some(tamma_providers::limits::ResetSource::Estimated);
    rig.factory.account("a").fail_next_turn(guessed);
    rig.turn("wf-1", false);
    assert_eq!(
        rig.factory.account("a").counters().turns,
        1,
        "`a` took the turn"
    );
    let a = &rig.hub.limits_view()["accounts"][0];
    assert_eq!(a["resetsAtMs"], T0 + 2 * HOUR);
    assert_eq!(a["resetSource"], "exact");
}

#[test]
fn nearly_used_up_accounts_are_avoided_for_long_tasks_only_when_another_can_run() {
    // Another company's account (a same-company account under its threshold comes first:
    // `a_nearly_used_up_account_gives_long_tasks_to_a_sibling_with_room`).
    let rig = Rig::with(&[("a", "claude"), ("b", "anthropicApi")]);
    rig.reads("a", 92.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();

    let long = rig.turn("long", true);
    assert_eq!(long["selected"]["instance_id"], "b", "{long}");
    let selected = rig.of("PROVIDER_FAILOVER.SELECT.SUCCEEDED");
    let skipped = &selected.iter().find(|p| p["workflowId"] == "long").unwrap()["skipped"];
    assert_eq!(skipped[0]["accountId"], "a");
    assert_eq!(skipped[0]["reason"], "nearly_used_up");

    // A quick reply still uses the first account (below its switching threshold).
    let short = rig.turn("short", false);
    assert_eq!(short["selected"]["instance_id"], "a", "{short}");

    // With no alternative, long work still runs on the nearly-used-up account.
    let only = Rig::new(&["a"]);
    only.reads("a", 92.0, T0 + HOUR);
    only.hub.probe("a").unwrap();
    let r = only.turn("long", true);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "a");
    // A warning is a badge, not a notice.
    assert_eq!(only.of("PROVIDER.LIMIT.NOTICE").len(), 0);
}

#[test]
fn the_only_account_waits_until_its_reset_and_then_resumes_on_schedule() {
    let rig = Rig::new(&["a"]);
    rig.reads("a", 40.0, T0 + 5 * HOUR);
    rig.hub.probe("a").unwrap();
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(r["suspension"]["next_eligible_at_ms"], T0 + HOUR, "{r}");
    assert_eq!(rig.notices("a", "out"), 1);

    // Before the reset nothing runs (and a fresh reading is not re-checked).
    rig.clock.advance(5 * MIN);
    let probes = rig.probes("a");
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(rig.probes("a"), probes);

    // The reset time passed: re-checked right away, back, and the work resumes.
    rig.clock.set(T0 + HOUR + 1_000);
    rig.reads("a", 0.0, T0 + 6 * HOUR);
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(rig.probes("a"), probes + 1);
    let resets = rig.of("PROVIDER.LIMIT.RESET_DETECTED");
    assert_eq!(resets.len(), 1);
    assert_eq!(resets[0]["detection"], "scheduled");
    assert_eq!(resets[0]["expectedResetsAt"], T0 + HOUR);
    assert_eq!(rig.notices("a", "back"), 1);
}

#[test]
fn an_early_reset_is_found_by_re_checking_a_stale_reading() {
    let rig = Rig::new(&["a", "b"]);
    rig.reads("a", 50.0, T0 + 5 * HOUR);
    rig.hub.probe("a").unwrap();
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + 3 * HOUR)));
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "b");

    // Fresh: routing trusts it.
    rig.clock.advance(2 * MIN);
    assert_eq!(rig.turn("wf-2", false)["selected"]["instance_id"], "b");

    // Stale (older than ten minutes): re-checked before acting; the plan was reset early.
    rig.clock.advance(10 * MIN);
    rig.reads("a", 3.0, T0 + 8 * HOUR);
    let r = rig.turn("wf-3", false);
    assert_eq!(r["selected"]["instance_id"], "a", "{r}");
    let resets = rig.of("PROVIDER.LIMIT.RESET_DETECTED");
    assert_eq!(resets.len(), 1);
    assert_eq!(resets[0]["detection"], "early");
    assert_eq!(rig.notices("a", "back"), 1);

    // Back is said once: later readings do not repeat it.
    rig.clock.advance(MIN);
    rig.reads("a", 4.0, T0 + 8 * HOUR);
    rig.hub.probe("a").unwrap();
    assert_eq!(rig.notices("a", "back"), 1);
    assert_eq!(rig.notices("a", "out"), 1);
}

#[test]
fn a_passed_reset_time_while_still_limited_stays_limited_and_is_re_checked_later() {
    let rig = Rig::new(&["a"]);
    rig.reads("a", 60.0, T0 + 5 * HOUR);
    rig.hub.probe("a").unwrap();
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");

    // The expected reset passed but the provider still reports the window full.
    rig.clock.set(T0 + HOUR + MIN);
    rig.reads("a", 100.0, T0 + 2 * HOUR);
    let probes = rig.probes("a");
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(r["suspension"]["next_eligible_at_ms"], T0 + 2 * HOUR, "{r}");
    assert_eq!(rig.probes("a"), probes + 1);
    assert_eq!(rig.notices("a", "back"), 0);
    assert_eq!(rig.notices("a", "out"), 1);
    assert!(rig.of("PROVIDER.LIMIT.RESET_DETECTED").is_empty());

    // Not re-checked again within the five-minute gap.
    rig.clock.advance(MIN);
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(rig.probes("a"), probes + 1);

    // At the new reset time it is checked again and comes back.
    rig.clock.set(T0 + 2 * HOUR + 1_000);
    rig.reads("a", 1.0, T0 + 7 * HOUR);
    assert_eq!(rig.turn("wf-1", false)["status"], "completed");
    assert_eq!(rig.probes("a"), probes + 2);
    assert_eq!(rig.notices("a", "back"), 1);
    assert_eq!(
        rig.of("PROVIDER.LIMIT.RESET_DETECTED")[0]["detection"],
        "scheduled"
    );
}

#[test]
fn without_a_quiet_usage_read_the_account_is_tried_once_per_reset_time() {
    let rig = Rig::new(&["a"]);
    // The tool has no quiet usage read (the scripted default): known after one check.
    rig.hub.probe("a").unwrap();
    let probes = rig.probes("a");
    let turns = || rig.factory.account("a").counters().turns;
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(turns(), 1);
    assert!(!rig.hub.ready_to_resume(&["a".into()]));

    // Before the reset: no turn at all.
    rig.clock.advance(30 * MIN);
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(turns(), 1);

    // After the reset: one try, which finds it still out until a newer time.
    rig.clock.set(T0 + HOUR + 1_000);
    assert!(rig.hub.ready_to_resume(&["a".into()]));
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + 2 * HOUR)));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(turns(), 2);
    assert_eq!(r["suspension"]["next_eligible_at_ms"], T0 + 2 * HOUR);
    assert_eq!(r["suspension"]["waiting_on"], json!(["a"]));

    // Not again before that newer reset, however often work asks.
    rig.clock.advance(10 * MIN);
    assert!(!rig.hub.ready_to_resume(&["a".into()]));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(turns(), 2);

    rig.clock.set(T0 + 2 * HOUR + 1_000);
    assert_eq!(rig.turn("wf-1", false)["status"], "completed");
    assert_eq!(turns(), 3);
    assert_eq!(rig.probes("a"), probes, "no quiet read to use");
    assert_eq!(rig.notices("a", "out"), 1);
    assert_eq!(rig.notices("a", "back"), 1);

    // With no reset time and no quiet read it waits: no blind turns, ever.
    let rig = Rig::new(&["a"]);
    rig.hub.probe("a").unwrap();
    rig.factory.account("a").fail_next_turn(out_of_usage(None));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    for _ in 0..3 {
        rig.clock.advance(2 * HOUR);
        assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    }
    assert_eq!(rig.factory.account("a").counters().turns, 1);
    assert!(!rig.hub.ready_to_resume(&["a".into()]));
}

#[test]
fn an_account_never_checked_is_read_quietly_before_any_retry() {
    let rig = Rig::new(&["a"]);
    // No reading yet (fresh start): the limit comes from a failed turn.
    rig.factory
        .account("a")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(rig.probes("a"), 0);
    // After the reset the quiet usage read runs first and shows it back: the work runs once.
    rig.clock.set(T0 + HOUR + 1_000);
    rig.reads("a", 2.0, T0 + 6 * HOUR);
    assert_eq!(rig.turn("wf-1", false)["status"], "completed");
    assert_eq!(rig.probes("a"), 1);
    assert_eq!(rig.factory.account("a").counters().turns, 2);
    assert_eq!(
        rig.of("PROVIDER.LIMIT.RESET_DETECTED")[0]["detection"],
        "scheduled"
    );
}

/// Shepherd's call: a sibling with no usage reading is not known to be over its threshold, so
/// it has room. `b` was never read; `a` is at 92%.
#[test]
fn r20_a_sibling_never_read_counts_as_having_room() {
    let rig = Rig::new(&["a", "b"]);
    rig.reads("a", 92.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();
    let r = rig.turn("long", true);
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(rig.factory.account("a").counters().turns, 0);
}

/// An account past its threshold ranks behind a same-company account under it (supervisor's
/// call): a nearly used up account takes no long work while a sibling has room.
#[test]
fn a_nearly_used_up_account_gives_long_tasks_to_a_sibling_with_room() {
    let rig = Rig::new(&["a", "b"]);
    rig.reads("a", 92.0, T0 + HOUR);
    rig.reads("b", 25.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();
    rig.hub.probe("b").unwrap();
    let r = rig.turn("long", true);
    assert_eq!(r["selected"]["instance_id"], "b", "{r}");
    assert_eq!(rig.factory.account("a").counters().turns, 0);
}

#[test]
fn usage_wobbling_around_ninety_percent_posts_nothing() {
    let rig = Rig::new(&["a"]);
    for pct in [90.2, 89.7, 90.4, 89.8, 90.1] {
        rig.reads("a", pct, T0 + 3 * HOUR);
        rig.hub.probe("a").unwrap();
        rig.clock.advance(MIN);
    }
    assert!(rig.of("PROVIDER.LIMIT.RESET_DETECTED").is_empty());
    assert!(rig.of("PROVIDER.LIMIT.NOTICE").is_empty());
}

#[test]
fn an_unnamed_outage_later_named_is_said_once() {
    let rig = Rig::new(&["a", "b"]);
    let mut unnamed = ProviderError::new(ErrorKind::QuotaExhausted, "quota exceeded");
    unnamed.window_kind = Some(WindowKind::Other);
    rig.factory.account("a").fail_next_turn(unnamed);
    rig.turn("wf-1", false);
    assert_eq!(rig.notices("a", "out"), 1);
    // A later reading names the window that ran out: the same outage, not a second notice.
    rig.clock.advance(11 * MIN);
    rig.reads("a", 100.0, T0 + 3 * HOUR);
    rig.hub.probe("a").unwrap();
    assert_eq!(rig.notices("a", "out"), 1);
    let a = &rig.hub.limits_view()["accounts"][0];
    assert_eq!(a["window"], "5h");
    assert_eq!(a["resetsAtMs"], T0 + 3 * HOUR);
}

#[test]
fn an_agent_sees_only_the_accounts_its_project_can_use() {
    let rig = Rig::new(&["a"]);
    rig.hub
        .register(spec(json!({
            "instance_id": "other", "driver": "claude", "account": "client-x",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "other-coding", "scope": {"project": "other", "role": "coder"},
            "entries": [{"instance_id": "other", "model": "m"}],
        }})))
        .unwrap();
    let ids = |v: Value| -> Vec<String> {
        v["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["accountId"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(rig.hub.limits_view_for(Some("shop"))), vec!["a"]);
    let mut other = ids(rig.hub.limits_view_for(Some("other")));
    other.sort();
    assert_eq!(other, vec!["a", "other"]);
    assert!(!rig
        .hub
        .limits_view_for(Some("shop"))
        .to_string()
        .contains("client-x"));
}

#[test]
fn project_limits_include_ranked_and_unranked_acp_accounts() {
    let rig = Rig::with(&[
        ("live", "acpRegistry:kimi-code"),
        ("observed", "antigravity"),
    ]);
    rig.hub
        .register(spec(json!({
            "instance_id": "local", "driver": "acpRegistry:glm-acp-agent", "models": ["m"],
            "account_home": "isolated",
            "plan_limits": [{"id": "requests", "period": "daily", "unit": "requests", "cap": 2}],
        })))
        .unwrap();
    rig.hub
        .register(spec(json!({
            "instance_id": "unknown", "driver": "acpRegistry:glm-acp-agent", "models": ["m"],
            "account_home": "isolated",
        })))
        .unwrap();
    rig.hub.probe("unknown").unwrap(); // The agent has no quiet usage reading.

    let reset = T0 + HOUR;
    rig.reads("live", 94.0, reset);
    rig.hub.probe("live").unwrap();
    rig.hub.probe("observed").unwrap();
    rig.factory
        .account("observed")
        .fail_next_turn(out_of_usage(None));
    for id in ["local", "observed"] {
        rig.hub
            .run_turn(spec(json!({
                "workflow_id": format!("use-{id}"), "project_id": "shop",
                "role": "coder", "input": "work",
                "model": {"instance_id": id, "model": "m"},
            })))
            .unwrap();
    }

    let view = rig.hub.limits_view_for(Some("shop"));
    let accounts = view["accounts"].as_array().unwrap();
    let account = |id: &str| accounts.iter().find(|a| a["accountId"] == id).unwrap();
    let live = account("live");
    assert_eq!(live["driver"], "acpRegistry:kimi-code");
    assert_eq!(live["inFallbackList"], true);
    assert_eq!(live["state"], "near");
    assert_eq!(live["usedPct"], 94.0);
    assert_eq!(live["window"], "5h");
    assert_eq!(live["resetsAt"], tamma_providers::clock::rfc3339(reset));
    assert_eq!(live["resetSource"], "exact");
    assert_eq!(live["canRun"], true);
    assert_eq!(live["canAutoCheck"], true);
    assert_eq!(live["stale"], false);

    let observed = account("observed");
    assert_eq!(observed["driver"], "antigravity");
    assert_eq!(observed["state"], "out");
    // A rejection without a CLI-reported percentage must not invent 100%.
    assert_eq!(observed["usedPct"], Value::Null);
    assert_eq!(observed["window"], "5h");
    assert_eq!(observed["resetsAt"], Value::Null);
    assert_eq!(observed["resetSource"], "unknown");
    assert_eq!(observed["canAutoCheck"], false);

    let local = account("local");
    assert_eq!(local["driver"], "acpRegistry:glm-acp-agent");
    assert_eq!(local["inFallbackList"], false);
    assert_eq!(local["state"], "ok");
    assert_eq!(local["usedPct"], 50.0);
    assert_eq!(local["window"], "daily");
    assert_eq!(local["resetsAtMs"], T0 + 24 * HOUR);
    assert_eq!(local["resetSource"], "estimated");

    let unknown = account("unknown");
    assert_eq!(unknown["inFallbackList"], false);
    assert_eq!(unknown["state"], "unknown");
    assert_eq!(unknown["usedPct"], Value::Null);
    assert_eq!(unknown["window"], Value::Null);
    assert_eq!(unknown["resetSource"], "unknown");

    rig.clock.advance(11 * MIN);
    let later = rig.hub.limits_view_for(Some("shop"));
    assert!(later["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| { a["accountId"] == "live" && a["stale"] == true }));
}

fn wait_for_catalog(rig: &Rig, id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !rig
        .of("PROVIDER.ACCOUNT.MODELS_REFRESHED")
        .iter()
        .any(|e| e["accountId"] == id)
    {
        assert!(std::time::Instant::now() < deadline, "catalog for {id}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The log lines written while `f` runs on this thread. A line logged from another thread (a
/// spawned thread, a tokio worker) is not captured.
///
/// One process-wide subscriber writes the lines of a thread that is capturing into that
/// thread's buffer, and skips every other thread's. A scoped subscriber (`with_default`) is
/// not enough here: while it is the only one registered, `tracing` works out a log line's
/// interest from whichever thread reaches that line first. A parallel test reaching it first,
/// with no subscriber of its own, marks the line "never", and it is then skipped on this
/// thread too.
fn logged<T>(f: impl FnOnce() -> T) -> (T, String) {
    use std::cell::{Cell, RefCell};
    thread_local! {
        static CAPTURING: Cell<bool> = const { Cell::new(false) };
        static CAPTURED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }
    /// Appends to this thread's capture buffer.
    struct ThreadBuffer;
    impl std::io::Write for ThreadBuffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            CAPTURED.with_borrow_mut(|captured| captured.extend_from_slice(bytes));
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;
        use tracing_subscriber::Layer as _;
        // Decided per event, never cached per line (as `filter_fn` would, again from whichever
        // thread reaches the line first): only a capturing thread formats anything. A line
        // logged while this thread's locals are torn down is skipped, not a panic.
        let capturing = tracing_subscriber::filter::DynFilterFn::new(|_, _| {
            CAPTURING.try_with(Cell::get).unwrap_or(false)
        });
        // `init` registers this subscriber a moment before it becomes the global default; a
        // line first reached in that window (microseconds, once per process) is cached as
        // "never". The first capture happens long after, once a rig is open.
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(|| ThreadBuffer)
                    .with_filter(capturing),
            )
            .init();
    });
    CAPTURING.set(true);
    let out = f();
    CAPTURING.set(false);
    let text = String::from_utf8(CAPTURED.take()).unwrap();
    (out, text)
}

/// What an agent says when its list call fails (its RPC error, its stderr) can name the person,
/// their account or a session: none of it is logged or shown, only Tamma's own reason. An
/// empty list and an account that can't be prepared log and show Tamma's reason too. Failure
/// messages name only the field under test, never the log or the account.
#[test]
fn an_agents_error_text_never_reaches_the_log_or_the_accounts_reason() {
    let rig = Rig::with(&[("kimi", "acpRegistry:kimi-code")]);
    wait_for_catalog(&rig, "kimi");
    let said = [
        "ada.lovelace@example.org",
        "acct-lovelace-analytical",
        "session_1f2e3d4c-5b6a-4789-8abc-0d1e2f3a4b5c",
    ];
    let refresh_says = |reason: &str| {
        let (refreshed, log) = logged(|| rig.hub.models_refresh("kimi").unwrap());
        assert!(log.contains("model discovery failed"), "nothing logged");
        assert!(log.contains(reason), "the log has no reason {reason:?}");
        let account = rig.hub.list(false)["accounts"][0].clone();
        let shown = account["discovery_error"].as_str().unwrap_or_default();
        assert_eq!(shown, reason);
        for (i, text) in said.iter().enumerate() {
            assert!(!log.contains(text), "said[{i}] is in the log");
            assert!(
                !refreshed.to_string().contains(text),
                "said[{i}] is in the refresh answer"
            );
            assert!(
                !account.to_string().contains(text),
                "said[{i}] is in the account"
            );
        }
    };
    for (kind, reason) in [
        (ErrorKind::Unknown, "the list call failed"),
        (ErrorKind::Unavailable, "the provider is unavailable"),
        (ErrorKind::AuthExpired, "not signed in"),
    ] {
        rig.factory
            .account("kimi")
            .set_models(Err(ProviderError::new(
                kind,
                format!(
                    "session {} for {} ({}) was refused",
                    said[2], said[0], said[1]
                ),
            )));
        refresh_says(reason);
    }
    rig.factory.account("kimi").set_models(Ok(Vec::new()));
    refresh_says("the provider returned no models");

    // An account folder that has gone away: no list call runs.
    let folders = tempfile::tempdir().unwrap();
    // A plain drive path on Windows (no `\\?\` prefix), as a person picks one.
    let custom = tamma_core::paths::canonicalize(folders.path())
        .unwrap()
        .join("work");
    std::fs::create_dir(&custom).unwrap();
    rig.hub
        .update(spec(
            json!({"instance_id": "kimi", "account_home": {"custom": custom}}),
        ))
        .unwrap();
    std::fs::remove_dir(&custom).unwrap();
    let discoveries = rig.factory.account("kimi").counters().discoveries;
    refresh_says("the account could not be prepared");
    assert_eq!(
        rig.factory.account("kimi").counters().discoveries,
        discoveries
    );
}

#[test]
fn project_model_catalogs_refresh_on_demand_with_redacted_per_account_fallbacks() {
    let rig = Rig::with(&[("api", "openaiApi"), ("fallback", "claude")]);
    for (id, driver) in [("private", "claude"), ("unranked", "acpRegistry:kimi-code")] {
        rig.hub
            .register(spec(json!({
                "instance_id": id, "driver": driver, "models": ["m"],
                "account_home": "isolated",
            })))
            .unwrap();
    }
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "private-coding", "scope": {"project": "other", "role": "coder"},
            "entries": [{"instance_id": "PRIVATE", "model": "m"}],
        }})))
        .unwrap();
    for id in ["api", "fallback", "private", "unranked"] {
        wait_for_catalog(&rig, id);
    }
    let api = rig.factory.account("api");
    rig.hub
        .update(spec(json!({"instance_id": "api", "default_model": "m"})))
        .unwrap();
    api.set_models(Ok(vec!["old-model".into()]));
    rig.hub.models_refresh("api").unwrap();
    let original_discoveries = api.counters().discoveries;
    let hidden_discoveries = rig.factory.account("private").counters().discoveries;
    let raw_secret = concat!("sk-", "proj-A1B2C3D4E5F6G7H8I9J0ABC");
    api.set_models(Ok(vec![
        "vendor/new-model".into(),
        "another-model".into(),
        "vendor/new-model".into(),
        "/private/account/catalog.json".into(),
        raw_secret.into(),
    ]));
    rig.factory
        .account("fallback")
        .set_models(Err(ProviderError::new(
            ErrorKind::Unavailable,
            "sensitive diagnostic /private/account/stderr test-token",
        )));

    let cached = rig
        .hub
        .models_view_for(Some("shop"), Some("API"), Some("OPENAI-API"), false);
    assert_eq!(cached["refreshed"], false);
    assert_eq!(cached["accounts"][0]["models"], json!(["old-model", "m"]));
    assert_eq!(api.counters().discoveries, original_discoveries);

    let refreshed = rig.hub.models_view_for(Some("shop"), None, None, true);
    assert_eq!(refreshed["refreshed"], true);
    let accounts = refreshed["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 3, "{refreshed}");
    assert_eq!(accounts[0]["accountId"], "api");
    assert_eq!(accounts[0]["inFallbackList"], true);
    assert_eq!(accounts[0]["driver"], "openaiApi");
    assert_eq!(
        accounts[0]["models"],
        json!(["vendor/new-model", "another-model", "m"])
    );
    assert_eq!(accounts[0]["discoveryError"], Value::Null);
    assert_eq!(accounts[0]["defaultModel"], "m");
    assert_eq!(accounts[0]["customModels"], json!(["m"]));
    assert!(accounts[0]["discoveredAt"].is_string());
    assert_eq!(accounts[1]["accountId"], "fallback");
    assert_eq!(accounts[1]["discoveryError"], "the provider is unavailable");
    assert_eq!(accounts[1]["catalogBuiltin"], true);
    assert!(accounts[1]["models"]
        .as_array()
        .unwrap()
        .contains(&json!("m")));
    assert!(accounts[1]["models"].as_array().unwrap().len() > 1);
    assert_eq!(accounts[2]["accountId"], "unranked");
    assert_eq!(accounts[2]["inFallbackList"], false);
    assert_eq!(api.counters().discoveries, original_discoveries + 1);
    assert_eq!(
        rig.factory.account("private").counters().discoveries,
        hidden_discoveries
    );
    let raw = refreshed.to_string();
    for secret in [
        raw_secret,
        "test-token",
        "/private/account",
        "credential",
        "sensitive diagnostic",
    ] {
        assert!(!raw.contains(secret), "{raw}");
    }

    let filtered = rig
        .hub
        .models_view_for(Some("shop"), Some("Api"), Some("OPENAIAPI"), false);
    assert_eq!(filtered["accounts"], json!([accounts[0]]));
    for id in ["private", "missing", "ap"] {
        let filtered = rig.hub.models_view_for(Some("shop"), Some(id), None, true);
        assert_eq!(filtered["accounts"], json!([]));
    }
    assert_eq!(
        rig.factory.account("private").counters().discoveries,
        hidden_discoveries
    );
    let other = rig
        .hub
        .models_view_for(Some("other"), Some("private"), None, false);
    assert_eq!(other["accounts"][0]["inFallbackList"], true);

    rig.clock.advance(24 * HOUR);
    api.set_models(Err(ProviderError::unsupported("catalog unavailable")));
    let cached_fallback = rig
        .hub
        .models_view_for(Some("shop"), Some("api"), None, true);
    assert_eq!(
        cached_fallback["accounts"][0]["models"],
        accounts[0]["models"]
    );
    assert_eq!(cached_fallback["accounts"][0]["catalogBuiltin"], false);
    assert!(cached_fallback["accounts"][0]["discoveryError"].is_string());
    assert_eq!(
        cached_fallback["accounts"][0]["discoveredAt"],
        accounts[0]["discoveredAt"]
    );
    assert_ne!(
        cached_fallback["now"],
        cached_fallback["accounts"][0]["discoveredAt"]
    );
    let calls_before_disable = api.counters().discoveries;
    rig.hub
        .update(spec(json!({"instance_id": "api", "enabled": false})))
        .unwrap();
    let disabled = rig
        .hub
        .models_view_for(Some("shop"), Some("api"), None, true);
    assert_eq!(disabled["accounts"][0]["canRun"], false);
    assert_eq!(disabled["accounts"][0]["inFallbackList"], true);
    assert_eq!(api.counters().discoveries, calls_before_disable);

    let hub = Arc::downgrade(&rig.hub);
    rig.factory
        .account("unranked")
        .during_next_discovery(move || {
            hub.upgrade()
                .unwrap()
                .set_chain(spec(json!({"chain": {
                    "id": "private-review", "scope": {"project": "other", "role": "reviewer"},
                    "entries": [{"instance_id": "unranked", "model": "m"}],
                }})))
                .unwrap();
        });
    let changed_scope = rig
        .hub
        .models_view_for(Some("shop"), Some("unranked"), None, true);
    assert_eq!(changed_scope["accounts"], json!([]));
}

#[test]
fn disabling_an_account_during_discovery_preserves_its_catalog() {
    let rig = Rig::new(&["a"]);
    wait_for_catalog(&rig, "a");
    let account = rig.factory.account("a");
    account.set_models(Ok(vec!["vendor/model:tag".into()]));
    let before = rig.hub.models_view_for(Some("shop"), Some("a"), None, true);
    assert_eq!(before["accounts"][0]["discoveryError"], Value::Null);
    assert_eq!(
        before["accounts"][0]["models"],
        json!(["vendor/model:tag", "m"])
    );
    rig.clock.advance(MIN);
    account.set_models(Err(ProviderError::unsupported("catalog unavailable")));
    let hub = Arc::downgrade(&rig.hub);
    account.during_next_discovery(move || {
        hub.upgrade()
            .unwrap()
            .update(spec(json!({"instance_id": "a", "enabled": false})))
            .unwrap();
    });
    let after = rig.hub.models_view_for(Some("shop"), Some("a"), None, true);
    assert_eq!(after["accounts"][0]["canRun"], false);
    for key in ["models", "discoveredAt", "discoveryError"] {
        assert_eq!(
            after["accounts"][0][key], before["accounts"][0][key],
            "{key}"
        );
    }
}

/// Out with no quiet usage read and no reset time.
fn out_silently(rig: &Rig, id: &str) {
    rig.hub.probe(id).unwrap(); // the scripted tool has no quiet read
    rig.factory.account(id).fail_next_turn(out_of_usage(None));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "suspended", "{r}");
    let view = rig.hub.limits_view();
    assert_eq!(view["accounts"][0]["canAutoCheck"], false, "{view}");
}

#[test]
fn try_again_on_a_cli_or_agent_tool_sends_no_turn_and_lets_the_next_task_through() {
    for driver in ["claude", "codex", "gemini", "acpRegistry:kimi-code"] {
        let rig = Rig::with(&[("a", driver)]);
        out_silently(&rig, "a");
        rig.clock.advance(6 * HOUR);
        assert!(!rig.hub.ready_to_resume(&["a".into()]), "{driver}");
        let sent = rig.factory.account("a").requests().len();

        // Try again: no synthetic turn at all — the next piece of work is the check.
        let r = rig.hub.limit_try_again("a").unwrap();
        assert_eq!(r["status"], "next_task", "{driver}: {r}");
        assert_eq!(
            rig.factory.account("a").requests().len(),
            sent,
            "{driver}: no turn sent"
        );
        // The 60-second check alone never resumes everything waiting on it.
        assert!(!rig.hub.ready_to_resume(&["a".into()]), "{driver}");
        assert_eq!(rig.hub.limit_try_again("a").unwrap()["status"], "too_soon");

        // The daemon gives the pass to the oldest waiting work (wf-1), which runs on it
        // through the normal path, once: still out.
        rig.hub.grant_try_pass("a", Some("wf-1")).unwrap();
        rig.factory.account("a").fail_next_turn(out_of_usage(None));
        assert_eq!(rig.turn("wf-1", false)["status"], "suspended", "{driver}");
        assert_eq!(rig.factory.account("a").requests().len(), sent + 1);
        // The pass is spent: no further turns until the next Try again.
        assert_eq!(rig.turn("wf-1", false)["status"], "suspended", "{driver}");
        assert_eq!(rig.factory.account("a").requests().len(), sent + 1);

        // A minute later, Try again again: this time the work goes through and it is back.
        rig.clock.advance(MIN);
        assert_eq!(rig.hub.limit_try_again("a").unwrap()["status"], "next_task");
        rig.hub.grant_try_pass("a", Some("wf-1")).unwrap();
        let r = rig.turn("wf-1", false);
        assert_eq!(r["status"], "completed", "{driver}: {r}");
        assert_eq!(rig.notices("a", "back"), 1, "{driver}");
        // The work ran in the normal working directory, never the account's own folder.
        let req = rig.factory.account("a").requests().last().unwrap().clone();
        assert!(!req.input.contains("availability check"), "{driver}");
    }
}

#[test]
fn try_again_on_an_api_account_sends_one_tiny_governed_request() {
    let rig = Rig::with(&[("api", "anthropicApi")]);
    out_silently(&rig, "api");
    let recorded = || rig.of("COST.TURN.RECORDED").len();
    let before = recorded();

    // Still out: it stays out, keeps waiting, and the request is tiny and recorded.
    rig.factory
        .account("api")
        .fail_next_turn(out_of_usage(None));
    let r = rig.hub.limit_try_again("api").unwrap();
    assert_eq!(r["status"], "still_out", "{r}");
    assert_eq!(r["method"], "small_request");
    let small = rig
        .factory
        .account("api")
        .requests()
        .last()
        .unwrap()
        .clone();
    assert_eq!(small.max_output_tokens, Some(16));
    assert!(small.input.contains("availability check"));
    assert_eq!(small.model, "m", "the account's default model");
    assert!(!rig.hub.ready_to_resume(&["api".into()]));
    assert_eq!(
        rig.hub.limit_try_again("api").unwrap()["status"],
        "too_soon"
    );

    // A minute later: back, recorded like any turn (usage and cost), said once.
    rig.clock.advance(MIN);
    let r = rig.hub.limit_try_again("api").unwrap();
    assert_eq!(r["status"], "back", "{r}");
    assert!(recorded() > before, "usage and cost recorded");
    assert_eq!(rig.notices("api", "back"), 1);
    assert!(rig.hub.ready_to_resume(&["api".into()]));
}

#[test]
fn try_again_keeps_the_providers_exact_time_over_an_estimate() {
    let rig = Rig::with(&[("api", "anthropicApi")]);
    rig.hub.probe("api").unwrap();
    rig.factory
        .account("api")
        .fail_next_turn(out_of_usage(Some(T0 + 4 * HOUR)));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    let mut guess = out_of_usage(Some(T0 + 30 * MIN));
    guess.reset_source = Some(tamma_providers::limits::ResetSource::Estimated);
    rig.factory.account("api").fail_next_turn(guess);
    assert_eq!(
        rig.hub.limit_try_again("api").unwrap()["status"],
        "still_out"
    );
    let a = &rig.hub.limits_view()["accounts"][0];
    assert_eq!(a["resetsAtMs"], T0 + 4 * HOUR);
    assert_eq!(a["resetSource"], "exact");
}

#[test]
fn an_unknown_quiet_read_is_tried_without_locking_the_account_out() {
    // Never checked: Try again tries the quiet read first; finding none, it goes on to the
    // next way to check without making the person wait a minute.
    let rig = Rig::new(&["a"]);
    rig.factory.account("a").fail_next_turn(out_of_usage(None));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    let r = rig.hub.limit_try_again("a").unwrap();
    assert_eq!(r["status"], "next_task", "{r}");
    assert_eq!(rig.probes("a"), 1);
}

#[test]
fn try_again_uses_the_quiet_read_when_there_is_one() {
    let rig = Rig::new(&["a"]);
    rig.reads("a", 100.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();
    let turns = rig.factory.account("a").counters().turns;
    rig.clock.advance(2 * MIN);
    rig.reads("a", 4.0, T0 + 6 * HOUR);
    let r = rig.hub.limit_try_again("a").unwrap();
    assert_eq!(r["status"], "back", "{r}");
    assert_eq!(r["method"], "usage_read");
    assert_eq!(
        rig.factory.account("a").counters().turns,
        turns,
        "no request sent"
    );
}

#[test]
fn an_api_account_with_no_read_never_gets_blind_turns() {
    let rig = Rig::with(&[("api", "anthropicApi")]);
    rig.factory
        .account("api")
        .fail_next_turn(out_of_usage(None));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    rig.hub.recheck_stale();
    for _ in 0..4 {
        rig.clock.advance(3 * HOUR);
        rig.hub.recheck_stale();
        assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
        assert!(!rig.hub.ready_to_resume(&["api".into()]));
    }
    assert_eq!(rig.factory.account("api").counters().turns, 1);
}

#[test]
fn a_try_again_pass_is_used_only_by_the_work_it_was_given_to() {
    let rig = Rig::new(&["a"]);
    out_silently(&rig, "a");
    assert_eq!(rig.hub.limit_try_again("a").unwrap()["status"], "next_task");
    rig.hub.grant_try_pass("a", Some("wf-1")).unwrap();
    let sent = rig.factory.account("a").requests().len();

    // An unrelated run asks first: it cannot take the pass.
    assert_eq!(rig.turn("wf-other", false)["status"], "suspended");
    assert_eq!(rig.factory.account("a").requests().len(), sent);
    // The work it was given to uses it.
    assert_eq!(rig.turn("wf-1", false)["status"], "completed");
    assert_eq!(rig.factory.account("a").requests().len(), sent + 1);

    // With nothing waiting, the pass goes to whichever task comes next.
    let rig = Rig::new(&["a"]);
    out_silently(&rig, "a");
    rig.hub.grant_try_pass("a", None).unwrap();
    assert_eq!(rig.turn("wf-new", false)["status"], "completed");
}

#[test]
fn a_quiet_read_that_cannot_be_made_is_not_an_answer() {
    let rig = Rig::new(&["a"]);
    rig.reads("a", 100.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();
    rig.factory.account("a").set_probe(Err(ProviderError::new(
        ErrorKind::Unavailable,
        "network down",
    )));
    rig.clock.advance(2 * MIN);
    let r = rig.hub.limit_try_again("a").unwrap();
    assert_eq!(r["status"], "failed", "{r}");
}

#[test]
fn a_re_check_without_the_model_skips_probes_that_start_it() {
    let rig = Rig::new(&["a", "b"]);
    for id in ["a", "b"] {
        rig.reads(id, 50.0, T0 + 5 * HOUR);
        rig.hub.probe(id).unwrap();
        rig.factory
            .account(id)
            .fail_next_turn(out_of_usage(Some(T0 + 3 * HOUR)));
    }
    rig.factory.account("a").set_probe_runs_model(true);
    rig.turn("wf-1", false);
    rig.turn("wf-2", false);
    // Both readings are now stale.
    rig.clock.advance(12 * MIN);
    let (a, b) = (rig.probes("a"), rig.probes("b"));
    rig.hub.recheck_stale_without_model();
    assert_eq!(
        rig.probes("a"),
        a,
        "the probe that starts the model is skipped"
    );
    assert_eq!(rig.probes("b"), b + 1, "a plain account read still runs");
    // The full re-check (once the tutorial is finished) runs it.
    rig.hub.recheck_stale();
    assert_eq!(rig.probes("a"), a + 1);
}

#[test]
fn an_antigravity_account_out_of_quota_is_skipped_until_its_reset_and_then_comes_back() {
    use tamma_providers::drivers::antigravity_errors::{limit_error, refusal_error};
    let rig = Rig::with(&[("ag", "antigravity"), ("b", "claude")]);
    let turns = || rig.factory.account("ag").counters().turns;
    // What agy reports when the account's quota for the period is used up.
    let quota = limit_error(
        "Error 429, Message: Quota exhausted for this model., Status: RESOURCE_EXHAUSTED, \
         Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com \
         metadata:map[quotaResetDelay:1h0m0s] reason:QUOTA_EXHAUSTED]]",
        rig.now(),
    )
    .unwrap();
    rig.factory.account("ag").fail_next_turn(quota);
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "b");
    let view = rig.hub.limits_view();
    let ag = view["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["accountId"] == "ag")
        .unwrap()
        .clone();
    assert_eq!(ag["state"], "out");
    assert_eq!(ag["resetsAtMs"], T0 + HOUR);
    assert_eq!(ag["resetSource"], "exact");
    assert_eq!(rig.notices("ag", "out"), 1);

    // Until the reset, routing skips it without trying.
    rig.clock.advance(30 * MIN);
    assert_eq!(rig.turn("wf-2", false)["selected"]["instance_id"], "b");
    assert_eq!(turns(), 1);

    // After the reset it is tried again, works, and is said to be back.
    rig.clock.set(T0 + HOUR + 1_000);
    let r = rig.turn("wf-3", false);
    assert_eq!(r["selected"]["instance_id"], "ag", "{r}");
    assert_eq!(turns(), 2);
    assert_eq!(rig.notices("ag", "back"), 1);

    // A `refusal` with no reset time: out, with the usual unknown-reset handling (no invented
    // time, no blind retries).
    let rig = Rig::with(&[("ag", "antigravity")]);
    rig.hub.probe("ag").unwrap();
    rig.factory
        .account("ag")
        .fail_next_turn(refusal_error("", rig.now()));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    let a = &rig.hub.limits_view()["accounts"][0];
    assert_eq!(a["state"], "out");
    assert!(a["resetsAtMs"].is_null(), "{a}");
    assert_eq!(a["resetSource"], "unknown");
    rig.clock.advance(3 * HOUR);
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(rig.factory.account("ag").counters().turns, 1);
}

/// Antigravity's limits as `agy usage --json` reports them: a 5-hour and a weekly window for
/// each model group.
fn agy_groups(at: i64, gemini: (f64, Option<i64>), other: (f64, Option<i64>)) -> UsageSnapshot {
    use tamma_providers::usage::WindowGroup;
    let group = |name: &str, models: &[&str]| WindowGroup {
        name: name.into(),
        models: models.iter().map(|m| (*m).to_owned()).collect(),
    };
    let w = |id: &str, g: &WindowGroup, pct: f64, resets: Option<i64>, kind| UsageWindow {
        id: id.into(),
        kind,
        label: String::new(),
        used_percent: pct,
        resets_at_ms: resets,
        window_duration_mins: None,
        model_scope: None,
        group: Some(g.clone()),
        provenance: Provenance::UpstreamProbe,
    };
    let (g, o) = (
        group("Gemini Models", &["gem"]),
        group("Claude and GPT models", &["gpt"]),
    );
    let mut s = UsageSnapshot::new(at);
    s.windows = vec![
        w("agy:gemini-5h", &g, gemini.0, gemini.1, WindowKind::Session),
        w(
            "agy:gemini-weekly",
            &g,
            20.0,
            Some(at + 100 * HOUR),
            WindowKind::Weekly,
        ),
        w("agy:3p-5h", &o, other.0, other.1, WindowKind::Session),
        w("agy:3p-weekly", &o, 0.0, None, WindowKind::Weekly),
    ];
    s
}

#[test]
fn a_used_up_antigravity_model_group_holds_back_only_its_own_models() {
    let rig = Rig::with(&[("ag", "antigravity"), ("b", "claude")]);
    rig.hub
        .update(spec(json!({"instance_id": "ag", "models": ["gem", "gpt"]})))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"}, "entries": [
                {"instance_id": "ag", "model": "gem"},
                {"instance_id": "ag", "model": "gpt"},
                {"instance_id": "b", "model": "m"},
            ],
        }})))
        .unwrap();
    let view = |rig: &Rig| {
        rig.hub.limits_view()["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["accountId"] == "ag")
            .unwrap()
            .clone()
    };

    // The Gemini group is used up until T0+2h; the other group has room.
    rig.factory.account("ag").set_probe(Ok(agy_groups(
        rig.now(),
        (100.0, Some(T0 + 2 * HOUR)),
        (10.0, Some(T0 + 4 * HOUR)),
    )));
    rig.hub.probe("ag").unwrap();
    let r = rig.turn("wf-1", false);
    assert_eq!(r["selected"]["instance_id"], "ag", "{r}");
    assert_eq!(r["selected"]["model"], "gpt", "{r}");
    // The account still runs, so it isn't out: its best group decides how much is left.
    let ag = view(&rig);
    assert_eq!(ag["state"], "ok", "{ag}");
    assert_eq!(ag["usedPct"], 10.0, "{ag}");
    assert_eq!(rig.notices("ag", "out"), 0);

    // Both groups used up: the account is out until the first group comes back.
    rig.clock.advance(MIN);
    rig.factory.account("ag").set_probe(Ok(agy_groups(
        rig.now(),
        (100.0, Some(T0 + 2 * HOUR)),
        (100.0, Some(T0 + 4 * HOUR)),
    )));
    rig.hub.probe("ag").unwrap();
    assert_eq!(rig.turn("wf-2", false)["selected"]["instance_id"], "b");
    let ag = view(&rig);
    assert_eq!(ag["state"], "out", "{ag}");
    assert_eq!(ag["resetsAtMs"], T0 + 2 * HOUR, "{ag}");
    assert_eq!(rig.notices("ag", "out"), 1);

    // The Gemini group resets (unused again: no reset pending); the other is still out.
    rig.clock.set(T0 + 2 * HOUR + MIN);
    rig.factory.account("ag").set_probe(Ok(agy_groups(
        rig.now(),
        (0.0, None),
        (100.0, Some(T0 + 4 * HOUR)),
    )));
    let probed = rig.hub.probe("ag").unwrap();
    assert_eq!(probed["recovered"], true);
    let r = rig.turn("wf-3", false);
    assert_eq!(r["selected"]["instance_id"], "ag", "{r}");
    assert_eq!(r["selected"]["model"], "gem", "{r}");
    assert_eq!(view(&rig)["state"], "ok");

    // The windows reach the usage view with their group.
    let windows = probed["usage"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 4, "{probed}");
    let gemini = windows.iter().find(|w| w["id"] == "agy:gemini-5h").unwrap();
    assert_eq!(gemini["group"]["name"], "Gemini Models", "{probed}");
    assert_eq!(gemini["group"]["models"], json!(["gem"]), "{probed}");
}

/// Try again asks the tool afresh; a background check may use a reading the tool cached.
#[test]
fn try_again_skips_a_cached_reading() {
    let rig = Rig::new(&["a"]);
    rig.reads("a", 20.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();
    assert_eq!(rig.factory.account("a").counters().fresh_probes, 0);
    rig.hub.limit_try_again("a").unwrap();
    assert_eq!(rig.factory.account("a").counters().fresh_probes, 1);
}

/// A limit error from a turn blocks the whole Antigravity account until the next reading by
/// model group. That reading shows the other group has room, so its models run again at once.
#[test]
fn a_reading_by_model_group_lifts_a_turn_errors_whole_account_block() {
    use tamma_providers::drivers::antigravity_errors::limit_error;
    let rig = Rig::with(&[("ag", "antigravity"), ("b", "claude")]);
    rig.hub
        .update(spec(json!({"instance_id": "ag", "models": ["gem", "gpt"]})))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"}, "entries": [
                {"instance_id": "ag", "model": "gem"},
                {"instance_id": "ag", "model": "gpt"},
                {"instance_id": "b", "model": "m"},
            ],
        }})))
        .unwrap();
    let quota = limit_error(
        "Error 429, Message: Quota exhausted for this model., Status: RESOURCE_EXHAUSTED, \
         Details: [map[metadata:map[quotaResetDelay:3h0m0s] reason:QUOTA_EXHAUSTED]]",
        rig.now(),
    )
    .unwrap();
    rig.factory.account("ag").fail_next_turn(quota);
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "b");

    rig.clock.advance(MIN);
    rig.factory.account("ag").set_probe(Ok(agy_groups(
        rig.now(),
        (100.0, Some(T0 + 2 * HOUR)),
        (10.0, Some(T0 + 4 * HOUR)),
    )));
    rig.hub.probe("ag").unwrap();
    let r = rig.turn("wf-2", false);
    assert_eq!(r["selected"]["instance_id"], "ag", "{r}");
    assert_eq!(r["selected"]["model"], "gpt", "{r}");
    let view = rig.hub.limits_view();
    let ag = view["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["accountId"] == "ag")
        .unwrap();
    assert_eq!(ag["state"], "ok", "{ag}");
}

#[test]
fn a_fresh_read_after_the_reset_that_still_shows_it_used_up_wins() {
    let rig = Rig::new(&["a"]);
    let mut out = out_of_usage(Some(T0 + HOUR));
    out.reset_source = Some(tamma_providers::limits::ResetSource::Exact);
    rig.factory.account("a").fail_next_turn(out);
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    rig.clock.advance(HOUR + 2 * MIN);
    // The exact reset time passed and nothing was read since: one trial is due.
    assert!(rig.hub.ready_to_resume(&["a".into()]));
    // A quiet read after the reset still shows the window used up: it wins, for routing,
    // the dry run and resuming alike.
    rig.reads("a", 100.0, T0 + HOUR);
    rig.hub.probe("a").unwrap();
    assert!(!rig.hub.ready_to_resume(&["a".into()]));
    let turns = rig.factory.account("a").counters().turns;
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(
        rig.factory.account("a").counters().turns,
        turns,
        "no trial turn"
    );
}

#[path = "account_limits/legacy_readings.rs"]
mod legacy_readings;

/// Only a subscription account brings its company's subscriptions forward. An API key is not
/// their sibling: when an Anthropic key ranked first runs out, the work follows the ranking to
/// codex, not to the Claude subscription ranked after it.
#[test]
fn an_api_key_running_out_does_not_bring_its_companys_subscriptions_forward() {
    let rig = Rig::with(&[
        ("api", "anthropicApi"),
        ("codex", "codex"),
        ("claude", "claude"),
    ]);
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "api");
    rig.factory
        .account("api")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "codex", "{r}");
    assert_eq!(rig.factory.account("claude").counters().turns, 0);
}

/// A running account that runs out moves to its sibling before another company ranked
/// between them: the company's accounts are compared at the running account's place.
#[test]
fn a_running_account_out_moves_to_its_sibling_before_another_company_ranked_between() {
    let rig = Rig::with(&[
        ("claude", "claude"),
        ("codex", "codex"),
        ("claude-msd", "claude"),
    ]);
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "claude");
    rig.factory
        .account("claude")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "claude-msd", "{r}");
    assert_eq!(rig.factory.account("codex").counters().turns, 0);
}

/// The running account brings its company forward only to its own place: another company
/// ranked before it, back after its reset, keeps its place when the running account runs out.
/// No automatic return, so the turn stays on `claude` until it runs out.
#[test]
fn a_company_ranked_before_the_running_account_keeps_its_place() {
    let rig = Rig::with(&[
        ("codex", "codex"),
        ("claude", "claude"),
        ("claude-msd", "claude"),
    ]);
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"},
            "entries": [
                {"instance_id": "codex", "model": "m"},
                {"instance_id": "claude", "model": "m"},
                {"instance_id": "claude-msd", "model": "m"},
            ],
            "policy": {"mode": "auto_any_in_chain", "auto_return_on_recovery": false},
        }})))
        .unwrap();
    rig.factory
        .account("codex")
        .fail_next_turn(out_of_usage(Some(T0 + HOUR)));
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "claude");
    rig.clock.set(T0 + HOUR + 1_000);
    rig.reads("codex", 0.0, T0 + 6 * HOUR);
    // codex is back, and the turn stays where it runs.
    assert_eq!(rig.turn("wf-1", false)["selected"]["instance_id"], "claude");
    rig.factory
        .account("claude")
        .fail_next_turn(out_of_usage(Some(T0 + 2 * HOUR)));
    let r = rig.turn("wf-1", false);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "codex", "{r}");
    assert_eq!(rig.factory.account("claude-msd").counters().turns, 0);
}
