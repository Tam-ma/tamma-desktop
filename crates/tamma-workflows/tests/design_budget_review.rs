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
    /// The create is made and charged, and then another process takes the database's write lock
    /// (as a person browsing it with a tool that holds a transaction open would) before the
    /// reply is back.
    LockAfterCreate,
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
    /// The workflow database and the other process's open write transaction on it.
    db: std::path::PathBuf,
    locker: Mutex<Option<rusqlite::Connection>>,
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
        if mode == Mode::LockAfterCreate {
            let other = rusqlite::Connection::open(&self.db).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            *self.locker.lock().unwrap() = Some(other);
        }
        match mode {
            Mode::Garbled => reply.map(|_| HttpResponse::new(200, "<html>gateway page</html>")),
            Mode::Pass | Mode::HoldFirst | Mode::LockAfterCreate => reply,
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
        db: h.base.join("state/workflows/workflows.sqlite"),
        locker: Mutex::new(None),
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

/// R6: Juice made and charged a create, and the workflow database is locked by another process
/// when the spend is to be written. The create's answer is an error and the spend is nowhere:
/// the month's total is short by what Juice charged, and the caller, told nothing was made,
/// may ask again. A create whose record cannot be kept must not be sent (the record is written
/// first, and settled after), so what Juice charged is always on record.
#[test]
fn a_create_charged_while_the_database_is_locked_is_still_on_record() {
    let f = fx(Mode::LockAfterCreate);
    budget(&f.wf, "shop", 1.0);
    let out = f.wf.design_tool_call(
        &ToolCaller::Agent {
            project_id: "shop".into(),
            thread_id: "thread-designer".into(),
        },
        &DesignAccess {
            role_allowed: true,
            workflow_id: None,
        },
        "juice.create_generation",
        json!({"prompt": "A pricing page", "count": 1}),
    );
    // The other process is done.
    drop(f.net.locker.lock().unwrap().take());
    // The design was made: the caller is told so, and is not left to ask again.
    let out = out.expect("an answer, not an error, for a create Juice made");
    assert_eq!(out["outcome"], "ok", "{out}");
    let charged = 4_000_000 - f.fake.balance_micros();
    assert_eq!(charged, 40_000, "Juice made and charged the design");
    assert_eq!(
        used(&f.wf, "shop"),
        0.04,
        "Juice charged $0.04 and the month's total does not show it (the call ended {out:?})"
    );
    // The spend stayed pending at its estimate; the next start settles it.
    assert_eq!(f.wf.recover().unwrap()["design_spends_settled"], 1);
    assert_eq!(used(&f.wf, "shop"), 0.04);
}

/// R7-1: `recover()` is `pub` and runs on a background thread while the daemon already serves
/// calls (`start_workflow_background` spawns it before `serve`). A create that has reserved its
/// spend and is waiting on Juice in this same process is "pending" to it, so recover settles the
/// create's own row as `outcome_unknown` at the estimate, and the create's own settle then finds
/// no pending row and is dropped with a warning: the real result (`ok`, the measured drop) never
/// reaches the record, and a start-up recover reports a spend it did not own.
#[test]
fn r7_recover_does_not_settle_the_spend_of_a_create_still_in_flight() {
    let f = fx(Mode::HoldFirst);
    budget(&f.wf, "shop", 1.0);
    let (out, report, mid) = std::thread::scope(|s| {
        let create = s.spawn(|| design(&f.wf, "shop"));
        while f.net.flight.lock().unwrap().arrived == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let report = f.wf.recover().unwrap();
        let mid: Vec<(String, i64)> = rows(&f);
        (create.join().unwrap(), report, mid)
    });
    assert_eq!(
        report["design_spends_settled"], 0,
        "recover settled a spend whose create was still waiting on Juice: {mid:?}"
    );
    assert_eq!(out["outcome"], "ok", "{out}");
    assert_eq!(
        rows(&f),
        vec![("ok".to_owned(), 40_000)],
        "the create's own result was lost to recover"
    );
    let spent = f.wf_events("DESIGN.BUDGET.SPENT");
    assert_eq!(spent.len(), 1, "{spent:?}");
    assert_eq!(
        (&spent[0]["outcome"], &spent[0]["source"]),
        (&json!("ok"), &json!("measured")),
        "{spent:?}"
    );
}

fn rows(f: &Fx) -> Vec<(String, i64)> {
    let conn = rusqlite::Connection::open(&f.net.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT outcome, usd_micros FROM design_spend ORDER BY at")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

impl Fx {
    fn wf_events(&self, ty: &str) -> Vec<Value> {
        self._h.events_of(ty)
    }
}

// ---------------------------------------------------------------------------------------------
// R8.
// ---------------------------------------------------------------------------------------------

/// R8-2: a file whose name holds spaces ("design_budget.rs design_tools.rs service.rs", empty)
/// was committed into `src/`: a stray from a shell command, not Rust.
#[test]
fn r8_no_source_file_has_a_space_in_its_name() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let odd: Vec<String> = std::fs::read_dir(&src)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(' '))
        .collect();
    assert!(odd.is_empty(), "stray file(s) in src/: {odd:?}");
}

fn is_initialize(req: &HttpRequest) -> bool {
    req.body
        .as_deref()
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|b| b["method"] == "initialize")
}

/// A transport that loses the reply to every `initialize` (sent, no reply back), and panics on
/// a create when told to.
#[derive(Debug)]
struct Lossy {
    inner: Arc<Net>,
    lose_initialize: std::sync::atomic::AtomicBool,
    panic_on_create: std::sync::atomic::AtomicBool,
}

impl HttpTransport for Lossy {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.lose_initialize.load(SeqCst) && is_initialize(req) {
            let _ = self.inner.send(req);
            return Err(TransportError::LostAfterSend("timed out".into()));
        }
        if self.panic_on_create.load(SeqCst) && is_create(req) {
            panic!("the transport blew up on a create");
        }
        self.inner.send(req)
    }
}

fn lossy_fx() -> (Fx, Arc<Lossy>) {
    let f = fx(Mode::Pass);
    let lossy = Arc::new(Lossy {
        inner: f.net.clone(),
        lose_initialize: Default::default(),
        panic_on_create: Default::default(),
    });
    let juice = Juice::new(lossy.clone(), Some(Arc::new(MemoryVault::new())));
    juice
        .set_api_key(&format!("ms_live_{}", "budget_review_fixture_0001"))
        .unwrap();
    f.wf.set_design_service(juice);
    // The price is known (as after any earlier create), so a create has an estimate.
    rusqlite::Connection::open(&f.net.db)
        .unwrap()
        .execute(
            "INSERT INTO design_price (id, per_design_micros, source, at) VALUES (1, 40000, 'account', '2026-11-01T00:00:00Z')",
            [],
        )
        .unwrap();
    (f, lossy)
}

/// R8-3: Juice's reply to `initialize` (the session opening that comes before the create) is
/// lost. The create was never sent: `fake.count("create_generation")` is 0. The spend is still
/// settled `outcome_unknown` at the full estimate, because the lost reply is mapped to
/// `OutcomeUnknown` and `may_have_charged` takes it for a lost create reply. The month then
/// shows $0.04 spent that Juice never saw.
#[test]
fn r8_a_lost_session_opening_is_not_a_create_that_may_have_been_charged() {
    let (f, lossy) = lossy_fx();
    budget(&f.wf, "shop", 1.0);
    lossy
        .lose_initialize
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let out = design(&f.wf, "shop");
    assert_eq!(f.fake.count("create_generation"), 0, "{out}");
    assert_eq!(
        rows(&f),
        vec![("not_charged".to_owned(), 0)],
        "nothing was sent to Juice, yet the month counts it: {out}"
    );
}

/// R8 probe (passes): a create whose transport panics leaves nothing on the in-flight list, so
/// the next `recover()` settles its row.
#[test]
fn r8_a_create_that_panics_after_reserving_is_settled_by_the_next_recovery() {
    let (f, lossy) = lossy_fx();
    budget(&f.wf, "shop", 1.0);
    lossy
        .panic_on_create
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| design(&f.wf, "shop")));
    assert!(r.is_err());
    assert_eq!(rows(&f), vec![("pending".to_owned(), 40_000)]);
    assert_eq!(f.wf.recover().unwrap()["design_spends_settled"], 1);
    assert_eq!(rows(&f), vec![("outcome_unknown".to_owned(), 40_000)]);
}

/// R8 probe: creates on many threads while `recover()` runs in a loop never lose a create's own
/// result to recovery and recovery never reports a spend it did not own.
#[test]
fn r8_recovery_in_a_loop_never_takes_a_live_creates_row() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, SeqCst);
        }
    }
    let f = fx(Mode::Pass);
    budget(&f.wf, "shop", 100.0);
    let stop = AtomicBool::new(false);
    let settled = AtomicUsize::new(0);
    let outcomes: Mutex<Vec<Value>> = Mutex::default();
    std::thread::scope(|s| {
        let _stop = Stop(&stop);
        s.spawn(|| {
            while !stop.load(SeqCst) {
                let n = f.wf.recover().unwrap()["design_spends_settled"]
                    .as_u64()
                    .unwrap() as usize;
                settled.fetch_add(n, SeqCst);
            }
        });
        let makers: Vec<_> = (0..3)
            .map(|_| {
                s.spawn(|| {
                    for _ in 0..3 {
                        let out = design(&f.wf, "shop");
                        outcomes.lock().unwrap().push(out);
                    }
                })
            })
            .collect();
        for m in makers {
            m.join().unwrap();
        }
    });
    assert_eq!(settled.load(SeqCst), 0);
    let bad: Vec<Value> = outcomes
        .lock()
        .unwrap()
        .iter()
        .filter(|o| o["outcome"] != "ok")
        .cloned()
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
    let all = rows(&f);
    assert_eq!(all.len(), 9, "{all:?}");
    assert!(all.iter().all(|(o, _)| o == "ok"), "{all:?}");
}

// ---------------------------------------------------------------------------------------------
// R10: the decision is made again after the account read.
// ---------------------------------------------------------------------------------------------

fn is_account_read(req: &HttpRequest) -> bool {
    req.body
        .as_deref()
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|b| b["method"] == "tools/call" && b["params"]["name"] == "get_account")
}

/// A transport that, while Juice is answering a create's account read, changes the project's
/// policy (the dial drops from 75 to 20, and an older Tamma's per-action "off" for the create is
/// saved, which is ignored): the change lands between the first decision and the record.
#[derive(Debug)]
struct PolicyFlip {
    inner: Arc<Net>,
    armed: std::sync::atomic::AtomicBool,
}

impl HttpTransport for PolicyFlip {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if is_account_read(req) && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let conn = rusqlite::Connection::open(&self.inner.db).unwrap();
            let body: String = conn
                .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
                .unwrap();
            let mut policy: tamma_workflows::governance::AutonomyPolicy =
                serde_json::from_str(&body).unwrap();
            policy.global_dial = 20;
            policy
                .action_assignments
                .push(tamma_workflows::governance::ActionAssignment {
                    action_key: "design.generation.create".into(),
                    min_autonomy: None,
                    enabled: Some(false),
                });
            conn.execute(
                "UPDATE policy SET body = ?1 WHERE id = 1",
                [serde_json::to_string(&policy).unwrap()],
            )
            .unwrap();
        }
        self.inner.send(req)
    }
}

/// The budget would answer this create, and the person changes the policy while Juice is
/// answering the account read. The decision recorded is the one made after that read (it names
/// the dial as it is then), and a saved per-action "off" does not refuse the create: per-action
/// levels were removed, so the budget still answers it.
#[test]
fn a_policy_change_during_the_account_read_is_seen_before_the_create_is_sent() {
    let f = fx(Mode::Pass);
    budget(&f.wf, "shop", 1.0);
    let flip = Arc::new(PolicyFlip {
        inner: f.net.clone(),
        armed: std::sync::atomic::AtomicBool::new(false),
    });
    let juice = Juice::new(flip.clone(), Some(Arc::new(MemoryVault::new())));
    juice
        .set_api_key(&format!("ms_live_{}", "budget_review_fixture_0001"))
        .unwrap();
    f.wf.set_design_service(juice);
    // Armed only now: setting the key reads the account too, and that read is not the create's.
    flip.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let out = design(&f.wf, "shop");
    assert!(
        !flip.armed.load(std::sync::atomic::Ordering::SeqCst),
        "the account was never read"
    );
    assert_ne!(out["status"], "denied", "{out}");
    let creates: Vec<Value> = f
        .wf_events(tamma_workflows::decision::DECISION_MADE_EVENT)
        .into_iter()
        .filter(|d| d["actionId"] == "design.generation.create" && d["decider"] == "rules")
        .collect();
    // The rules' ask and the budget's answer to it, both from the policy read after the account.
    assert_eq!(creates.len(), 2, "{creates:?}");
    assert!(creates.iter().all(|d| d["dial"] == 20), "{creates:?}");
    assert_eq!(creates[0]["outcome"], "escalate", "{creates:?}");
    assert_eq!(creates[1]["reasonCode"], "budget_rule", "{creates:?}");
    assert_eq!(f.fake.count("create_generation"), 1);
}

/// A transport that drops the policy table while Juice is answering a create's account read:
/// the second policy read, right before the record, is the one that fails.
#[derive(Debug)]
struct PolicyGone {
    inner: Arc<Net>,
    armed: std::sync::atomic::AtomicBool,
}

impl HttpTransport for PolicyGone {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if is_account_read(req) && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            rusqlite::Connection::open(&self.inner.db)
                .unwrap()
                .execute("DROP TABLE policy", [])
                .unwrap();
        }
        self.inner.send(req)
    }
}

/// The policy reads fine for the first decision but not for the second: the create is not
/// sent, and the answer is the refused-read `needs_you`, never a raw error.
#[test]
fn a_policy_the_database_cannot_read_again_stops_a_create_with_a_needs_you_answer() {
    let f = fx(Mode::Pass);
    budget(&f.wf, "shop", 1.0);
    let gone = Arc::new(PolicyGone {
        inner: f.net.clone(),
        armed: std::sync::atomic::AtomicBool::new(false),
    });
    let juice = Juice::new(gone.clone(), Some(Arc::new(MemoryVault::new())));
    juice
        .set_api_key(&format!("ms_live_{}", "budget_review_fixture_0001"))
        .unwrap();
    f.wf.set_design_service(juice);
    // Armed only now: setting the key reads the account too, and that read is not the create's.
    gone.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let out =
        f.wf.design_tool_call(
            &ToolCaller::Agent {
                project_id: "shop".into(),
                thread_id: "thread-designer".into(),
            },
            &DesignAccess {
                role_allowed: true,
                workflow_id: None,
            },
            "juice.create_generation",
            json!({"prompt": "A pricing page", "count": 1}),
        )
        .unwrap_or_else(|e| panic!("an error, not an answer: {e}"));
    assert!(
        !gone.armed.load(std::sync::atomic::Ordering::SeqCst),
        "the account was never read"
    );
    assert_eq!(out["status"], "needs_you", "{out}");
    assert_eq!(out["reason"], "budget_unreadable", "{out}");
    assert!(
        out["message"]
            .as_str()
            .unwrap_or_default()
            .contains("its database refused the read"),
        "{out}"
    );
    assert_eq!(f.fake.count("create_generation"), 0);
}
