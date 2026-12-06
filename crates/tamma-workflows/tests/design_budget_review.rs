//! The Juice budget at the edges a review found: two designs at once cannot both fit in the
//! last of a budget, a create Juice made but whose reply was unreadable still counts, and one
//! project's budget covers no other. Every call goes to the fake Juice, through a transport
//! that can garble a create's reply or hold a create until a second one arrives.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use common::Harness;
use serde_json::{json, Value};
use tamma_connectors::http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
use tamma_connectors::juice::Juice;
use tamma_connectors::testing::juice::FakeJuice;
use tamma_connectors::vault::MemoryVault;
use tamma_workflows::design_tools::DesignAccess;
use tamma_workflows::tools::ToolCaller;
use tamma_workflows::Workflows;

/// 2026-11-30T12:00:00Z.
const NOVEMBER: i64 = 1_796_040_000_000;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Pass,
    /// The create reaches Juice (made and charged); the reply is a gateway page.
    Garbled,
    /// The first create waits until a second arrives (or 1500 ms).
    HoldFirst,
}

#[derive(Debug, Default)]
struct Flight {
    in_flight: usize,
    peak: usize,
    arrived: usize,
}

#[derive(Debug)]
struct Net {
    fake: Arc<FakeJuice>,
    mode: Mutex<Mode>,
    flight: Mutex<Flight>,
    second: Condvar,
}

fn is_create(req: &HttpRequest) -> bool {
    req.body
        .as_deref()
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|b| b["method"] == "tools/call" && b["params"]["name"] == "create_generation")
}

impl HttpTransport for Net {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if !is_create(req) {
            return self.fake.send(req);
        }
        let mode = *self.mode.lock().unwrap();
        {
            let mut f = self.flight.lock().unwrap();
            f.in_flight += 1;
            f.arrived += 1;
            f.peak = f.peak.max(f.in_flight);
            if mode == Mode::HoldFirst {
                if f.arrived == 1 {
                    let (held, _) = self
                        .second
                        .wait_timeout_while(f, Duration::from_millis(1500), |f| f.arrived < 2)
                        .unwrap();
                    f = held;
                } else {
                    self.second.notify_all();
                }
            }
            drop(f);
        }
        let reply = self.fake.send(req);
        self.flight.lock().unwrap().in_flight -= 1;
        match mode {
            Mode::Garbled => reply.map(|_| HttpResponse::new(200, "<html>gateway page</html>")),
            Mode::Pass | Mode::HoldFirst => reply,
        }
    }
}

struct Fx {
    wf: Workflows,
    fake: Arc<FakeJuice>,
    net: Arc<Net>,
    _h: Harness,
}

fn fx(mode: Mode) -> Fx {
    let h = Harness::new();
    let wf = h.open();
    h.clock.set(NOVEMBER);
    let fake = Arc::new(FakeJuice::new());
    let key = format!("ms_live_{}", "budget_review_fixture_0001");
    fake.add_api_key(&key);
    fake.set_price_usd(0.04);
    let net = Arc::new(Net {
        fake: fake.clone(),
        mode: Mutex::new(mode),
        flight: Mutex::default(),
        second: Condvar::new(),
    });
    let juice = Juice::new(net.clone(), Some(Arc::new(MemoryVault::new())));
    juice.set_api_key(&key).unwrap();
    wf.set_design_service(juice);
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    Fx {
        wf,
        fake,
        net,
        _h: h,
    }
}

fn design(wf: &Workflows, project: &str) -> Value {
    wf.design_tool_call(
        &ToolCaller::Agent {
            project_id: project.into(),
            thread_id: "thread-designer".into(),
        },
        &DesignAccess {
            role_allowed: true,
            workflow_id: None,
        },
        "juice.create_generation",
        json!({"prompt": "A pricing page", "count": 1}),
    )
    .unwrap()
}

fn budget(wf: &Workflows, project: &str, usd: f64) {
    wf.design_budget_set(json!({"project_id": project, "usd": usd}), "local:person")
        .unwrap();
}

fn used(wf: &Workflows, project: &str) -> f64 {
    wf.design_budget_get(json!({"project_id": project}))
        .unwrap()["used_usd"]
        .as_f64()
        .unwrap()
}

#[test]
fn two_designs_at_once_cannot_both_fit_in_the_last_design_of_a_budget() {
    let f = fx(Mode::HoldFirst);
    // Room for exactly one $0.04 design (the account names the price).
    budget(&f.wf, "shop", 0.04);
    let outcomes: Vec<Value> = std::thread::scope(|s| {
        let a = s.spawn(|| design(&f.wf, "shop"));
        let b = s.spawn(|| design(&f.wf, "shop"));
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    let ok = outcomes.iter().filter(|o| o["outcome"] == "ok").count();
    assert_eq!(ok, 1, "{outcomes:?}");
    assert!(
        outcomes.iter().any(|o| o["status"] == "needs_you"),
        "{outcomes:?}"
    );
    assert_eq!(f.fake.count("create_generation"), 1);
    assert_eq!(f.net.flight.lock().unwrap().peak, 1);
    assert_eq!(used(&f.wf, "shop"), 0.04);
}

#[test]
fn a_create_juice_made_but_whose_reply_was_unreadable_counts_as_spent() {
    let f = fx(Mode::Garbled);
    budget(&f.wf, "shop", 0.04);
    let first = design(&f.wf, "shop");
    assert_eq!(first["outcome"], "outcome_unknown", "{first}");
    assert_eq!(f.fake.count("create_generation"), 1);
    // Juice made it and charged: the balance drop is what it spent.
    assert_eq!(f.fake.balance_micros(), 3_960_000);
    assert_eq!(used(&f.wf, "shop"), 0.04);
    // The budget is used up, so the next design asks instead of paying twice.
    *f.net.mode.lock().unwrap() = Mode::Pass;
    let next = design(&f.wf, "shop");
    assert_eq!(next["status"], "needs_you", "{next}");
    assert_eq!(f.fake.count("create_generation"), 1);
}

#[test]
fn a_budget_on_one_project_covers_no_other_project() {
    let f = fx(Mode::Pass);
    budget(&f.wf, "shop", 1.0);
    assert_eq!(design(&f.wf, "shop")["outcome"], "ok");
    let other = design(&f.wf, "blog");
    assert_eq!(other["status"], "needs_you", "{other}");
    assert_eq!(other["budget"]["state"], "none");
    assert_eq!(f.fake.count("create_generation"), 1);
    assert_eq!(used(&f.wf, "blog"), 0.0);
}

#[test]
fn a_budget_change_waits_for_the_create_in_progress() {
    // The create is held at Juice (up to 1500 ms: no second create comes).
    let f = fx(Mode::HoldFirst);
    budget(&f.wf, "shop", 1.0);
    let (created, changed) = std::thread::scope(|s| {
        let create = s.spawn(|| {
            let out = design(&f.wf, "shop");
            (out, std::time::Instant::now())
        });
        // The create has reached Juice before the person changes the budget.
        while f.net.flight.lock().unwrap().arrived == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        budget(&f.wf, "shop", 0.0);
        let changed = std::time::Instant::now();
        (create.join().unwrap(), changed)
    });
    assert_eq!(created.0["outcome"], "ok", "{}", created.0);
    assert!(
        changed >= created.1,
        "the budget changed while the create it was judged against was still running"
    );
}
