//! A workflow step's held command goes to the person in the main chat.
//!
//! A step's shell command the rules cannot clear used to be refused outright
//! (`STEP_HELD_REFUSAL`): the agent reported a blocker, and nothing structured left the turn.
//! Now, when the person's answer can be remembered for exactly that command
//! ([`crate::approvals::ReadPolicy::memory_key`], the one key) and the run's asks go to the
//! Orchestrator, the call is parked and the project's Tamma gets a [`HeldCommandAsk`]: the
//! person is asked in the main chat, never with a card in the agent's chat. Their answer,
//! remembered by the project's Tamma once it verified the answer was the person's, resumes
//! exactly the parked call ([`ActiveTurnRegistry::answer_in_main_chat`]). A no refuses it and
//! the step goes on. A command the person's answer could not stand for (a pipe, a redirect, a
//! substitution, a variable in front, an always-ask action) is never put to them, and neither
//! is any call in a run the Orchestrator does not mediate.
use super::*;
use tamma_decide::approval_memory::{
    ApprovalMemory, ApprovalMemorySource, MemoryDecision, MemorySource, NewMemory, Remembered,
};
use tamma_decide::decision::{
    MAIN_CHAT_ORCHESTRATOR_REFUSAL, MAIN_CHAT_REFUSAL, MAIN_CHAT_WAITING, STEP_HELD_REFUSAL,
};

/// A program the command map does not list: the rules hold it for the person.
const UNLISTED: &str = "acme-cloud push --all";

/// The project's Tamma, as the turn sees it: whether it mediates the run, and the asks it got.
#[derive(Default)]
struct Orchestrator {
    mediates: bool,
    asks: Mutex<Vec<HeldCommandAsk>>,
}

impl Orchestrator {
    fn mediating() -> Arc<Self> {
        Arc::new(Self {
            mediates: true,
            ..Self::default()
        })
    }

    fn asks(&self) -> Vec<HeldCommandAsk> {
        self.asks.lock().unwrap().clone()
    }
}

impl AgentChannel for Orchestrator {
    fn project_for(&self, _: &str) -> Option<String> {
        Some("proj".into())
    }
    fn tool_approval(&self, _: AgentToolApproval) {}
    fn asks_in_main_chat(&self, _: &str) -> bool {
        self.mediates
    }
    fn held_command(&self, ask: &HeldCommandAsk) -> bool {
        self.asks.lock().unwrap().push(ask.clone());
        true
    }
}

/// A project memory that records every write.
#[derive(Debug, Default)]
struct Memory {
    rows: Mutex<Vec<(String, MemorySource, MemoryDecision)>>,
    writes: Mutex<usize>,
}

impl ApprovalMemorySource for Memory {
    fn lookup(&self, key: &str, sources: &[MemorySource]) -> Option<Remembered> {
        let rows = self.rows.lock().unwrap();
        let (_, source, decision) = rows
            .iter()
            .find(|(k, s, _)| k == key && sources.contains(s))?
            .clone();
        Some(Remembered {
            entry_id: "am-1".into(),
            decision,
            source,
        })
    }
    fn remember(&self, entry: &NewMemory<'_>) -> Option<String> {
        *self.writes.lock().unwrap() += 1;
        self.rows
            .lock()
            .unwrap()
            .push((entry.key.key.clone(), entry.source, entry.decision));
        Some("am-1".into())
    }
}

impl Memory {
    fn writes(&self) -> usize {
        *self.writes.lock().unwrap()
    }
}

impl Run {
    /// A step's live turn in a run whose project's Tamma is `orc`, with `memory`, and a held
    /// command's bound of `wait_ms`.
    fn held_step(
        &self,
        workflow: &str,
        orc: Arc<Orchestrator>,
        memory: Arc<Memory>,
        wait_ms: Option<u64>,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        self.held_step_in(workflow, "implement", true, orc, memory, wait_ms)
    }

    /// [`Self::held_step`] on stage `stage`, which may edit the checkout or not.
    fn held_step_in(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
        orc: Arc<Orchestrator>,
        memory: Arc<Memory>,
        wait_ms: Option<u64>,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        self.registry.set_agent_channel(orc);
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
            workflow_step: true,
            memory: ApprovalMemory::new(Some(memory)),
            // Bounded in tests, so a failed check never leaves a call waiting an hour.
            held_command_wait_ms: wait_ms.or(Some(20_000)),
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

    /// The remembered-decision key the policy gives `req`: the one key.
    fn key_of(&self, req: &ApprovalRequest) -> ShapeKey {
        let policy = crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: true,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            workflow_step: true,
            ..Default::default()
        };
        let classified = policy.classify("proj", "wf", Some(self.root.path()), req);
        policy
            .memory_key(Some(self.root.path()), req, &classified.request)
            .expect("a rememberable command")
    }
}

/// Decides `req` on its own thread, waits until the project's Tamma got its question, runs
/// `answer`, and returns what the agent got.
fn asked_then(
    exec: &TurnExecutionContext,
    orc: &Orchestrator,
    req: &ApprovalRequest,
    answer: impl FnOnce(),
) -> ApprovalDecision {
    std::thread::scope(|s| {
        let asked = s.spawn(|| exec.decide(req));
        let until = Instant::now() + Duration::from_secs(20);
        while orc.asks().is_empty() && !asked.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        answer();
        asked.join().unwrap()
    })
}

#[test]
fn a_held_command_waits_for_the_person_in_the_main_chat_never_on_a_card() {
    let run = Run::new();
    let orc = Orchestrator::mediating();
    let memory = Arc::new(Memory::default());
    let (turn, exec) = run.held_step("wf-held", orc.clone(), memory.clone(), None);
    let req = bash("held", UNLISTED);
    let decision = asked_then(&exec, &orc, &req, || {
        // While it waits: no card in the agent's chat, and a card answer is refused.
        let events = run
            .registry
            .events(&turn.turn_id, 0, 100, Duration::ZERO)
            .unwrap();
        assert_eq!(events["pending_approvals"], json!([]), "a card lists it");
        assert!(!carded_event(&turn, "held"), "a card was announced");
        assert!(run
            .registry
            .respond(
                &turn.turn_id,
                "held",
                ApprovalChoice::AllowAlways,
                None,
                "desktop"
            )
            .is_err());
        assert!(run
            .registry
            .respond(
                &turn.turn_id,
                "held",
                ApprovalChoice::AllowOnce,
                None,
                "desktop"
            )
            .is_err());
        assert_eq!(turn.lock().status, LiveTurnStatus::Running);
        run.registry
            .answer_in_main_chat(&turn.turn_id, "held", HeldCommandAnswer::PersonAllows)
            .unwrap();
    });
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    let asks = orc.asks();
    assert_eq!(asks.len(), 1);
    // The one key: exactly what the policy's memory key gives the command.
    assert_eq!(asks[0].key, run.key_of(&req));
    assert_eq!(asks[0].request_id, "held");
    assert_eq!(asks[0].turn_id, turn.turn_id);
    assert_eq!(asks[0].command, UNLISTED);
    assert_eq!(run.approvals_requested(), 0);
    assert!(turn
        .lock()
        .events
        .iter()
        .any(|b| b.event["type"] == "approval_held" && b.event["in_main_chat"] == true));
    // The turn writes no memory: only the project's Tamma does, from the person's own reply.
    assert_eq!(memory.writes(), 0);
    // Answering twice delivers once.
    assert!(run
        .registry
        .answer_in_main_chat(&turn.turn_id, "held", HeldCommandAnswer::PersonAllows)
        .is_err());
}

/// End to end on a stage that only reads and on one that writes: the person is shown the
/// command, their yes runs exactly it, their no refuses it, and a question nobody answers ends
/// the wait with the agent told it still waits. The step's turn runs on each time: it never
/// stalls with nothing said, and nothing goes to a card.
#[test]
fn on_a_reading_and_a_writing_stage_the_person_sees_the_command_and_answers_it() {
    for (i, (stage, edits)) in [("review", false), ("implement", true)]
        .into_iter()
        .enumerate()
    {
        for (j, answer) in [
            Some(HeldCommandAnswer::PersonAllows),
            Some(HeldCommandAnswer::PersonRefuses),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let run = Run::new();
            let orc = Orchestrator::mediating();
            let wait = answer.is_none().then_some(200);
            let (turn, exec) = run.held_step_in(
                &format!("wf-{i}-{j}"),
                stage,
                edits,
                orc.clone(),
                Arc::default(),
                wait,
            );
            let id = format!("cmd-{i}-{j}");
            let decision = asked_then(&exec, &orc, &bash(&id, UNLISTED), || {
                if let Some(answer) = answer {
                    run.registry
                        .answer_in_main_chat(&turn.turn_id, &id, answer)
                        .unwrap();
                }
            });
            let asks = orc.asks();
            assert_eq!(asks.len(), 1, "case {i}/{j}: the person was not asked");
            assert_eq!(asks[0].command, UNLISTED, "case {i}/{j}");
            assert_eq!(asks[0].stage_id.as_deref(), Some(stage), "case {i}/{j}");
            let expected = match answer {
                Some(HeldCommandAnswer::PersonAllows) => ApprovalDecision::AllowOnce,
                Some(_) => ApprovalDecision::deny(MAIN_CHAT_REFUSAL),
                None => ApprovalDecision::deny(MAIN_CHAT_WAITING),
            };
            assert_eq!(decision, expected, "case {i}/{j}");
            assert_eq!(
                run.approvals_requested(),
                0,
                "case {i}/{j}: a card was shown"
            );
            assert_eq!(turn.lock().status, LiveTurnStatus::Running, "case {i}/{j}");
            assert!(!turn.control.is_cancelled(), "case {i}/{j}");
        }
    }
}

#[test]
fn the_persons_no_refuses_the_call_and_the_step_goes_on() {
    let run = Run::new();
    let orc = Orchestrator::mediating();
    let (turn, exec) = run.held_step("wf-no", orc.clone(), Arc::default(), None);
    let decision = asked_then(&exec, &orc, &bash("no", UNLISTED), || {
        run.registry
            .answer_in_main_chat(&turn.turn_id, "no", HeldCommandAnswer::PersonRefuses)
            .unwrap();
    });
    assert_eq!(decision, ApprovalDecision::deny(MAIN_CHAT_REFUSAL));
    // Not a failure of the step: its turn runs on.
    assert_eq!(turn.lock().status, LiveTurnStatus::Running);
    assert!(!turn.control.is_cancelled());
}

/// The Orchestrator may refuse a held command (never allow it: no [`HeldCommandAnswer`] lets
/// it). The call is refused with the Orchestrator's own reason, the turn writes no memory, and
/// the step goes on.
#[test]
fn the_orchestrators_refusal_refuses_the_call_and_keeps_nothing() {
    let run = Run::new();
    let orc = Orchestrator::mediating();
    let memory = Arc::new(Memory::default());
    let (turn, exec) = run.held_step("wf-orc-no", orc.clone(), memory.clone(), None);
    let decision = asked_then(&exec, &orc, &bash("orc-no", UNLISTED), || {
        run.registry
            .answer_in_main_chat(
                &turn.turn_id,
                "orc-no",
                HeldCommandAnswer::OrchestratorRefuses,
            )
            .unwrap();
    });
    assert_eq!(
        decision,
        ApprovalDecision::deny(MAIN_CHAT_ORCHESTRATOR_REFUSAL)
    );
    assert_eq!(memory.writes(), 0);
    assert_eq!(turn.lock().status, LiveTurnStatus::Running);
    assert_eq!(
        HeldCommandAnswer::OrchestratorRefuses.decided_by(),
        "orchestrator"
    );
    assert_eq!(HeldCommandAnswer::PersonAllows.decided_by(), "person");
    assert_eq!(HeldCommandAnswer::PersonRefuses.decided_by(), "person");
}

/// Once remembered (by the project's Tamma, from the person's reply), the same command runs at
/// once on the next try, and a refusal refuses it at once: neither asks again. Another command
/// of the same program still asks.
#[test]
fn the_remembered_answer_answers_the_next_try_of_exactly_that_command() {
    for (decision, runs) in [(MemoryDecision::Allow, true), (MemoryDecision::Deny, false)] {
        let run = Run::new();
        let orc = Orchestrator::mediating();
        let req = bash("again", UNLISTED);
        let memory = Arc::new(Memory::default());
        memory
            .rows
            .lock()
            .unwrap()
            .push((run.key_of(&req).key, MemorySource::Person, decision));
        let (turn, exec) = run.held_step("wf-again", orc.clone(), memory, None);
        assert_eq!(exec.decide(&req).is_allow(), runs, "{decision:?}");
        assert!(orc.asks().is_empty(), "asked again");
        // Another command of the same program asks.
        let other = bash("other", "acme-cloud push --only api");
        let got = asked_then(&exec, &orc, &other, || {
            run.registry
                .answer_in_main_chat(&turn.turn_id, "other", HeldCommandAnswer::PersonRefuses)
                .unwrap();
        });
        assert!(!got.is_allow());
        assert_eq!(orc.asks().len(), 1);
        assert_eq!(orc.asks()[0].key, run.key_of(&other));
        assert_ne!(orc.asks()[0].key, run.key_of(&req));
    }
}

/// A held command no remembered answer could stand for is never offered: a pipe, a redirect, a
/// substitution, a variable in front, an always-ask action. Nor is any held call in a run the
/// Orchestrator does not mediate. Each is refused as before, and nothing is parked.
#[test]
fn what_the_persons_answer_could_not_stand_for_is_never_offered() {
    let mut wrong = Vec::new();
    for (i, command) in [
        "acme-cloud push --all | tee out.txt",
        "acme-cloud push --all > out.txt",
        "acme-cloud push $(cat targets.txt)",
        "TOKEN=abc acme-cloud push --all",
        "sudo ls src",
    ]
    .iter()
    .enumerate()
    {
        let run = Run::new();
        let orc = Orchestrator::mediating();
        let (turn, exec) =
            run.held_step(&format!("wf-never-{i}"), orc.clone(), Arc::default(), None);
        let decision = exec.decide(&bash("never", command));
        if decision.is_allow() || !orc.asks().is_empty() || !turn.lock().pending.is_empty() {
            wrong.push(format!("{command}: {decision:?}"));
        }
    }
    // A run whose asks are not the Orchestrator's.
    let run = Run::new();
    let orc = Arc::new(Orchestrator::default());
    let (turn, exec) = run.held_step("wf-unmediated", orc.clone(), Arc::default(), None);
    let decision = exec.decide(&bash("unmediated", UNLISTED));
    assert_eq!(decision, ApprovalDecision::deny(STEP_HELD_REFUSAL));
    assert!(orc.asks().is_empty());
    assert!(turn.lock().pending.is_empty());
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A held command waits for its bound, then the agent is told it still waits for the person
/// (and its next try is answered from their answer). The turn is not failed or cancelled, and
/// the wait is the person's: it is not charged to the step.
#[test]
fn a_held_command_that_waits_its_bound_tells_the_agent_it_still_waits() {
    let run = Run::new();
    let orc = Orchestrator::mediating();
    let (turn, exec) = run.held_step("wf-late", orc.clone(), Arc::default(), Some(1_000));
    let decision = exec.decide(&bash("late", UNLISTED));
    assert_eq!(decision, ApprovalDecision::deny(MAIN_CHAT_WAITING));
    assert_eq!(orc.asks().len(), 1);
    assert!(turn.lock().pending.is_empty());
    assert_eq!(turn.lock().status, LiveTurnStatus::Running);
    // An answer that comes later finds no call waiting: the remembered answer is for the
    // next try.
    assert!(run
        .registry
        .answer_in_main_chat(&turn.turn_id, "late", HeldCommandAnswer::PersonAllows)
        .is_err());
}

/// The bound comes from the step's spec, at most the longest any approval waits.
#[test]
fn the_held_command_bound_is_the_specs_within_the_floor_and_the_ceiling() {
    let policy = |ms| crate::approvals::ReadPolicy {
        held_command_wait_ms: ms,
        ..Default::default()
    };
    assert_eq!(policy(None).held_command_wait(), Duration::from_secs(3_600));
    assert_eq!(
        policy(Some(5_000)).held_command_wait(),
        Duration::from_secs(5)
    );
    assert_eq!(policy(Some(10)).held_command_wait(), Duration::from_secs(1));
    assert_eq!(
        policy(Some(u64::MAX)).held_command_wait(),
        Duration::from_secs(3_600)
    );
}

/// The question shows the command with secret values masked, in its folder too, and the
/// turn's events and records never carry the secret.
#[test]
fn the_question_masks_secret_values_in_the_command_and_its_folder() {
    let run = Run::new();
    // Built at run time: no secret-shaped literal in the source.
    let secret = format!("ghp_{}", "Q7".repeat(18));
    let folder = format!("deploy-{secret}");
    std::fs::create_dir_all(run.root.path().join(&folder)).unwrap();
    let orc = Orchestrator::mediating();
    let (turn, exec) = run.held_step("wf-mask", orc.clone(), Arc::default(), None);
    let mut req = bash("mask", &format!("acme-cloud login {secret}"));
    req.input["cwd"] = json!(folder);
    let _ = asked_then(&exec, &orc, &req, || {
        let _ = run.registry.answer_in_main_chat(
            &turn.turn_id,
            "mask",
            HeldCommandAnswer::PersonRefuses,
        );
    });
    let asks = orc.asks();
    assert_eq!(asks.len(), 1, "the command was not offered");
    let ask = serde_json::to_string(&asks[0]).unwrap();
    assert!(!ask.contains(&secret), "the question shows the secret");
    assert!(asks[0].command.starts_with("acme-cloud login "));
    assert!(asks[0].folder.starts_with("deploy-"));
    let events = serde_json::to_string(
        &turn
            .lock()
            .events
            .iter()
            .map(|b| b.event.clone())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(
        !events.contains(&secret),
        "the turn's events carry the secret"
    );
    let stored = run
        .stored
        .lock()
        .unwrap()
        .iter()
        .any(|e| e.payload.to_string().contains(&secret));
    assert!(!stored, "a stored event carries the secret");
}

/// Whether the turn announced a card for `request_id`.
fn carded_event(turn: &LiveTurn, request_id: &str) -> bool {
    turn.lock()
        .events
        .iter()
        .any(|b| b.event["type"] == "approval_requested" && b.event["request_id"] == request_id)
}
