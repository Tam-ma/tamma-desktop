//! A workflow step's held command, from the project's Tamma's side.
//!
//! The step's turn hands the command over ([`tamma_providers::turns::HeldCommandAsk`], through
//! the agent channel). In a run the Orchestrator mediates, the question goes straight to the
//! person in the main chat, and the Orchestrator is woken to pass on their reply. Only the
//! person's own reply answers it (`workflow.answer` with `person_message_id`): the answer is
//! remembered as the person's decision for exactly the command's key (the one the policy
//! gives, [`tamma_providers::approvals::ReadPolicy::memory_key`]), and the waiting call is
//! resumed once. The Orchestrator's own answer, a message it wrote, or one relayed from an
//! agent never answers it. The question survives a restart; a step that moved on drops it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use serde_json::{json, Value};
use tamma_decide::approval_memory::{ApprovalMemorySource, MemoryDecision, MemorySource};
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;
use tamma_providers::turns::{AgentChannel, HeldCommandAnswer, HeldCommandAsk};
use tamma_workflows::approval_memory::DbApprovalMemory;
use tamma_workflows::orc::agent::AgentChannelBridge;
use tamma_workflows::ports::{
    Agent, AgentOutput, AgentRequest, PortError, ScriptedAgent, ToolCall,
};
use tamma_workflows::{WorkflowEvent, Workflows};

/// A program the command map does not list.
const UNLISTED: &str = "acme-cloud push --all";

/// The agent port, recording each resumed held command: whether it runs, and each answer.
#[derive(Debug)]
struct Resumes {
    inner: Arc<ScriptedAgent>,
    calls: Mutex<Vec<(String, String, bool)>>,
    answers: Mutex<Vec<HeldCommandAnswer>>,
}

impl Agent for Resumes {
    fn run(&self, req: &AgentRequest) -> Result<AgentOutput, PortError> {
        self.inner.run(req)
    }
    fn answer_held_command(
        &self,
        turn_id: &str,
        request_id: &str,
        answer: HeldCommandAnswer,
    ) -> bool {
        self.calls.lock().unwrap().push((
            turn_id.into(),
            request_id.into(),
            answer == HeldCommandAnswer::PersonAllows,
        ));
        self.answers.lock().unwrap().push(answer);
        true
    }
}

impl Resumes {
    fn calls(&self) -> Vec<(String, String, bool)> {
        self.calls.lock().unwrap().clone()
    }
    fn answers(&self) -> Vec<HeldCommandAnswer> {
        self.answers.lock().unwrap().clone()
    }
}

fn open(h: &Harness, resumes: &Arc<Resumes>) -> Arc<Workflows> {
    let mut cfg = h.config();
    cfg.ports.agent = resumes.clone();
    let events = h.events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    h.seed_finished_tutorial();
    wf.set_waker(Arc::new(|_, _| {}));
    Arc::new(wf)
}

fn resumes(h: &Harness) -> Arc<Resumes> {
    Arc::new(Resumes {
        inner: h.agent.clone(),
        calls: Mutex::default(),
        answers: Mutex::default(),
    })
}

fn db(h: &Harness) -> std::path::PathBuf {
    h.config().dir.join("workflows.sqlite")
}

fn sql(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(db(h)).unwrap()
}

/// An Orchestrator's run of `project`, running at a step.
fn orchestrators_run(h: &Harness, wf: &Workflows) -> String {
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Deploy",
                "brief": "Push the release", "input": {"original_request": "Push the release"}}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    let conn = sql(h);
    conn.execute(
        "UPDATE workflows SET status = 'running' WHERE workflow_id = ?1",
        [&id],
    )
    .unwrap();
    // The scripted start leaves the run's own question open (its completion check found the
    // plan not done). A run at a step has none: with it open, the person's reply in chat could
    // answer either, and no chat reply answers an ambiguous question.
    conn.execute(
        "UPDATE bookmarks SET closed_at = '2026-01-01T00:00:00Z' WHERE workflow_id = ?1",
        [&id],
    )
    .unwrap();
    id
}

fn bash(id: &str, command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Bash".into(),
        input: json!({"command": command}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    }
}

/// The step's checkout and the policy its turn runs with.
fn step_policy(h: &Harness) -> (std::path::PathBuf, ReadPolicy) {
    let root = h.base.join("checkout");
    std::fs::create_dir_all(&root).unwrap();
    let policy = ReadPolicy {
        dial: 75,
        worktree_edits: true,
        workflow_step: true,
        ..Default::default()
    };
    (root, policy)
}

/// What the step's turn hands over for `req`: its key is the policy's own.
fn held(h: &Harness, workflow_id: &str, turn_id: &str, req: &ApprovalRequest) -> HeldCommandAsk {
    let (root, policy) = step_policy(h);
    let classified = policy.classify("proj", workflow_id, Some(&root), req);
    let key = policy
        .memory_key(Some(&root), req, &classified.request)
        .expect("a rememberable command");
    HeldCommandAsk {
        project_id: "proj".into(),
        workflow_id: workflow_id.into(),
        turn_id: turn_id.into(),
        request_id: req.request_id.clone(),
        stage_id: Some("implement".into()),
        step_id: None,
        key,
        command: tamma_core::redact::redact_command(
            req.input["command"].as_str().unwrap_or_default(),
        ),
        folder: String::new(),
    }
}

/// The policy's key for `req` (the one key).
fn key_of(h: &Harness, req: &ApprovalRequest) -> String {
    let (root, policy) = step_policy(h);
    let classified = policy.classify("proj", "wf", Some(&root), req);
    policy
        .memory_key(Some(&root), req, &classified.request)
        .unwrap()
        .key
}

fn tamma_says(h: &Harness, text: &str, tool_calls: Vec<ToolCall>) {
    h.chat.push(tamma_workflows::ports::ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
}

fn person_says(wf: &Workflows, text: &str) -> Value {
    wf.orc_project_chat_from(
        json!({"text": text, "project_id": "proj"}),
        "local:test",
        None,
        true,
    )
    .unwrap()
}

fn answer(workflow_id: &str, choice: &str, message: Option<&str>) -> ToolCall {
    let mut args = json!({"workflow_id": workflow_id, "choice": choice});
    if let Some(m) = message {
        args["person_message_id"] = json!(m);
    }
    ToolCall {
        tool: "workflow.answer".into(),
        args,
    }
}

/// The Orchestrator's turn for the person's next message calls `call`; what it returned.
fn orchestrator_calls(h: &Harness, wf: &Workflows, call: ToolCall, then: &str) -> Value {
    tamma_says(h, "Passing it on.", vec![call]);
    tamma_says(h, "Done.", vec![]);
    let out = person_says(wf, then);
    assert_eq!(out["tool_results"][0]["tool"], "workflow.answer", "{out}");
    out["tool_results"][0].clone()
}

/// The person writes `text`; the Orchestrator only notes it. Its message id.
fn person_replies(h: &Harness, wf: &Workflows, text: &str) -> String {
    tamma_says(h, "Noted.", vec![]);
    person_says(wf, text)["message_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn remembered(h: &Harness, key: &str) -> Option<tamma_decide::approval_memory::Remembered> {
    DbApprovalMemory::new(db(h), "proj").lookup(key, &[MemorySource::Person])
}

fn step_question_messages(h: &Harness) -> Vec<(String, String)> {
    let conn = sql(h);
    let mut stmt = conn
        .prepare(
            "SELECT message_id, body FROM orc_messages
             WHERE channel = 'chat' AND kind = 'step_command' ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// End to end at the seam: a step runs an unlisted command, the main chat gets the question,
/// the person's yes is remembered for exactly that command (the same command runs on the next
/// try: the key the policy gives it is remembered), and the waiting call resumes once. A
/// different command of the same program is not covered: it asks again.
#[test]
fn the_persons_yes_in_main_chat_is_remembered_and_resumes_the_step_once() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let wf = open(&h, &resumes);
    let run = orchestrators_run(&h, &wf);
    let bridge = AgentChannelBridge::start(&wf);
    let req = bash("req-1", UNLISTED);
    assert!(bridge.asks_in_main_chat(&run));
    assert!(bridge.held_command(&held(&h, &run, "turn-1", &req)));

    // The question is in the main chat, with the command.
    let questions = step_question_messages(&h);
    assert_eq!(questions.len(), 1);
    assert!(questions[0].1.contains(UNLISTED));
    // The Orchestrator was woken with it.
    let wake: String = sql(&h)
        .query_row(
            "SELECT body FROM orc_messages WHERE channel = 'trigger' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(wake.contains("step_command"));

    let yes = person_replies(&h, &wf, "allow");
    let out = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&yes)), "thanks");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["answered_by"], "person");
    assert_eq!(out["result"]["resumed"], true);
    assert_eq!(
        resumes.calls(),
        vec![("turn-1".to_owned(), "req-1".to_owned(), true)]
    );

    // Remembered as the person's allow, for the policy's own key of the same command.
    let r = remembered(&h, &key_of(&h, &bash("req-2", UNLISTED))).expect("remembered");
    assert_eq!(r.decision, MemoryDecision::Allow);
    assert_eq!(r.source, MemorySource::Person);
    let list = wf
        .governance_memory_list(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(list["entries"][0]["decided_by"], "person", "{list}");
    assert_eq!(list["entries"][0]["source_request_id"], "req-1", "{list}");
    // Answering again runs nothing again.
    let again = person_replies(&h, &wf, "allow");
    let twice = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&again)), "ok then");
    assert_eq!(resumes.calls().len(), 1, "{twice}");
    // Another command of the same program: not covered, so it is asked again.
    let other = bash("req-3", "acme-cloud push --only api");
    assert!(remembered(&h, &key_of(&h, &other)).is_none());
    assert!(bridge.held_command(&held(&h, &run, "turn-1", &other)));
    assert_eq!(step_question_messages(&h).len(), 2);
}

/// The person's no is remembered too, for exactly that command, and the waiting call is
/// refused (the agent goes on): not a step failure.
#[test]
fn the_persons_no_is_remembered_and_refuses_the_waiting_call() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let wf = open(&h, &resumes);
    let run = orchestrators_run(&h, &wf);
    let bridge = AgentChannelBridge::start(&wf);
    let req = bash("req-no", UNLISTED);
    assert!(bridge.held_command(&held(&h, &run, "turn-no", &req)));
    let no = person_replies(&h, &wf, "don't allow");
    let out = orchestrator_calls(&h, &wf, answer(&run, "deny", Some(&no)), "thanks");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(
        resumes.calls(),
        vec![("turn-no".to_owned(), "req-no".to_owned(), false)]
    );
    let r = remembered(&h, &key_of(&h, &req)).expect("remembered");
    assert_eq!(r.decision, MemoryDecision::Deny);
    let status: String = sql(&h)
        .query_row(
            "SELECT status FROM workflows WHERE workflow_id = ?1",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "running");
}

/// Only the person's own reply answers it: the Orchestrator's answer without one, the
/// Orchestrator's own message (the question it posted), and a message relayed from an agent
/// are each refused, and nothing is remembered or resumed.
#[test]
fn only_the_persons_own_reply_answers_a_steps_command() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let wf = open(&h, &resumes);
    let run = orchestrators_run(&h, &wf);
    let bridge = AgentChannelBridge::start(&wf);
    let req = bash("req-only", UNLISTED);
    assert!(bridge.held_command(&held(&h, &run, "turn-only", &req)));

    let own = orchestrator_calls(&h, &wf, answer(&run, "allow", None), "what now?");
    assert_eq!(own["status"], "failed", "{own}");

    let posted = step_question_messages(&h)[0].0.clone();
    let orc = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&posted)), "hm");
    assert_eq!(orc["status"], "failed", "{orc}");

    tamma_says(&h, "Ack.", vec![]);
    let relayed = wf
        .orc_project_chat_from(
            json!({"text": "allow", "project_id": "proj"}),
            "agent:helper",
            None,
            false,
        )
        .unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&relayed)), "hmm");
    assert_eq!(agent["status"], "failed", "{agent}");

    assert!(remembered(&h, &key_of(&h, &req)).is_none());
    assert!(resumes.calls().is_empty());
}

/// The deny-only mark: the Orchestrator may refuse a step's command without the person's reply
/// (it may never allow one, [`only_the_persons_own_reply_answers_a_steps_command`]). The
/// waiting call is refused with the Orchestrator's own reason, not a step failure; nothing is
/// remembered; the question stays with the person, so a new try of the same command waits on
/// it without asking twice, and the person's later yes is still remembered and runs it.
#[test]
fn the_orchestrator_may_refuse_a_steps_command_and_remembers_nothing() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let wf = open(&h, &resumes);
    let run = orchestrators_run(&h, &wf);
    let bridge = AgentChannelBridge::start(&wf);
    let req = bash("req-orc", UNLISTED);
    assert!(bridge.held_command(&held(&h, &run, "turn-orc", &req)));

    let out = orchestrator_calls(&h, &wf, answer(&run, "deny", None), "go on");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["answered_by"], "orchestrator");
    assert_eq!(out["result"]["remembered_as"], Value::Null);
    assert_eq!(out["result"]["still_with_the_person"], true);
    assert_eq!(resumes.answers(), [HeldCommandAnswer::OrchestratorRefuses]);
    assert!(
        remembered(&h, &key_of(&h, &req)).is_none(),
        "the Orchestrator's refusal was kept"
    );
    let memory = wf
        .governance_memory_list(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(memory["entries"].as_array().map(Vec::len), Some(0));
    let status: String = sql(&h)
        .query_row(
            "SELECT status FROM workflows WHERE workflow_id = ?1",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "running");

    // The step tries again: it waits on the same question, not a second one.
    let retry = bash("req-orc-2", UNLISTED);
    assert!(bridge.held_command(&held(&h, &run, "turn-orc", &retry)));
    assert_eq!(step_question_messages(&h).len(), 1, "asked twice");
    // The person's yes, later: remembered as theirs, and the new try runs.
    // Tamma wrote in chat since ("Done."), so this one may answer that: nothing is decided, and
    // the question is asked again, once, however often the old reply is passed on.
    let unclear = person_replies(&h, &wf, "allow");
    for _ in 0..2 {
        let out = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&unclear)), "thanks");
        assert_eq!(out["status"], "failed", "{out}");
        assert_eq!(step_question_messages(&h).len(), 2);
    }
    assert!(remembered(&h, &key_of(&h, &req)).is_none());
    assert_eq!(resumes.answers().len(), 1);
    let unclear = person_replies(&h, &wf, "allow");
    orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&unclear)), "thanks");
    assert_eq!(step_question_messages(&h).len(), 3);
    let yes = person_replies(&h, &wf, "allow");
    let out = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&yes)), "thanks");
    assert_eq!(out["result"]["answered_by"], "person", "{out}");
    assert_eq!(
        resumes.answers(),
        [
            HeldCommandAnswer::OrchestratorRefuses,
            HeldCommandAnswer::PersonAllows
        ]
    );
    assert_eq!(resumes.calls()[1].1, "req-orc-2");
    let r = remembered(&h, &key_of(&h, &req)).expect("remembered");
    assert_eq!(r.decision, MemoryDecision::Allow);
    assert_eq!(r.source, MemorySource::Person);
}

/// The question and its answer survive a restart: after reopening, the same step asking the
/// same command again finds the question already there (it is not asked twice), and the
/// person's answer then is remembered and resumes the call the step makes now.
#[test]
fn the_question_survives_a_restart_and_is_not_asked_twice() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let wf = open(&h, &resumes);
    let run = orchestrators_run(&h, &wf);
    let req = bash("req-before", UNLISTED);
    assert!(AgentChannelBridge::start(&wf).held_command(&held(&h, &run, "turn-before", &req)));
    drop(wf);

    let wf = open(&h, &resumes);
    let bridge = AgentChannelBridge::start(&wf);
    let retry = bash("req-after", UNLISTED);
    assert!(bridge.held_command(&held(&h, &run, "turn-after", &retry)));
    assert_eq!(step_question_messages(&h).len(), 1, "asked twice");

    let yes = person_replies(&h, &wf, "allow");
    let out = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&yes)), "thanks");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(
        resumes.calls(),
        vec![("turn-after".to_owned(), "req-after".to_owned(), true)]
    );
    assert!(remembered(&h, &key_of(&h, &req)).is_some());
}

/// An answer after the step moved on (the run went on to another stage, or ended) is not
/// kept: nothing is remembered or resumed, and the question is no longer open.
#[test]
fn an_answer_after_the_step_moved_on_keeps_nothing() {
    for moved in [
        "UPDATE workflows SET stage_index = stage_index + 1 WHERE workflow_id = ?1",
        "UPDATE workflows SET status = 'completed' WHERE workflow_id = ?1",
    ] {
        let h = Harness::new();
        let resumes = resumes(&h);
        let wf = open(&h, &resumes);
        let run = orchestrators_run(&h, &wf);
        let req = bash("req-moved", UNLISTED);
        assert!(AgentChannelBridge::start(&wf).held_command(&held(&h, &run, "turn-m", &req)));
        let yes = person_replies(&h, &wf, "allow");
        sql(&h).execute(moved, [&run]).unwrap();
        let out = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&yes)), "thanks");
        assert_eq!(out["status"], "failed", "{moved}: {out}");
        assert!(remembered(&h, &key_of(&h, &req)).is_none(), "{moved}");
        assert!(resumes.calls().is_empty(), "{moved}");
    }
}

/// A run the Orchestrator does not mediate (no Orchestrator to wake) keeps today's refusal:
/// nothing is put to the person.
#[test]
fn a_run_the_orchestrator_does_not_mediate_puts_nothing_to_the_person() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let mut cfg = h.config();
    cfg.ports.agent = resumes.clone();
    let wf = Arc::new(Workflows::open(cfg, Arc::new(|_: &WorkflowEvent| Ok(()))).unwrap());
    h.seed_finished_tutorial();
    // No waker: no Orchestrator to ask.
    let run = orchestrators_run(&h, &wf);
    let bridge = AgentChannelBridge::start(&wf);
    assert!(!bridge.asks_in_main_chat(&run));
    assert!(!bridge.held_command(&held(&h, &run, "turn-x", &bash("x", UNLISTED))));
    assert!(step_question_messages(&h).is_empty());
}

/// The question in the main chat, its event and the Orchestrator's wake-up carry the command
/// masked: a secret in the command or its folder never shows.
#[test]
fn the_main_chat_question_masks_secret_values() {
    let h = Harness::new();
    let resumes = resumes(&h);
    let wf = open(&h, &resumes);
    let run = orchestrators_run(&h, &wf);
    // Built at run time: no secret-shaped literal in the source.
    let secret = format!("ghp_{}", "Q7".repeat(18));
    let req = bash("req-mask", &format!("acme-cloud login {secret}"));
    let mut ask = held(&h, &run, "turn-mask", &req);
    ask.folder = tamma_core::redact::redact_command(&format!("deploy-{secret}"));
    assert!(AgentChannelBridge::start(&wf).held_command(&ask));
    let conn = sql(&h);
    let leaked: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM orc_messages WHERE instr(body, ?1) > 0",
            [&secret],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        leaked, 0,
        "a main-chat message or wake-up carries the secret"
    );
    let kept: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM receipts WHERE instr(response, ?1) > 0",
            [&secret],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 0, "the held question's record carries the secret");
    let events = h.events.lock().unwrap();
    assert!(
        !events
            .iter()
            .any(|e| e.payload.to_string().contains(&secret)),
        "an event carries the secret"
    );
    assert!(step_question_messages(&h)[0].1.contains("acme-cloud login"));
}

/// The turn the question wakes may say it in its own words: the person's "allow" after them is
/// still their first reply to the question. A question of its own in those words is not excused.
#[test]
fn the_woken_turns_own_words_do_not_void_the_persons_reply() {
    for (words, taken) in [
        ("A step waits on your answer above.", true),
        ("Shall I open a pull request?", false),
    ] {
        let h = Harness::new();
        let resumes = resumes(&h);
        let wf = open(&h, &resumes);
        let run = orchestrators_run(&h, &wf);
        let bridge = AgentChannelBridge::start(&wf);
        assert!(bridge.held_command(&held(&h, &run, "turn-w", &bash("req-w", UNLISTED))));
        let n = sql(&h)
            .execute(
                "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
                    causation_id, state, created_at)
                 SELECT 'm-words', 'chat', 'outbound', 'proj', 'orc', json_object('text', ?1),
                    message_id, 'recorded', created_at
                 FROM orc_messages WHERE channel = 'trigger' AND kind = 'run.asks'
                 ORDER BY seq DESC LIMIT 1",
                [words],
            )
            .unwrap();
        assert_eq!(n, 1);
        let yes = person_replies(&h, &wf, "allow");
        let out = orchestrator_calls(&h, &wf, answer(&run, "allow", Some(&yes)), "thanks");
        assert_eq!(out["status"] == "completed", taken, "{words}: {out}");
        assert_eq!(resumes.answers().len(), usize::from(taken), "{words}");
        assert_eq!(step_question_messages(&h).len(), 2 - usize::from(taken));
    }
}
