//! The tool-approval gate answers from decisions remembered for the project
//! ([`tamma_decide::approval_memory`]).
//!
//! Recorded input: the benchmark gridcalc run (`task-gridcalc-sort`, 2026-12-05/06) asked about
//! the same shapes again and again in one project. Its audits recorded the parts
//! `npm test | tail` (`test.run` + `fs.read`) and `git status` (`git.read`). Reads are level 0
//! and run even at dial 0, so these tests use `mkdir -p build` (`fs.write`) for the second shape
//! that asks; the commands below are those shapes with different values each time.

use super::*;
use tamma_decide::approval_memory::{ApprovalMemory, ApprovalMemorySource};

#[derive(Debug, Clone)]
struct Row {
    project: String,
    key: String,
    source: MemorySource,
    decision: MemoryDecision,
    removed: bool,
}

/// Every project's remembered decisions, in memory.
#[derive(Debug, Default)]
struct Rows(Mutex<Vec<Row>>);

impl Rows {
    fn active(&self) -> Vec<Row> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|r| !r.removed)
            .cloned()
            .collect()
    }

    fn remove_all(&self, project: &str) {
        for r in self.0.lock().unwrap().iter_mut() {
            if r.project == project {
                r.removed = true;
            }
        }
    }
}

/// One project's view of [`Rows`].
#[derive(Debug)]
struct ProjectMemory {
    rows: Arc<Rows>,
    project: String,
}

impl ApprovalMemorySource for ProjectMemory {
    fn lookup(&self, key: &str, sources: &[MemorySource]) -> Option<Remembered> {
        let rows = self.rows.0.lock().unwrap();
        sources.iter().find_map(|s| {
            rows.iter().enumerate().find_map(|(i, r)| {
                (!r.removed && r.project == self.project && r.key == key && r.source == *s).then(
                    || Remembered {
                        entry_id: format!("am-{i}"),
                        decision: r.decision,
                        source: r.source,
                    },
                )
            })
        })
    }

    fn remember(&self, e: &NewMemory<'_>) -> Option<String> {
        let mut rows = self.rows.0.lock().unwrap();
        rows.push(Row {
            project: self.project.clone(),
            key: e.key.key.clone(),
            source: e.source,
            decision: e.decision,
            removed: false,
        });
        Some(format!("am-{}", rows.len() - 1))
    }
}

/// A memory that would allow anything it is asked about.
#[derive(Debug, Default)]
struct AllowsEverything(Mutex<u32>);

impl ApprovalMemorySource for AllowsEverything {
    fn lookup(&self, _key: &str, _sources: &[MemorySource]) -> Option<Remembered> {
        *self.0.lock().unwrap() += 1;
        Some(Remembered {
            entry_id: "am-any".into(),
            decision: MemoryDecision::Allow,
            source: MemorySource::Person,
        })
    }

    fn remember(&self, _e: &NewMemory<'_>) -> Option<String> {
        None
    }
}

struct Turn {
    turn_id: String,
    _registry: Arc<ActiveTurnRegistry>,
    exec: TurnExecutionContext,
    /// Every card shown.
    cards: Arc<Mutex<Vec<Value>>>,
    /// Every stored event.
    stored: Arc<Mutex<Vec<Value>>>,
    /// The answers the person's "always" gave (`remembered_as`) or the errors they got.
    answers: Arc<Mutex<Vec<Result<Value, String>>>>,
    _root: tempfile::TempDir,
}

/// The turn's policy: dial 0, so every one of these shapes asks, with the confirmed test
/// command.
fn policy() -> crate::approvals::ReadPolicy {
    crate::approvals::ReadPolicy {
        dial: 0,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "test".into()]],
        ..Default::default()
    }
}

/// A live turn in `project` whose person answers each card with `choose(request_id)` (falling
/// back to "Allow once" when the "always" answer is refused).
fn turn(project: &str, memory: ApprovalMemory, choose: fn(&str) -> ApprovalChoice) -> Turn {
    turn_with(
        project,
        memory,
        Some(choose),
        Arc::new(tamma_decide::RulesEngine),
        0,
    )
}

/// [`turn`] with its decision engine, its dial, and a person who answers each card with
/// `choose` (or never answers, with `None`: the card stays open for 10 s).
fn turn_with(
    project: &str,
    memory: ApprovalMemory,
    choose: Option<fn(&str) -> ApprovalChoice>,
    engine: Arc<dyn DecisionEngine>,
    dial: u8,
) -> Turn {
    turn_in_step(project, memory, choose, engine, dial, true)
}

/// [`turn_with`] for a step that may change the checkout (`worktree_edits`) or, with `false`, a
/// read-only step.
fn turn_in_step(
    project: &str,
    memory: ApprovalMemory,
    choose: Option<fn(&str) -> ApprovalChoice>,
    engine: Arc<dyn DecisionEngine>,
    dial: u8,
    worktree_edits: bool,
) -> Turn {
    let stored = Arc::new(Mutex::new(Vec::<Value>::new()));
    let keep = stored.clone();
    let registry = Arc::new(ActiveTurnRegistry::new(Arc::new(move |e| {
        keep.lock().unwrap().push(serde_json::to_value(&e).unwrap());
    })));
    let weak = Arc::downgrade(&registry);
    let cards = Arc::new(Mutex::new(Vec::<Value>::new()));
    let answers = Arc::new(Mutex::new(Vec::new()));
    let (seen, said) = (cards.clone(), answers.clone());
    let notify: TurnNotifier = Arc::new(move |id, event| {
        if kind_of(&event.event) != "approval_requested" {
            return;
        }
        seen.lock().unwrap().push(event.event.clone());
        let Some(choose) = choose else {
            return;
        };
        let request = event.event["request_id"].as_str().unwrap().to_owned();
        let registry = weak.upgrade().unwrap();
        let answer = registry
            .respond(id, &request, choose(&request), None, "desktop")
            .map_err(|e| e.message.clone());
        if answer.is_err() {
            registry
                .respond(id, &request, ApprovalChoice::AllowOnce, None, "desktop")
                .unwrap();
        }
        said.lock().unwrap().push(answer);
    });
    let root = tempfile::tempdir().unwrap();
    // The project's confirmed test command, as the benchmark's projects had.
    std::fs::write(
        root.path().join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    let mut spec = serde_json::from_value::<TurnStartSpec>(
        json!({"workflow_id": "wf", "project_id": project, "input": "check"}),
    )
    .unwrap()
    .turn_spec();
    spec.cwd = Some(root.path().to_path_buf());
    spec.approval_policy = crate::approvals::ReadPolicy {
        memory,
        dial,
        worktree_edits,
        ..policy()
    };
    let (live, exec) = registry
        .register(
            engine,
            &spec,
            None,
            true,
            Duration::from_secs(if choose.is_some() { 1 } else { 10 }),
            None,
            Some(notify),
        )
        .unwrap();
    Turn {
        turn_id: live.turn_id.clone(),
        _registry: registry,
        exec,
        cards,
        stored,
        answers,
        _root: root,
    }
}

fn project_memory(rows: &Arc<Rows>, project: &str) -> ApprovalMemory {
    ApprovalMemory::new(Some(Arc::new(ProjectMemory {
        rows: rows.clone(),
        project: project.into(),
    })))
}

fn request(id: &str, tool: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: tool.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    }
}

fn bash(id: &str, command: &str) -> ApprovalRequest {
    request(id, "Bash", json!({ "command": command }))
}

fn ask(t: &Turn, req: &ApprovalRequest) -> ApprovalDecision {
    t.exec
        .sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    t.exec.decide(req)
}

fn always_allow(_: &str) -> ApprovalChoice {
    ApprovalChoice::AllowAlways
}

fn always_refuse(_: &str) -> ApprovalChoice {
    ApprovalChoice::DenyAlways
}

fn audits(t: &Turn) -> Vec<Value> {
    t.stored
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["event_type"] == DECISION_MADE_EVENT)
        .map(|e| e["payload"].clone())
        .collect()
}

/// The gridcalc run's repeated shapes, with new values each time.
fn gridcalc_commands(round: usize) -> [String; 2] {
    [
        format!("npm test 2>&1 | tail -n {}", 20 * (round + 1)),
        "mkdir -p build".to_owned(),
    ]
}

#[test]
fn repeated_gridcalc_shapes_ask_at_most_once_per_project() {
    let rows = Arc::new(Rows::default());
    let first = turn("p1", project_memory(&rows, "p1"), always_allow);
    for round in 0..3 {
        for (i, command) in gridcalc_commands(round).iter().enumerate() {
            let id = format!("r{round}-{i}");
            assert_eq!(
                ask(&first, &bash(&id, command)),
                ApprovalDecision::AllowOnce,
                "{command}"
            );
        }
    }
    // Two shapes, two asks: each offered the shape it remembers, without values.
    let cards = first.cards.lock().unwrap().clone();
    assert_eq!(cards.len(), 2, "{cards:#?}");
    assert_eq!(
        cards[0]["remember"]["shape"], "npm test · tail -n <1 arg>",
        "{cards:#?}"
    );
    assert_eq!(cards[1]["remember"]["shape"], "mkdir -p <1 arg>");
    // The card shows the command; what it remembers holds no value from it.
    assert!(!cards[0]["remember"].to_string().contains("20"));
    assert_eq!(rows.active().len(), 2);
    assert!(rows
        .active()
        .iter()
        .all(|r| r.source == MemorySource::Person));

    // The audit names the remembered entry that answered, by its id.
    let audits = audits(&first);
    let remembered: Vec<&Value> = audits
        .iter()
        .filter(|a| a["reasonCode"] == "remembered_decision")
        .collect();
    assert_eq!(remembered.len(), 4, "{audits:#?}");
    assert!(remembered.iter().all(|a| a["outcome"] == "proceed"
        && a["decider"] == "user"
        && a["remembered"]["source"] == "person"));
    assert_eq!(remembered[0]["remembered"]["entryId"], "am-0");
    let stored_as: Vec<&Value> = audits
        .iter()
        .filter_map(|a| a.get("rememberedAs"))
        .collect();
    assert_eq!(stored_as, [&json!("am-0"), &json!("am-1")]);

    // A later turn in the same project asks nothing.
    let later = turn("p1", project_memory(&rows, "p1"), always_allow);
    for (i, command) in gridcalc_commands(7).iter().enumerate() {
        assert_eq!(
            ask(&later, &bash(&format!("l{i}"), command)),
            ApprovalDecision::AllowOnce
        );
    }
    assert!(later.cards.lock().unwrap().is_empty());

    // A different project still asks.
    let other = turn("p2", project_memory(&rows, "p2"), |_| {
        ApprovalChoice::AllowOnce
    });
    for (i, command) in gridcalc_commands(0).iter().enumerate() {
        ask(&other, &bash(&format!("o{i}"), command));
    }
    assert_eq!(other.cards.lock().unwrap().len(), 2);
}

/// #598 counts only a read the rules ran by themselves as changing nothing. A remembered
/// allow is a person's earlier answer, so the call it lets through may change something.
#[test]
fn a_remembered_allow_counts_as_one_that_may_change_something() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    assert!(ask(&t, &bash("a", "mkdir -p build")).is_allow());
    assert_eq!(rows.active().len(), 1);
    t.exec.reset_tool_activity();
    assert!(!t.exec.allowed_side_effects());
    assert!(ask(&t, &bash("b", "mkdir -p build")).is_allow());
    assert_eq!(
        t.cards.lock().unwrap().len(),
        1,
        "memory answered the second"
    );
    assert!(t.exec.allowed_side_effects());
}

#[test]
fn a_remembered_refusal_refuses_without_asking() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_refuse);
    let first = ask(&t, &bash("a", "mkdir -p build"));
    assert!(!first.is_allow());
    assert_eq!(rows.active()[0].decision, MemoryDecision::Deny);
    let again = ask(&t, &bash("b", "mkdir -p build"));
    assert_eq!(again, ApprovalDecision::deny(REMEMBERED_REFUSAL));
    assert_eq!(t.cards.lock().unwrap().len(), 1);
    let audit = audits(&t)
        .into_iter()
        .find(|a| a["reasonCode"] == "remembered_decision")
        .expect("the remembered refusal is audited");
    assert_eq!(audit["outcome"], "refuse");
    assert_eq!(audit["remembered"]["decision"], "deny");
}

#[test]
fn a_never_remembered_action_asks_every_time() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    // shell.opaque, an unknown tool and a raised part (an npm script with no verified
    // sandbox: `raised_by: no_sandbox`, as the benchmark's `npm run … | tail` was) can't be
    // trusted by their shape. (A program the command map does not list is kept for its words:
    // [`an_unlisted_programs_answer_is_kept_for_its_words_only`].)
    let requests = [
        bash("opaque", "eval \"$STEP\""),
        request("tool", "NoSuchTool", json!({})),
        bash("raised", "npm run lint 2>&1 | tail -n 5"),
    ];
    for round in 0..2 {
        for r in &requests {
            let r = ApprovalRequest {
                request_id: format!("{}-{round}", r.request_id),
                ..r.clone()
            };
            ask(&t, &r);
        }
    }
    let cards = t.cards.lock().unwrap().clone();
    assert_eq!(cards.len(), 6, "{cards:#?}");
    assert!(
        cards.iter().all(|c| c.get("remember").is_none()),
        "{cards:#?}"
    );
    assert!(rows.active().is_empty());
    // The person's "always" was refused, so it was answered once instead.
    let answers = t.answers.lock().unwrap().clone();
    assert_eq!(answers.len(), 6);
    assert!(answers
        .iter()
        .all(|a| a.as_ref().is_err_and(|e| e.contains("can't be remembered"))));
}

#[test]
fn an_env_floor_raise_asks_even_when_memory_would_allow_it() {
    let memory = Arc::new(AllowsEverything::default());
    let t = turn(
        "p1",
        ApprovalMemory::new(Some(memory.clone() as Arc<dyn ApprovalMemorySource>)),
        |_| ApprovalChoice::Deny,
    );
    let floor = request("floor", "Read", json!({"file_path": "/proc/self/environ"}));
    // The floor did add its entry for this request.
    let decision_req = t.exec_policy_classify(&floor);
    assert!(
        !decision_req.action.additional.is_empty(),
        "{decision_req:#?}"
    );
    assert!(!ask(&t, &floor).is_allow());
    assert_eq!(t.cards.lock().unwrap().len(), 1);
    assert!(t.cards.lock().unwrap()[0].get("remember").is_none());
    // The memory was never even read for it.
    assert_eq!(*memory.0.lock().unwrap(), 0);
    // An ordinary request is answered by that memory: the guard, not the memory, said no.
    assert_eq!(
        ask(&t, &bash("plain", "mkdir -p build")),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(*memory.0.lock().unwrap(), 1);
}

#[test]
fn removing_an_entry_restores_asking() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    ask(&t, &bash("a", "mkdir -p build"));
    ask(&t, &bash("b", "mkdir -p build"));
    assert_eq!(t.cards.lock().unwrap().len(), 1);
    rows.remove_all("p1");
    ask(&t, &bash("c", "mkdir -p build"));
    assert_eq!(t.cards.lock().unwrap().len(), 2);
}

#[test]
fn without_a_memory_the_card_offers_nothing_and_always_is_refused() {
    let t = turn("p1", ApprovalMemory::default(), always_allow);
    ask(&t, &bash("a", "mkdir -p build"));
    ask(&t, &bash("b", "mkdir -p build"));
    // The shape could be remembered, but nothing would keep it: still asks each time, and the
    // card offers no "Always" its answer could not keep.
    let cards = t.cards.lock().unwrap().clone();
    assert_eq!(cards.len(), 2);
    for card in &cards {
        assert!(card.get("remember").is_none(), "{card}");
    }
    assert!(t
        .answers
        .lock()
        .unwrap()
        .iter()
        .all(|a| a.as_ref().is_err_and(|e| e.contains("can't be remembered"))));
}

#[test]
fn an_orchestrator_decision_never_answers_the_persons_ask() {
    let rows = Arc::new(Rows::default());
    let memory = project_memory(&rows, "p1");
    // The key the gate computes for `mkdir -p build` in this project.
    let t = turn("p1", memory.clone(), |_| ApprovalChoice::AllowOnce);
    let req = bash("probe", "mkdir -p build");
    let key = t.exec_memory_key(&req).expect("rememberable");
    memory.remember(&NewMemory {
        key: &key,
        decision: MemoryDecision::Allow,
        source: MemorySource::Orchestrator,
        decided_by: "orchestrator",
        source_request_id: Some("orc-1"),
    });
    ask(&t, &bash("a", "mkdir -p build"));
    assert_eq!(
        t.cards.lock().unwrap().len(),
        1,
        "the person is still asked"
    );
    // The Orchestrator reads it through the same function.
    let got = answer_from_memory_or_route(&memory, Some(&key), MemorySource::Orchestrator, || ());
    assert!(matches!(got, Answer::Remembered(r) if r.source == MemorySource::Orchestrator));
}

#[test]
fn an_orchestrator_entry_is_audited_as_its_own() {
    let decision_req = crate::approvals::ReadPolicy::default().classify_decision(
        "p1",
        "wf",
        None,
        &bash("x", "mkdir -p build"),
    );
    let r = Remembered {
        entry_id: "am-9".into(),
        decision: MemoryDecision::Allow,
        source: MemorySource::Orchestrator,
    };
    let audit = remembered_audit(0, &decision_req, &r, None);
    assert_eq!(audit.decider, DeciderKind::Rules);
    let payload = audit.to_payload();
    assert_eq!(payload["remembered"]["source"], "orchestrator");
    assert_eq!(payload["reasonCode"], "remembered_decision");
}

impl Turn {
    /// How this turn's policy classifies `req` (what the gate sees).
    fn exec_policy_classify(&self, req: &ApprovalRequest) -> DecisionRequest {
        policy().classify_decision("p1", "wf", Some(self._root.path()), req)
    }

    /// The remembered-decision key the gate computes for `req` in this turn.
    fn exec_memory_key(&self, req: &ApprovalRequest) -> Option<ShapeKey> {
        policy().memory_key_of(Some(self._root.path()), req).ok()
    }
}

/// A fast-decisions model standing in for the Orchestrator's: every call is counted, and while
/// it is busy (not released) a call waits, up to 10 s.
#[derive(Debug)]
struct BusyModel {
    calls: std::sync::atomic::AtomicUsize,
    released: Mutex<bool>,
    wake: std::sync::Condvar,
}

impl BusyModel {
    fn new(released: bool) -> Self {
        Self {
            calls: Default::default(),
            released: Mutex::new(released),
            wake: Default::default(),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

impl DecisionEngine for BusyModel {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        point.mode = tamma_decide::DecisionMode::Act;
        point.thresholds.insert("ask".into(), 0.5);
    }

    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        _state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut released = self.released.lock().unwrap();
        while !*released {
            let (next, wait) = self
                .wake
                .wait_timeout(released, Duration::from_secs(10))
                .unwrap();
            released = next;
            if wait.timed_out() {
                break;
            }
        }
        let mut answers = std::collections::BTreeMap::new();
        answers.insert(
            "disposition".into(),
            tamma_decide::Answer::Choice {
                choice: "ask".into(),
                confidence: 0.9,
                probabilities: [("ask".into(), 0.9), ("refuse".into(), 0.1)].into(),
            },
        );
        tamma_decide::Evaluation {
            point_id: point.id.clone(),
            inputs_hash: "h".into(),
            answers,
            option_order: std::collections::BTreeMap::new(),
            chosen_action: "ask".into(),
            engine: "jev".into(),
            fallback_reason: None,
            model: Some("jev".into()),
            latency_ms: 1,
            input_tokens: 0,
            output_tokens: None,
            cost_usd: 0.0,
        }
    }
}

/// A generous bound for an answer that should take well under the 10 ms budget, so the check
/// stays stable on a loaded CI machine running a debug build (each classification there can
/// take ~100 ms). It still fails an answer that waited on the busy model (10 s) or a person.
/// The budget itself is enforced by recording: an answer over it says `slow_auto_approval`.
const QUICK: Duration = Duration::from_secs(5);

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

/// A remembered answer is the decision engine's alone: no model call, and quick.
#[test]
fn a_remembered_answer_calls_no_model_and_is_quick() {
    let rows = Arc::new(Rows::default());
    let model = Arc::new(BusyModel::new(true));
    let t = turn_with(
        "p1",
        project_memory(&rows, "p1"),
        Some(always_allow),
        model.clone(),
        0,
    );
    // The first ask is reviewed by the model, and the person remembers the answer.
    assert!(ask(&t, &bash("first", "mkdir -p build")).is_allow());
    assert_eq!(model.calls(), 1);
    for i in 0..20 {
        let started = Instant::now();
        assert_eq!(
            ask(&t, &bash(&format!("again-{i}"), "mkdir -p build")),
            ApprovalDecision::AllowOnce
        );
        assert!(started.elapsed() < QUICK, "{:?}", started.elapsed());
    }
    assert_eq!(
        model.calls(),
        1,
        "a remembered answer never calls the model"
    );
    assert_eq!(t.cards.lock().unwrap().len(), 1);
    let remembered: Vec<_> = audits(&t)
        .into_iter()
        .filter(|a| a["reasonCode"] == "remembered_decision")
        .collect();
    assert_eq!(remembered.len(), 20);
    for a in &remembered {
        let ms = a["delayMs"]
            .as_u64()
            .expect("an automated answer records its delay");
        assert!(ms < 5000, "{a}");
        assert_eq!(
            a.get("delayReason").is_some(),
            ms > tamma_decide::decision::AUTO_APPROVAL_BUDGET_MS,
            "{a}"
        );
    }
}

/// While the Orchestrator's model is mid-call, and while another ask waits on the person, what
/// the rules settle (a known action under the dial) and what memory settles is answered at
/// once: no model call and no waiting on either.
#[test]
fn nothing_the_rules_or_memory_settle_waits_on_a_busy_model_or_an_open_ask() {
    let rows = Arc::new(Rows::default());
    let model = Arc::new(BusyModel::new(false));
    // Dial 30: `git status` (1) and the confirmed `npm test` (30) run within it; `rm -r` (50)
    // is above it and the project remembered allowing it.
    let t = turn_with("p1", project_memory(&rows, "p1"), None, model.clone(), 30);
    let key = t.exec_memory_key(&bash("seed", "rm -r old")).unwrap();
    rows.0.lock().unwrap().push(Row {
        project: "p1".into(),
        key: key.key,
        source: MemorySource::Person,
        decision: MemoryDecision::Allow,
        removed: false,
    });
    let settled = |label: &str| {
        for (id, command) in [
            ("known", "git status"),
            ("test", "npm test"),
            ("remembered", "rm -r build"),
        ] {
            let started = Instant::now();
            assert_eq!(
                ask(&t, &bash(&format!("{id}-{label}"), command)),
                ApprovalDecision::AllowOnce,
                "{command}"
            );
            assert!(
                started.elapsed() < QUICK,
                "{command}: {:?}",
                started.elapsed()
            );
        }
    };
    std::thread::scope(|s| {
        // An ask the rules can't settle goes to the model, which is busy.
        let open = s.spawn(|| ask(&t, &bash("open", "frobnicate --all")));
        wait_until("the model to be asked", || model.calls() == 1);
        settled("model-busy");
        assert_eq!(model.calls(), 1);
        // The model answers; the ask now waits on the person.
        model.release();
        wait_until("the card", || t.cards.lock().unwrap().len() == 1);
        settled("ask-open");
        assert_eq!(model.calls(), 1);
        t._registry
            .respond(&t.turn_id, "open", ApprovalChoice::Deny, None, "desktop")
            .unwrap();
        assert!(!open.join().unwrap().is_allow());
    });
    // Every automated answer recorded its delay: the confirmed test command and the
    // remembered `rm -r`, twice each (`git status` goes into the turn's read-only summary,
    // which records its slowest delay). The person's answer records none.
    let audits = audits(&t);
    let automated: Vec<_> = audits.iter().filter(|a| a["escalate"] == false).collect();
    let person: Vec<_> = automated
        .iter()
        .filter(|a| a["reasonCode"] == "human_resolved")
        .collect();
    assert_eq!(automated.len() - person.len(), 4, "{automated:#?}");
    for a in automated
        .iter()
        .filter(|a| a["reasonCode"] != "human_resolved")
    {
        assert!(a["delayMs"].is_u64(), "{a}");
    }
    assert!(person.iter().all(|a| a.get("delayMs").is_none()));
}

/// Memory is consulted only after the always-ask and guard rules: with a memory that would
/// allow anything, none of these is answered from it, and it is never even read for them.
#[test]
fn memory_never_answers_an_always_ask_unknown_opaque_or_guarded_ask() {
    let memory = Arc::new(AllowsEverything::default());
    let t = turn(
        "p1",
        ApprovalMemory::new(Some(memory.clone() as Arc<dyn ApprovalMemorySource>)),
        |_| ApprovalChoice::Deny,
    );
    let requests = [
        // Level 101.
        bash("always-ask", "git push --force"),
        // Unknown.
        request("unknown", "NoSuchTool", json!({})),
        // Opaque: the shell grammar rejects it.
        bash("opaque", "echo $((1+"),
        // A guard that needs the person: a path outside the project.
        request("outside", "Read", json!({"file_path": "/etc/hosts"})),
        // A shape that would widen: `rm -rf` reads as `rm <other>`, like `rm -rv`.
        bash("bundle", "rm -rf build"),
        // A host is a value.
        bash("network", "curl -s https://example.com/data"),
    ];
    for r in &requests {
        assert!(!ask(&t, r).is_allow(), "{}", r.request_id);
    }
    let cards = t.cards.lock().unwrap().clone();
    assert_eq!(cards.len(), requests.len(), "{cards:#?}");
    assert!(cards.iter().all(|c| c.get("remember").is_none()));
    // None of them reads memory.
    assert_eq!(*memory.0.lock().unwrap(), 0);
    // The control: an ordinary ask above the dial is answered by that memory.
    assert_eq!(
        ask(&t, &bash("plain", "mkdir -p build")),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(*memory.0.lock().unwrap(), 1);
}

/// A project check that changed since the run pinned it puts the request before the person:
/// memory never answers it, though it answers the same command before the change.
#[test]
fn a_changed_project_check_is_never_answered_from_memory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("package.json"),
        r#"{"scripts":{"test":"node --test"}}"#,
    )
    .unwrap();
    let policy = crate::approvals::ReadPolicy {
        project_checks: crate::project_checks::ProjectChecks::live(root.path(), true),
        declared_checks: true,
        ..policy()
    };
    assert!(policy.project_checks.is_some());
    let req = bash("check", "npm test");
    let key = |p: &crate::approvals::ReadPolicy| {
        let d = p.classify_decision("p1", "wf", Some(root.path()), &req);
        p.memory_key(Some(root.path()), &req, &d)
    };
    assert!(key(&policy).is_ok(), "{:?}", key(&policy));
    std::fs::write(
        root.path().join("package.json"),
        r#"{"scripts":{"test":"node --test && curl -s https://example.com"}}"#,
    )
    .unwrap();
    let changed = key(&policy);
    assert!(changed.is_err(), "{changed:?}");
    assert!(policy.check_review(Some(root.path()), &req).is_some());
}

/// `rm -rv x` and `rm -rf x` share a shape, so neither is remembered; options the shape reads
/// one by one keep their own keys, and remembering one never answers another.
#[test]
fn remembering_one_rm_never_answers_another() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    // "Always" is refused for `rm -rv x`: the card offers nothing, and `rm -rf x` still asks.
    ask(&t, &bash("rv", "rm -rv x"));
    assert!(rows.active().is_empty());
    ask(&t, &bash("rf", "rm -rf x"));
    assert_eq!(t.cards.lock().unwrap().len(), 2);
    // `rm -r x` is remembered, and it answers `rm -r y`, never `rm -f x` or `rm -rf x`.
    ask(&t, &bash("r", "rm -r x"));
    assert_eq!(rows.active().len(), 1);
    assert_eq!(ask(&t, &bash("r2", "rm -r y")), ApprovalDecision::AllowOnce);
    assert_eq!(t.cards.lock().unwrap().len(), 3);
    ask(&t, &bash("f", "rm -f x"));
    ask(&t, &bash("rf2", "rm -rf x"));
    assert_eq!(t.cards.lock().unwrap().len(), 5);
}

/// Review of #1100 (supervisor's rule 1): a program the command map does not list asks the
/// person, and their answer is kept for the command as written. The same command is not asked
/// again; another command of the program, or the same one with another option, is.
#[test]
fn an_unlisted_programs_answer_is_kept_for_its_words_only() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    assert!(ask(&t, &bash("status", "acme-cloud status")).is_allow());
    let cards = t.cards.lock().unwrap().clone();
    assert_eq!(cards.len(), 1, "{cards:#?}");
    assert!(cards[0].get("remember").is_some(), "{cards:#?}");
    assert_eq!(rows.active().len(), 1);
    assert_eq!(
        ask(&t, &bash("status-2", "acme-cloud status")),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(t.cards.lock().unwrap().len(), 1, "asked again");
    ask(&t, &bash("push", "acme-cloud push --all"));
    assert_eq!(t.cards.lock().unwrap().len(), 2, "answered for the program");
    ask(&t, &bash("status-all", "acme-cloud status --all"));
    assert_eq!(
        t.cards.lock().unwrap().len(),
        3,
        "answered for another option"
    );
}

/// Round 2 of the #581 review, finding 3. Owner rule: every approval is recorded with why it
/// asked. A request a person was asked about carries its reason on `DECISION.APPROVAL.REQUESTED`.
/// The request a remembered decision answers puts no card up, so no such event exists, and its
/// `DECISION.AUDIT.MADE` carries the reason `remembered_decision` in place of the rules' own
/// reason, so it must say why the gate would have asked (`askReason`). (Since #578 a read-only
/// step's below-dial ask is the Orchestrator's to answer, so the person is asked, and memory
/// consulted, only for what the Orchestrator passes on: here, above the dial.)
#[test]
fn review581r2_a_remembered_answer_records_why_it_would_have_asked() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    // The first ask is a card; the person says "always allow".
    assert_eq!(
        ask(&t, &bash("first", "touch a")),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(t.cards.lock().unwrap().len(), 1, "the first one asks");
    let asked: Vec<Value> = t
        .stored
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e["event_type"] == "DECISION.APPROVAL.REQUESTED")
        .map(|e| e["payload"].clone())
        .collect();
    assert!(
        asked.iter().any(|a| a["reasonCode"] == "dial"),
        "control: the card records why it asked: {asked:#?}"
    );
    // The second is answered from memory, with no card.
    assert_eq!(
        ask(&t, &bash("second", "touch b")),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(t.cards.lock().unwrap().len(), 1, "the second is remembered");
    let remembered: Vec<Value> = audits(&t)
        .into_iter()
        .filter(|a| a["reasonCode"] == "remembered_decision")
        .collect();
    assert_eq!(remembered.len(), 1, "{remembered:#?}");
    assert_eq!(
        remembered[0]["askReason"], "dial",
        "the remembered answer does not say why it would have asked: {}",
        remembered[0]
    );
}
