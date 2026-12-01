//! Knowing when each account runs out and when it comes back: routing skips an exhausted
//! account and says why, avoids a nearly-used-up account for long work, re-checks stale or
//! expired readings (and detects early and on-schedule resets), waits when the only account is
//! out, and posts each "out" / "back" notice once.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::ProviderError;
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
                    providers_dir: dir.path().join("providers"),
                    factory: factory.clone(),
                    clock: clock.clone(),
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: Vec::new(),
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
    // e.g. "Your quota will reset in the next cycle": no time in the message.
    rig.factory.account("a").fail_next_turn(out_of_usage(None));
    rig.turn("wf-1", false);
    let view = rig.hub.limits_view();
    let a = &view["accounts"][0];
    assert_eq!(a["state"], "out");
    assert_eq!(a["resetsAtMs"], T0 + 2 * HOUR);
    assert_eq!(a["resetSource"], "estimated");
}

#[test]
fn nearly_used_up_accounts_are_avoided_for_long_tasks_only_when_another_can_run() {
    // Another company's account (same-company accounts are never balanced, only switched on
    // real exhaustion).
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
fn without_a_quiet_usage_read_a_recovery_trial_runs_at_most_every_five_minutes() {
    // Never read quietly (no usage read known for this account).
    let rig = Rig::new(&["a"]);
    rig.factory.account("a").fail_next_turn(out_of_usage(None));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    let turns = || rig.factory.account("a").counters().turns;
    assert_eq!(turns(), 1);

    // No reset time: wait the re-check gap, then one small real turn finds it still out.
    rig.clock.advance(MIN);
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(turns(), 1);
    rig.clock.advance(5 * MIN);
    rig.factory.account("a").fail_next_turn(out_of_usage(None));
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    assert_eq!(turns(), 2);
    assert_eq!(rig.probes("a"), 0);

    // Five minutes later the next trial succeeds: back, once.
    rig.clock.advance(MIN);
    assert_eq!(rig.turn("wf-1", false)["status"], "suspended");
    rig.clock.advance(5 * MIN);
    assert_eq!(rig.turn("wf-1", false)["status"], "completed");
    assert_eq!(rig.notices("a", "out"), 1);
    assert_eq!(rig.notices("a", "back"), 1);
}
