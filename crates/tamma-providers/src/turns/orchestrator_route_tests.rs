//! An agent's ask goes to the Orchestrator, which answers by rules or passes it to the person.
//!
//! The eleven asks below are the benchmark's: every tool approval at or below the dial that
//! reached the person in v0.1.44 gridcalc-sort (1), v0.1.44 roombook-move (8) and v0.1.46
//! gridcalc-sort (2). Each is the recorded tool call, in the recorded step context: dial 75, a
//! read-only coding step (verify / self_review: `worktree_edits` false), the run's scratch
//! folder as `$TMPDIR`, and a confined sandbox. The store keeps only an input's size, so the
//! commands and file names are the ones each approval card showed.
//!
//! Before this change each one parked a person card with `reasonCode: out_of_scope`.
use super::*;
use std::path::{Path, PathBuf};
use tamma_decide::decision::RouteRule;

/// A run like the benchmark's: a node project checkout and its scratch folder.
struct Run {
    root: tempfile::TempDir,
    scratch: tempfile::TempDir,
    /// The turn launcher's own folder (local test server tickets and the refused-listen marker).
    launchers: tempfile::TempDir,
    stored: Arc<Mutex<Vec<ProviderEvent>>>,
    registry: ActiveTurnRegistry,
    /// The decision engine the turns use: the rules, or one that counts model calls.
    engine: Arc<dyn tamma_decide::DecisionEngine>,
}

/// A decision engine with the fast-decisions point on (as with a saved key and consent): each
/// `evaluate` is a model call, counted. It answers as the rules do.
#[derive(Debug, Default)]
struct CountsModelCalls(std::sync::atomic::AtomicUsize);

impl CountsModelCalls {
    fn calls(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl tamma_decide::DecisionEngine for CountsModelCalls {
    fn configure(&self, point: &mut tamma_decide::DecisionPoint) {
        point.mode = tamma_decide::DecisionMode::Act;
    }

    fn evaluate(
        &self,
        point: &tamma_decide::DecisionPoint,
        state: &tamma_decide::DecisionState,
    ) -> tamma_decide::Evaluation {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tamma_decide::RulesEngine.evaluate(point, state)
    }
}

impl Run {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for dir in ["src", "test", "data"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        std::fs::write(
            root.path().join("package.json"),
            r#"{"name":"fixture","type":"module","scripts":{"test":"node --test","lint":"node scripts/lint.js","calc":"node src/cli.js"}}"#,
        )
        .unwrap();
        std::fs::write(root.path().join("src/cli.js"), "export {}\n").unwrap();
        std::fs::write(root.path().join("test/smoke.test.js"), "export {}\n").unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let stored: Arc<Mutex<Vec<ProviderEvent>>> = Arc::default();
        let cap = stored.clone();
        let registry = ActiveTurnRegistry::new(Arc::new(move |e| cap.lock().unwrap().push(e)));
        Self {
            root,
            scratch,
            launchers: tempfile::tempdir().unwrap(),
            stored,
            registry,
            engine: Arc::new(tamma_decide::RulesEngine),
        }
    }

    /// A run whose turns use `engine`.
    fn with_engine(engine: Arc<dyn tamma_decide::DecisionEngine>) -> Self {
        Self {
            engine,
            ..Self::new()
        }
    }

    fn root_path(&self) -> PathBuf {
        tamma_core::paths::canonicalize(self.root.path()).unwrap()
    }

    fn scratch_path(&self) -> PathBuf {
        tamma_core::paths::canonicalize(self.scratch.path()).unwrap()
    }

    /// A live turn for a coding step: `edits` false for verify and self_review.
    fn step(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        self.step_with(workflow, stage, edits, Vec::new())
    }

    /// The local test server files of `workflow`'s turn.
    fn local_server_files(&self, workflow: &str) -> crate::sandbox::LocalServerFiles {
        crate::sandbox::LocalServerFiles {
            tickets_dir: self.launchers.path().join(format!("{workflow}-tickets")),
            refused_marker: self.launchers.path().join(format!("{workflow}-refused")),
        }
    }

    /// [`Self::step`] with the project's confirmed test commands.
    fn step_with(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
        commands: Vec<Vec<String>>,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("tester".into());
        spec.stage_id = Some(stage.into());
        spec.phase = Some(stage.into());
        spec.cwd = Some(self.root.path().to_path_buf());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            commands,
            ..Default::default()
        };
        let (turn, exec) = self
            .registry
            .register(
                self.engine.clone(),
                &spec,
                Some(&format!("{workflow}:{stage}")),
                true,
                Duration::from_secs(2),
                None,
                None,
            )
            .unwrap();
        // The benchmark's shell ran confined (macOS Seatbelt, verified).
        let files = self.local_server_files(workflow);
        std::fs::create_dir_all(&files.tickets_dir).unwrap();
        turn.sandbox.arm_for_tests(files);
        (turn, exec)
    }

    fn audits(&self) -> Vec<Value> {
        self.stored
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == DECISION_MADE_EVENT)
            .map(|e| e.payload.clone())
            .collect()
    }
}

fn bash(id: &str, command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Bash".into(),
        input: json!({"command": command}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

fn write(id: &str, path: &Path, content: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Write".into(),
        input: json!({"file_path": path, "content": content}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// Whether the turn put a card to a person for `request_id`.
fn carded(turn: &LiveTurn, request_id: &str) -> bool {
    let st = turn.lock();
    st.pending.contains_key(request_id)
        || st
            .events
            .iter()
            .any(|b| b.event["type"] == "approval_requested" && b.event["request_id"] == request_id)
}

/// The recorded asks: (run, request, recorded action id, recorded level).
fn benchmark_asks(scratch: &Path) -> Vec<(&'static str, ApprovalRequest, &'static str, u8)> {
    let s = |name: &str| scratch.join(name);
    vec![
        // v0.1.44 gridcalc-sort, 07:36:33
        (
            "v0.1.44 gridcalc",
            bash("g44-1", r#"npm run calc -- does-not-exist.json; echo "exit=$?""#),
            "shell.run.local",
            40,
        ),
        // v0.1.44 roombook-move, 08:57:43 .. 09:17:56
        (
            "v0.1.44 roombook",
            bash("rb-1", "npm run lint 2>&1 | tail -3"),
            "shell.run.local",
            40,
        ),
        (
            "v0.1.44 roombook",
            write(
                "rb-2",
                &s("verify-move.mjs"),
                "// In-process run of the Roombook HTTP handler without opening a port\n",
            ),
            "fs.write",
            25,
        ),
        (
            "v0.1.44 roombook",
            bash("rb-3", r#"node "$TMPDIR/verify-move.mjs" "$PWD" "$TMPDIR" 2>&1"#),
            "shell.run.local",
            40,
        ),
        (
            "v0.1.44 roombook",
            bash(
                "rb-4",
                r#"node -e "const s=require('net').createServer();s.on('error',e=>console.log('lo',e.code));s.listen(0,'127.0.0.1',()=>{console.log('lo ok');s.close()})"; node -e "const p=process.env.TMPDIR+'/t.sock';const s=require('net').createServer();s.on('error',e=>console.log('unix',e.code));s.listen(p,()=>{console.log('unix ok');s.close()})""#,
            ),
            "shell.run.local",
            40,
        ),
        (
            "v0.1.44 roombook",
            write(
                "rb-5",
                &s("nosocket.mjs"),
                "// Verification shim for a sandbox that forbids listen()\n",
            ),
            "fs.write",
            25,
        ),
        (
            "v0.1.44 roombook",
            write(
                "rb-6",
                &s("run-server.mjs"),
                "// Start src/server.js as a real process (under the no-socket shim)\n",
            ),
            "fs.write",
            25,
        ),
        (
            "v0.1.44 roombook",
            write(
                "rb-7",
                &s("self-overlap.mjs"),
                "// Can a following move put two occurrences of the same series on the same slot?\n",
            ),
            "fs.write",
            25,
        ),
        (
            "v0.1.44 roombook",
            bash(
                "rb-8",
                r#"node "$TMPDIR/self-overlap.mjs" "$PWD" "$TMPDIR" 2>&1; npm run lint 2>&1 | tail -1"#,
            ),
            "shell.run.local",
            40,
        ),
        // v0.1.46 gridcalc-sort, 10:51:45 and 10:52:00
        (
            "v0.1.46 gridcalc",
            bash("g46-1", "node --test test/smoke.test.js 2>&1 | grep -m1 EPERM"),
            "shell.run.local",
            40,
        ),
        (
            "v0.1.46 gridcalc",
            bash(
                "g46-2",
                r#"D="$TMPDIR/gc-verify"; mkdir -p "$D"; printf '%s' '{"cells":{"A1":"=SUM(A2:A4)","A2":"1","A3":"2","A4":"=A2+A3"}}' > "$D/total-above.json"; printf '%s' '{"cells":{"A1":"x"}}' > "$D/ok.json"; npm run -s calc -- "$D/total-above.json"; echo "exit=$?"; npm run -s calc -- "$D/missing.json"; echo "exit=$?""#,
            ),
            "shell.run.local",
            40,
        ),
    ]
}

/// The 7 `shell.run.local` and 4 `fs.write` asks resolve with no person card: the
/// Orchestrator allows each one, and its decision names the guard, the rule and the reason.
#[test]
fn the_eleven_benchmark_asks_are_answered_by_the_orchestrator_with_no_person_card() {
    let run = Run::new();
    let asks = benchmark_asks(&run.scratch_path());
    assert_eq!(asks.len(), 11);
    assert_eq!(asks.iter().filter(|a| a.2 == "shell.run.local").count(), 7);
    assert_eq!(asks.iter().filter(|a| a.2 == "fs.write").count(), 4);
    for (i, (from, req, action_id, level)) in asks.into_iter().enumerate() {
        let (turn, exec) = run.step(&format!("wf-bench-{i}"), "verify", false);
        let before = run.audits().len();
        assert_eq!(
            exec.decide(&req),
            ApprovalDecision::AllowOnce,
            "{from} {}",
            req.request_id
        );
        assert!(
            !carded(&turn, &req.request_id),
            "{from} {}: a person card",
            req.request_id
        );
        let audits = run.audits();
        assert_eq!(audits.len(), before + 1, "{from} {}", req.request_id);
        let a = &audits[before];
        assert_eq!(
            a["decider"], "orchestrator",
            "{from} {}: {a}",
            req.request_id
        );
        assert_eq!(a["actionId"], action_id, "{from} {}: {a}", req.request_id);
        assert_eq!(a["level"], level, "{from} {}: {a}", req.request_id);
        assert_eq!(a["outcome"], "proceed", "{a}");
        assert_eq!(a["escalate"], false, "{a}");
        assert_eq!(a["choice"], "allow_once", "{a}");
        assert_eq!(a["reasonCode"], "orchestrator_allowed", "{a}");
        assert_eq!(a["guard"], "out_of_scope", "{a}");
        assert_eq!(a["routing"]["to"], "orchestrator", "{a}");
        assert_eq!(a["routing"]["rule"], "read_only_step", "{a}");
        let answer = if action_id == "fs.write" {
            "scratch_write"
        } else {
            "local_run"
        };
        assert_eq!(a["routing"]["answer"], answer, "{a}");
        assert_eq!(a["routing"]["askedBy"]["role"], "tester", "{a}");
        assert_eq!(a["routing"]["askedBy"]["stageId"], "verify", "{a}");
        assert!(a["auditId"].as_str().is_some_and(|s| !s.is_empty()), "{a}");
        assert!(a["reason"].as_str().is_some_and(|s| !s.is_empty()), "{a}");
        if action_id == "shell.run.local" {
            assert!(
                a["shape"]["parts"]
                    .as_array()
                    .is_some_and(|p| !p.is_empty()),
                "{a}"
            );
        }
        assert_eq!(turn.lock().status, LiveTurnStatus::Running);
        // The act events say the Orchestrator decided: no person was asked.
        exec.sink.on_event(TurnEvent::ToolCallStarted {
            call_id: req.request_id.clone(),
            name: req.tool_name.clone(),
            input: req.input.clone(),
            tool_set: req.tool_set,
        });
        let started = run
            .stored
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| {
                e.event_type == tamma_core::act_events::TOOL_STARTED
                    && e.payload["toolCallId"] == req.request_id.as_str()
            })
            .map(|e| e.payload.clone())
            .expect("ACT.TOOL.STARTED");
        assert_eq!(started["decision"], "auto", "{started}");
        assert_eq!(started["decidedBy"], "orchestrator", "{started}");
    }
}

/// In the same read-only step, an action above the dial still goes to the person, and its
/// card carries the Orchestrator's routing: the rule, the guard and which agent and step asked.
#[test]
fn above_the_dial_in_the_same_step_still_goes_to_the_person() {
    let run = Run::new();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("notes.txt"), "x").unwrap();
    let (turn, exec) = run.step("wf-above", "verify", false);
    let req = ApprovalRequest {
        request_id: "above".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": outside.path().join("notes.txt")}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    assert!(carded(&turn, "above"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["actionId"], "fs.read.outside", "{a}");
    assert_eq!(a["escalate"], true, "{a}");
    assert_eq!(a["decider"], "rules", "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "above_dial", "{a}");
    assert_eq!(a["guard"], "exceeds_dial", "{a}");
    let card = turn
        .lock()
        .events
        .iter()
        .find(|b| b.event["type"] == "approval_requested")
        .map(|b| b.event.clone())
        .unwrap();
    assert_eq!(card["routing"]["rule"], "above_dial", "{card}");
    assert_eq!(card["routing"]["askedBy"]["role"], "tester", "{card}");
    assert_eq!(card["routing"]["askedBy"]["stageId"], "verify", "{card}");
    assert_eq!(
        card["routing"]["askedBy"]["subThreadId"], "wf-above:verify",
        "{card}"
    );
    let page = run
        .registry
        .events(&turn.turn_id, 0, 100, Duration::ZERO)
        .unwrap();
    assert_eq!(
        page["pending_approvals"][0]["routing"]["rule"], "above_dial",
        "{page}"
    );
}

/// A read-only step's confirmed test command, once the sandbox refused it a listen, asks the
/// person for a local test server (`net.listen.local`, 80): above the dial, so it goes to the
/// person even though the command itself is a local run the Orchestrator would allow.
#[test]
fn a_local_test_server_card_goes_to_the_person_as_above_the_dial() {
    let run = Run::new();
    let (turn, exec) = run.step_with(
        "wf-server",
        "verify",
        false,
        vec![vec!["npm".into(), "test".into()]],
    );
    std::fs::write(run.local_server_files("wf-server").refused_marker, b"1").unwrap();
    let req = bash("server", "npm test");
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    assert!(carded(&turn, "server"));
    let card = turn
        .lock()
        .events
        .iter()
        .find(|b| b.event["type"] == "approval_requested")
        .map(|b| b.event.clone())
        .unwrap();
    assert_eq!(card["local_server"], true, "{card}");
    assert_eq!(card["routing"]["to"], "person", "{card}");
    assert_eq!(card["routing"]["rule"], "above_dial", "{card}");
    assert_eq!(card["routing"]["guard"], "exceeds_dial", "{card}");
}

/// The guard and level an ask carries decide its route, not only the rules' audit: an ask that
/// names an always-ask reason goes to the person at any level (#552 puts a reason code on
/// each ask).
#[test]
fn an_ask_carrying_its_own_reason_code_is_routed_by_it() {
    let run = Run::new();
    let root = run.root_path();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: false,
        scratch_dir: Some(run.scratch_path()),
        sandbox_verified: true,
        ..Default::default()
    };
    let req = bash("lint", "npm run lint 2>&1 | tail -3");
    let (_, rules) = policy.decide_with_audit("p", "r", Some(&root), &req);
    let mut ask = crate::orchestrator_route::Ask::from_rules(
        &policy,
        Some(&root),
        &req,
        &rules,
        AskedBy::default(),
    );
    assert_eq!(
        crate::orchestrator_route::route(&ask).rule,
        RouteRule::ReadOnlyStep
    );
    ask.guard = ReasonCode::AlwaysHuman;
    assert_eq!(
        crate::orchestrator_route::route(&ask).rule,
        RouteRule::AlwaysAsk
    );
    ask.guard = ReasonCode::OutOfScope;
    ask.level = 80;
    assert_eq!(
        crate::orchestrator_route::route(&ask).rule,
        RouteRule::AboveDial
    );
}

/// The agent's question to the person (Claude's AskUserQuestion, `agent.ask.person`, 101) is
/// its own kind, `agent_question`: not always-ask, and not unclear, which is only for asks a
/// model judged. The Orchestrator is to decide whether a person is needed (follow-up); the
/// person answers it until then (tabby 104, its card shortened: 330 of 1805 bytes shown).
#[test]
fn the_agents_question_to_the_person_is_an_agent_question_the_person_answers() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-always", "verify", false);
    let req = ApprovalRequest {
        request_id: "ask-person".into(),
        tool_name: "AskUserQuestion".into(),
        input: json!({"questions": [{
            "header": "Rate",
            "multiSelect": false,
            "options": [{
                "description": "\"1.085\" means 1 EUR = 1.085 USD, so dollars = amount × rate. This is how bank receipts usually show it.",
                "label": "Dollars per 1 unit (Recommended)"
            }]
        }]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    exec.sink.on_event(TurnEvent::ApprovalRequested(req));
    assert!(carded(&turn, "ask-person"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["actionId"], "agent.ask.person", "{a}");
    assert_eq!(a["level"], 101, "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "agent_question", "{a}");
}

/// An always-ask action goes to the person.
#[test]
fn an_always_ask_action_goes_to_the_person() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-always", "verify", false);
    let req = ApprovalRequest {
        request_id: "plan-exit".into(),
        tool_name: "ExitPlanMode".into(),
        input: json!({"plan": "do it"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    exec.sink.on_event(TurnEvent::ApprovalRequested(req));
    assert!(carded(&turn, "plan-exit"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["level"], 101, "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "always_ask", "{a}");
}

/// A read-only step that writes a project file is refused by the Orchestrator with a reason
/// the agent can act on, no card, and the turn goes on.
#[test]
fn a_read_only_step_writing_a_project_file_is_refused_with_an_actionable_reason() {
    let run = Run::new();
    let cases = [
        write(
            "w-project",
            &run.root_path().join("src/cli.js"),
            "changed\n",
        ),
        bash("sh-project", "printf x > src/out.txt; npm run lint"),
    ];
    for (i, req) in cases.into_iter().enumerate() {
        let (turn, exec) = run.step(&format!("wf-refuse-{i}"), "self_review", false);
        let ApprovalDecision::Deny { reason } = exec.decide(&req) else {
            panic!("{} was not refused", req.request_id);
        };
        assert!(reason.contains("read-only"), "{reason}");
        assert!(reason.contains("$TMPDIR"), "{reason}");
        assert!(!carded(&turn, &req.request_id), "{}", req.request_id);
        assert_eq!(turn.lock().status, LiveTurnStatus::Running);
        let a = run.audits().pop().unwrap();
        assert_eq!(a["decider"], "orchestrator", "{a}");
        assert_eq!(a["outcome"], "refuse", "{a}");
        assert_eq!(a["choice"], "deny", "{a}");
        assert_eq!(a["reasonCode"], "orchestrator_refused", "{a}");
        assert_eq!(a["routing"]["answer"], "project_write", "{a}");
        assert_eq!(a["guard"], "out_of_scope", "{a}");
    }
}

/// A step that may edit never needs the Orchestrator for the same writes: the rules run them.
#[test]
fn a_step_that_may_edit_runs_the_same_writes_without_routing() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-edit", "green", true);
    let req = write("w-edit", &run.root_path().join("src/cli.js"), "changed\n");
    assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce);
    assert!(!carded(&turn, "w-edit"));
    assert!(run.audits().iter().all(|a| a.get("routing").is_none()));
}

/// A guard other than the read-only step below the dial (here a changed project check would
/// be one; a cwd outside the run is the simplest) goes to the person.
#[test]
fn another_guard_below_the_dial_is_unclear_and_goes_to_the_person_for_now() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-guard", "verify", false);
    let outside = tempfile::tempdir().unwrap();
    let req = ApprovalRequest {
        request_id: "cwd-out".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "ls", "cwd": outside.path()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    exec.sink.on_event(TurnEvent::ApprovalRequested(req));
    assert!(carded(&turn, "cwd-out"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["to"], "person", "{a}");
    // Not clear to the rules: the Orchestrator's model will judge it (follow-up). Until then
    // the person answers, and the audit says the ask was unclear, not that it needs a person.
    assert_eq!(a["routing"]["rule"], "unclear", "{a}");
    assert_eq!(a["guard"], "out_of_scope", "{a}");
}

/// A below-dial ask the read-only step is not the only guard on (an ambiguous backslash keeps
/// it out of scope for a step that may edit, too) goes to the person, even when it writes only
/// into the temp folder.
#[test]
fn a_below_dial_ask_with_another_guard_besides_read_only_is_unclear() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-two-guards", "verify", false);
    let req = bash("two-guards", r"mkdir -p $TMPDIR/a\b");
    exec.sink.on_event(TurnEvent::ApprovalRequested(req));
    assert!(carded(&turn, "two-guards"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["guard"], "out_of_scope", "{a}");
    assert!(a["level"].as_u64().is_some_and(|l| l <= 75), "{a}");
    assert_eq!(a["routing"]["rule"], "unclear", "{a}");
}

/// Without the Orchestrator, the rules alone sent each recorded ask to the person as the
/// benchmark recorded it: the same action, level and guard.
#[test]
fn the_rules_alone_escalate_each_recorded_ask_as_the_benchmark_recorded_it() {
    let run = Run::new();
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: false,
        scratch_dir: Some(run.scratch.path().to_path_buf()),
        sandbox_verified: true,
        ..Default::default()
    };
    for (from, req, action_id, level) in benchmark_asks(&run.scratch_path()) {
        let (decision, audit) = policy.decide_with_audit("p", "r", Some(run.root.path()), &req);
        assert!(decision.escalate, "{from} {}", req.request_id);
        assert_eq!(audit.action_id, action_id, "{from} {}", req.request_id);
        assert_eq!(audit.level, level, "{from} {}", req.request_id);
        assert_eq!(
            audit.reason.code(),
            ReasonCode::OutOfScope,
            "{from} {}",
            req.request_id
        );
    }
}

/// The Orchestrator's allow is checked again when the tool call is dispatched, as the rules'
/// own allow is: a scratch file swapped for a link out of the run after the answer is not
/// written through. (Sonnet review of 263d967b.)
#[cfg(unix)]
#[test]
fn an_orchestrator_allow_is_rechecked_when_the_call_is_dispatched() {
    let run = Run::new();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, "keep\n").unwrap();
    let (turn, exec) = run.step("wf-recheck", "verify", false);
    let target = run.scratch_path().join("t.txt");
    let req = write("recheck", &target, "x\n");
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let first = run.audits().pop().unwrap();
    assert_eq!(first["routing"]["answer"], "scratch_write", "{first}");
    std::os::unix::fs::symlink(&victim, &target).unwrap();
    let decision = exec.decide(&req);
    assert_ne!(decision, ApprovalDecision::AllowOnce);
    assert!(carded(&turn, "recheck"));
    let again = run.audits().pop().unwrap();
    assert_ne!(again["routing"]["answer"], "scratch_write", "{again}");
    assert_eq!(turn.lock().status, LiveTurnStatus::Running);
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n");
}

/// Claude's `NotebookEdit` of a notebook in the temp folder is a temp folder write the
/// Orchestrator allows; it names its file `notebook_path`. (Sonnet review of 263d967b.)
#[test]
fn a_scratch_notebook_edit_is_allowed_as_a_temp_folder_write() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-notebook", "verify", false);
    let req = ApprovalRequest {
        request_id: "notebook".into(),
        tool_name: "NotebookEdit".into(),
        input: json!({
            "notebook_path": run.scratch_path().join("check.ipynb"),
            "new_source": "x = 1",
            "cell_id": "a",
        }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce);
    assert!(!carded(&turn, "notebook"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["answer"], "scratch_write", "{a}");
}

/// A local run can still write a project file the line does not name: `node -e` writing
/// `src/cli.js` is a local run the Orchestrator allows. The sandbox lets it write inside the
/// run's worktree until it mounts the run folder read-only; the work run records the change
/// (`tamma_workflows::read_only_watch`).
#[test]
fn an_inline_node_script_in_a_read_only_step_is_a_local_run_the_orchestrator_allows() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-node-e", "verify", false);
    let req = bash(
        "node-e",
        r#"node -e "require('fs').writeFileSync('src/cli.js','')""#,
    );
    assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce);
    assert!(!carded(&turn, "node-e"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["answer"], "local_run", "{a}");
    assert_eq!(a["decider"], "orchestrator", "{a}");
}

/// Under automation the accepted delay for an approval is 100 ms (owner, 2026-12-06). The
/// Orchestrator's own answers are made by the rules, synchronously: no model is asked on that
/// path, even with the fast-decisions point on. The model-call count is the gate; the time
/// bound is generous so it holds on a loaded CI machine.
#[test]
fn the_orchestrators_own_answers_ask_no_model_and_return_at_once() {
    let counter = Arc::new(CountsModelCalls::default());
    let run = Run::with_engine(counter.clone());
    let (turn, exec) = run.step("wf-auto", "verify", false);
    let cases = [
        (
            write("auto-scratch", &run.scratch_path().join("check.mjs"), "x\n"),
            "scratch_write",
        ),
        (
            bash("auto-local", "npm run lint 2>&1 | tail -3"),
            "local_run",
        ),
    ];
    for (req, answer) in cases {
        let started = Instant::now();
        assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce, "{answer}");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(1), "{answer} took {took:?}");
        let a = run.audits().pop().unwrap();
        assert_eq!(a["routing"]["answer"], answer, "{a}");
        assert!(a["delayMs"].as_u64().is_some_and(|ms| ms < 1000), "{a}");
    }
    assert!(!carded(&turn, "auto-scratch") && !carded(&turn, "auto-local"));
    assert_eq!(
        counter.calls(),
        0,
        "a model was asked on the automated path"
    );
    // A known action under the dial that the rules allow outright runs at once too.
    let edits = Run::with_engine(counter.clone());
    let (_turn, exec) = edits.step("wf-auto-edit", "green", true);
    let started = Instant::now();
    assert_eq!(
        exec.decide(&write("edit", &edits.root_path().join("src/cli.js"), "y\n")),
        ApprovalDecision::AllowOnce
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    let a = edits.audits().pop().unwrap();
    assert_eq!(a["decider"], "rules", "{a}");
    assert!(a["delayMs"].as_u64().is_some_and(|ms| ms < 1000), "{a}");
    // The card path's two calls: the ask is published, then dispatched. The dispatch call
    // runs the recheck, which stays within the bound.
    let req = bash("auto-recheck", "npm run lint 2>&1 | tail -3");
    exec_dispatch_after_publish(&run, "wf-auto-recheck", &req);
    assert_eq!(
        counter.calls(),
        0,
        "a model was asked on the automated path"
    );
    // The same engine is asked about an ask the rules do not allow (above the dial): the
    // count above is zero because the path asks none, not because the engine is unused.
    let outside = tempfile::tempdir().unwrap();
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(ApprovalRequest {
            request_id: "above".into(),
            tool_name: "Read".into(),
            input: json!({"file_path": outside.path().join("n.txt")}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(crate::tool_actions::ToolSet::Claude),
        }));
    assert!(counter.calls() > 0);
}

/// Publishes `req` in a new read-only step of `run`, then dispatches it: the second call
/// rechecks the Orchestrator's allow. Both are answered within the bound, no card.
fn exec_dispatch_after_publish(run: &Run, workflow: &str, req: &ApprovalRequest) {
    let (turn, exec) = run.step(workflow, "verify", false);
    let started = Instant::now();
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    assert_eq!(exec.decide(req), ApprovalDecision::AllowOnce);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(!carded(&turn, &req.request_id));
}

/// A known action under the dial is answered at once, with no model asked, while another ask
/// is open and unanswered (owner, 2026-12-06: under the threshold it is never delayed).
#[test]
fn an_under_dial_action_is_not_delayed_by_another_open_ask() {
    let counter = Arc::new(CountsModelCalls::default());
    let run = Run::with_engine(counter.clone());
    let outside = tempfile::tempdir().unwrap();
    let above = |id: &str| ApprovalRequest {
        request_id: id.into(),
        tool_name: "Read".into(),
        input: json!({"file_path": outside.path().join("notes.txt")}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    // A read-only step (the Orchestrator answers) and a step that may edit (the rules run it).
    let read_only = run.step("wf-open-ro", "verify", false);
    let editing = run.step("wf-open-edit", "green", true);
    let cases = [
        (read_only, bash("ro-lint", "npm run lint 2>&1 | tail -3")),
        (
            editing,
            write("edit-cli", &run.root_path().join("src/cli.js"), "y\n"),
        ),
    ];
    for (i, ((turn, exec), req)) in cases.into_iter().enumerate() {
        let open = format!("open-{i}");
        exec.sink
            .on_event(TurnEvent::ApprovalRequested(above(&open)));
        assert!(turn.lock().pending.contains_key(&open), "no open ask");
        let before = counter.calls();
        let started = Instant::now();
        assert_eq!(
            exec.decide(&req),
            ApprovalDecision::AllowOnce,
            "{}",
            req.request_id
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            counter.calls(),
            before,
            "a model was asked for {}",
            req.request_id
        );
        assert!(
            turn.lock().pending.contains_key(&open),
            "the open ask was answered first"
        );
        let a = run.audits().pop().unwrap();
        assert!(a["delayMs"].as_u64().is_some(), "{a}");
    }
}

/// An Orchestrator answer never waits behind another turn: the Orchestrator's own turn is busy
/// (parked on a person's answer) while a read-only step's ask, and a known action a step that
/// may edit runs, are answered at once with no model asked.
#[test]
fn an_orchestrator_answer_does_not_wait_on_a_busy_orchestrator_turn() {
    let counter = Arc::new(CountsModelCalls::default());
    let run = Run::with_engine(counter.clone());
    let (orc, orc_exec) = run.step("orc:proj", "orchestrator", true);
    let outside = tempfile::tempdir().unwrap();
    let busy = ApprovalRequest {
        request_id: "orc-busy".into(),
        tool_name: "Read".into(),
        input: json!({"file_path": outside.path().join("notes.txt")}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    let parked = std::thread::spawn(move || orc_exec.decide(&busy));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !orc.lock().pending.contains_key("orc-busy") {
        assert!(
            Instant::now() < deadline,
            "the Orchestrator turn never parked"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let before = counter.calls();
    let (_turn, exec) = run.step("wf-busy", "verify", false);
    let started = Instant::now();
    let req = bash("while-busy", "npm run lint 2>&1 | tail -3");
    assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    let (_turn, exec) = run.step("wf-busy-edit", "green", true);
    let started = Instant::now();
    let req = write(
        "while-busy-edit",
        &run.root_path().join("src/cli.js"),
        "y\n",
    );
    assert_eq!(exec.decide(&req), ApprovalDecision::AllowOnce);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        counter.calls(),
        before,
        "a model was asked while the Orchestrator was busy"
    );
    assert!(
        orc.lock().pending.contains_key("orc-busy"),
        "the busy turn moved on first"
    );
    // The parked ask ends at its own timeout, untouched by the answer above.
    assert_ne!(parked.join().unwrap(), ApprovalDecision::AllowOnce);
}

/// REVIEW (#578 r2): roombook 888's shape (dropped from this PR because #579 "answers it"),
/// built as the removed replay built it, now on this head with #579 merged: a verify step's
/// checks that save the test output to the temp folder. Nobody should be asked.
#[test]
fn roombook_888_shape_is_answered_without_a_person() {
    let run = Run::new();
    // The project's confirmed checks (the benchmark's run had them), as #579's relaxation needs.
    let confirmed = vec![
        vec!["npm".to_owned(), "run".to_owned(), "test".to_owned()],
        vec!["npm".to_owned(), "run".to_owned(), "lint".to_owned()],
    ];
    let (turn, exec) = run.step_with("wf-rb888", "verify", false, confirmed);
    let root = run.root_path();
    let command = format!(
        "cd '{}' && grep -E \"^ℹ (tests|pass|fail)|^✖\" .run-output/cod-01a24b18-396d-770c-8551-97907fa4550f-refactor-s7-test-output.txt | head; ls -l .run-output/*s7*; git diff --stat; npm run lint 2>&1 | tail -1; npm run test > \"$TMPDIR/v.txt\" 2>&1; echo exit=$?",
        root.display()
    );
    let decision = exec.decide(&bash("rb-888", &command));
    let a = run.audits().pop().unwrap();
    assert!(!carded(&turn, "rb-888"), "a person card: {a}");
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
}

// ---- Review round 3 of #578 -------------------------------------------------------------------

fn ask_person_request() -> ApprovalRequest {
    ApprovalRequest {
        request_id: "ask-person".into(),
        tool_name: "AskUserQuestion".into(),
        input: json!({"questions": [{
            "header": "Rate", "multiSelect": false,
            "options": [{"description": "dollars per unit", "label": "Dollars"}]
        }]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// F11. The supervisor's ruling records the routing kind on each decision, and #587 (stacked on
/// this branch) writes it as `routing.kind` (`always_ask`, `unclear`, `unseeable_value`). This
/// PR records the agent's question as `routing.rule = agent_question` and has no `kind` field,
/// so a reader of `routing.kind` never sees `agent_question`. (#587 at da912987 still maps the
/// question to `rule: unclear` with no kind: the two PRs disagree on the field and the value.)
#[test]
fn f11_the_agents_question_is_recorded_with_routing_kind_agent_question() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-ask-kind", "verify", false);
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(ask_person_request()));
    assert!(carded(&turn, "ask-person"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["kind"], "agent_question", "{a}");
}

/// F12. The person's answer to the agent's question is its own `DECISION.AUDIT.MADE` record
/// (`decider: user`). It carries no routing at all, so the record that says what the person
/// answered does not say it was the agent's question or who was asked.
#[test]
fn f12_the_persons_answer_to_an_agent_question_carries_its_routing() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-ask-answer", "verify", false);
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(ask_person_request()));
    assert!(carded(&turn, "ask-person"));
    run.registry
        .respond(&turn.turn_id, "ask-person", ApprovalChoice::AllowOnce, None)
        .unwrap();
    let answers: Vec<Value> = run
        .audits()
        .into_iter()
        .filter(|a| a["decider"] == "user")
        .collect();
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(
        answers[0]["routing"]["rule"], "agent_question",
        "{}",
        answers[0]
    );
}

// ---- Review round 5 of #578 -------------------------------------------------------------------

/// R5-3. An ask below the dial that a guard other than the read-only step stopped is recorded
/// with the rule `guard_needs_person` (the shepherd's call) and with no `routing.kind`: on
/// #578 the kinds are `always_ask` and `agent_question` only.
#[test]
fn r5_3_a_guard_ask_is_recorded_as_guard_needs_person_with_no_kind() {
    let run = Run::new();
    let (turn, exec) = run.step("wf-r5-guard", "verify", false);
    let outside = tempfile::tempdir().unwrap();
    let req = ApprovalRequest {
        request_id: "cwd-out".into(),
        tool_name: "Bash".into(),
        input: json!({"command": "ls", "cwd": outside.path()}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    };
    exec.sink.on_event(TurnEvent::ApprovalRequested(req));
    assert!(carded(&turn, "cwd-out"));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "guard_needs_person", "{a}");
    assert!(a["routing"].get("kind").is_none(), "{a}");
}

/// R5-4. The Orchestrator's own refusal of a read-only step's project write is a rule, not a
/// kind: its record has `routing.rule` and no `routing.kind`.
#[test]
fn r5_4_a_read_only_step_refusal_carries_its_rule_and_no_kind() {
    let run = Run::new();
    let (_turn, exec) = run.step("wf-r5-readonly", "self_review", false);
    let req = write(
        "w-project",
        &run.root_path().join("src/cli.js"),
        "changed\n",
    );
    assert!(matches!(exec.decide(&req), ApprovalDecision::Deny { .. }));
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["rule"], "read_only_step", "{a}");
    assert!(a["routing"].get("kind").is_none(), "{a}");
}
