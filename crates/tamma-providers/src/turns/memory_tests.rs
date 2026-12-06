//! The tool-approval gate answers from decisions remembered for the project
//! ([`tamma_decide::approval_memory`]).
//!
//! Recorded input: the benchmark gridcalc run (`task-gridcalc-sort`, 2026-12-05/06) asked about
//! the same shapes again and again in one project. Its audits recorded the parts
//! `npm test | tail` (`test.run` + `fs.read`) and `git status` (`git.read`); the commands below
//! are those shapes with different values each time.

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
    spec.approval_policy = crate::approvals::ReadPolicy { memory, ..policy() };
    let (_turn, exec) = registry
        .register(
            Arc::new(tamma_decide::RulesEngine),
            &spec,
            None,
            true,
            Duration::from_secs(1),
            None,
            Some(notify),
        )
        .unwrap();
    Turn {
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
        "git status".to_owned(),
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
    assert_eq!(cards[1]["remember"]["shape"], "git status");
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

#[test]
fn a_remembered_refusal_refuses_without_asking() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_refuse);
    let first = ask(&t, &bash("a", "git status"));
    assert!(!first.is_allow());
    assert_eq!(rows.active()[0].decision, MemoryDecision::Deny);
    let again = ask(&t, &bash("b", "git status"));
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
    // ACTION.MISSING, shell.opaque, an unknown tool and a raised part (an npm script with no
    // verified sandbox: `raised_by: no_sandbox`, as the benchmark's `npm run … | tail` was)
    // can't be trusted by their shape.
    let requests = [
        bash("missing", "frobnicate --all"),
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
    assert_eq!(cards.len(), 8, "{cards:#?}");
    assert!(
        cards.iter().all(|c| c.get("remember").is_none()),
        "{cards:#?}"
    );
    assert!(rows.active().is_empty());
    // The person's "always" was refused, so it was answered once instead.
    let answers = t.answers.lock().unwrap().clone();
    assert_eq!(answers.len(), 8);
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
        ask(&t, &bash("plain", "git status")),
        ApprovalDecision::AllowOnce
    );
    assert_eq!(*memory.0.lock().unwrap(), 1);
}

#[test]
fn removing_an_entry_restores_asking() {
    let rows = Arc::new(Rows::default());
    let t = turn("p1", project_memory(&rows, "p1"), always_allow);
    ask(&t, &bash("a", "git status"));
    ask(&t, &bash("b", "git status"));
    assert_eq!(t.cards.lock().unwrap().len(), 1);
    rows.remove_all("p1");
    ask(&t, &bash("c", "git status"));
    assert_eq!(t.cards.lock().unwrap().len(), 2);
}

#[test]
fn without_a_memory_the_card_offers_nothing_and_always_is_refused() {
    let t = turn("p1", ApprovalMemory::default(), always_allow);
    ask(&t, &bash("a", "git status"));
    ask(&t, &bash("b", "git status"));
    // The shape could be remembered, but nothing would keep it: still asks each time.
    assert_eq!(t.cards.lock().unwrap().len(), 2);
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
    // The key the gate computes for `git status` in this project.
    let t = turn("p1", memory.clone(), |_| ApprovalChoice::AllowOnce);
    let req = bash("probe", "git status");
    let key = t.exec_memory_key(&req).expect("rememberable");
    memory.remember(&NewMemory {
        key: &key,
        decision: MemoryDecision::Allow,
        source: MemorySource::Orchestrator,
        decided_by: "orchestrator",
        source_request_id: Some("orc-1"),
    });
    ask(&t, &bash("a", "git status"));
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
        &bash("x", "git status"),
    );
    let r = Remembered {
        entry_id: "am-9".into(),
        decision: MemoryDecision::Allow,
        source: MemorySource::Orchestrator,
    };
    let audit = remembered_audit(0, &decision_req, &r);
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

/// "Let the test command run a local test server" is a question about the run
/// (`net.listen.local`), answered for the rest of that run: no remembered shape answers it, and
/// its card offers nothing to remember.
#[test]
fn a_local_test_server_card_is_never_answered_from_memory() {
    let memory = Arc::new(AllowsEverything::default());
    let t = turn(
        "p1",
        ApprovalMemory::new(Some(memory.clone() as Arc<dyn ApprovalMemorySource>)),
        always_allow,
    );
    let files = crate::sandbox::LocalServerFiles {
        tickets_dir: t._root.path().join("tickets"),
        refused_marker: t._root.path().join("refused"),
    };
    std::fs::create_dir(&files.tickets_dir).unwrap();
    t.exec.sandbox_controller().arm_for_tests(files.clone());
    std::fs::write(&files.refused_marker, b"1").unwrap();

    assert!(ask(&t, &bash("server", "npm test")).is_allow());
    let cards = t.cards.lock().unwrap().clone();
    assert_eq!(cards.len(), 1, "{cards:#?}");
    assert_eq!(cards[0]["local_server"], true);
    assert!(cards[0].get("remember").is_none(), "{:#?}", cards[0]);
    // "Always" was refused for it, and the memory was never read.
    assert!(t.answers.lock().unwrap()[0].is_err());
    assert_eq!(*memory.0.lock().unwrap(), 0);
}
