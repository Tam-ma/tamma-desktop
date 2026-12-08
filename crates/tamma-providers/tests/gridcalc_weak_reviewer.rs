//! Benchmark run v0.1.48 gridcalc-sort (wf-01a24d4b-…): both reviewer turns (plan review and
//! diff review) ran on OpenCode's unnamed default `ollama/qwen2.5:7b`, rank position 7,
//! `fellBack: true`, with no ask, and were recorded as `reviewer_independence: cross_provider`.
//!
//! The recorded state at the diff review (seq 8961, `PROVIDER_FAILOVER.SELECT.SUCCEEDED`):
//! - Author: claude-msd on `claude-opus-5-5` (25% of its week, eligible).
//! - `claude`: 91-92% of its week, over the 90% long-work threshold (soft exclusion only).
//! - `claude-Hamza`: out until 7 Dec (weekly, 100%).
//! - codex, antigravity, kimi-code: out.
//! - opencode: no limits known, its default is `ollama/qwen2.5:7b`.
//! - Saved reviewer ranking (seq 46, `desktop-reviewer`): claude-msd/claude-opus-5-5, claude/,
//!   claude-Hamza/, codex/, antigravity/, kimi-code/, opencode/.
//!
//! claude-msd on `sonnet` was eligible at position 2 with no exclusions, yet the review went to
//! position 7.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const T0: i64 = 1_796_595_116_000; // 2026-12-06T22:11:56Z, the diff review
const HOUR: i64 = 3_600_000;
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
    fn new() -> Rig {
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
        if driver == "claude" || id.starts_with("opencode-") {
            account["account_home"] = json!("isolated");
        }
        self.hub.register(spec(account)).unwrap();
        self.hub.models_refresh(id).unwrap();
    }

    /// The account's quiet usage read reports one weekly window at `pct`.
    fn reads(&self, id: &str, pct: f64, resets_in_hours: i64) {
        let mut s = UsageSnapshot::new(T0);
        s.windows = vec![UsageWindow {
            id: "weekly".into(),
            kind: WindowKind::Weekly,
            label: "Weekly".into(),
            used_percent: pct,
            resets_at_ms: Some(T0 + resets_in_hours * HOUR),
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

    /// A long coding turn on this developer ranking.
    fn work(&self, entries: Value) -> Value {
        self.hub
            .set_roles(spec(
                json!({"roles": [{"role": "developer", "entries": entries}]}),
            ))
            .unwrap();
        self.hub
            .run_turn(spec(json!({
                "workflow_id": "wf-work", "role": "developer", "task": "work",
                "input": "do it", "long_task": true,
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

/// The recorded accounts and the recorded saved reviewer ranking (antigravity was out as well;
/// codex stands for it). `kimi_out`: at the plan review (seq 6635) kimi-code was eligible, and
/// went out before the diff review (seq 8961).
fn gridcalc(kimi_out: bool) -> Rig {
    let rig = Rig::new();
    let _ = &rig.clock;
    for id in ["claude", "claude-hamza", "claude-msd"] {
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
        rig.reads("kimi-code", 100.0, 290);
    }
    rig.reads("claude", 91.0, 126);
    rig.reads("claude-hamza", 100.0, 22); // out until 7 Dec
    rig.reads("claude-msd", 25.0, 150);
    rig.reads("codex", 100.0, 80);
    rig.rank_reviewers(json!([
        {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
        {"instance_id": "claude", "model": ""},
        {"instance_id": "claude-hamza", "model": ""},
        {"instance_id": "codex", "model": ""},
        {"instance_id": "kimi-code", "model": ""},
        {"instance_id": "opencode", "model": ""},
    ]));
    rig
}

/// Defect 1a: with a comparable Claude model eligible, the review never falls silently to
/// OpenCode's 7B default. It runs on a comparable model, or it stops and asks.
#[test]
fn gridcalc_diff_review_prefers_a_comparable_model_over_the_7b_default() {
    comparable_or_ask(&gridcalc(true), "wf-gridcalc-diff-review");
}

/// The plan review (seq 6635-6700): kimi-code's unnamed default was eligible and took the
/// review, replied with nothing, failed as `unavailable` "provider completed with empty
/// output" (seq 6697, `failover: true`), and the failover went to OpenCode's 7B default (seq 6700) while claude-msd
/// on `sonnet` was still eligible. The failover lands on a comparable model, or asks.
#[test]
fn gridcalc_plan_review_failover_prefers_a_comparable_model_over_the_7b_default() {
    let rig = gridcalc(false);
    // kimi-code replied with nothing; the hub turns that into this failure and moves on.
    rig.factory
        .account("kimi-code")
        .next_turn(spec(json!({"output": ""})));
    comparable_or_ask(&rig, "wf-gridcalc-plan-review");
}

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

/// Defect 1b: when a review does fall back to a weak model, the record says so. Independence
/// bought with a 7B local model is `weak_fallback`, never `cross_provider`.
///
/// Set-up that reaches a weak fallback on any routing: the reviewer ranking holds only two
/// OpenCode accounts on their unnamed (weak) defaults; the first is out on its first turn, so
/// the second runs at rank position 1 (`fellBack: true`).
#[test]
fn a_review_that_falls_back_to_a_weak_model_is_recorded_as_weak_fallback() {
    let rig = Rig::new();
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
            Some(T0 + 24 * HOUR),
        ));
    let out = rig.review("wf-weak-fallback");
    assert_eq!(out["status"], "completed", "{out}");
    let review = rig
        .of("PROVIDER_RUN.ROLE.RESOLVED")
        .into_iter()
        .rfind(|p| p["role"] == "reviewer")
        .expect("the review's run record");
    assert_eq!(review["fellBack"], true, "{review}");
    assert_eq!(review["accountId"], "opencode-2", "{review}");
    assert_eq!(
        review["reviewer_independence"], "weak_fallback",
        "a weak fallback is never recorded as independent review: {review}"
    );
    let completed = rig
        .of("PROVIDER_RUN.FINISH.SUCCEEDED")
        .into_iter()
        .next_back()
        .unwrap();
    assert_eq!(
        completed["reviewer_independence"], "weak_fallback",
        "{completed}"
    );
}

/// Account ranking (supervisor's call): an account past its usage threshold ranks behind every
/// same-company account under its threshold, and only then does the ranking fall to another
/// company. With the recorded state, `claude` at 91% (over the 90% long-work threshold) never
/// takes the review while claude-msd at 25% can: the reviewer is claude-msd, on Opus or
/// Sonnet as the independence rule picks (the author was Opus on claude-msd), and never the
/// weak OpenCode default.
fn reviews_on_the_sibling_under_its_threshold(rig: &Rig, wf: &str) {
    let out = rig.review(wf);
    assert_eq!(out["status"], "completed", "{out}");
    let review = rig
        .of("PROVIDER_RUN.ROLE.RESOLVED")
        .into_iter()
        .rfind(|p| p["role"] == "reviewer")
        .expect("the review's run record");
    assert_eq!(review["accountId"], "claude-msd", "{review}");
    let model = review["requestedModel"].as_str().unwrap_or_default();
    assert!(
        model.contains("opus") || model.contains("sonnet"),
        "the reviewer runs Opus or Sonnet: {review}"
    );
    assert_eq!(
        rig.turns_on("claude"),
        0,
        "the account past its threshold took the review"
    );
    assert_eq!(rig.turns_on("opencode"), 0, "the review ran on {WEAK}");
}

#[test]
fn gridcalc_diff_review_runs_on_the_sibling_under_its_threshold() {
    reviews_on_the_sibling_under_its_threshold(&gridcalc(true), "wf-gridcalc-diff-sibling");
}

/// The plan review: kimi-code was eligible and replied with nothing.
#[test]
fn gridcalc_plan_review_runs_on_the_sibling_under_its_threshold() {
    let rig = gridcalc(false);
    rig.factory
        .account("kimi-code")
        .next_turn(spec(json!({"output": ""})));
    reviews_on_the_sibling_under_its_threshold(&rig, "wf-gridcalc-plan-sibling");
}

/// The sibling rule never trades a model for a weaker one: `opencode`, past its threshold on
/// a model the person named, keeps the work while opencode-2 under its threshold has only its
/// unnamed default (the weak local model). It stays until it really runs out.
#[test]
fn a_sibling_under_its_threshold_never_takes_work_down_a_tier() {
    let rig = Rig::new();
    for id in ["opencode", "opencode-2"] {
        rig.add(id, "opencode", &OPENCODE_MODELS);
    }
    rig.reads("opencode", 91.0, 126);
    rig.reads("opencode-2", 25.0, 150);
    let out = rig.work(json!([
        {"instance_id": "opencode", "model": "opencode-go/glm-5.4"},
        {"instance_id": "opencode-2", "model": ""},
    ]));
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(rig.turns_on("opencode"), 1, "{out}");
    assert_eq!(rig.turns_on("opencode-2"), 0, "{out}");
}

/// Every same-company account under its threshold comes before another company, whichever
/// place the other company holds in the ranking: with `opencode` past its threshold and
/// opencode-2 (weak default) held back by the tier floor, opencode-3's named model takes the
/// work, never codex ranked between them.
#[test]
fn every_sibling_under_its_threshold_comes_before_another_company() {
    let rig = Rig::new();
    for id in ["opencode", "opencode-2", "opencode-3"] {
        rig.add(id, "opencode", &OPENCODE_MODELS);
    }
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.reads("opencode", 91.0, 126);
    rig.reads("opencode-2", 25.0, 150);
    rig.reads("opencode-3", 25.0, 150);
    let out = rig.work(json!([
        {"instance_id": "opencode", "model": "opencode-go/glm-5.4"},
        {"instance_id": "codex", "model": "gpt-6.2-sol"},
        {"instance_id": "opencode-2", "model": ""},
        {"instance_id": "opencode-3", "model": "opencode-go/deepseek-v4-pro"},
    ]));
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(rig.turns_on("opencode-3"), 1, "{out}");
    for id in ["opencode", "opencode-2", "codex"] {
        assert_eq!(rig.turns_on(id), 0, "{id}: {out}");
    }
}

/// Another company ranked between two siblings never jumps ahead of the sibling under its
/// threshold, on a turn after the first too. `claude` carried the first turn at 50%; it is at
/// 91% for the second (past the 90% long-work threshold), `claude-msd` is at 25%, and codex is
/// ranked between them with a model the person named. The work moves to `claude-msd`, never to
/// codex: an account past its threshold ranks behind every same-company account under it
/// before the ranking falls to another company.
#[test]
fn r20_a_running_account_past_its_threshold_moves_to_its_sibling_before_another_company() {
    let rig = Rig::new();
    rig.add("claude", "claude", &CLAUDE_MODELS);
    rig.add("claude-msd", "claude", &CLAUDE_MODELS);
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.reads("claude", 50.0, 126);
    rig.reads("claude-msd", 25.0, 150);
    rig.reads("codex", 10.0, 150);
    let ranking = json!([
        {"instance_id": "claude", "model": "claude-opus-5-5"},
        {"instance_id": "codex", "model": "gpt-6.2-sol"},
        {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
    ]);
    let first = rig.work(ranking.clone());
    assert_eq!(first["status"], "completed", "{first}");
    assert_eq!(rig.turns_on("claude"), 1, "{first}");
    rig.reads("claude", 91.0, 126);
    let second = rig.work(ranking);
    assert_eq!(second["status"], "completed", "{second}");
    assert_eq!(
        rig.turns_on("codex"),
        0,
        "codex jumped the sibling: {second}"
    );
    assert_eq!(rig.turns_on("claude-msd"), 1, "{second}");
}
