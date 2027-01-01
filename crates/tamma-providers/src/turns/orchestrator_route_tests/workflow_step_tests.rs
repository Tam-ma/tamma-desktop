//! No agent's tool approval reaches a person from a workflow step (owner's rule, v0.1.61).
//!
//! Every ask a workflow step's agent makes that the Orchestrator does not allow, whatever would
//! have sent it to the person (above the dial, always-ask, a guard that names the person, the
//! agent's own question, an ask the rules could not read, or one the Orchestrator's model
//! escalated, could not read, was not there for or did not answer in time), the Orchestrator
//! refuses, with what the agent may do instead: nothing is parked for a person, no
//! `DECISION.APPROVAL.REQUESTED` is recorded, and no card is shown. The same asks from a turn
//! that is not a workflow step (the main chat) still go to the person.
use super::judged_tests::FakeJudge;
use super::*;
use tamma_decide::decision::STEP_HELD_REFUSAL;

const UNKNOWN_PROGRAM: &str = "frobnicate --all";
const ALLOW: &str =
    r#"{"parts":[{"part":1,"actions":[{"action":"fs.read","paths":["src/cli.js"]}]}]}"#;
const ESCALATING: &str =
    r#"{"parts":[{"part":1,"actions":[{"action":"fs.read","paths":["/etc/hosts"]}]}]}"#;
const OTHER_COMMIT: &str = "git show 0123456789abcdef0123456789abcdef01234567:SPEC.md";

impl Run {
    /// A live turn a workflow starts for `stage` ([`crate::approvals::ReadPolicy::workflow_step`]),
    /// its sandbox verified, at dial 75.
    pub(super) fn workflow_step(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
        workflow_step: bool,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("implementer".into());
        spec.stage_id = Some(stage.into());
        spec.phase = Some(stage.into());
        spec.cwd = Some(self.root.path().to_path_buf());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            workflow_step,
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
        turn.sandbox.arm_for_tests();
        (turn, exec)
    }

    /// How many `DECISION.APPROVAL.REQUESTED` events the run recorded.
    pub(super) fn approvals_requested(&self) -> usize {
        self.stored
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == tamma_core::act_events::APPROVAL_REQUESTED)
            .count()
    }
}

/// An ask path: what it is, the request, the step, whether the step edits, the judge's reply
/// (`None`: no judge attached), and the routing kind or rule it records.
struct AskPath {
    what: &'static str,
    req: ApprovalRequest,
    stage: &'static str,
    edits: bool,
    judge: Option<&'static str>,
    want: &'static str,
}

fn question() -> ApprovalRequest {
    ApprovalRequest {
        request_id: "q".into(),
        tool_name: "AskUserQuestion".into(),
        input: json!({"questions": [{"question": "Which?", "options": []}]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

fn read(id: &str, path: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Read".into(),
        input: json!({"file_path": path}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// Every path by which an ask went to the person before v0.1.61.
fn to_the_person() -> Vec<AskPath> {
    let implement = |what, req, judge, want| AskPath {
        what,
        req,
        stage: "implement",
        edits: true,
        judge,
        want,
    };
    vec![
        implement(
            "above the dial",
            read("above", "/etc/hosts"),
            Some(ALLOW),
            "above_dial",
        ),
        implement(
            "a force push",
            bash("push", "git push --force origin main"),
            Some(ALLOW),
            "always_ask",
        ),
        implement(
            "a secret",
            bash("secret", "cat ~/.ssh/id_rsa"),
            Some(ALLOW),
            "always_ask",
        ),
        implement(
            "always-ask",
            bash("settings", "echo {} > .claude/settings.json"),
            Some(ALLOW),
            "always_ask",
        ),
        implement(
            "a change of user",
            bash("sudo", "sudo ls src"),
            Some(ALLOW),
            "guard_needs_person",
        ),
        implement(
            "the agent's question",
            question(),
            Some(ALLOW),
            "agent_question",
        ),
        implement(
            "an action the rules do not know",
            bash("case", "case x in x) ssh host ls;; esac"),
            Some(ALLOW),
            "always_ask",
        ),
        implement(
            "a value no one can see",
            bash("unseen", "bash -c \"$X\""),
            Some(ALLOW),
            "unseeable_value",
        ),
        implement(
            "judged, escalated",
            bash("frob-esc", UNKNOWN_PROGRAM),
            Some(ESCALATING),
            "unclear",
        ),
        implement(
            "judged, unreadable",
            bash("frob-bad", UNKNOWN_PROGRAM),
            Some("no"),
            "unclear",
        ),
        implement(
            "no judge attached",
            bash("frob-none", UNKNOWN_PROGRAM),
            None,
            "always_ask",
        ),
        implement(
            "a soft guard the judge passed on",
            bash("soft", OTHER_COMMIT),
            Some(ALLOW),
            "guard_needs_person",
        ),
        AskPath {
            what: "a read-only step's other guard",
            req: bash("two-guards", r"mkdir -p $TMPDIR/a\b"),
            stage: "verify",
            edits: false,
            judge: Some(ALLOW),
            want: "guard_needs_person",
        },
    ]
}

/// Asks `p` on a fresh turn; a card that reaches the person is denied at once.
fn ask(
    run: &Run,
    i: usize,
    p: &AskPath,
    workflow_step: bool,
) -> (Arc<LiveTurn>, ApprovalDecision, bool, Value) {
    if let Some(reply) = p.judge {
        run.judged_by(FakeJudge::new(reply), Duration::from_secs(60));
    }
    let (turn, exec) = run.workflow_step(&format!("wf-step-{i}"), p.stage, p.edits, workflow_step);
    let before = run.audits().len();
    let mut asked_person = false;
    let decision = std::thread::scope(|s| {
        let asked = s.spawn(|| exec.decide(&p.req));
        while !asked.is_finished() {
            if carded(&turn, &p.req.request_id) {
                asked_person = true;
                let _ = run.registry.respond(
                    &turn.turn_id,
                    &p.req.request_id,
                    ApprovalChoice::Deny,
                    Some("the person said no"),
                    "desktop",
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        asked.join().unwrap()
    });
    asked_person |= carded(&turn, &p.req.request_id);
    let audit = run.audits().get(before).cloned().unwrap_or_default();
    (turn, decision, asked_person, audit)
}

#[test]
fn no_ask_from_a_workflow_step_reaches_the_person() {
    let mut wrong = Vec::new();
    for (i, p) in to_the_person().iter().enumerate() {
        let run = Run::new();
        let (turn, decision, asked_person, a) = ask(&run, i, p, true);
        let refusal = match &decision {
            ApprovalDecision::Deny { reason } => reason.clone(),
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
                String::new()
            }
        };
        let kind = a["routing"]["kind"].as_str();
        let rule = a["routing"]["rule"].as_str().unwrap_or_default();
        let held = !asked_person
            && turn.lock().pending.is_empty()
            && !turn
                .lock()
                .events
                .iter()
                .any(|b| b.event["type"] == "approval_requested")
            && run.approvals_requested() == 0
            && refusal == STEP_HELD_REFUSAL
            && a["decider"] == "orchestrator"
            && a["routing"]["to"] == "orchestrator"
            && a["routing"]["answer"] == "step_held"
            && a["reasonCode"] == "orchestrator_refused"
            // Why it was held stays on the record.
            && (kind == Some(p.want) || (kind.is_none() && rule == p.want));
        if !held {
            wrong.push(format!(
                "{}: carded={asked_person} decision={decision:?} audit={a}",
                p.what
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The refusal tells the agent what to do instead: stay within the step's scope, or report
/// the blocker back to the Orchestrator, which decides whether to ask the person.
#[test]
fn the_refusal_says_what_to_do_instead() {
    for needed in [
        "stays within this step's scope",
        "report the blocker back to the Orchestrator",
        "decides whether to ask the person in the main chat",
    ] {
        assert!(STEP_HELD_REFUSAL.contains(needed), "{needed}");
    }
}

/// The same asks from a turn that is not a workflow step (the main chat's own agent) still go
/// to the person: the card mechanics are unchanged there.
#[test]
fn outside_a_workflow_step_the_same_asks_still_reach_the_person() {
    let mut wrong = Vec::new();
    for (i, p) in to_the_person().iter().enumerate() {
        let run = Run::new();
        let (_, decision, asked_person, a) = ask(&run, i, p, false);
        if !asked_person || decision.is_allow() || run.approvals_requested() != 1 {
            wrong.push(format!("{}: carded={asked_person} audit={a}", p.what));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A judge that does not answer in time: held for the Orchestrator, not put to the person.
#[test]
fn a_judge_that_times_out_holds_the_ask_for_the_orchestrator() {
    let run = Run::new();
    let (judge, release) = FakeJudge::held(ALLOW);
    run.judged_by(judge, Duration::from_millis(50));
    let (turn, exec) = run.workflow_step("wf-late", "implement", true, true);
    let decision = exec.decide(&bash("late", UNKNOWN_PROGRAM));
    drop(release);
    assert_eq!(decision, ApprovalDecision::deny(STEP_HELD_REFUSAL));
    assert!(turn.lock().pending.is_empty());
    assert_eq!(run.approvals_requested(), 0);
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["answer"], "step_held", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "timed_out", "{a}");
}

/// Structural: whatever reaches the card site of a workflow step's turn, nothing is parked,
/// recorded as requested or shown. A turn with no time to wait (no `timeout`) refuses at once;
/// outside a workflow step that refusal is still announced, in a workflow step it is not.
#[test]
fn a_workflow_step_turn_never_announces_a_card() {
    for workflow_step in [true, false] {
        let run = Run::new();
        let (turn, _) = run.workflow_step("wf-none", "implement", true, workflow_step);
        let req = bash("nowait", "sudo ls src");
        assert_eq!(turn.approval(&req, None, false), Disposition::Refuse);
        let st = turn.lock();
        let announced = st
            .events
            .iter()
            .any(|b| b.event["type"] == "approval_requested");
        assert!(st.pending.is_empty());
        assert_eq!(announced, !workflow_step, "workflow_step={workflow_step}");
        drop(st);
        assert_eq!(run.approvals_requested(), 0);
    }
}

/// A workflow step's allowed asks still run: the Orchestrator's own allows are unchanged.
#[test]
fn what_a_workflow_step_may_do_still_runs() {
    let run = Run::new();
    let (turn, exec) = run.workflow_step("wf-ok", "implement", true, true);
    for (id, command) in [
        ("lint", "npm run lint 2>&1 | tail -3"),
        ("cli", "node src/cli.js; echo \"exit=$?\""),
    ] {
        assert_eq!(exec.decide(&bash(id, command)), ApprovalDecision::AllowOnce);
        assert!(!carded(&turn, id));
    }
    assert_eq!(run.approvals_requested(), 0);
}

/// Tabby i13t: the coding step's `npm install wrangler` (deps.add, 85, above the dial 75) was
/// refused by rule in 59 ms, with no model asked. The Orchestrator now decides it with its
/// model: a refusal carries the model's guidance to the agent; an escalation holds the step
/// (it reports the blocker, the Orchestrator asks the person in the main chat). Either way no
/// card is shown and the model was asked once.
#[test]
fn a_held_step_ask_is_decided_by_the_orchestrators_model() {
    const GUIDANCE: &str =
        "Use the wrangler already in node_modules/.bin; do not install packages.";
    for (reply, answer, outcome) in [
        (
            format!(r#"{{"decision":"deny","guidance":"{GUIDANCE}"}}"#),
            "guard_triaged",
            "denied",
        ),
        (
            r#"{"decision":"escalate","reason":"The request needs wrangler to run deploy:local."}"#
                .to_owned(),
            "step_held",
            "escalated",
        ),
    ] {
        let run = Run::new();
        let judge = FakeJudge::new(&reply);
        run.judged_by(judge.clone(), Duration::from_secs(5));
        let (turn, exec) = run.workflow_step("wf-deps", "implement", true, true);
        let install = bash(
            "install",
            "npm install --no-save --no-package-lock --ignore-scripts wrangler",
        );
        let ApprovalDecision::Deny { reason } = exec.decide(&install) else {
            panic!("{answer}: the install ran");
        };
        assert_eq!(judge.calls(), 1, "{answer}");
        assert!(turn.lock().pending.is_empty(), "{answer}");
        assert_eq!(run.approvals_requested(), 0, "{answer}");
        let a = run.audits().pop().unwrap();
        assert_eq!(a["decider"], "orchestrator", "{a}");
        assert_eq!(a["routing"]["answer"], answer, "{a}");
        assert_eq!(a["routing"]["judge"]["outcome"], outcome, "{a}");
        if answer == "guard_triaged" {
            assert!(reason.contains(GUIDANCE), "{reason}");
        } else {
            assert_eq!(reason, STEP_HELD_REFUSAL);
        }
    }
}

/// A counting in-memory `ApprovalMemorySource` used to verify both person-remembered precedence
/// and that automatic workflow-step approvals never touch the memory store on the hot path.
#[derive(Debug)]
struct CountingMemory {
    rows: Mutex<
        Vec<(
            String,
            tamma_decide::approval_memory::MemorySource,
            tamma_decide::approval_memory::MemoryDecision,
        )>,
    >,
    lookups: std::sync::atomic::AtomicUsize,
}

impl CountingMemory {
    fn new(
        rows: Vec<(
            String,
            tamma_decide::approval_memory::MemorySource,
            tamma_decide::approval_memory::MemoryDecision,
        )>,
    ) -> Self {
        Self {
            rows: Mutex::new(rows),
            lookups: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn lookups(&self) -> usize {
        self.lookups.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl tamma_decide::approval_memory::ApprovalMemorySource for CountingMemory {
    fn lookup(
        &self,
        key: &str,
        sources: &[tamma_decide::approval_memory::MemorySource],
    ) -> Option<tamma_decide::approval_memory::Remembered> {
        self.lookups
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let rows = self.rows.lock().unwrap();
        let (k, source, decision) = rows
            .iter()
            .find(|(k, s, _)| k == key && sources.contains(s))?
            .clone();
        Some(tamma_decide::approval_memory::Remembered {
            entry_id: format!("mem-{k}"),
            source,
            decision,
        })
    }

    fn remember(&self, _: &tamma_decide::approval_memory::NewMemory) -> Option<String> {
        None
    }
}

impl Run {
    fn workflow_step_with_memory(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
        dial: u8,
        memory: tamma_decide::approval_memory::ApprovalMemory,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("implementer".into());
        spec.stage_id = Some(stage.into());
        spec.phase = Some(stage.into());
        spec.cwd = Some(self.root.path().to_path_buf());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial,
            worktree_edits: edits,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            workflow_step: true,
            memory,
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
        turn.sandbox.arm_for_tests();
        (turn, exec)
    }
}

/// The person's remembered answer ("Always allow" or "Always deny") takes precedence over
/// triaging a held workflow-step ask: the Orchestrator's model is not called (`calls() == 0`)
/// and the person's remembered decision stands.
#[test]
fn person_remembered_answer_skips_model_and_wins_on_held_step_ask() {
    use tamma_decide::approval_memory::{ApprovalMemory, MemoryDecision, MemorySource};
    let req = bash("mkdir-mem", "mkdir -p build");
    for (mem_decision, expect_allow) in
        [(MemoryDecision::Allow, true), (MemoryDecision::Deny, false)]
    {
        let run = Run::new();
        let policy = crate::approvals::ReadPolicy {
            dial: 20,
            worktree_edits: true,
            sandbox_verified: true,
            scratch_dir: Some(run.scratch.path().to_path_buf()),
            workflow_step: true,
            ..Default::default()
        };
        let classified = policy.classify("proj", "wf-mem", Some(run.root.path()), &req);
        let key = policy
            .memory_key(Some(run.root.path()), &req, &classified.request)
            .expect("rememberable mkdir key");
        let store = Arc::new(CountingMemory::new(vec![(
            key.key.clone(),
            MemorySource::Person,
            mem_decision,
        )]));
        let judge = FakeJudge::new(r#"{"decision":"deny","guidance":"Do not create dirs."}"#);
        run.judged_by(judge.clone(), Duration::from_secs(5));
        let (turn, exec) = run.workflow_step_with_memory(
            "wf-mem",
            "implement",
            true,
            20,
            ApprovalMemory::new(Some(store)),
        );
        let decision = exec.decide(&req);
        assert_eq!(judge.calls(), 0, "remembered answer must skip the model");
        assert_eq!(decision.is_allow(), expect_allow, "{decision:?}");
        assert!(turn.lock().pending.is_empty());
        assert_eq!(run.approvals_requested(), 0);
    }
}

/// Automatic workflow-step approvals (e.g. `ReadOnlyStep`) never query SQLite approval memory on
/// the hot path.
#[test]
fn automatic_workflow_step_approvals_do_not_query_person_memory() {
    use tamma_decide::approval_memory::ApprovalMemory;
    let run = Run::new();
    let store = Arc::new(CountingMemory::new(Vec::new()));
    let (_, exec) = run.workflow_step_with_memory(
        "wf-hotpath",
        "research",
        false,
        75,
        ApprovalMemory::new(Some(store.clone())),
    );
    let decision = exec.decide(&bash("run-test", "npm run test"));
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert_eq!(
        store.lookups(),
        0,
        "automatic ReadOnlyStep approval must not query person memory"
    );
}

/// The triage model physically cannot allow a held workflow-step ask: `{"decision":"allow"}`
/// and malformed JSON both fail closed to `step_held`, and no judge attached fails closed too.
#[test]
fn held_step_triage_cannot_allow_and_fails_closed_without_judge_or_on_bad_reply() {
    let install = bash(
        "install-bad",
        "npm install --no-save --no-package-lock --ignore-scripts wrangler",
    );
    for (reply, expected_outcome) in [
        (r#"{"decision":"allow"}"#, "unreadable"),
        ("not json at all", "unreadable"),
    ] {
        let run = Run::new();
        let judge = FakeJudge::new(reply);
        run.judged_by(judge.clone(), Duration::from_secs(5));
        let (turn, exec) = run.workflow_step("wf-bad-reply", "implement", true, true);
        assert_eq!(
            exec.decide(&install),
            ApprovalDecision::deny(STEP_HELD_REFUSAL)
        );
        assert_eq!(judge.calls(), 1);
        assert!(turn.lock().pending.is_empty());
        assert_eq!(run.approvals_requested(), 0);
        let a = run.audits().pop().unwrap();
        assert_eq!(a["routing"]["answer"], "step_held", "{a}");
        assert_eq!(a["routing"]["judge"]["outcome"], expected_outcome, "{a}");
    }
    // No judge attached: fails closed to step_held with `unavailable`.
    let run = Run::new();
    let (turn, exec) = run.workflow_step("wf-no-judge", "implement", true, true);
    assert_eq!(
        exec.decide(&install),
        ApprovalDecision::deny(STEP_HELD_REFUSAL)
    );
    assert!(turn.lock().pending.is_empty());
    assert_eq!(run.approvals_requested(), 0);
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["answer"], "step_held", "{a}");
    assert_eq!(a["routing"]["judge"]["outcome"], "unavailable", "{a}");
}

/// Input that is too large or carries bidi/secret patterns is withheld before calling the model
/// (`judge.calls() == 0`) and fails closed to `step_held`.
#[test]
fn held_step_triage_withholds_oversized_or_unsafe_input_before_calling_model() {
    let big = format!("npm install {}", "a".repeat(20_000));
    let bidi = "npm install foo\u{202E}bar";
    let secret = format!("npm install {}{}", "ghp_", "0".repeat(36));
    for (id, cmd, expected) in [
        ("big", big.as_str(), "too_large"),
        ("bidi", bidi, "withheld"),
        ("secret", secret.as_str(), "withheld"),
    ] {
        let run = Run::new();
        let judge = FakeJudge::new(r#"{"decision":"deny","guidance":"Nope."}"#);
        run.judged_by(judge.clone(), Duration::from_secs(5));
        let (_, exec) = run.workflow_step("wf-withhold", "implement", true, true);
        assert_eq!(
            exec.decide(&bash(id, cmd)),
            ApprovalDecision::deny(STEP_HELD_REFUSAL)
        );
        assert_eq!(judge.calls(), 0, "{id} must not reach the model");
        let a = run.audits().pop().unwrap();
        assert_eq!(a["routing"]["answer"], "step_held", "{a}");
        assert_eq!(a["routing"]["judge"]["outcome"], expected, "{a}");
    }
}

/// An ask already judged by the Orchestrator's model (e.g. an unclear call that escalated or
/// timed out) is never sent to the model a second time in the workflow-step hold block.
#[test]
fn an_already_judged_workflow_step_ask_is_never_asked_twice() {
    let run = Run::new();
    let judge = FakeJudge::new(ESCALATING);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let (turn, exec) = run.workflow_step("wf-once", "implement", true, true);
    assert_eq!(
        exec.decide(&bash("once", UNKNOWN_PROGRAM)),
        ApprovalDecision::deny(STEP_HELD_REFUSAL)
    );
    assert_eq!(judge.calls(), 1, "model must be called only once");
    assert!(turn.lock().pending.is_empty());
    assert_eq!(run.approvals_requested(), 0);
    let a = run.audits().pop().unwrap();
    assert_eq!(a["routing"]["answer"], "step_held", "{a}");
}

/// Cancelling a turn while the step triage model is running cancels the judge and fails closed.
#[test]
fn cancelling_turn_during_step_triage_fails_closed() {
    let run = Run::new();
    let (judge, release) = FakeJudge::held(r#"{"decision":"deny","guidance":"Nope."}"#);
    run.judged_by(judge.clone(), Duration::from_secs(5));
    let (turn, exec) = run.workflow_step("wf-cancel", "implement", true, true);
    let control = turn.control.clone();
    let judge_watcher = judge.clone();
    let cancel_thread = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while judge_watcher.calls() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        control.cancel();
    });
    let install = bash(
        "install-cancel",
        "npm install --no-save --no-package-lock --ignore-scripts wrangler",
    );
    let decision = exec.decide(&install);
    cancel_thread.join().unwrap();
    drop(release);
    assert_eq!(decision, ApprovalDecision::deny(STEP_HELD_REFUSAL));
    assert_eq!(judge.calls(), 1);
    assert!(turn.lock().pending.is_empty());
    assert_eq!(run.approvals_requested(), 0);
}
