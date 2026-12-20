//! Falling back without falling to a weak model. Benchmark run v0.1.44 tabby-currency moved
//! planner, implementer, researcher, UX and tester turns to OpenCode's unnamed default
//! (`ollama/qwen2.5:7b`) while another Claude account was signed in with usage left.
//!
//! For every role in the catalog: the main Claude account nears its limit with another Claude
//! account, a used-up Claude account and OpenCode offering only small local models signed in.
//! - Near the limit, the work stays on a Claude account; nothing moves to the 7B model.
//! - Once the main account really runs out, the other Claude account takes the work.
//! - When only the weak model is left, the turn stops and asks the person (`weaker_model_only`)
//!   instead of running on it.
//! - The used-up account is skipped, never tried.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::{Provenance, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

const T0: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;
const WEAK: &str = "ollama/qwen2.5:7b";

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
        let rig = Rig {
            _dir: dir,
            factory,
            hub,
            events,
            clock,
        };
        let claude_models = ["claude-opus-5-5", "claude-sonnet-5-5", "haiku"];
        for id in ["claude-msd", "claude", "claude-hamza"] {
            rig.add(id, "claude", &claude_models);
        }
        // OpenCode offering only small local models; its default is whatever OpenCode picks.
        rig.add("opencode", "opencode", &[WEAK, "ollama/llama3.2:3b"]);
        rig
    }

    fn add(&self, id: &str, driver: &str, models: &[&str]) {
        self.factory
            .account(id)
            .set_models(Ok(models.iter().map(|m| (*m).to_owned()).collect()));
        let mut account = json!({
            "instance_id": id, "driver": driver, "account": id,
            "billing": "subscription", "models": models,
        });
        if driver == "claude" {
            account["account_home"] = json!("isolated");
        }
        self.hub.register(spec(account)).unwrap();
        self.hub.models_refresh(id).unwrap();
    }

    /// Saves `work_role`'s ranking: the main account by name, OpenCode appended with its
    /// default ahead of the other Claude accounts (as an account signed in later can land).
    fn rank(&self, work_role: &str) {
        self.hub
            .set_roles(spec(json!({"roles": [{"role": work_role, "entries": [
                {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
                {"instance_id": "opencode", "model": ""},
                {"instance_id": "claude", "model": ""},
                {"instance_id": "claude-hamza", "model": ""},
            ]}]})))
            .unwrap();
    }

    /// The account's quiet usage read reports one weekly window at `pct`.
    fn reads(&self, id: &str, pct: f64) {
        let mut s = UsageSnapshot::new(self.now());
        s.windows = vec![UsageWindow {
            id: "weekly".into(),
            kind: WindowKind::Weekly,
            label: "Weekly".into(),
            used_percent: pct,
            resets_at_ms: Some(T0 + 72 * HOUR),
            window_duration_mins: Some(7 * 24 * 60),
            model_scope: None,
            group: None,
            provenance: Provenance::UpstreamProbe,
        }];
        self.factory.account(id).set_probe(Ok(s));
        self.hub.probe(id).unwrap();
    }

    fn now(&self) -> i64 {
        tamma_providers::clock::Clock::now_ms(&*self.clock)
    }

    fn turn(&self, wf: &str, role: &str) -> Value {
        let mut turn = json!({
            "workflow_id": wf, "run_id": wf, "role": role, "task": "work",
            "input": "do it", "long_task": true,
        });
        if matches!(
            tamma_providers::roles::recorded_role(Some(role)).as_str(),
            "reviewer" | "pentester"
        ) {
            turn["review_authors"] = json!(["claude-msd"]);
            turn["review_author_models"] = json!(["claude-opus-5-5"]);
        }
        self.hub.run_turn(spec(turn)).unwrap()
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

fn selected(r: &Value) -> &str {
    r["selected"]["instance_id"].as_str().unwrap_or_default()
}

/// The whole story for one routing role (see the module docs).
fn falls_back_to_a_comparable_model(role: &str) {
    let rig = Rig::new();
    rig.rank(&tamma_providers::roles::canonical_role(role));
    rig.reads("claude-hamza", 100.0);
    let wf = format!("wf-{role}");

    // Near its limit (92% of the week, over the long-work threshold): the work stays on a
    // Claude account. A threshold never trades it for the 7B model.
    rig.reads("claude-msd", 92.0);
    let near = rig.turn(&wf, role);
    assert_eq!(near["status"], "completed", "{role}: {near}");
    assert!(
        ["claude-msd", "claude"].contains(&selected(&near)),
        "{role}: {near}"
    );
    // The suggested model on another Claude account is ranked before OpenCode's unknown default.
    let select = rig
        .of("PROVIDER_FAILOVER.SELECT.SUCCEEDED")
        .into_iter()
        .rfind(|p| p["workflowId"] == wf.as_str())
        .unwrap();
    let place = |id: &str| {
        select["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .position(|d| d["instance_id"] == id)
            .unwrap()
    };
    assert!(place("claude") < place("opencode"), "{role}: {select}");

    // The main account really runs out: the other Claude account takes the work.
    rig.reads("claude-msd", 100.0);
    let out = rig.turn(&wf, role);
    assert_eq!(out["status"], "completed", "{role}: {out}");
    assert_eq!(selected(&out), "claude", "{role}: {out}");

    // Every Claude account is out: only the weak model is left. Tamma says so and asks.
    rig.reads("claude", 100.0);
    let ask = rig.turn(&wf, role);
    assert_eq!(ask["status"], "suspended", "{role}: {ask}");
    assert_eq!(
        ask["suspension"]["reason"], "weaker_model_only",
        "{role}: {ask}"
    );
    assert_eq!(ask["error"]["kind"], "weaker_model_only", "{role}: {ask}");
    assert_eq!(ask["suspension"]["proposed"]["instance_id"], "opencode");
    // A question, not a wait: nothing resumes on its own when an account comes back.
    assert!(
        ask["suspension"]["waiting_on"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{role}: {ask}"
    );
    let detail = ask["suspension"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("Only a much weaker model is left") && detail.contains("`opencode`"),
        "{role}: {detail}"
    );
    // Asking again keeps asking; it never slips onto the weak model.
    assert_eq!(rig.turn(&wf, role)["status"], "suspended");

    // The weak model never ran, and the used-up account was skipped, not tried.
    assert_eq!(rig.turns_on("opencode"), 0, "{role}");
    assert_eq!(rig.turns_on("claude-hamza"), 0, "{role}");
    assert!(
        rig.of("PROVIDER_RUN.ROLE.RESOLVED")
            .iter()
            .all(|r| r["accountId"] != "opencode" && r["model"] != WEAK),
        "{role}"
    );
}

macro_rules! every_role {
    ($($name:ident => $role:literal),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                falls_back_to_a_comparable_model($role);
            }
        )*

        /// Every routing role in the catalog has its test above.
        #[test]
        fn every_routing_role_in_the_catalog_is_covered() {
            let covered = [$($role),*];
            for role in tamma_providers::roles::CanonicalRole::ALL {
                assert!(covered.contains(&role.as_str()), "no test for `{role}`");
            }
        }
    };
}

every_role! {
    orchestrator => "orchestrator",
    product_owner => "product_owner",
    developer => "developer",
    devops => "devops",
    sre => "sre",
    tester => "tester",
    architect => "architect",
    reviewer => "reviewer",
    pentester => "pentester",
    tech_writer => "tech_writer",
    ux_designer => "ux_designer",
    researcher => "researcher",
    dba => "dba",
    scrum_master => "scrum_master",
    support => "support",
    // Older names stages and v1/v2 runs still route by.
    planner => "planner",
    implementer => "implementer",
    debugger => "debugger",
    repairer => "repairer",
    analyst => "analyst",
    security => "security",
    older_ux_designer => "ux-designer",
    older_tech_writer => "tech-writer",
}

#[test]
fn a_weak_model_the_person_ranked_by_name_plans_and_codes() {
    let rig = Rig::new();
    for role in ["architect", "developer"] {
        rig.hub
            .set_roles(spec(json!({"roles": [{"role": role, "entries": [
                {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
                {"instance_id": "opencode", "model": WEAK},
            ]}]})))
            .unwrap();
    }
    rig.reads("claude-msd", 100.0);
    for role in ["planner", "implementer"] {
        let r = rig.turn(&format!("wf-named-{role}"), role);
        assert_eq!(r["status"], "completed", "{role}: {r}");
        assert_eq!(selected(&r), "opencode", "{role}: {r}");
        assert_eq!(r["selected"]["model"], WEAK);
    }
}

#[test]
fn with_nothing_stronger_ranked_a_weak_model_still_never_plans_or_codes_unasked() {
    let rig = Rig::new();
    for role in ["architect", "developer", "tester"] {
        rig.hub
            .set_roles(spec(
                json!({"roles": [{"role": role, "entries": [{"instance_id": "opencode", "model": ""}]}]}),
            ))
            .unwrap();
    }
    for role in ["planner", "implementer"] {
        let r = rig.turn(&format!("wf-only-{role}"), role);
        assert_eq!(
            r["suspension"]["reason"], "weaker_model_only",
            "{role}: {r}"
        );
    }
    // Other work with nothing stronger ranked runs on what the person has.
    let tester = rig.turn("wf-only-tester", "tester");
    assert_eq!(tester["status"], "completed", "{tester}");
    assert_eq!(selected(&tester), "opencode");
}

#[test]
fn a_threshold_still_moves_work_to_a_comparable_model_at_another_company() {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
            {"instance_id": "opencode", "model": ""},
            {"instance_id": "codex", "model": "gpt-6.2-sol"},
        ]}]})))
        .unwrap();
    rig.reads("claude-msd", 92.0);
    let r = rig.turn("wf-codex", "implementer");
    assert_eq!(selected(&r), "codex", "{r}");
}

/// A rig ranking claude-hamza, then claude-msd, then Codex for developer work.
fn ranked_hamza_msd_codex() -> Rig {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude-hamza", "model": "claude-opus-5-5"},
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
            {"instance_id": "codex", "model": "gpt-6.2-sol"},
        ]}]})))
        .unwrap();
    rig
}

fn fell_back(rig: &Rig, wf: &str) -> Value {
    rig.of("PROVIDER_FAILOVER.QUOTA.FELL_BACK")
        .into_iter()
        .rfind(|p| p["workflowId"] == wf)
        .unwrap()
}

/// P0 #3 (v0.1.44: the fallback record named claude-Hamza when the work left claude-msd). An
/// old step ran on claude-hamza while it was healthy; the main account ran the last step and
/// then ran out; a comparable model at another company takes the next step. The record says
/// the work left the account that ran the last step (not one an older step stands on), for the
/// account that ran this one.
#[test]
fn the_fallback_record_names_the_accounts_that_ran_the_turns() {
    let rig = ranked_hamza_msd_codex();
    let old = rig.turn("wf-old", "implementer");
    assert_eq!(selected(&old), "claude-hamza", "{old}");
    rig.reads("claude-hamza", 100.0);
    let before = rig.turn("wf-plan", "implementer");
    assert_eq!(selected(&before), "claude-msd", "{before}");

    rig.reads("claude-msd", 100.0);
    let after = rig.turn("wf-build", "implementer");
    assert_eq!(selected(&after), "codex", "{after}");

    let fell = fell_back(&rig, "wf-build");
    assert_eq!(fell["fromAccountId"], selected(&before), "{fell}");
    assert_eq!(fell["toAccountId"], selected(&after), "{fell}");
    assert_eq!(fell["fromReason"], "out_of_usage", "{fell}");
    assert_eq!(rig.turns_on("claude-hamza"), 1);
}

/// With no earlier step to go by, the record names the account only nearly used up (the
/// threshold moved the work; the used-up one was not taking it), and with every account
/// passed over used up, the first of them.
#[test]
fn without_an_earlier_step_the_record_names_the_account_the_threshold_moved_work_from() {
    let rig = ranked_hamza_msd_codex();
    rig.reads("claude-hamza", 100.0);
    rig.reads("claude-msd", 92.0);
    let near = rig.turn("wf-near", "implementer");
    assert_eq!(selected(&near), "codex", "{near}");
    let fell = fell_back(&rig, "wf-near");
    assert_eq!(fell["fromAccountId"], "claude-msd", "{fell}");
    assert_eq!(fell["fromReason"], "nearly_used_up", "{fell}");

    let rig = ranked_hamza_msd_codex();
    rig.reads("claude-hamza", 100.0);
    rig.reads("claude-msd", 100.0);
    let out = rig.turn("wf-out", "implementer");
    assert_eq!(selected(&out), "codex", "{out}");
    let fell = fell_back(&rig, "wf-out");
    assert_eq!(fell["fromAccountId"], "claude-hamza", "{fell}");
    assert_eq!(fell["fromReason"], "out_of_usage", "{fell}");
}

/// P0 #2: a fallback account Tamma has never read the limits of is read before its first use.
/// Already out, it is skipped: the turn is never sent to it (v0.1.44: the researcher ran on an
/// out-of-quota Kimi account whose usage was unknown).
#[test]
fn a_fallback_accounts_limits_are_read_before_its_first_use() {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
            {"instance_id": "codex", "model": "gpt-6.2-sol"},
        ]}]})))
        .unwrap();
    // Codex reports a used-up week, but nobody has asked it yet.
    let mut out = UsageSnapshot::new(rig.now());
    out.windows = vec![UsageWindow {
        id: "weekly".into(),
        kind: WindowKind::Weekly,
        label: "Weekly".into(),
        used_percent: 100.0,
        resets_at_ms: Some(T0 + 72 * HOUR),
        window_duration_mins: Some(7 * 24 * 60),
        model_scope: None,
        group: None,
        provenance: Provenance::UpstreamProbe,
    }];
    rig.factory.account("codex").set_probe(Ok(out));
    assert_eq!(rig.factory.account("codex").counters().probes, 0);

    let first = rig.turn("wf-a", "implementer");
    assert_eq!(selected(&first), "claude-msd", "{first}");
    assert_eq!(rig.factory.account("codex").counters().probes, 1);
    // Read once: the next turn does not ask again.
    rig.turn("wf-a", "implementer");
    assert_eq!(rig.factory.account("codex").counters().probes, 1);

    // The main account runs out mid-turn: the used-up fallback is skipped, never tried.
    rig.factory.account("claude-msd").fail_next_turn(
        tamma_providers::driver::ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(T0 + 5 * HOUR),
        ),
    );
    let stopped = rig.turn("wf-a", "implementer");
    assert_ne!(stopped["status"], "completed", "{stopped}");
    assert_eq!(rig.turns_on("codex"), 0, "{stopped}");
}

/// P0 #4 (v0.1.44: the 7B model got prompts of 12,776 to 816,923 tokens). A model is eligible
/// only when the prompt fits its context window with room for the reply: a big prompt skips a
/// small model nobody chose, and a small prompt runs on it. The window can be the person's own
/// (`config.context_tokens`).
#[test]
fn a_model_whose_context_is_too_small_for_the_prompt_is_skipped() {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .update(spec(
            json!({"instance_id": "codex", "context_tokens": 16_000}),
        ))
        .unwrap();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "codex", "model": ""},
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
        ]}]})))
        .unwrap();
    let big = sized(&rig, "wf-big", 50_000, None);
    assert_eq!(selected(&big), "claude-msd", "{big}");
    let select = rig
        .of("PROVIDER_FAILOVER.SELECT.SUCCEEDED")
        .into_iter()
        .rfind(|p| p["workflowId"] == "wf-big")
        .unwrap();
    let skipped = &select["decisions"][0];
    assert_eq!(skipped["instance_id"], "codex", "{select}");
    assert_eq!(
        skipped["exclusions"][0]["reason"], "context_too_small",
        "{select}"
    );
    assert_eq!(
        skipped["exclusions"][0]["window_tokens"], 16_000,
        "{select}"
    );
    assert_eq!(rig.turns_on("codex"), 0);

    let fits = sized(&rig, "wf-small", 1_000, None);
    assert_eq!(fits["status"], "completed", "{fits}");
    assert_eq!(selected(&fits), "codex", "{fits}");
}

/// A prompt too big for every model that may run it stops with its own reason and words: how
/// many tokens it needs, the largest window, and what to do. It is not called a reset wait,
/// and no reset-credit advice is given (no reset makes it fit).
#[test]
fn a_prompt_too_big_for_every_window_says_so_with_its_own_reason() {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .update(spec(
            json!({"instance_id": "codex", "context_tokens": 16_000}),
        ))
        .unwrap();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "codex", "model": ""},
        ]}]})))
        .unwrap();
    let big = sized(&rig, "wf-big", 50_000, None);
    assert_eq!(big["status"], "suspended", "{big}");
    assert_eq!(big["suspension"]["reason"], "context_too_small", "{big}");
    assert_eq!(big["error"]["kind"], "context_too_small", "{big}");
    let words = big["error"]["message"].as_str().unwrap();
    // The prompt plus room for the reply.
    assert!(
        words.starts_with("The prompt needs about 52048 tokens"),
        "{words}"
    );
    assert!(words.contains("holds 16000"), "{words}");
    assert!(
        words.contains("rank a larger-window model by name"),
        "{words}"
    );
    assert!(!words.contains("Redeem"), "{words}");
    assert!(big["suspension"]["waiting_on"].is_null(), "{big}");
    assert_eq!(rig.turns_on("codex"), 0);
}

/// Without the caller's estimate, the hub estimates the prompt from its characters: CJK text
/// counts a token a character, never a quarter of its bytes, so a long Chinese prompt is
/// not sent to a model whose window it overflows.
#[test]
fn a_cjk_prompt_is_estimated_by_its_characters() {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .update(spec(
            json!({"instance_id": "codex", "context_tokens": 16_000}),
        ))
        .unwrap();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "codex", "model": ""},
        ]}]})))
        .unwrap();
    // 15,000 characters: 45,000 bytes, so a byte count over four would say 11,250 tokens.
    let input = "汉".repeat(15_000);
    let r = rig
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-cjk", "role": "implementer", "task": "work", "input": input,
        })))
        .unwrap();
    assert_eq!(r["suspension"]["reason"], "context_too_small", "{r}");
    let words = r["error"]["message"].as_str().unwrap();
    assert!(
        words.starts_with("The prompt needs about 17048 tokens"),
        "{words}"
    );
    assert_eq!(rig.turns_on("codex"), 0);
}

/// Where a ranking's work last ran is set by turns only: an idle route switched back to a
/// recovered account (no turn ran there) does not change which account a later fallback
/// record says the work left.
#[test]
fn an_idle_switch_back_does_not_move_where_the_work_last_ran() {
    let rig = ranked_hamza_msd_codex();
    rig.reads("claude-hamza", 100.0);
    let ran = rig.turn("wf-a", "implementer");
    assert_eq!(selected(&ran), "claude-msd", "{ran}");
    rig.reads("claude-msd", 100.0);
    // claude-hamza recovers while wf-a is idle: its route switches back, with no turn.
    let before = rig.turns_on("claude-hamza");
    rig.clock.advance(60_000);
    rig.reads("claude-hamza", 5.0);
    assert!(!rig.of("PROVIDER.QUOTA.RECOVERED").is_empty());
    assert_eq!(rig.turns_on("claude-hamza"), before);
    rig.clock.advance(60_000);
    rig.reads("claude-hamza", 100.0);

    let after = rig.turn("wf-b", "implementer");
    assert_eq!(selected(&after), "codex", "{after}");
    let fell = fell_back(&rig, "wf-b");
    assert_eq!(fell["fromAccountId"], "claude-msd", "{fell}");
}

/// The person's own choice stands whatever the prompt: a model they ranked by name, or one
/// they pinned for the turn, is never skipped for its context size.
#[test]
fn a_model_the_person_chose_is_never_skipped_for_its_context() {
    let rig = Rig::new();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "opencode", "model": WEAK},
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
        ]}]})))
        .unwrap();
    let named = sized(&rig, "wf-named", 50_000, None);
    assert_eq!(named["status"], "completed", "{named}");
    assert_eq!(selected(&named), "opencode", "{named}");

    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
        ]}]})))
        .unwrap();
    let pinned = sized(
        &rig,
        "wf-pinned",
        50_000,
        Some(json!({"instance_id": "opencode", "model": "ollama/llama3.2:3b"})),
    );
    assert_eq!(pinned["status"], "completed", "{pinned}");
    assert_eq!(selected(&pinned), "opencode", "{pinned}");
    assert_eq!(rig.turns_on("opencode"), 2);
}

fn sized(rig: &Rig, wf: &str, tokens: u64, pin: Option<Value>) -> Value {
    let mut turn = json!({
        "workflow_id": wf, "role": "implementer", "task": "work", "input": "do it",
        "estimated_input_tokens": tokens,
    });
    if let Some(pin) = pin {
        turn["model"] = pin;
    }
    rig.hub.run_turn(spec(turn)).unwrap()
}

/// r13: an account that ran out with no reset time known is still waited on (the engine checks
/// it every five minutes and resumes), so a prompt that fits it is not "too big for every
/// model" just because the other ranked model's window is small. The step must wait for the
/// account, not stop with `context_too_small`, which nothing ever resumes.
#[test]
fn r13_an_account_out_with_no_reset_time_is_waited_on_not_called_too_small() {
    use tamma_providers::driver::{ErrorKind, ProviderError};
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .update(spec(
            json!({"instance_id": "codex", "context_tokens": 16_000}),
        ))
        .unwrap();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude-msd", "model": "claude-opus-5-5"},
            {"instance_id": "codex", "model": ""},
        ]}]})))
        .unwrap();
    rig.factory
        .account("claude-msd")
        .fail_next_turn(ProviderError::new(
            ErrorKind::QuotaExhausted,
            "You've hit your usage limit.",
        ));
    let r = sized(&rig, "wf-r13", 50_000, None);
    assert_eq!(r["status"], "suspended", "{r}");
    assert_ne!(r["suspension"]["reason"], "context_too_small", "{r}");
    assert_eq!(r["suspension"]["waiting_on"], json!(["claude-msd"]), "{r}");
}

/// r13: a caller's estimate near `u64::MAX` must not wrap the context check (prompt plus reply
/// reserve) back to a small number that fits.
#[test]
fn r13_an_estimate_at_u64_max_does_not_overflow_the_context_check() {
    let rig = Rig::new();
    rig.add("codex", "codex", &["gpt-6.2-sol"]);
    rig.hub
        .update(spec(
            json!({"instance_id": "codex", "context_tokens": 16_000}),
        ))
        .unwrap();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "codex", "model": ""},
        ]}]})))
        .unwrap();
    let r = sized(&rig, "wf-max", u64::MAX, None);
    assert_eq!(r["suspension"]["reason"], "context_too_small", "{r}");
    assert_eq!(rig.turns_on("codex"), 0);
}

/// r14: an account that is out of quota AND whose window is too small for the prompt is no wait:
/// the prompt does not fit it when it comes back. With the other account too small too, the
/// step must say `context_too_small` (the person shortens the prompt), not hang as
/// `all_candidates_unavailable` waiting on nobody.
#[test]
fn r14_out_of_quota_and_too_small_on_the_same_account_is_context_too_small() {
    use tamma_providers::driver::{ErrorKind, ProviderError};
    let rig = Rig::new();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude", "model": ""},
            {"instance_id": "claude-hamza", "model": ""},
        ]}]})))
        .unwrap();
    // The first account runs out (no reset time known); a small prompt moves on to the second.
    rig.factory
        .account("claude")
        .fail_next_turn(ProviderError::new(
            ErrorKind::QuotaExhausted,
            "You've hit your usage limit.",
        ));
    let first = sized(&rig, "wf-r14-a", 1_000, None);
    assert_eq!(first["status"], "completed", "{first}");
    // Both windows are now smaller than the next prompt.
    for id in ["claude", "claude-hamza"] {
        rig.hub
            .update(spec(json!({"instance_id": id, "context_tokens": 16_000})))
            .unwrap();
    }
    let r = sized(&rig, "wf-r14-b", 50_000, None);
    assert_eq!(r["status"], "suspended", "{r}");
    let waiting = r["suspension"]["waiting_on"].as_array().map_or(0, Vec::len);
    assert!(
        r["suspension"]["reason"] == "context_too_small" || waiting > 0,
        "waits on nobody and is not called too small: {r}"
    );
}

/// r15: the r14 hang with one account. It runs out (no reset time known) and its window is
/// then smaller than the next prompt. `too_small` ignores a candidate that has any other
/// exclusion, so nothing is "too small", nothing is waited on, and the step suspends as
/// `all_candidates_unavailable` with an empty `waiting_on`: the engine never resumes it, and
/// the person is told to "redeem a credit" for a prompt this account cannot hold anyway.
#[test]
fn r15_one_account_out_of_quota_and_too_small_is_context_too_small() {
    use tamma_providers::driver::{ErrorKind, ProviderError};
    let rig = Rig::new();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude", "model": ""},
        ]}]})))
        .unwrap();
    rig.factory
        .account("claude")
        .fail_next_turn(ProviderError::new(
            ErrorKind::QuotaExhausted,
            "You've hit your usage limit.",
        ));
    let first = sized(&rig, "wf-r15-a", 1_000, None);
    assert_eq!(first["status"], "suspended", "{first}");
    rig.hub
        .update(spec(
            json!({"instance_id": "claude", "context_tokens": 16_000}),
        ))
        .unwrap();
    let r = sized(&rig, "wf-r15-b", 50_000, None);
    assert_eq!(r["status"], "suspended", "{r}");
    let waiting = r["suspension"]["waiting_on"].as_array().map_or(0, Vec::len);
    assert!(
        r["suspension"]["reason"] == "context_too_small" || waiting > 0,
        "waits on nobody and is not called too small: {r}"
    );
}

/// #589: the work runs on a subscription account with quota left whose window is too small
/// for its next prompt. Another account of the same vendor holds it, but was set aside because
/// "the active subscription has not reached its limit". The active account cannot run this
/// prompt, so its quota is no reason to keep the other one out: the turn runs there and does
/// not ask the person to shorten the prompt.
#[test]
fn issue_589_a_too_small_active_subscription_does_not_set_aside_one_that_fits() {
    let rig = Rig::new();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude", "model": ""},
            {"instance_id": "claude-hamza", "model": ""},
        ]}]})))
        .unwrap();
    let first = sized(&rig, "wf-589", 1_000, None);
    assert_eq!(first["status"], "completed", "{first}");
    assert_eq!(selected(&first), "claude", "{first}");
    // The running account keeps its quota, but its window is now smaller than the next prompt.
    rig.hub
        .update(spec(
            json!({"instance_id": "claude", "context_tokens": 16_000}),
        ))
        .unwrap();
    let r = sized(&rig, "wf-589", 50_000, None);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(selected(&r), "claude-hamza", "{r}");
    assert_ne!(r["suspension"]["reason"], "context_too_small", "{r}");
    assert_eq!(rig.turns_on("claude"), 1, "{r}");
    assert_eq!(rig.turns_on("claude-hamza"), 1, "{r}");
}

/// #589 control: while the running subscription account holds the prompt and has quota, the
/// vendor's other subscription account stays set aside and the work stays where it runs.
#[test]
fn issue_589_an_active_subscription_that_fits_still_keeps_its_sibling_aside() {
    let rig = Rig::new();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude", "model": ""},
            {"instance_id": "claude-hamza", "model": ""},
        ]}]})))
        .unwrap();
    let first = sized(&rig, "wf-589c", 1_000, None);
    assert_eq!(selected(&first), "claude", "{first}");
    // At the boundary before the turn, the sibling is set aside by the vendor guard.
    let guard = exclusions_of(&rig, "wf-589c", 50_000, "claude-hamza");
    let r = sized(&rig, "wf-589c", 50_000, None);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(selected(&r), "claude", "{r}");
    assert_eq!(rig.turns_on("claude-hamza"), 0, "{r}");
    assert_eq!(
        guard,
        json!([{"reason": "active_subscription_has_quota", "vendor": "anthropic"}])
    );
}

/// #589: the running account's model is too small for the prompt, but another of its own
/// ranked models holds it. The account still has quota, so the work moves to that model and
/// the vendor's other subscription stays set aside.
#[test]
fn issue_589_a_fitting_model_on_the_running_account_keeps_its_sibling_aside() {
    let rig = Rig::new();
    rig.hub
        .set_roles(spec(json!({"roles": [{"role": "developer", "entries": [
            {"instance_id": "claude", "model": ""},
            {"instance_id": "claude-hamza", "model": ""},
            {"instance_id": "claude", "model": "claude-opus-5-5"},
        ]}]})))
        .unwrap();
    let first = sized(&rig, "wf-589m", 1_000, None);
    assert_eq!(selected(&first), "claude", "{first}");
    assert_eq!(first["selected"]["model"], "", "{first}");
    rig.hub
        .update(spec(
            json!({"instance_id": "claude", "context_tokens": 16_000}),
        ))
        .unwrap();
    // The model ranked by name is the person's choice: never skipped for its size.
    // At the boundary before the turn, the sibling is set aside by the vendor guard.
    let guard = exclusions_of(&rig, "wf-589m", 50_000, "claude-hamza");
    let r = sized(&rig, "wf-589m", 50_000, None);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(selected(&r), "claude", "{r}");
    assert_eq!(r["selected"]["model"], "claude-opus-5-5", "{r}");
    assert_eq!(rig.turns_on("claude-hamza"), 0, "{r}");
    assert_eq!(
        guard,
        json!([{"reason": "active_subscription_has_quota", "vendor": "anthropic"}])
    );
}

/// The exclusions a selection for `wf`'s next prompt of `tokens` records on `id` (the
/// decisions `PROVIDER_FAILOVER.SELECT.SUCCEEDED` carries; a turn that stays on its account
/// emits none, and a completed turn's reply does not list them).
fn exclusions_of(rig: &Rig, wf: &str, tokens: u64, id: &str) -> Value {
    let view = rig
        .hub
        .select(spec(json!({
            "workflow_id": wf, "role": "implementer", "task": "work",
            "estimated_input_tokens": tokens,
        })))
        .unwrap();
    view["decisions"]
        .as_array()
        .unwrap_or_else(|| panic!("no decisions: {view}"))
        .iter()
        .find(|d| d["instance_id"] == id)
        .map(|d| d["exclusions"].clone())
        .unwrap_or_else(|| panic!("no decision for {id}: {view}"))
}
