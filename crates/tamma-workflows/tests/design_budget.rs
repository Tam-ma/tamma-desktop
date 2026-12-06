//! The optional Juice budget: with no budget every design asks; inside the budget a designer's
//! design runs without asking and the budget's answer is recorded like a person's; the design
//! that would go over asks and says the budget is used up; sharing always asks; managed rules
//! win; and spend is recorded per project, per calendar month (UTC).
//!
//! Every call goes to the fake Juice. No test reaches the real service or spends credits.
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

fn install(h: Harness, wf: Workflows) -> Fx {
    let fake = Arc::new(FakeJuice::new());
    fake.add_api_key(&key());
    let juice = Juice::new(fake.clone(), Some(Arc::new(MemoryVault::new())));
    juice.set_api_key(&key()).unwrap();
    wf.set_design_service(juice);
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

    fn set_budget(&self, credits: Value) -> Value {
        self.wf
            .design_budget_set(
                json!({"project_id": PROJECT, "credits": credits}),
                "local:person",
            )
            .unwrap()
    }

    fn budget(&self) -> Value {
        self.wf
            .design_budget_get(json!({"project_id": PROJECT}))
            .unwrap()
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
        assert_eq!(out["budget"]["settings"], "agents/design-budget");
    }
    assert_eq!(f.fake.count("create_generation"), 0);
    assert_eq!(f.fake.credits(), 100, "no credits were spent");
    assert!(f.h.events_of("DESIGN.BUDGET.APPROVED").is_empty());
    assert!(f.h.events_of("DESIGN.BUDGET.SPENT").is_empty());
    let shown = f.budget();
    assert_eq!(shown["state"], "none", "{shown}");
    assert_eq!(shown["used"], 0);
    assert!(shown.get("credits").is_none() && shown.get("remaining").is_none());
}

#[test]
fn inside_the_budget_a_design_runs_without_asking_and_the_budget_answer_is_recorded() {
    let f = fx();
    let set = f.set_budget(json!(3));
    assert_eq!(set["credits"], 3, "{set}");
    let out = f.design(2);
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("completed"), &json!("ok")),
        "{out}"
    );
    assert_eq!(f.fake.count("create_generation"), 1);
    assert_eq!(f.fake.credits(), 98);
    assert_eq!(out["approved_by"], "budget");
    assert_eq!(out["budget"]["remaining"], 1, "{out}");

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
    assert_eq!(a["rule"], "design_budget");
    assert_eq!(a["budgetSetBy"], "local:person");
    assert_eq!(a["actionId"], "design.generation.create");
    assert_eq!((&a["credits"], &a["limit"]), (&json!(2), &json!(3)));
    assert_eq!((&a["used"], &a["remaining"]), (&json!(0), &json!(1)));
    assert_eq!(a["period"], "2026-11");
    assert_eq!(a["projectId"], PROJECT);
}

#[test]
fn the_design_that_would_cross_the_budget_asks_and_says_the_budget_is_used_up() {
    let f = fx();
    f.set_budget(json!(3));
    assert_eq!(f.design(2)["outcome"], "ok");
    // Two more would make four of three: asks, nothing runs.
    let over = f.design(2);
    held(&over);
    assert_eq!(over["budget"]["state"], "used_up", "{over}");
    assert_eq!(over["budget"]["remaining"], 1);
    assert_eq!(over["budget"]["settings"], "agents/design-budget");
    assert!(
        over["message"]
            .as_str()
            .unwrap()
            .contains("budget for this month is used up"),
        "{over}"
    );
    assert_eq!(f.fake.count("create_generation"), 1);
    // One still fits, and then the next asks.
    assert_eq!(f.design(1)["outcome"], "ok");
    let last = f.design(1);
    held(&last);
    assert_eq!(last["budget"]["state"], "used_up");
    assert_eq!(last["budget"]["remaining"], 0);
    assert_eq!(f.fake.credits(), 97);
    assert_eq!(f.h.events_of("DESIGN.BUDGET.APPROVED").len(), 2);
}

#[test]
fn sharing_a_design_always_asks_whatever_the_budget() {
    let f = fx();
    f.set_budget(json!(50));
    let made = f.design(1);
    let id = made["result"]["id"].as_str().unwrap().to_owned();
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
fn managed_rules_win_over_the_budget() {
    // A person's own always-ask rule for making designs.
    let f = fx();
    f.set_budget(json!(10));
    f.policy(|p| {
        p.always_escalate
            .push(tamma_workflows::governance::EscalationFloor {
                action_key: "design.generation.create".into(),
                source: "user".into(),
                reason: "Ask me before every design".into(),
            });
    });
    let out = f.design(1);
    held(&out);
    assert_eq!(out["budget"]["state"], "managed", "{out}");
    assert!(out["budget"].get("settings").is_none());

    // Making designs turned off: refused, budget or not, even for a confirmed person.
    let f = fx();
    f.set_budget(json!(10));
    f.policy(|p| {
        p.action_assignments
            .push(tamma_workflows::governance::ActionAssignment {
                action_key: "design.generation.create".into(),
                min_autonomy: None,
                enabled: Some(false),
            });
    });
    let out = f.design(1);
    assert_eq!(
        (&out["status"], &out["outcome"]),
        (&json!("denied"), &json!("refused")),
        "{out}"
    );

    // Before the automation tutorial is finished nothing runs by itself, budget included.
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    let f = install(h, wf);
    f.set_budget(json!(10));
    let out = f.design(1);
    held(&out);
    assert_eq!(out["budget"]["state"], "managed", "{out}");

    assert_eq!(f.fake.count("create_generation"), 0);
    assert!(f.h.events_of("DESIGN.BUDGET.APPROVED").is_empty());
}

#[test]
fn spend_is_recorded_and_used_and_remaining_follow_the_calendar_month() {
    let f = fx();
    f.set_budget(json!(5));
    // A design the person confirmed counts against the month too.
    let confirmed =
        f.wf.design_tool_call(
            &person(true),
            &DesignAccess::default(),
            CREATE,
            json!({"prompt": "A page", "count": 2}),
        )
        .unwrap();
    assert_eq!(confirmed["outcome"], "ok", "{confirmed}");
    assert_eq!(f.design(1)["outcome"], "ok");
    // A create whose reply was lost may have spent: counted. A refused one spent nothing.
    f.fake.set_lose_replies(true);
    assert_eq!(f.design(1)["outcome"], "outcome_unknown");
    f.fake.set_lose_replies(false);
    f.fake.set_credits(0);
    assert_eq!(f.design(1)["outcome"], "out_of_credits");
    f.fake.set_credits(100);

    let november = f.budget();
    assert_eq!(november["period"], "month", "{november}");
    assert_eq!(november["period_key"], "2026-11");
    assert_eq!(november["resets_at"], "2026-12-01T00:00:00Z");
    assert_eq!(
        (
            &november["credits"],
            &november["used"],
            &november["remaining"]
        ),
        (&json!(5), &json!(4), &json!(1))
    );
    let spent = f.h.events_of("DESIGN.BUDGET.SPENT");
    let by: Vec<(&str, u64, &str)> = spent
        .iter()
        .map(|e| {
            (
                e["answeredBy"].as_str().unwrap(),
                e["credits"].as_u64().unwrap(),
                e["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        by,
        [
            ("person", 2, "ok"),
            ("budget", 1, "ok"),
            ("budget", 1, "outcome_unknown")
        ]
    );
    assert!(spent.iter().all(|e| e["period"] == "2026-11"));
    assert_eq!(spent[2]["used"], 4);
    assert_eq!(spent[2]["remaining"], 1);

    // Past midnight UTC on the first: a new month, nothing used yet.
    f.h.clock.advance(HOUR);
    let december = f.budget();
    assert_eq!(december["period_key"], "2026-12", "{december}");
    assert_eq!(
        (&december["used"], &december["remaining"]),
        (&json!(0), &json!(5))
    );
    assert_eq!(f.design(3)["outcome"], "ok");
    let december = f.budget();
    assert_eq!(
        (&december["used"], &december["remaining"]),
        (&json!(3), &json!(2))
    );
    assert_eq!(
        f.h.events_of("DESIGN.BUDGET.SPENT").last().unwrap()["period"],
        "2026-12"
    );
    // Another project's budget and spend are its own.
    let other =
        f.wf.design_budget_get(json!({"project_id": "other"}))
            .unwrap();
    assert_eq!(
        (&other["state"], &other["used"]),
        (&json!("none"), &json!(0))
    );
}

#[test]
fn the_budget_is_set_and_cleared_by_the_person_and_bad_values_are_refused() {
    let f = fx();
    let set = f.set_budget(json!(20));
    assert_eq!(
        (&set["state"], &set["credits"]),
        (&json!("within"), &json!(20))
    );
    let events = f.h.events_of("DESIGN.BUDGET.SET");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["projectId"], PROJECT);
    assert_eq!(events[0]["credits"], 20);
    assert_eq!(events[0]["setBy"], "local:person");

    // Off again: every design asks.
    let cleared = f.set_budget(json!(0));
    assert_eq!(cleared["state"], "none", "{cleared}");
    assert_eq!(f.h.events_of("DESIGN.BUDGET.SET")[1]["credits"], 0);
    held(&f.design(1));

    for bad in [
        json!(-1),
        json!("10"),
        json!(1.5),
        json!(100_001),
        Value::Null,
    ] {
        let error =
            f.wf.design_budget_set(
                json!({"project_id": PROJECT, "credits": bad}),
                "local:person",
            )
            .unwrap_err();
        assert_eq!(error.code, tamma_core::ErrorCode::InvalidParams, "{bad}");
    }
    for raw in [
        json!({"credits": 3}),
        json!({"project_id": "../x", "credits": 3}),
    ] {
        assert!(
            f.wf.design_budget_set(raw.clone(), "local:person").is_err(),
            "{raw}"
        );
        assert!(f.wf.design_budget_get(raw.clone()).is_err(), "{raw}");
    }
    assert_eq!(f.h.events_of("DESIGN.BUDGET.SET").len(), 2);
}

// The design step: what the person sees when Tamma asks.

fn ui_project(repo: &std::path::Path) {
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(repo.join("index.html"), "<main>Fixture</main>\n").unwrap();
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
fn run_at_design(f: &Fx, repo: &std::path::Path) -> (String, Value) {
    dial(&f.wf, 99);
    f.policy(|p| {
        p.action_assignments
            .retain(|a| a.action_key != "agent.design" && a.action_key != "agent-action:design-ux");
        p.action_assignments
            .push(tamma_workflows::governance::ActionAssignment {
                action_key: "agent.design".into(),
                min_autonomy: Some(100),
                enabled: None,
            });
    });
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
    let task = pending_task(&f.wf, &id);
    (id, task)
}

/// The design step's turn asks Juice for `count` designs; then the step's answer is read.
fn design_step(budget: Option<u64>, spent_before: u64) -> (Fx, Value, Value) {
    let (h, repo) = Harness::new().with_git();
    ui_project(&repo);
    let f = fx_on(h);
    if let Some(credits) = budget {
        f.set_budget(json!(credits));
    }
    if spent_before > 0 {
        assert_eq!(f.design(spent_before)["outcome"], "ok");
    }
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
    let after = respond(&f.wf, &approval, "accept", json!({}));
    let run = status(&f.wf, after["workflow"]["workflow_id"].as_str().unwrap());
    (f, out, run)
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
    assert_eq!(budget["settings"], "agents/design-budget");
    assert!(run["accepted"]["ux_design"].is_null());
}

#[test]
fn with_the_budget_used_up_the_design_step_asks_and_points_at_the_budget_setting() {
    let (f, out, run) = design_step(Some(2), 2);
    held(&out);
    let workflow_id = run["workflow_id"].as_str().unwrap();
    let task = pending_task(&f.wf, workflow_id);
    let budget = &task["subject"]["evidence"]["designBudget"];
    assert_eq!(budget["state"], "used_up", "{task}");
    assert_eq!(budget["settings"], "agents/design-budget");
    assert_eq!(
        (&budget["limit"], &budget["remaining"]),
        (&json!(2), &json!(0))
    );
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("budget for this month is used up"));
}

#[test]
fn with_room_in_the_budget_the_design_step_does_not_ask() {
    let (f, out, run) = design_step(Some(5), 0);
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
