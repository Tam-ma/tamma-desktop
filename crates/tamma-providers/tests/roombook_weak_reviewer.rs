//! Benchmark run v0.1.48 roombook-move (wf-01a24d75-86dc-7570-bc92-32ac5bc1bf15): five reviewer
//! turns ran on OpenCode's unnamed default `ollama/qwen2.5:7b` (rank position 7, `fellBack:
//! true`, no ask, each recorded `reviewer_independence: cross_provider`, `reviewer_model_listed:
//! false`): 22:38:52 and 22:44:52 (plan reviews), 23:20:28, 23:25:19 and 23:37:45 (diff reviews).
//! 22.7 minutes of model time; its diff review needed an OUTPUT.NOT_JSON repair and sent the
//! work back, which ran a second design-red-green-verify-self_review cycle.
//!
//! The recorded state at each `PROVIDER_FAILOVER.SELECT.SUCCEEDED` of chain `desktop-reviewer`
//! (revision 16; seq 1472, 1630, 2899, 3955):
//! - Author: claude-msd on `claude-opus-5-5` (25-28% of its week, eligible). Its own `sonnet`
//!   and `claude-opus-5-5` entries (positions 2-3) were eligible and not independent.
//! - `claude`: 91, 93, 94, 96% of its week, over the 90% long-work threshold
//!   (`over_threshold`, `used_pct` 91.0/93.0/94.0/96.0, `threshold_pct` 90.0; a soft exclusion).
//!   The only other account of the author's company that was not out.
//! - `claude-Hamza`: 100%, out until 7 Dec (`quota_exhausted`, weekly).
//! - codex 100% (weekly, out to 9 Dec); antigravity out (`agy:3p-weekly`); kimi-code: no limits
//!   known at 22:35, then 100% monthly (out) from 22:39.
//! - opencode: no limits known; its default is `ollama/qwen2.5:7b`.
//! - Saved reviewer ranking (seq 46): claude-msd/claude-opus-5-5, claude/, claude-Hamza/,
//!   codex/, antigravity/, kimi-code/, opencode/.
//!
//! So the comparable models left were `claude` past its 90% threshold and claude-msd's own
//! `sonnet` (a different model of the author's account, `cross_model`); the review went past
//! both to a 7B local model. A nearly used-up account of the author's company ranks behind its
//! siblings that are under their threshold and ahead of every other company's entries, and a
//! weak model is never silently the next.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::{Clock, ManualClock};
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const WEAK: &str = "ollama/qwen2.5:7b";
const CLAUDE_MODELS: [&str; 7] = [
    "sonnet",
    "opus",
    "haiku",
    "claude-fable-5-2",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
];
// The first of OpenCode's 75 recorded models; its default is the weak local one.
const OPENCODE_MODELS: [&str; 4] = [
    WEAK,
    "opencode-go/claude-haiku-5-5",
    "opencode-go/deepseek-v4-pro",
    "opencode-go/glm-5.4",
];

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
    clock: Arc<ManualClock>,
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl Rig {
    fn new(t0: i64) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |e| events.lock().unwrap().push(e))
        };
        let factory = ScriptedFactory::new();
        let clock = Arc::new(ManualClock::new(t0));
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
        Rig {
            _dir: dir,
            factory,
            hub,
            events,
            clock,
        }
    }

    fn add(&self, id: &str, driver: &str, models: &[&str]) {
        self.factory
            .account(id)
            .set_models(Ok(models.iter().map(|m| (*m).to_owned()).collect()));
        let mut account = json!({
            "instance_id": id, "driver": driver, "account": id,
            "billing": "subscription", "models": models,
        });
        if driver == "claude" || id == "opencode-2" {
            account["account_home"] = json!("isolated");
        }
        self.hub.register(spec(account)).unwrap();
        self.hub.models_refresh(id).unwrap();
    }

    /// The account's quiet usage read reports one weekly window at `pct`.
    fn reads(&self, id: &str, pct: f64, resets_at_ms: i64) {
        let mut s = UsageSnapshot::new(self.clock.now_ms());
        s.windows = vec![UsageWindow {
            id: "weekly".into(),
            kind: WindowKind::Weekly,
            label: "Weekly".into(),
            used_percent: pct,
            resets_at_ms: Some(resets_at_ms),
            window_duration_mins: Some(7 * 24 * 60),
            model_scope: None,
            group: None,
            provenance: Provenance::UpstreamProbe,
        }];
        self.factory.account(id).set_probe(Ok(s));
        self.hub.probe(id).unwrap();
    }

    fn rank_reviewers(&self, entries: Value) {
        self.hub
            .set_roles(spec(
                json!({"roles": [{"role": "reviewer", "entries": entries}]}),
            ))
            .unwrap();
    }

    /// A review of claude-msd's Opus work, as the workflow's review step sends it.
    fn review(&self, wf: &str) -> Value {
        self.hub
            .run_turn(spec(json!({
                "workflow_id": wf, "run_id": wf, "role": "reviewer",
                "task": "review-diff review (attempt 0)", "input": "review it",
                "long_task": true,
                "review_authors": ["claude-msd"],
                "review_author_models": ["claude-opus-5-5"],
            })))
            .unwrap()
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

    fn turns_on(&self, id: &str) -> u64 {
        self.factory.account(id).counters().turns as u64
    }
}

/// The recorded accounts, usage and saved reviewer ranking. `kimi_out`: at the 22:35 selection
/// (seq 1472) kimi-code had no limits known and was eligible; from 22:39 it was out (100%,
/// monthly). `claude_pct` / `msd_pct`: the weekly usage the run read at that selection.
fn roombook(t0: i64, claude_pct: f64, msd_pct: f64, kimi_out: bool) -> Rig {
    let rig = Rig::new(t0);
    for id in ["claude", "claude-Hamza", "claude-msd"] {
        rig.add(id, "claude", &CLAUDE_MODELS);
    }
    rig.add(
        "codex",
        "codex",
        &["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6.1-terra"],
    );
    rig.add(
        "kimi-code",
        "acpRegistry:kimi-code",
        &["kimi-code/kimi-for-coding", "kimi-code/k3.1-pro"],
    );
    rig.add("opencode", "opencode", &OPENCODE_MODELS);
    if kimi_out {
        rig.reads("kimi-code", 100.0, 1_797_638_400_000);
    }
    rig.reads("claude", claude_pct, 1_797_051_599_620);
    rig.reads("claude-Hamza", 100.0, 1_796_673_599_992);
    rig.reads("claude-msd", msd_pct, 1_797_138_000_000);
    rig.reads("codex", 100.0, 1_796_887_621_000);
    rig.rank_reviewers(json!([
        {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
        {"instance_id": "claude", "model": ""},
        {"instance_id": "claude-Hamza", "model": ""},
        {"instance_id": "codex", "model": ""},
        {"instance_id": "kimi-code", "model": ""},
        {"instance_id": "opencode", "model": ""},
    ]));
    rig
}

/// The review never falls silently to OpenCode's 7B default while the author's company still has
/// a model that is not out: it runs on a model Tamma lists (a sibling account, another model of
/// the author's account, or `claude` past its threshold), or it stops and asks.
fn comparable_or_ask(rig: &Rig, wf: &str) {
    let out = rig.review(wf);
    let select = rig
        .of("PROVIDER_FAILOVER.SELECT.SUCCEEDED")
        .into_iter()
        .next_back();
    let resolved = rig.of("PROVIDER_RUN.ROLE.RESOLVED");
    assert_eq!(
        rig.turns_on("opencode"),
        0,
        "the review ran on OpenCode's weak default without asking.\nturn: {out}\nselect: {select:?}\nresolved: {resolved:?}"
    );
    if out["status"] == "completed" {
        assert_eq!(
            out["reviewer_model_listed"], true,
            "a model Tamma suggests reviews: {out}"
        );
    } else {
        // An ask, not a silent wait: it names the weak model it would use.
        assert_eq!(out["error"]["kind"], "weaker_model_only", "{out}");
    }
}

/// 22:35:04 (seq 1472): kimi-code (no limits known) was eligible and took the plan review, then
/// the failover went on to OpenCode's default (22:38:52, rank position 7).
/// `claude` at 91%, claude-msd (the author) at 25%.
#[test]
fn roombook_plan_review_failover_prefers_a_comparable_model_over_the_7b_default() {
    let rig = roombook(1_796_596_504_000, 91.0, 25.0, false);
    rig.factory
        .account("kimi-code")
        .next_turn(spec(json!({"output": ""})));
    comparable_or_ask(&rig, "wf-roombook-plan-review");
}

/// 22:42:30 (seq 1630): kimi-code out (100%, monthly), so the second plan review went straight
/// to OpenCode (22:44:52). `claude` at 93%, claude-msd at 26%.
#[test]
fn roombook_second_plan_review_prefers_a_comparable_model_over_the_7b_default() {
    let rig = roombook(1_796_596_951_000, 93.0, 26.0, true);
    comparable_or_ask(&rig, "wf-roombook-plan-review-2");
}

/// 23:11:06 (seq 2899, diff review at 23:20:28) and 23:35:23 (seq 3955, diff review at
/// 23:37:45, the one after the second cycle): `claude` at 94% and 96%, claude-msd at 28%.
/// The diff review's OUTPUT.NOT_JSON repair and send-back ran on OpenCode's 7B default.
#[test]
fn roombook_diff_review_prefers_a_comparable_model_over_the_7b_default() {
    for (t0, claude, msd, wf) in [
        (1_796_597_466_000, 94.0, 27.0, "wf-roombook-diff-review"),
        (1_796_599_523_000, 96.0, 28.0, "wf-roombook-diff-review-2"),
    ] {
        comparable_or_ask(&roombook(t0, claude, msd, true), wf);
    }
}

/// The recorded independence label: bought with a 7B local model it is `weak_fallback`, never
/// `cross_provider` (all five recorded reviews say `cross_provider`, `basis: mixed`,
/// `reviewer_model_listed: false`). Same set-up as the gridcalc test: the ranking holds only
/// OpenCode accounts on their unnamed defaults and the first is out on its first turn.
#[test]
fn roombook_a_review_on_the_7b_default_is_recorded_as_weak_fallback() {
    let rig = Rig::new(1_796_596_504_000);
    rig.add("claude-msd", "claude", &CLAUDE_MODELS);
    rig.add("opencode", "opencode", &OPENCODE_MODELS);
    rig.add("opencode-2", "opencode", &OPENCODE_MODELS);
    rig.rank_reviewers(json!([
        {"instance_id": "opencode", "model": ""},
        {"instance_id": "opencode-2", "model": ""},
    ]));
    rig.factory
        .account("opencode")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(1_796_596_504_000 + 24 * 3_600_000),
        ));
    let out = rig.review("wf-roombook-weak-fallback");
    assert_eq!(out["status"], "completed", "{out}");
    let review = rig
        .of("PROVIDER_RUN.ROLE.RESOLVED")
        .into_iter()
        .rfind(|p| p["role"] == "reviewer")
        .expect("the review's run record");
    assert_eq!(review["fellBack"], true, "{review}");
    assert_eq!(
        review["reviewer_independence"], "weak_fallback",
        "a weak fallback is never recorded as independent review: {review}"
    );
}
