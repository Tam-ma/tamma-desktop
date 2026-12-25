//! The requirements stage in front of work: questions in the thread, answers, the document,
//! the round cap, chat routing, cancel, restart at every waiting step, and what never leaves
//! this computer. Runs against the local engine and a mock of the server workflow.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_workflows::issues::{Issue, RecordingIssues, Tracker};
use tamma_workflows::ports::{
    Agent, AgentOutput, AgentRequest, ChatReply, PortError, ScriptedAgent, ToolCall,
};
use tamma_workflows::requirements::stages::{RequirementsModel, RequirementsTurn};
use tamma_workflows::requirements::{
    policy, ActiveRun, Advance, ReqDecision, ReqQuestion, ReqReceipt, RequirementsBackend,
    RunContext,
};
use tamma_workflows::{Result, WorkflowError, WorkflowEvent, Workflows};

// ---------------------------------------------------------------------------------------
// A scripted model for the requirements stages.

#[derive(Debug, Default)]
struct Model {
    replies: Mutex<HashMap<String, VecDeque<Value>>>,
    turns: Mutex<Vec<RequirementsTurn>>,
    /// Per turn, whether its private temp folder existed while the turn ran.
    scratch_live: Mutex<Vec<bool>>,
    /// Runs once, inside the next `write` turn (while the writer works).
    on_write: Hook,
    /// Runs once, inside the next `assess` turn.
    on_assess: Hook,
}

/// A one-shot callback a test runs at a chosen moment.
#[derive(Default)]
struct Hook(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hook")
    }
}

impl Hook {
    fn set(&self, hook: impl FnOnce() + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(hook));
    }

    fn run(&self) {
        let hook = self.0.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
    }
}

impl Model {
    fn new() -> Arc<Model> {
        Arc::new(Model::default())
    }

    fn push(&self, stage: &str, reply: Value) {
        self.replies
            .lock()
            .unwrap()
            .entry(stage.into())
            .or_default()
            .push_back(reply);
    }

    fn stages(&self) -> Vec<String> {
        self.turns
            .lock()
            .unwrap()
            .iter()
            .map(|t| t.stage.clone())
            .collect()
    }

    fn last_prompt(&self, stage: &str) -> String {
        self.turns
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|t| t.stage == stage)
            .map(|t| t.prompt.clone())
            .unwrap_or_default()
    }

    fn default_reply(stage: &str) -> Value {
        match stage {
            "assess" => {
                json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []})
            }
            "ask" => json!({"phase": "questions", "questions": [
                {"text": "Who can export?", "options": ["Admins", "Everyone"]},
            ]}),
            "incorporate" => {
                json!({"phase": "resolution", "clarifiedRequirement": "Admins export invoices as CSV.", "remainingAmbiguities": [], "resolved": true})
            }
            "write" => json!({"issueId": "local", "criteria": [
                {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
            ], "summary": "Invoice export for admins.", "outOfScope": ["Importing invoices"], "assumptions": []}),
            _ => json!({}),
        }
    }
}

impl RequirementsModel for Model {
    fn turn(&self, turn: &RequirementsTurn) -> std::result::Result<String, PortError> {
        self.turns.lock().unwrap().push(turn.clone());
        self.scratch_live.lock().unwrap().push(
            turn.approval_policy
                .scratch_dir
                .as_deref()
                .is_some_and(std::path::Path::is_dir),
        );
        if turn.stage == "write" {
            self.on_write.run();
        }
        if turn.stage == "assess" {
            self.on_assess.run();
        }
        let reply = self
            .replies
            .lock()
            .unwrap()
            .get_mut(&turn.stage)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Model::default_reply(&turn.stage));
        Ok(reply.to_string())
    }
}

fn vague() -> Value {
    json!({"score": 0.8, "confidence": 0.8, "rationale": "Who and what format are open.",
        "ambiguities": [{"id": "A1", "description": "Who may export?", "impact": "high", "recommendation": "Ask who may export."}]})
}

/// An assessment made after the answers: each point with its severity.
fn assessed(points: &[(&str, &str)]) -> Value {
    let points: Vec<Value> = points
        .iter()
        .map(|(p, severity)| {
            json!({"type": "vague", "description": p, "severity": severity, "recommendation": p})
        })
        .collect();
    json!({"score": 0.3, "confidence": 0.8, "rationale": "Details are open.", "ambiguities": points})
}

// ---------------------------------------------------------------------------------------
// A mock of the server workflow `desktop-requirements`: the same policy, run ids and tokens,
// `active` and `cancel`, and a record of every payload it received.

#[derive(Debug, Default)]
struct FakeBrain {
    runs: Mutex<HashMap<String, (policy::State, RunContext)>>,
    by_client: Mutex<HashMap<String, String>>,
    received: Mutex<Vec<String>>,
    offline: AtomicBool,
    /// When set, strips `action_key` from returned waits (simulating a wait that names no action).
    drop_action_key: AtomicBool,
    /// When set, replaces `action_key` on returned approve waits (testing mismatch / stricter floor).
    override_action_key: Mutex<Option<String>>,
    /// The next cancel says it arrived, then waits until the test lets it go on.
    cancel_hold: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    /// Waits carry no deadline (`expires_at_ms: 0`, as the cell's own flow sends them).
    no_deadline: AtomicBool,
    /// The choices this server marks for the Orchestrator (`orchestrator: true`).
    marks: Mutex<Vec<&'static str>>,
    /// The earlier stages each stage's step reads (`reads_stages`), as a flow declares them.
    reads: Mutex<HashMap<String, Vec<String>>>,
    /// The server flow's own round limit (0: none); the app has none (#1232).
    round_limit: AtomicU32,
    /// The server takes `settled_by` on an `ask` receipt, and asks again when one brings
    /// neither a question nor that word (`requirements_settled_by`).
    settles_ask: AtomicBool,
    /// The run is on a flow version from before `settled_by`: whatever the gateway lists, the
    /// field changes nothing.
    ignores_settled: AtomicBool,
    /// The server gives the same wait back for an answer that is not the person's.
    keeps_for_person: AtomicBool,
    /// Question waits come with an empty question list.
    drop_questions: AtomicBool,
    /// The gateway's header no longer lists `requirements_settled_by`.
    header_off: AtomicBool,
    /// The gateway was rolled back: it refuses a receipt with `settled_by`, and that answer has
    /// no header. The run's own flow stays as it is.
    rolled_back: AtomicBool,
    /// The next receipt with `settled_by` is taken, and its answer never arrives.
    lose_settled: AtomicBool,
    /// The answers kept for a repeated receipt, by run and step, are gone.
    answers_gone: AtomicBool,
    /// The receipt taken for each run and step, with its answer.
    taken: Mutex<HashMap<(String, u32), (ReqReceipt, Advance)>>,
    /// Runs whose last `ask` brought neither a question nor `settled_by`.
    asked_again: Mutex<HashSet<String>>,
    /// How many tokens each run got beyond its first: a wait given back brings a new one.
    turned: Mutex<HashMap<String, u32>>,
}

/// The run a token of [`FakeBrain`] belongs to (`srv-1#2` is the second token of `srv-1`).
fn run_of_token(token: &str) -> &str {
    token.split('#').next().unwrap()
}

/// The server's own question when a run is still open and nothing names what about (engine 25).
const GENERAL_QUESTION: &str = "Something about this request is still open. What should Tamma know before it writes the requirements?";

impl FakeBrain {
    fn new() -> Arc<FakeBrain> {
        Arc::new(FakeBrain::default())
    }

    fn record(&self, v: Value) -> Result<()> {
        if self.offline.load(Ordering::SeqCst) {
            return Err(WorkflowError::internal("Tamma AI is unreachable."));
        }
        self.received.lock().unwrap().push(v.to_string());
        Ok(())
    }

    fn advance(&self, id: &str, state: policy::State) -> Advance {
        let mut decision = state.decision();
        if let ReqDecision::Await(ref mut w) = decision {
            if self.no_deadline.load(Ordering::SeqCst) {
                w.expires_at_ms = None;
            }
            if w.stage_id == policy::ASK && self.drop_questions.load(Ordering::SeqCst) {
                w.questions.clear();
            }
            let marks = self.marks.lock().unwrap();
            let unsettled = w.reason_code.as_deref() == Some("questions_unsettled");
            for o in &mut w.options {
                o.orchestrator = if unsettled {
                    o.id == "escalate"
                } else {
                    marks.contains(&o.id.as_str())
                };
            }
        }
        if let ReqDecision::Execute {
            ref stage_id,
            ref mut reads_stages,
            ..
        } = decision
        {
            if let Some(reads) = self.reads.lock().unwrap().get(stage_id) {
                reads_stages.clone_from(reads);
            }
        }
        if self.drop_action_key.load(Ordering::SeqCst) {
            if let ReqDecision::Await(ref mut w) = decision {
                w.action_key = None;
            }
        } else if let Some(key) = self.override_action_key.lock().unwrap().clone() {
            if let ReqDecision::Await(ref mut w) = decision {
                if w.stage_id == policy::APPROVE {
                    w.action_key = Some(key);
                }
            }
        }
        let mut runs = self.runs.lock().unwrap();
        let ctx = runs.get(id).map(|(_, c)| c.clone()).unwrap();
        runs.insert(id.into(), (state, ctx));
        Advance {
            token: self.current(id),
            decision,
            remote_run_id: Some(id.into()),
        }
    }

    fn state(&self, token: &str) -> policy::State {
        self.runs.lock().unwrap()[run_of_token(token)].0.clone()
    }

    /// The latest token of run `id`.
    fn current(&self, id: &str) -> String {
        match self.turned.lock().unwrap().get(id) {
            Some(n) => format!("{id}#{}", n + 1),
            None => id.to_owned(),
        }
    }

    /// Every answer or receipt must bring the latest token the run got.
    fn check_token(&self, token: &str) {
        assert_eq!(token, self.current(run_of_token(token)), "an old token");
    }
}

/// A refusal of the server with a stable code.
fn refused(code: &str) -> WorkflowError {
    WorkflowError::coded(tamma_core::ErrorCode::InvalidRequest, code, "Refused.")
}

impl RequirementsBackend for FakeBrain {
    fn workflow_id(&self) -> &'static str {
        "desktop-requirements"
    }

    fn engine(&self) -> &'static str {
        "brain"
    }

    fn start(&self, run_id: &str, ctx: &RunContext, _: i64) -> Result<Advance> {
        self.record(json!({"start": run_id, "run_context": ctx}))?;
        let existing = self.by_client.lock().unwrap().get(run_id).cloned();
        if let Some(id) = existing {
            let state = self.state(&id);
            return Ok(self.advance(&id, state));
        }
        let id = format!("srv-{}", self.runs.lock().unwrap().len() + 1);
        self.by_client
            .lock()
            .unwrap()
            .insert(run_id.into(), id.clone());
        self.runs.lock().unwrap().insert(
            id.clone(),
            (
                policy::State::initial(policy::DEFAULT_WAIT_SECS),
                ctx.clone(),
            ),
        );
        let state = self.state(&id);
        Ok(self.advance(&id, state))
    }

    fn settles_ask(&self) -> bool {
        self.settles_ask.load(Ordering::SeqCst) && !self.header_off.load(Ordering::SeqCst)
    }

    fn resume(&self, _run_id: &str, token: &str) -> Result<Advance> {
        self.record(json!({"resume": token}))?;
        let state = self.state(token);
        if state.is_terminal() {
            return Ok(self.advance(run_of_token(token), state));
        }
        Err(refused("TAMMA_AI.STALE_STEP"))
    }

    fn next_step(
        &self,
        _run_id: &str,
        token: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &ReqReceipt,
        now_ms: i64,
    ) -> Result<Advance> {
        self.record(json!({"next_step": token, "step_seq": step_seq, "stage_id": stage_id, "receipt": receipt}))?;
        if receipt.settled_by.is_some() && self.rolled_back.load(Ordering::SeqCst) {
            self.header_off.store(true, Ordering::SeqCst);
            return Err(refused(tamma_workflows::requirements::SETTLED_BY_REFUSED));
        }
        let step = (run_of_token(token).to_owned(), step_seq);
        if let Some((first, answer)) = self.taken.lock().unwrap().get(&step) {
            if self.answers_gone.load(Ordering::SeqCst) {
                return Err(refused("TAMMA_AI.STALE_STEP"));
            }
            if first != receipt {
                return Err(refused(tamma_workflows::requirements::OTHER_RECEIPT_TAKEN));
            }
            return Ok(answer.clone());
        }
        self.check_token(token);
        let sent = receipt.clone();
        let token = run_of_token(token);
        let state = self.state(token);
        if state.stage != stage_id || state.steps + 1 != step_seq || state.pending.is_some() {
            return Ok(self.advance(token, state));
        }
        // Past its limit the server writes on stated assumptions, and it has no rule for what an
        // assessment calls new.
        let limit = self.round_limit.load(Ordering::SeqCst);
        let mut receipt = receipt.clone();
        if stage_id == policy::ASSESS {
            receipt.new_questions = (limit > 0 && state.rounds >= limit).then_some(false);
        }
        let settles = self.settles_ask.load(Ordering::SeqCst);
        assert!(
            receipt.settled_by.is_none() || settles,
            "a server that does not take settled_by refuses the receipt"
        );
        let settles = settles && !self.ignores_settled.load(Ordering::SeqCst);
        // Without a round limit the server asks whenever the assessment is unclear.
        if settles
            && matches!(
                receipt.verdict,
                Some(
                    tamma_workflows::requirements::Verdict::Clarify
                        | tamma_workflows::requirements::Verdict::Escalate
                )
            )
        {
            receipt.new_questions = Some(true);
        }
        let mut next = state.advance(&receipt, now_ms);
        if settles && receipt.settled_by.as_deref() == Some("answers") && !state.assumed {
            next.assumed = false;
            next.assumption_reason = None;
        }
        if settles
            && receipt.settled_by.as_deref() == Some("left_to_tamma")
            && next.stage == policy::WRITE
            && !state.assumed
        {
            next.assumption_reason = Some("left_to_tamma".into());
        }
        let silent = settles
            && stage_id == policy::ASK
            && next.stage == policy::WRITE
            && receipt.settled_by.is_none();
        if !silent {
            self.asked_again.lock().unwrap().remove(token);
        } else if self.asked_again.lock().unwrap().insert(token.into()) {
            next = policy::State {
                steps: state.steps + 1,
                ..state
            };
        } else {
            // The second one in a row: the person gets the server's own question.
            self.asked_again.lock().unwrap().remove(token);
            receipt.questions = vec![ReqQuestion {
                id: format!("r{}q1", state.rounds + 1),
                text: GENERAL_QUESTION.into(),
                options: Vec::new(),
            }];
            next = state.advance(&receipt, now_ms);
            next.pending.as_mut().unwrap().reason_code = "questions_unsettled".into();
        }
        let answer = self.advance(token, next);
        let settled = sent.settled_by.is_some();
        self.taken
            .lock()
            .unwrap()
            .insert(step, (sent, answer.clone()));
        if settled && self.lose_settled.swap(false, Ordering::SeqCst) {
            return Err(refused("TAMMA_AI.UNREACHABLE"));
        }
        Ok(answer)
    }

    fn respond(
        &self,
        run_id: &str,
        token: &str,
        wait_id: &str,
        choice: &str,
        answered_by: Option<&str>,
        _: i64,
    ) -> Result<Advance> {
        self.record(json!({"respond": token, "run_id": run_id, "wait_id": wait_id, "choice": choice, "answered_by": answered_by}))?;
        self.check_token(token);
        let token = run_of_token(token);
        let state = self.state(token);
        match &state.pending {
            Some(w)
                if w.wait_id == wait_id
                    && answered_by != Some("person")
                    && (w.reason_code == "questions_unsettled"
                        || self.keeps_for_person.load(Ordering::SeqCst)) =>
            {
                if w.reason_code == "questions_unsettled" && choice != "escalate" {
                    return Err(refused("approval_requires_user"));
                }
                *self.turned.lock().unwrap().entry(token.into()).or_default() += 1;
                Ok(self.advance(token, state))
            }
            Some(w) if w.wait_id == wait_id => {
                let next = state.apply_human_by(Some(choice), answered_by);
                Ok(self.advance(token, next))
            }
            _ => Ok(self.advance(token, state)),
        }
    }

    fn cancel(&self, token: &str) -> Result<Advance> {
        self.record(json!({"cancel": token}))?;
        let hold = self.cancel_hold.lock().unwrap().take();
        if let Some((arrived, go)) = hold {
            arrived.send(()).unwrap();
            go.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        }
        let state = self.state(token).cancel();
        Ok(self.advance(run_of_token(token), state))
    }

    fn active(&self, thread_id: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
        self.record(json!({"active": thread_id}))?;
        let runs = self.runs.lock().unwrap();
        Ok(Some(
            runs.iter()
                .filter(|(_, (s, c))| {
                    !s.is_terminal() && thread_id.is_none_or(|t| t == c.thread_id)
                })
                .map(|(id, (s, c))| {
                    let wait = match s.decision() {
                        ReqDecision::Await(mut w) => {
                            if self.drop_action_key.load(Ordering::SeqCst) {
                                w.action_key = None;
                            } else if let Some(k) = self.override_action_key.lock().unwrap().clone()
                            {
                                w.action_key = Some(k);
                            }
                            Some(w)
                        }
                        _ => None,
                    };
                    ActiveRun {
                        remote_run_id: id.clone(),
                        workflow_id: "desktop-requirements".into(),
                        stage_id: s.stage.clone(),
                        stage_label: policy::stage_label(&s.stage, wait.is_some()).into(),
                        waiting_for: if wait.is_some() { "human" } else { "step" }.into(),
                        wait,
                        round: s.rounds,
                        thread_id: Some(c.thread_id.clone()),
                        updated_at_ms: 0,
                    }
                })
                .collect(),
        ))
    }
}

// ---------------------------------------------------------------------------------------
// Harness helpers.

fn open(
    h: &Harness,
    model: &Arc<Model>,
    brain: Option<&Arc<FakeBrain>>,
    server_rounds: u32,
) -> Workflows {
    open_with_agent(h, model, brain, server_rounds, h.agent.clone())
}

fn open_with_agent(
    h: &Harness,
    model: &Arc<Model>,
    brain: Option<&Arc<FakeBrain>>,
    server_rounds: u32,
    agent: Arc<dyn Agent>,
) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.agent = agent;
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    let events = h.events.clone();
    let wf = Workflows::open(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    if let Some(b) = brain {
        b.round_limit.store(server_rounds, Ordering::SeqCst);
        wf.set_requirements_brain(b.clone());
    }
    wf
}

/// Starts gated work; returns (work id, requirements run id).
fn start(wf: &Workflows, request: &str) -> (String, String) {
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice export",
                "brief": request, "input": {"original_request": request},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "local:test",
        )
        .unwrap();
    let work = s["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(wf, &work);
    (work, run["run_id"].as_str().unwrap().to_owned())
}

fn run_of(wf: &Workflows, work: &str) -> Value {
    wf.requirements_list(json!({"open_only": false})).unwrap()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["work_workflow_id"] == work)
        .cloned()
        .unwrap()
}

fn get(wf: &Workflows, run: &str) -> Value {
    wf.requirements_get(json!({"run_id": run})).unwrap()
}

fn work_status(wf: &Workflows, work: &str) -> String {
    wf.workflow_status(json!({"workflow_id": work})).unwrap()["status"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn answer_all(wf: &Workflows, run: &str, text: &str) -> Value {
    let r = get(wf, run);
    let answers: Vec<Value> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| json!({"question_id": q["id"], "answer": text}))
        .collect();
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": answers}),
        "local:test",
    )
    .unwrap()
}

fn respond(wf: &Workflows, run: &str, choice: &str) -> Value {
    let r = get(wf, run);
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": choice}),
        "local:test",
    )
    .unwrap()
}

fn set_dial(wf: &Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn events(h: &Harness, prefix: &str) -> Vec<WorkflowEvent> {
    h.events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type.starts_with(prefix))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------------------

#[test]
fn a_vague_request_asks_then_writes_the_document_and_planning_reads_it() {
    for brain in [None, Some(FakeBrain::new())] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, brain.as_ref(), 3);
        set_dial(&wf, 0);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [
                {"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
                {"text": "Which format?", "options": ["CSV", "PDF"]},
            ]}),
        );
        let (work, run) = start(&wf, "Let people export invoices");

        // The questions wait in the flow's own sub-thread (never `orc:proj`); nothing of the work has run.
        let r = get(&wf, &run);
        assert_eq!(r["waiting_for_you"], true, "{r}");
        assert_eq!(r["stage"], "ask");
        assert_eq!(r["round"], 1);
        assert_eq!(r["thread_id"], work.as_str());
        assert_ne!(r["thread_id"], "orc:proj");
        assert_eq!(r["stage_label"], "Waiting for your answers");
        let questions = r["wait"]["questions"].as_array().unwrap();
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0]["text"], "Who can export invoices?");
        assert_eq!(questions[0]["options"], json!(["Admins", "Everyone"]));
        assert_eq!(work_status(&wf, &work), "waiting");
        assert!(
            h.agent.calls().is_empty(),
            "planning waits for the requirements"
        );
        let expected_engine = if brain.is_some() { "brain" } else { "local" };
        assert_eq!(r["engine"], expected_engine);

        // The answers become the document, which waits for approval.
        answer_all(&wf, &run, "Admins only, CSV");
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{r}");
        assert_eq!(r["waiting_for_you"], true);
        let doc = r["document"].as_str().unwrap();
        assert!(
            doc.contains("## Acceptance criteria") && doc.contains("AC-1"),
            "{doc}"
        );
        assert!(
            doc.contains("## Out of scope") && doc.contains("## Assumptions"),
            "{doc}"
        );
        assert!(model
            .last_prompt("incorporate")
            .contains("Answer: Admins only, CSV"));
        assert_eq!(
            model.stages(),
            ["assess", "ask", "incorporate", "assess", "write"]
        );
        // What each stage was given (ids and kinds only in the event).
        let kinds = |stage: &str| -> Vec<Vec<String>> {
            h.events_of(tamma_workflows::inputs::EVENT)
                .iter()
                .filter(|e| e["stage_key"] == stage)
                .map(|e| {
                    e["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|i| i["kind"].as_str().unwrap().to_owned())
                        .collect()
                })
                .collect()
        };
        let has = |stage: &str, turn: usize, want: &[&str]| {
            let all = kinds(stage);
            let got = all
                .get(turn)
                .unwrap_or_else(|| panic!("no {stage} turn {turn}: {all:?}"));
            for w in want {
                assert!(
                    got.iter().any(|k| k == w),
                    "{stage} ran without {w}: {got:?}"
                );
            }
        };
        has("assess", 0, &["request"]);
        has("ask", 0, &["request"]);
        has("incorporate", 0, &["request", "answers"]);
        has("assess", 1, &["request", "answers"]);
        has("write", 0, &["request", "answers"]);

        // Approved: the work plans from the document.
        set_dial(&wf, 100);
        respond(&wf, &run, "approve");
        let r = get(&wf, &run);
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["outcome_code"], "approved");
        let plan = h
            .agent
            .calls()
            .into_iter()
            .find(|c| c.document_type == tamma_workflows::documents::DocumentTypeKey::Plan)
            .expect("planning ran");
        // The document is one of the planner's inputs, not just brief text.
        let req = plan
            .inputs
            .iter()
            .find(|i| i.document_id == format!("requirements-{run}"))
            .expect("the approved requirements are a planner input");
        assert_eq!(
            req.document_type,
            tamma_workflows::documents::DocumentTypeKey::AcceptanceCriteria
        );
        let text = req.body.as_str().unwrap();
        assert!(
            text.contains("AC-1") && text.contains("Approved by the person."),
            "{text}"
        );
        assert!(plan.render_prompt().contains("## Acceptance criteria"));
        has("plan", 0, &["request", "answers", "requirements"]);
        let types: Vec<String> = events(&h, "REQUIREMENTS.")
            .iter()
            .map(|e| e.event_type.clone())
            .collect();
        for t in [
            "REQUIREMENTS.RUN.STARTED",
            "REQUIREMENTS.RUN.WAITING",
            "REQUIREMENTS.RUN.ANSWERED",
            "REQUIREMENTS.RUN.COMPLETED",
        ] {
            assert!(types.iter().any(|x| x == t), "{t} in {types:?}");
        }
        if let Some(b) = &brain {
            let id = r["remote_run_id"].as_str().unwrap();
            assert_eq!(b.state(id).stage, "complete");
        }
    }
}

/// Hold just the speculative reply. The real requirements driver and brief can keep going,
/// even when the provider takes time to react to cancellation.
#[derive(Debug)]
struct HeldPlanner {
    inner: Arc<ScriptedAgent>,
    on_begin: Arc<Hook>,
    reply: Mutex<mpsc::Receiver<()>>,
    events: mpsc::Sender<(&'static str, String)>,
}

impl Agent for HeldPlanner {
    fn begin_drive(&self, key: &str) {
        if key.starts_with("investigation-") {
            self.on_begin.run();
        }
    }

    fn run(&self, req: &AgentRequest) -> std::result::Result<AgentOutput, PortError> {
        let output = self.inner.run(req);
        if req.stage_id.as_deref() == Some("investigation") {
            self.events
                .send(("started", req.workflow_id.clone()))
                .unwrap();
            self.reply
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(30))
                .unwrap();
        }
        output
    }

    fn cancel(&self, key: &str) {
        let _ = self.events.send(("cancelled", key.into()));
    }

    fn end_drive(&self, key: &str) {
        let _ = self.events.send(("finished", key.into()));
    }
}

struct Investigation {
    on_begin: Arc<Hook>,
    reply: mpsc::Sender<()>,
    events: mpsc::Receiver<(&'static str, String)>,
}

impl Investigation {
    fn held_agent(h: &Harness) -> (Arc<HeldPlanner>, Self) {
        let (reply, hold) = mpsc::channel();
        let (send, events) = mpsc::channel();
        let on_begin = Arc::<Hook>::default();
        let agent = Arc::new(HeldPlanner {
            inner: h.agent.clone(),
            on_begin: on_begin.clone(),
            reply: Mutex::new(hold),
            events: send,
        });
        (
            agent,
            Self {
                on_begin,
                reply,
                events,
            },
        )
    }

    fn open(h: &Harness, model: &Arc<Model>) -> (Workflows, Self) {
        let (agent, investigation) = Self::held_agent(h);
        let wf = open_with_agent(h, model, None, 3, agent);
        set_dial(&wf, 0);
        // Stop after the brief is accepted, before implementation.
        h.faults.arm("workflow.stage.after_commit", 1);
        (wf, investigation)
    }

    fn started(&self) -> String {
        let (event, key) = self.events.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(event, "started");
        key
    }

    fn wait(&self, expected: &str, key: &str) {
        loop {
            let (event, id) = self.events.recv_timeout(Duration::from_secs(10)).unwrap();
            if id == key {
                assert_eq!(event, expected);
                return;
            }
        }
    }

    fn finish(&self, key: &str) {
        self.reply.send(()).unwrap();
        self.wait("finished", key);
    }
}

fn export_request(repo: &std::path::Path) -> Value {
    json!({
        "definition_id": "adl.issue-to-pr", "project_id": "proj", "repo_path": repo,
        "input": {"size": "small", "original_request": "Let people export invoices"},
        "requirements": {"origin": "chat"}, "command_id": "start-export",
        "test_command": ["cargo", "test"],
    })
}

fn assert_no_investigation_inputs(h: &Harness) {
    assert!(!h
        .events_of(tamma_workflows::inputs::EVENT)
        .iter()
        .any(|e| e["stage_key"] == "investigation"));
}

#[test]
fn the_brief_reuses_code_findings_gathered_while_requirements_are_open() {
    use tamma_workflows::documents::{examples, DocumentTypeKey as K};
    use tamma_workflows::inputs::EVENT;

    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    model.push("assess", vague());
    let (wf, investigation) = Investigation::open(&h, &model);
    let mut findings = examples::valid_example(K::Findings);
    findings["summary"] = json!("Invoice rows already have a CSV serializer in export.rs.");
    h.agent.push_body(K::Findings, findings.clone());
    let start = export_request(&repo);
    let started = wf.workflow_start(start.clone(), "local:test").unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    let run = started["requirements"]["run_id"].as_str().unwrap();
    assert_eq!(started["requirements"]["stage"], "ask");
    let key = investigation.started();
    assert_eq!(
        wf.workflow_start(start, "local:test").unwrap()["replayed"],
        true
    );

    let turns = h.events_of(EVENT);
    let readings: Vec<_> = turns
        .iter()
        .filter(|e| e["stage_key"] == "investigation")
        .collect();
    assert_eq!(readings.len(), 1, "investigate once before any answers");
    assert_eq!(readings[0]["workflow_id"], work);
    assert_eq!(readings[0]["counts"], json!({"request": 1}));
    assert!(h.events_of("WORKFLOW.INVESTIGATION.SAVED").is_empty());
    investigation.finish(&key);
    let saved = events(&h, "WORKFLOW.INVESTIGATION.SAVED");
    assert_eq!(saved.len(), 1);
    assert_eq!(wf.outbox_pending().unwrap(), 0);
    let event = &saved[0];
    assert_eq!(event.payload["workflow_id"], work);
    assert_eq!(event.payload["turn_id"], readings[0]["turn_id"]);
    assert_eq!(event.payload["status"], "waiting");
    assert_eq!(event.payload["output_bytes"], findings.to_string().len());
    let wire = serde_json::to_string(event).unwrap();
    assert!(!wire.contains("export.rs"));
    assert!(!wire.contains("Let people export invoices"));
    let store = tamma_store::Store::open_at(
        &h.base.join("events.db"),
        &h.base.join("blobs"),
        tamma_store::StoreConfig::default(),
    )
    .unwrap();
    let append = || {
        store
            .append(tamma_workflows::events::store_request(event).unwrap())
            .unwrap()
    };
    assert!(!append().replayed);
    assert!(append().replayed);
    assert_eq!(status(&wf, work)["outputs"]["investigation"], findings);
    assert_eq!(
        status(&wf, work)["outputs"]["investigation_oid"],
        git(&repo, &["rev-parse", "HEAD"]).trim()
    );
    let calls = h.agent.calls();
    assert_eq!(calls.len(), 1, "the brief still waits for approval");
    let probe = &calls[0];
    assert_eq!(probe.workflow_id, key);
    assert_eq!(probe.role, "planner");
    assert_eq!(probe.document_type, K::Findings);
    assert_ne!(
        probe.workflow_id,
        model.turns.lock().unwrap()[0].workflow_id
    );
    assert_eq!(probe.cwd.as_ref(), Some(&repo));
    assert!(!probe.approval_policy.worktree_edits);
    assert!(!probe.approval_policy.declared_checks);
    assert!(probe.approval_policy.commands.is_empty());
    assert!(!probe.approval_policy.scratch_dir.as_ref().unwrap().exists());
    assert!(!probe.may_ask_person);
    assert!(probe.inputs.is_empty());
    assert!(probe.render_prompt().contains("Let people export invoices"));

    // The findings survive a restart while the workflow is waiting on the person.
    drop(wf);
    let wf = open(&h, &model, None, 3);
    answer_all(&wf, run, "Admins only, CSV");
    set_dial(&wf, 100);
    respond(&wf, run, "approve");
    let calls = h.agent.calls();
    let brief = calls
        .iter()
        .find(|c| c.document_type == K::WorkBrief)
        .expect("the brief ran");
    let prompt = brief.render_prompt();
    assert!(prompt.contains("<tamma-investigation untrusted=\"true\">"));
    assert!(prompt.contains(findings["summary"].as_str().unwrap()));
    assert!(prompt.contains("Admins only, CSV"));
    assert!(prompt.contains("## Acceptance criteria"));
    assert!(prompt.contains("Reuse"));
    let events = h.events_of(EVENT);
    let inputs = events.iter().find(|e| e["stage_key"] == "brief").unwrap();
    assert_eq!(inputs["counts"]["investigation"], 1);
    assert!(!events.iter().any(|e| e.to_string().contains("export.rs")));
    assert!(status(&wf, work)["accepted"]["brief"].is_string());
}

#[test]
fn saved_investigation_is_withheld_when_reopened_without_a_workspace() {
    let (mut h, repo) = Harness::new().with_git();
    let model = Model::new();
    let (wf, investigation) = Investigation::open(&h, &model);
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    let run = started["requirements"]["run_id"].as_str().unwrap();
    investigation.finish(&investigation.started());
    drop(wf);

    // The daemon can reopen the workflow database even if the workspace registry fails to open.
    h.workspace = None;
    let wf = open(&h, &model, None, 3);
    let outputs = &status(&wf, work)["outputs"];
    assert!(outputs["investigation"].is_object());
    assert_eq!(
        outputs["investigation_oid"],
        git(&repo, &["rev-parse", "HEAD"]).trim()
    );
    set_dial(&wf, 100);
    respond(&wf, run, "approve");

    let calls = h.agent.calls();
    let brief = calls
        .iter()
        .find(|c| c.document_type == tamma_workflows::documents::DocumentTypeKey::WorkBrief)
        .expect("the brief ran");
    assert_eq!(brief.cwd.as_ref(), Some(&repo));
    assert!(!brief.render_prompt().contains("tamma-investigation"));
    let inputs = h.events_of(tamma_workflows::inputs::EVENT);
    let brief = inputs.iter().find(|e| e["stage_key"] == "brief").unwrap();
    assert!(brief["counts"]["investigation"].is_null());
    assert!(status(&wf, work)["accepted"]["brief"].is_string());
}

#[test]
fn an_outbox_error_rolls_back_the_findings_without_blocking_the_brief() {
    let (h, repo) = Harness::new().with_git();
    let (wf, investigation) = Investigation::open(&h, &Model::new());
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    let run = started["requirements"]["run_id"].as_str().unwrap();
    let key = investigation.started();
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_findings_event BEFORE INSERT ON outbox
             WHEN NEW.event_type = 'WORKFLOW.INVESTIGATION.SAVED'
             BEGIN SELECT RAISE(ABORT, 'outbox write failed'); END;",
        )
        .unwrap();
    investigation.finish(&key);
    assert!(status(&wf, work)["outputs"]["investigation"].is_null());
    assert!(h.events_of("WORKFLOW.INVESTIGATION.SAVED").is_empty());
    set_dial(&wf, 100);
    respond(&wf, run, "approve");
    assert!(status(&wf, work)["accepted"]["brief"].is_string());
}

#[test]
fn failed_invalid_or_late_investigations_leave_the_normal_brief_intact() {
    use tamma_workflows::documents::{
        examples, validate_body, DocumentTypeKey as K, ReferenceSets,
    };
    use tamma_workflows::ports::Scripted;

    let mut oversized = examples::valid_example(K::Findings);
    oversized["summary"] = json!("a".repeat(6000));
    for finding in oversized["findings"].as_array_mut().unwrap() {
        finding["detail"] = json!("b".repeat(6000));
    }
    assert!(validate_body(K::Findings, &oversized, &ReferenceSets::default()).ok);
    assert!(oversized.to_string().len() > 16 * 1024);
    for reply in [
        Some(Scripted::Fail(PortError::fatal("offline"))),
        Some(Scripted::Body(json!({"findings": "malformed"}))),
        Some(Scripted::Body(oversized)),
        None, // A valid reply that only arrives after the brief.
    ] {
        let (h, repo) = Harness::new().with_git();
        let (wf, investigation) = Investigation::open(&h, &Model::new());
        let late = reply.is_none();
        if let Some(reply) = reply {
            h.agent.push(K::Findings, reply);
        }
        let started = wf
            .workflow_start(export_request(&repo), "local:test")
            .unwrap();
        let work = started["workflow_id"].as_str().unwrap();
        let run = started["requirements"]["run_id"].as_str().unwrap();
        let key = investigation.started();
        if !late {
            investigation.finish(&key);
        }

        set_dial(&wf, 100);
        respond(&wf, run, "approve");
        assert!(status(&wf, work)["accepted"]["brief"].is_string());
        if late {
            investigation.wait("cancelled", &key);
            investigation.finish(&key);
        }
        assert!(status(&wf, work)["outputs"]["investigation"].is_null());
        assert!(h.events_of("WORKFLOW.INVESTIGATION.SAVED").is_empty());
        let calls = h.agent.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].document_type, K::WorkBrief);
        assert!(calls[1].render_prompt().contains("## Acceptance criteria"));
        assert!(!calls[1].brief.contains("preliminary code findings"));
        assert!(!calls[1].brief.contains("tamma-investigation"));
    }
}

#[test]
fn an_investigation_requires_a_finished_tutorial_and_a_workspace() {
    for tutorial_finished in [false, true] {
        let (h, repo) = Harness::new().with_git();
        let (agent, investigation) = Investigation::held_agent(&h);
        // Registration is synchronous, even though the Git and provider calls are not.
        investigation
            .on_begin
            .set(|| panic!("unexpected investigation"));
        let mut cfg = h.config();
        cfg.ports.agent = agent;
        cfg.ports.requirements = Model::new();
        if tutorial_finished {
            cfg.ports.workspace = None;
        }
        let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
        wf.confirm_caller_test_commands_for_tests();
        if tutorial_finished {
            h.seed_finished_tutorial();
        }
        let started = wf
            .workflow_start(export_request(&repo), "local:test")
            .unwrap();
        assert!(started["requirements"]["run_id"].is_string());
    }
}

#[test]
fn workflow_cancellation_at_registration_stops_the_investigation_even_if_the_gate_cannot_cancel() {
    let (h, repo) = Harness::new().with_git();
    let (wf, investigation) = Investigation::open(&h, &Model::new());
    let wf = Arc::new(wf);
    // Simulate a failure of the separate requirements cancellation transaction.
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_gate_cancel BEFORE INSERT ON outbox
             WHEN NEW.event_type = 'REQUIREMENTS.RUN.CANCELLED'
             BEGIN SELECT RAISE(ABORT, 'cannot cancel requirements'); END;",
        )
        .unwrap();
    let events = h.events.clone();
    let weak = Arc::downgrade(&wf);
    investigation.on_begin.set(move || {
        let work = events
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.event_type == "WORKFLOW.RUN.STARTED")
            .unwrap()
            .payload["workflow_id"]
            .clone();
        weak.upgrade()
            .unwrap()
            .workflow_cancel(json!({"workflow_id": work}), "local:test")
            .unwrap();
    });
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    assert_eq!(started["status"], "cancelled");
    let key = format!("investigation-{}", started["workflow_id"].as_str().unwrap());
    investigation.wait("cancelled", &key);
    investigation.wait("finished", &key);
    assert_no_investigation_inputs(&h);
    assert!(h.agent.calls().is_empty());
}

#[test]
fn an_investigation_cannot_publish_into_a_reopened_workflow() {
    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    let (wf, investigation) = Investigation::open(&h, &model);
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    let key = investigation.started();
    let scratch = h.config().dir.join("runs").join(&key).join("tmp");
    drop(wf);
    let wf = open(&h, &model, None, 3);
    assert!(scratch.is_dir(), "startup preserves active scratch folders");
    investigation.finish(&key);
    assert!(!scratch.exists());
    assert!(status(&wf, work)["outputs"]["investigation"].is_null());
    assert!(h.events_of("WORKFLOW.INVESTIGATION.SAVED").is_empty());
}

#[test]
fn changing_the_live_folder_during_the_investigation_discards_the_reply() {
    for commit in [false, true] {
        let (h, repo) = Harness::new().with_git();
        let (wf, investigation) = Investigation::open(&h, &Model::new());
        let started = wf
            .workflow_start(export_request(&repo), "local:test")
            .unwrap();
        let work = started["workflow_id"].as_str().unwrap();
        let key = investigation.started();
        std::fs::write(repo.join("README.md"), "new state").unwrap();
        if commit {
            git(&repo, &["commit", "-qam", "updated", "--no-verify"]);
        }
        investigation.finish(&key);
        assert!(status(&wf, work)["outputs"]["investigation"].is_null());
        assert!(h.events_of("WORKFLOW.INVESTIGATION.SAVED").is_empty());
    }
}

#[test]
fn a_repeated_brief_drops_the_investigation_if_its_checkout_has_changed() {
    use tamma_workflows::documents::{examples, DocumentTypeKey as K};
    let (h, repo) = Harness::new().with_git();
    let (wf, investigation) = Investigation::open(&h, &Model::new());
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    investigation.finish(&investigation.started());
    let mut brief = examples::valid_example(K::WorkBrief);
    brief["plan"]["acceptanceTests"] = json!([{"criterion": "AC-1", "test": "ac1_is_met"}]);
    brief["ambiguity"] = json!({
        "score": 0.75, "threshold": 0.5, "recommendation": "clarify",
        "ambiguities": [{"id": "amb-q1", "kind": "requirement", "impact": "high",
            "description": "Which columns should be included?"}]
    });
    h.agent.push_body(K::WorkBrief, brief);
    set_dial(&wf, 100);
    respond(
        &wf,
        started["requirements"]["run_id"].as_str().unwrap(),
        "approve",
    );
    let task = pending_task(&wf, work);
    assert_eq!(task["kind"], "clarification");
    let first = &h.agent.calls()[1];
    assert!(first.brief.contains("tamma-investigation"));
    std::fs::write(first.cwd.as_ref().unwrap().join("README.md"), "changed").unwrap();
    let stopped = wf
        .task_respond(
            json!({
                "task_id": task["task_id"], "expected_revision": task["revision"],
                "command_id": "include-columns", "response": "accept",
                "answers": [{"questionId": "amb-q1", "answer": "Include every column."}]
            }),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(stopped.stable_code(), Some("FAULT.INJECTED"));
    assert!(status(&wf, work)["accepted"]["brief"].is_string());
    let calls = h.agent.calls();
    assert_eq!(calls[2].document_type, K::WorkBrief);
    assert!(!calls[2].render_prompt().contains("tamma-investigation"));
    let turns = h.events_of(tamma_workflows::inputs::EVENT);
    let last = turns.iter().rfind(|e| e["stage_key"] == "brief").unwrap();
    assert!(last["counts"]["investigation"].is_null());
}

#[test]
fn an_investigation_checks_git_settings_before_running_status_in_the_live_folder() {
    for setting in ["filter.test.clean", "filter.test.smudge", "core.fsmonitor"] {
        let (mut h, repo) = Harness::new().with_git();
        let ws = h.workspace.as_ref().unwrap();
        // The runner disables the repository's fsmonitor. Supply our own marker only to
        // the workspace's Git commands and prove that its status probe trips it.
        // In clean_head, status is the only workspace Git command before head().
        let marker = repo.join(".git/status-called");
        let probe = ws.git().with_defaults([
            "-c",
            "core.fsmonitor=echo checked >.git/status-called; exit 1",
        ]);
        let workspace = tamma_git::Workspace::open_with(probe, ws.config().clone()).unwrap();
        assert!(!workspace.is_dirty(&repo).unwrap());
        std::fs::remove_file(&marker).expect("the control git status should create the marker");
        h.workspace = Some(Arc::new(workspace));
        git(&repo, &["config", setting, "cat"]);

        let (wf, investigation) = Investigation::open(&h, &Model::new());
        let started = wf
            .workflow_start(export_request(&repo), "local:test")
            .unwrap();
        let work = started["workflow_id"].as_str().unwrap();
        investigation.wait("finished", &format!("investigation-{work}"));
        assert!(!marker.exists(), "ran git status with {setting}");
        assert!(h.agent.calls().is_empty(), "started a turn with {setting}");
        assert_no_investigation_inputs(&h);
    }
}

#[test]
fn an_investigation_starting_after_approval_skips_the_turn_and_its_input_record() {
    let (h, repo) = Harness::new().with_git();
    let (wf, investigation) = Investigation::open(&h, &Model::new());
    let wf = Arc::new(wf);
    // By the time the worker can dispatch, the run is waiting again at a later gate.
    let weak = Arc::downgrade(&wf);
    investigation.on_begin.set(move || {
        let wf = weak.upgrade().unwrap();
        let runs = wf.requirements_list(json!({})).unwrap();
        let run = runs["runs"][0]["run_id"].as_str().unwrap();
        wf.requirements_drive(run).unwrap();
        respond(&wf, run, "approve");
        assert_eq!(get(&wf, run)["status"], "completed");
    });
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    assert_eq!(started["status"], "waiting");
    let key = format!("investigation-{work}");
    investigation.wait("cancelled", &key);
    investigation.wait("finished", &key);
    assert!(!h
        .agent
        .calls()
        .iter()
        .any(|req| req.stage_id.as_deref() == Some("investigation")));
    assert_no_investigation_inputs(&h);
}

#[test]
fn a_dirty_project_skips_the_investigation_and_keeps_the_normal_brief() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("export.rs"), "untracked").unwrap();
    let (wf, investigation) = Investigation::open(&h, &Model::new());
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    investigation.wait("finished", &format!("investigation-{work}"));
    assert!(h.agent.calls().is_empty());
    assert_no_investigation_inputs(&h);
    set_dial(&wf, 100);
    respond(
        &wf,
        started["requirements"]["run_id"].as_str().unwrap(),
        "approve",
    );
    assert!(status(&wf, work)["accepted"]["brief"].is_string());
    assert!(!h.agent.calls()[0].brief.contains("tamma-investigation"));
}

#[test]
fn cancelling_requirements_stops_the_investigation_and_discards_its_late_reply() {
    let (h, repo) = Harness::new().with_git();
    let (wf, investigation) = Investigation::open(&h, &Model::new());
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    let key = investigation.started();
    wf.requirements_cancel(
        json!({"run_id": started["requirements"]["run_id"]}),
        "local:test",
    )
    .unwrap();
    investigation.wait("cancelled", &key);
    investigation.finish(&key);
    let run = status(&wf, work);
    assert_eq!(run["status"], "cancelled");
    assert!(run["outputs"]["investigation"].is_null());
    assert!(h.events_of("WORKFLOW.INVESTIGATION.SAVED").is_empty());
    assert_eq!(h.agent.calls().len(), 1);
}

#[test]
fn the_fast_path_without_a_requirements_gate_starts_with_the_normal_brief() {
    use tamma_workflows::documents::DocumentTypeKey as K;

    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let mut start = export_request(&repo);
    start.as_object_mut().unwrap().remove("requirements");
    start["wait"] = json!(false);
    let started = wf.workflow_start(start, "local:test").unwrap();
    h.faults.arm("workflow.stage.after_commit", 1);
    let work = started["workflow_id"].as_str().unwrap();
    assert_eq!(
        wf.drive(work).unwrap_err().stable_code(),
        Some("FAULT.INJECTED")
    );
    let calls = h.agent.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].document_type, K::WorkBrief);
    assert!(!calls[0].brief.contains("tamma-investigation"));
    assert_no_investigation_inputs(&h);
}

/// The plan reviewer reads what the plan was made from: the approved requirements and
/// acceptance criteria, the findings and the ambiguity assessment; the stored review records
/// those documents as its inputs. Requirements approved by the automation level say so.
#[test]
fn the_plan_reviewer_reads_the_approved_requirements_findings_and_ambiguity() {
    use tamma_workflows::documents::DocumentTypeKey as K;
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    assert_eq!(get(&wf, &run)["status"], "completed");
    let calls = h.agent.calls();
    let plan = calls.iter().find(|c| c.document_type == K::Plan).unwrap();
    let review = calls
        .iter()
        .find(|c| {
            c.document_type == K::Review
                && c.inputs.first().is_some_and(|i| i.document_type == K::Plan)
        })
        .expect("the plan was reviewed");
    let requirements = format!("requirements-{run}");
    for call in [plan, review] {
        let input = call
            .inputs
            .iter()
            .find(|i| i.document_id == requirements)
            .unwrap_or_else(|| panic!("{:?} turn lacks the requirements", call.document_type));
        let text = input.body.as_str().unwrap();
        assert!(
            text.contains("AC-1: An admin can export invoices as CSV."),
            "{text}"
        );
        assert!(
            text.contains("Approved by the orchestrator")
                && text.contains("automation level, not read by the person"),
            "{text}"
        );
    }
    let kinds: Vec<K> = review.inputs.iter().map(|i| i.document_type).collect();
    assert_eq!(kinds[0], K::Plan, "the subject comes first: {kinds:?}");
    for k in [K::AcceptanceCriteria, K::Findings, K::AmbiguityAssessment] {
        assert!(kinds.contains(&k), "{k:?} in {kinds:?}");
    }
    let docs = wf
        .document_list(json!({"workflow_id": work, "limit": 100}))
        .unwrap();
    let docs = docs["documents"].as_array().unwrap();
    let id_of = |t: &str| {
        docs.iter()
            .find(|d| d["envelope"]["documentType"] == t)
            .map(|d| d["envelope"]["documentId"].as_str().unwrap().to_owned())
            .unwrap_or_else(|| panic!("no {t} document"))
    };
    let stored = docs
        .iter()
        .find(|d| d["envelope"]["documentType"] == "review")
        .expect("the review is stored");
    let inputs: Vec<&str> = stored["envelope"]["inputIds"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for t in ["plan", "findings", "ambiguity-assessment"] {
        assert!(inputs.contains(&id_of(t).as_str()), "{t} in {inputs:?}");
    }
}

#[test]
fn a_clear_request_skips_the_questions() {
    for brain in [None, Some(FakeBrain::new())] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, brain.as_ref(), 3);
        set_dial(&wf, 100);
        let (work, run) = start(
            &wf,
            "Add a CSV export button to the invoices page for admins",
        );
        let r = get(&wf, &run);
        assert_eq!(r["status"], "completed", "{r}");
        let answered = events(&h, "REQUIREMENTS.RUN.ANSWERED");
        assert_eq!(
            answered.last().unwrap().payload["answeredBy"],
            "orchestrator",
            "{answered:?}"
        );
        assert_eq!(model.stages(), ["assess", "write"], "no questions");
        assert_eq!(r["assumed"], false);
        assert!(events(&h, "REQUIREMENTS.RUN.WAITING")
            .iter()
            .all(|e| e.payload["kind"] != "question"));
        assert_ne!(work_status(&wf, &work), "waiting");
    }
}

#[test]
fn a_follow_up_round_comes_only_when_the_answers_open_a_new_question() {
    // Resolved answers: one round, then the document.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push("assess", vague());
    let (_, run) = start(&wf, "Let people export invoices");
    answer_all(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["round"], 1);

    // Answers that open a real new question: a second round.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
        "remainingAmbiguities": ["Should exports include archived invoices?"], "resolved": false}),
    );
    model.push(
        "assess",
        assessed(&[("Should exports include archived invoices?", "medium")]),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Who can export?"}]}),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "Who can export?"},
            {"text": "Include archived invoices?", "options": ["Yes", "No"]},
        ]}),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    answer_all(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["round"], 2);
    let qs = r["wait"]["questions"].as_array().unwrap();
    assert_eq!(
        qs.len(),
        1,
        "an asked question is never asked again: {qs:?}"
    );
    assert_eq!(qs[0]["text"], "Include archived invoices?");
    answer_all(&wf, &run, "No");
    assert_eq!(get(&wf, &run)["stage"], "approve");
}

#[test]
fn a_point_worded_as_before_is_not_asked_twice_and_stays_open_in_the_document() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
        "remainingAmbiguities": ["Should exports include archived invoices?"], "resolved": false}),
    );
    model.push("assess", vague());
    let (_, run) = start(&wf, "Let people export invoices");
    answer_all(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["round"], 1, "the same question is not asked again");
    assert_eq!(r["assumed"], true);
    assert_eq!(r["assumption_reason"], "no_new_questions");
    // The unanswered point is not settled by a reading: it stays open, for the person.
    assert!(model
        .last_prompt("write")
        .contains("Do not settle them: list each under openPoints"));
    let doc = r["document"].as_str().unwrap();
    // No filler sentence stands in for a decision under assumptions.
    assert!(doc.contains("## Assumptions\n\n- None"), "{doc}");
    assert!(doc.contains("## Open points"), "{doc}");
    // The point the last assessment found, which no answer settles.
    assert!(doc.contains("- Ask who may export."), "{doc}");
    assert!(!doc.contains("most likely reading"), "{doc}");
}

/// #1109 re-review (Fable, blocker 1): the last assessment is still vague, and
/// its point is the question the person already answered ("use your judgment"). The
/// person is not asked it again: Tamma's own choice, with the answer that left it open,
/// stands in the document, whether the writer moved the point to assumptions or kept it listed with
/// its decision, as the send-back asks.
#[test]
fn an_answered_point_the_last_assessment_repeats_is_tammas_decision() {
    const SEED: &str = "Who may export?";
    for listed in [false, true] {
        let case = if listed { "listed" } else { "moved" };
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 1);
        set_dial(&wf, 0);
        model.push("assess", vague());
        model.push("ask", json!({"phase": "questions", "questions": [SEED]}));
        model.push(
            "incorporate",
            json!({"phase": "resolution", "clarifiedRequirement": "Export invoices.",
            "remainingAmbiguities": ["Who may export?"], "resolved": false}),
        );
        model.push("assess", assessed(&[(SEED, "medium")]));
        let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
        let write = |assumptions: Value, open_points: Value| {
            json!({"issueId": "local", "summary": "Invoice export.",
                "criteria": [{"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": asks}],
                "outOfScope": [], "assumptions": assumptions, "openPoints": open_points})
        };
        let decision = json!({"about": SEED, "chose": "Admins and accountants may export",
            "keeps_existing": true, "why": "The person left it to Tamma", "ask_id": "r1q1"});
        let open = json!([SEED]);
        if listed {
            model.push("write", write(json!([]), open.clone()));
            model.push("write", write(json!([decision]), open));
        } else {
            model.push("write", write(json!([decision]), json!([])));
        }
        let (_, run) = start(&wf, "Let people export invoices");
        answer_all(&wf, &run, "No preference, use your judgment");
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "case={case}");
        assert_eq!(r["round"], 1, "case={case}");
        assert_eq!(r["assumption_reason"], "no_new_questions", "case={case}");
        let doc = r["document"].as_str().unwrap();
        assert!(
            !doc.contains("## Open points"),
            "case={case}: not asked again"
        );
        assert!(
            doc.contains(
                "Admins and accountants may export (Tamma's own choice, not the person's: asked"
            ),
            "case={case}"
        );
        let writes = model.stages().iter().filter(|s| *s == "write").count();
        assert_eq!(writes, if listed { 2 } else { 1 }, "case={case}");
        if listed {
            assert!(
                model
                    .last_prompt("write")
                    .contains("Take each of them out of openPoints"),
                "case={case}"
            );
        }
    }
}

/// #1109 re-review (Fable, blocker 2): a writer that gives the same reply every time, which a
/// deferring assumption and an answered point each send back. Each reason sends it back once: the
/// third call writes the document, with both points open for the person. Before, the two notes
/// took turns until the provider gave up (about 32 calls, then "Check the accounts in
/// Settings").
#[test]
fn a_writer_that_repeats_its_reply_is_sent_back_once_per_reason() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let point = "Should admins also export archived invoices?";
    model.push("ask", json!({"phase": "questions", "questions": [point]}));
    model.push("assess", assessed(&[(point, "medium")]));
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    let reply = json!({"issueId": "local", "summary": "Invoice export.",
        "criteria": [{"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": asks}],
        "outOfScope": [], "assumptions": ["The file format is to be decided."],
        "openPoints": [point]});
    for _ in 0..40 {
        model.push("write", reply.clone());
    }
    let (_, run) = start(&wf, "Let people export invoices");
    answer_all(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(
        model.stages().iter().filter(|s| *s == "write").count(),
        3,
        "one write, and one again per reason"
    );
    let doc = r["document"].as_str().unwrap();
    assert!(doc.contains("## Open points"), "{doc}");
    assert!(
        doc.contains(point) && doc.contains("to be decided"),
        "both stay open for the person: {doc}"
    );
    let sent: Vec<String> = h
        .events_of("REQUIREMENTS.RUN.STEPPED")
        .into_iter()
        .filter(|e| e["runId"] == run.as_str() && e["stage"] == "write")
        .filter_map(|e| e["sentBack"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(sent, ["deferred_assumptions", "linked_open_points"]);
}

/// Replay of a run that went to planning without asking anything: the assessment scored the
/// request below the threshold while listing open decisions that change the tested
/// behaviour. Those decisions now wait for the person as questions, even at the highest
/// automation level, and only the person can answer them.
#[test]
fn decisions_that_change_the_tested_behaviour_go_to_the_person_at_any_automation_level() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push(
        "assess",
        json!({"score": 0.3, "confidence": 0.7, "rationale": "Mostly clear.", "ambiguities": [
            {"type": "missing", "description": "The rounding rule is not given.", "severity": "high",
             "recommendation": "Decide how converted amounts are rounded."},
            {"type": "implicit", "description": "Whether parts must add up to the total.", "severity": "medium",
             "recommendation": "Decide how parts are kept equal to the total."},
            {"type": "vague", "description": "The label wording.", "severity": "low",
             "recommendation": "Pick a label."}
        ]}),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "How are converted amounts rounded?", "options": ["Half up to the cent"]},
            {"text": "How do parts stay equal to the total?", "options": ["Largest remainder"]}
        ]}),
    );
    let (work, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert_eq!(r["wait"]["questions"].as_array().unwrap().len(), 2);
    assert_eq!(work_status(&wf, &work), "waiting");
    assert!(h.agent.calls().is_empty(), "nothing is planned on a guess");
    assert!(model
        .last_prompt("ask")
        .contains("Decide how converted amounts are rounded."));
    // An agent cannot answer for the person.
    let wait_id = r["wait"]["wait_id"].clone();
    let by_agent = wf.requirements_respond(
        json!({"run_id": run, "wait_id": wait_id, "choice": "answer",
               "answers": [{"question_id": "r1q1", "answer": "Half up"}]}),
        "agent:orchestrator",
    );
    assert!(by_agent.is_err(), "{by_agent:?}");
    // The person's answers settle them; the document is written from the answers, not on
    // assumptions, so the automation level may approve it.
    answer_all(
        &wf,
        &run,
        "Half up to the cent; the last part takes the remainder",
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["assumed"], false);
    assert!(model
        .last_prompt("write")
        .contains("Answer: Half up to the cent; the last part takes the remainder"));
}

/// The writer settling a point on its own reading (an assumption in the document) does not get
/// approved by automation either; a person who chose to skip the questions keeps it.
/// The cell's own requirements flow asks with no deadline and marks nothing: automation
/// approves at the dial as before. A wait it marked for the Orchestrator takes an answer on
/// the person's behalf only for a marked choice, refused here before any request otherwise;
/// the person still answers it.
#[test]
fn on_tamma_ai_automation_answers_a_wait_with_no_deadline_only_as_its_marks_allow() {
    let written = json!({"issueId": "local", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
        "summary": "Invoice export.", "outOfScope": [], "assumptions": []});
    let responds = |b: &FakeBrain| {
        b.received
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains(r#""respond""#))
            .count()
    };
    for (marks, no_deadline, automated) in [
        (vec![], true, true),
        (vec![policy::CHOICE_CHANGE], true, false),
        (vec![policy::CHOICE_APPROVE], true, true),
        // A deadline keeps the cell's own fallback, so the dial still answers.
        (vec![policy::CHOICE_CHANGE], false, true),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let b = FakeBrain::new();
        b.no_deadline.store(no_deadline, Ordering::SeqCst);
        *b.marks.lock().unwrap() = marks.clone();
        let wf = open(&h, &model, Some(&b), 3);
        set_dial(&wf, 100);
        model.push("write", written.clone());
        let (_, run) = start(
            &wf,
            "Add a CSV export button to the invoices page for admins",
        );
        let r = get(&wf, &run);
        if automated {
            assert_eq!(r["status"], "completed", "{marks:?}: {r}");
            assert_eq!(responds(&b), 1, "{marks:?}");
            continue;
        }
        assert_eq!(r["stage"], "approve", "{marks:?}: {r}");
        assert_eq!(r["waiting_for_you"], true, "{marks:?}: {r}");
        assert!(r["wait"]["expires_at_ms"].is_null(), "{r}");
        assert_eq!(responds(&b), 0, "{marks:?}");
        let wait_id = r["wait"]["wait_id"].as_str().unwrap().to_owned();
        assert!(wf
            .requirements_answer_as_orchestrator_for_tests(&run, &wait_id, policy::CHOICE_APPROVE)
            .is_err());
        assert_eq!(responds(&b), 0, "a refused answer reached Tamma AI");
        respond(&wf, &run, policy::CHOICE_APPROVE);
        assert_eq!(get(&wf, &run)["status"], "completed");
        assert_eq!(responds(&b), 1);
    }
}

/// A raised dial on recovery approves a held wait only as its marks allow: with no deadline
/// and only `change` marked, the approval stays the person's.
#[test]
fn recovery_approves_a_marked_wait_with_no_deadline_only_for_a_marked_approve() {
    for (marks, approved) in [
        (vec![], true),
        (vec![policy::CHOICE_CHANGE], false),
        (vec![policy::CHOICE_APPROVE], true),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let brain = FakeBrain::new();
        brain.no_deadline.store(true, Ordering::SeqCst);
        *brain.marks.lock().unwrap() = marks.clone();
        let wf = open(&h, &model, Some(&brain), 3);
        set_dial(&wf, 40);
        let (_, run) = start(
            &wf,
            "Add a CSV export button to the invoices page for admins",
        );
        let before = get(&wf, &run);
        assert_eq!(before["stage"], "approve", "{marks:?}: {before}");
        assert_eq!(before["waiting_for_you"], true, "{marks:?}: {before}");
        set_dial(&wf, 100);
        wf.requirements_resume(json!({})).unwrap();
        let after = get(&wf, &run);
        let responds = brain
            .received
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains(r#""respond""#))
            .count();
        if approved {
            assert_eq!(after["status"], "completed", "{marks:?}: {after}");
            assert_eq!(responds, 1, "{marks:?}");
        } else {
            assert_eq!(after["stage"], "approve", "{marks:?}: {after}");
            assert_eq!(after["waiting_for_you"], true, "{marks:?}: {after}");
            assert_eq!(responds, 0, "a refused answer reached Tamma AI");
        }
    }
}

#[test]
fn automation_approves_only_requirements_without_assumptions_unless_the_person_skipped() {
    let written = |assumptions: Value| {
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "summary": "Invoice export.", "outOfScope": [], "assumptions": assumptions})
    };
    // A clear request, but the writer assumes something: the person approves.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push(
        "write",
        written(json!(["Totals round half up to the cent."])),
    );
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert_eq!(work_status(&wf, &work), "waiting");

    // The person skips the questions: the open points are Tamma's to settle, so automation
    // approves an assumption that keeps existing behaviour. One that changes it, or does not
    // say (the older one-line shape), is not handed over by a skip: the person approves.
    let skipped = |assumption: Value| {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 100);
        model.push("assess", vague());
        model.push("write", written(json!([assumption])));
        let (_, run) = start(&wf, "Let people export invoices");
        assert_eq!(get(&wf, &run)["stage"], "ask");
        respond(&wf, &run, "proceed");
        let r = get(&wf, &run);
        assert_eq!(r["assumption_reason"], "user_skipped", "{r}");
        r
    };
    let keeps = skipped(json!({"about": "Who can export?", "chose": "Admins only.",
        "keeps_existing": true, "why": "Only admins see invoices today"}));
    assert_eq!(keeps["status"], "completed", "{keeps}");
    let unknown = skipped(json!("Admins only."));
    let changes = skipped(json!({"about": "Who can export?", "chose": "Everyone.",
        "keeps_existing": false, "changes": "Non-admins see invoices", "why": "No preference"}));
    for r in [unknown, changes] {
        assert_eq!(r["status"], "active", "{r}");
        assert_eq!(r["stage"], "approve", "{r}");
        assert_eq!(r["waiting_for_you"], true, "{r}");
    }
}

/// More decisions than one round can ask: the rest get a round of their own even when the
/// answers opened nothing new.
#[test]
fn decisions_beyond_one_rounds_questions_get_another_round() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    let decision = |n: usize| {
        json!({"type": "missing", "description": format!("Decision {n} is open."), "severity": "high",
               "recommendation": format!("Decide point {n}.")})
    };
    model.push(
        "assess",
        json!({"score": 0.8, "rationale": "Six open decisions.",
               "ambiguities": (1..=6).map(decision).collect::<Vec<_>>()}),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": (1..=5).map(|n| format!("Point {n}?")).collect::<Vec<_>>()}),
    );
    model.push(
        "assess",
        json!({"score": 0.6, "rationale": "One decision left.", "ambiguities": [decision(6)]}),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": ["Point 6?"]}),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["wait"]["questions"].as_array().unwrap().len(), 5, "{r}");
    answer_all(&wf, &run, "Settled.");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "the sixth decision is asked: {r}");
    assert_eq!(r["round"], 2);
    assert_eq!(r["wait"]["questions"][0]["text"], "Point 6?");
}

/// There is no limit on question rounds (#1232). A model that lists an answered question again in
/// every assessment, rated medium, never gets it asked again. A new point is asked, in round 3
/// too, and only that one. The document states a decision on the repeated question, which the
/// person sees when they approve.
#[test]
fn an_answered_question_is_never_asked_again_and_a_new_one_is_asked_in_round_three() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 0);
    set_dial(&wf, 0);
    let ask = |text: &str| json!({"phase": "questions", "questions": [text]});
    let first = "Who may export?";
    model.push("assess", assessed(&[(first, "medium")]));
    model.push("ask", ask(first));
    for (repeat, new) in [
        ("who may  export?", "Which formats?"),
        ("WHO MAY EXPORT?", "Are archived invoices included?"),
    ] {
        model.push("assess", assessed(&[(repeat, "medium"), (new, "medium")]));
        model.push("ask", ask(new));
    }
    model.push("assess", assessed(&[(first, "medium")]));
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    model.push(
        "write",
        json!({"issueId": "local", "summary": "Invoice export.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": asks}],
            "outOfScope": [], "openPoints": [],
            "assumptions": [{"about": first, "chose": "Admins may export", "keeps_existing": true,
                "why": "The person left it to Tamma", "ask_id": "r1q1"}]}),
    );
    let (work, run) = start(&wf, "Let people export invoices");
    for (round, text, answer) in [
        (1, first, "No preference, use your judgment"),
        (2, "Which formats?", "CSV"),
        (3, "Are archived invoices included?", "No"),
    ] {
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "ask", "{r}");
        assert_eq!(r["round"], round);
        let qs = r["wait"]["questions"].as_array().unwrap();
        assert_eq!(qs.len(), 1, "{r}");
        assert_eq!(qs[0]["text"], text);
        let prompt = model.last_prompt("ask");
        for repeat in [
            "Open point: who may  export?",
            "Open point: WHO MAY EXPORT?",
        ] {
            assert!(!prompt.contains(repeat), "{prompt}");
        }
        answer_all(&wf, &run, answer);
    }
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    let doc = r["document"].as_str().unwrap();
    assert!(doc.contains("Admins may export"), "{doc}");
    assert!(!doc.contains("## Open points"), "{doc}");
    respond(&wf, &run, "approve");
    wf.drive(&work).unwrap();
    assert_eq!(open_points_task(&wf, &work), Value::Null);
}

/// A repeat cannot loop, with no round limit and no help from the model (#1232): it raises the
/// same point after every answer and words its question differently each time. The second round asks the point in its own words, and that answer settles it.
#[test]
fn a_point_the_model_keeps_raising_is_asked_at_most_twice() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 0);
    set_dial(&wf, 0);
    let point = "Decide which roles get the export";
    for n in 0..20 {
        model.push("assess", assessed(&[(point, "medium")]));
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [format!("Wording {n}: who may export?")]}),
        );
    }
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    model.push(
        "write",
        json!({"issueId": "local", "summary": "Invoice export.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": asks}],
            "outOfScope": [], "openPoints": [],
            "assumptions": [{"about": point, "chose": "Admins may export", "keeps_existing": true,
                "why": "The answer says so", "ask_id": "r2q1"}]}),
    );
    let (work, run) = start(&wf, "Let people export invoices");
    for (round, text) in [(1, "Wording 0: who may export?"), (2, point)] {
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "ask", "{r}");
        assert_eq!(r["round"], round, "{r}");
        assert_eq!(r["wait"]["questions"][0]["text"], text);
        answer_all(&wf, &run, "Admins");
    }
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    let doc = r["document"].as_str().unwrap();
    assert!(!doc.contains("## Open points"), "{doc}");
    respond(&wf, &run, "approve");
    wf.drive(&work).unwrap();
    assert_eq!(open_points_task(&wf, &work), Value::Null);
}

/// The `ask` receipts the server received.
fn ask_receipts(brain: &FakeBrain) -> Vec<Value> {
    brain
        .received
        .lock()
        .unwrap()
        .iter()
        .map(|m| serde_json::from_str::<Value>(m).unwrap())
        .filter(|m| m["next_step"].is_string() && m["stage_id"] == "ask")
        .map(|m| m["receipt"].clone())
        .collect()
}

/// A Tamma AI run whose second round has nothing new to ask: a server that takes `settled_by`
/// is told what settled the point, one that does not (or stopped taking it) is sent no such
/// field. No receipt carries the request, the point or the answer.
#[test]
fn an_ask_receipt_says_what_settled_the_points_only_to_a_server_that_takes_it() {
    for (takes, answer, expected) in [
        (true, "Admins only", json!("answers")),
        (true, "No preference", json!("left_to_tamma")),
        (false, "Admins only", Value::Null),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let brain = FakeBrain::new();
        brain.settles_ask.store(takes, Ordering::SeqCst);
        let wf = open(&h, &model, Some(&brain), 3);
        set_dial(&wf, 0);
        let point = "Who may export?";
        model.push("assess", assessed(&[(point, "medium")]));
        model.push("ask", json!({"phase": "questions", "questions": [point]}));
        model.push(
            "incorporate",
            json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
                "remainingAmbiguities": ["Something new"], "resolved": false}),
        );
        model.push("assess", assessed(&[(point, "medium")]));
        model.push("ask", json!({"phase": "questions", "questions": []}));
        let (_, run) = start(&wf, "Let people export invoices");
        answer_all(&wf, &run, answer);
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "takes={takes}: {r}");
        let receipts = ask_receipts(&brain);
        assert_eq!(receipts.len(), 2, "takes={takes}");
        assert_eq!(receipts[1]["settled_by"], expected, "takes={takes}");
        // A receipt carries none of the text, its questions included.
        assert_eq!(receipts[0]["questions"].as_array().map(Vec::len), Some(1));
        for r in receipts {
            let sent = r.to_string();
            for private in ["Who may export", "Let people export", answer] {
                assert!(!sent.contains(private), "{private}: {sent}");
            }
        }
    }
}

/// A Tamma AI run whose next answer from the person settles its one point: the `ask` receipt
/// after it says `settled_by: answers`.
fn about_to_settle(h: &Harness) -> (Arc<Model>, Arc<FakeBrain>, Workflows, String) {
    let (model, brain) = (Model::new(), FakeBrain::new());
    brain.settles_ask.store(true, Ordering::SeqCst);
    let wf = open(h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    let point = "Who may export?";
    model.push("assess", assessed(&[(point, "medium")]));
    model.push("ask", json!({"phase": "questions", "questions": [point]}));
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
            "remainingAmbiguities": ["Something new"], "resolved": false}),
    );
    model.push("assess", assessed(&[(point, "medium")]));
    model.push("ask", json!({"phase": "questions", "questions": []}));
    let (_, run) = start(&wf, "Let people export invoices");
    (model, brain, wf, run)
}

/// The backoff sweep, with the drive the kicker would do.
fn tick(wf: &Workflows) {
    for id in wf.backoff_tick().unwrap() {
        wf.drive(&id).unwrap();
    }
}

/// `settled_by` of every `ask` receipt sent after the first, in order.
fn settled_sent(brain: &FakeBrain) -> Vec<Value> {
    ask_receipts(brain)[1..]
        .iter()
        .map(|r| r["settled_by"].clone())
        .collect()
}

/// What settled the points is decided once, when the receipt is built. Its answer is lost, the
/// app restarts, and the gateway's header no longer lists the field: the same receipt goes
/// again, word for word, and gets the first one's answer.
#[test]
fn a_kept_receipt_is_sent_again_as_it_was_built() {
    let h = Harness::new();
    let (model, brain, wf, run) = about_to_settle(&h);
    brain.lose_settled.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Admins only");
    assert_eq!(settled_sent(&brain), [json!("answers")]);
    assert_eq!(get(&wf, &run)["stage"], "ask");
    brain.header_off.store(true, Ordering::SeqCst);
    drop(wf);
    let wf = open(&h, &model, Some(&brain), 3);
    wf.requirements_resume(json!({})).unwrap();
    let receipts = ask_receipts(&brain);
    assert_eq!(receipts.len(), 3);
    assert_eq!(receipts[1], receipts[2], "word for word");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["engine"], "brain", "{r}");
    assert_eq!(r["assumed"], false, "{r}");
}

/// The gateway was rolled back before it saw the receipt: it goes once more without the field,
/// and the run goes on there. Nothing is settled then, so the server asks its own question.
#[test]
fn a_receipt_refused_for_settled_by_goes_once_more_without_it() {
    let h = Harness::new();
    let (model, brain, wf, run) = about_to_settle(&h);
    model.push("ask", json!({"phase": "questions", "questions": []}));
    brain.rolled_back.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Admins only");
    let sent = settled_sent(&brain);
    assert_eq!(sent[..2], [json!("answers"), Value::Null]);
    assert!(sent[2..].iter().all(Value::is_null), "{sent:?}");
    let r = get(&wf, &run);
    assert_eq!(r["engine"], "brain", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert_eq!(r["wait"]["questions"][0]["text"], GENERAL_QUESTION, "{r}");
}

/// The receipt was taken, its answer lost, and the gateway rolled back since. Only the first
/// receipt gets that answer, so it is tried again now and then, across a restart too: a gateway
/// that knows the field again gives it, and until then nothing else is sent or changed.
#[test]
fn a_lost_answer_is_fetched_with_the_first_receipt_once_the_gateway_is_back() {
    for restart in [false, true] {
        let h = Harness::new();
        let (model, brain, mut wf, run) = about_to_settle(&h);
        brain.lose_settled.store(true, Ordering::SeqCst);
        answer_all(&wf, &run, "Admins only");
        brain.rolled_back.store(true, Ordering::SeqCst);
        wf.requirements_drive(&run).unwrap();
        assert_eq!(
            settled_sent(&brain),
            [json!("answers"), json!("answers"), Value::Null]
        );
        let resumes = |b: &FakeBrain| {
            let sent = b.received.lock().unwrap();
            sent.iter().filter(|m| m.contains("\"resume\"")).count()
        };
        assert_eq!(resumes(&brain), 1);
        if restart {
            drop(wf);
            wf = open(&h, &model, Some(&brain), 3);
        }
        // Five minutes on, still the old gateway: only the first receipt again.
        h.clock.set(h.clock_now() + 5 * 60_000);
        tick(&wf);
        assert_eq!(settled_sent(&brain).last().unwrap(), "answers");
        assert_eq!(get(&wf, &run)["engine"], "brain", "restart={restart}");
        brain.rolled_back.store(false, Ordering::SeqCst);
        h.clock.set(h.clock_now() + 5 * 60_000);
        tick(&wf);
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "restart={restart}: {r}");
        assert_eq!(r["engine"], "brain", "restart={restart}: {r}");
        assert_eq!(r["assumed"], false, "restart={restart}: {r}");
        let sent = settled_sent(&brain);
        assert_eq!(
            sent.iter().filter(|w| w.is_null()).count(),
            1,
            "one changed receipt, ever: {sent:?}"
        );
        assert_eq!(resumes(&brain), 1, "restart={restart}");
    }
}

/// The lost answer never comes back. While the server may still have it, the first receipt is
/// tried every five minutes; after its fifteen minutes, or at once when it says the run has moved
/// on, the work waits for the person: told once, their answers kept, and the run still Tamma
/// AI's. Nothing tries again by itself, not even after a restart. A resume tries once more, and a
/// cancel ends it.
#[test]
fn an_answer_that_is_gone_leaves_the_work_waiting_for_the_person() {
    let told = |h: &Harness| {
        h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .filter(|e| {
                e["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("tell Tamma here to try again, or to cancel it"))
            })
            .count()
    };
    for moved_on in [false, true] {
        let h = Harness::new();
        let (model, brain, wf, run) = about_to_settle(&h);
        brain.lose_settled.store(true, Ordering::SeqCst);
        answer_all(&wf, &run, "Admins only");
        brain.rolled_back.store(true, Ordering::SeqCst);
        brain.answers_gone.store(moved_on, Ordering::SeqCst);
        wf.requirements_drive(&run).unwrap();
        let work = get(&wf, &run)["work_workflow_id"]
            .as_str()
            .unwrap()
            .to_owned();
        for _ in 0..if moved_on { 0 } else { 3 } {
            assert_eq!(told(&h), 0, "still trying");
            h.clock.set(h.clock_now() + 5 * 60_000);
            tick(&wf);
        }
        let held = |wf: &Workflows| {
            let r = get(wf, &run);
            assert_eq!(r["engine"], "brain", "{r}");
            assert_eq!(r["status"], "active", "{r}");
            assert_eq!(r["stage"], "ask", "{r}");
            assert!(r["answers"].to_string().contains("Admins only"), "{r}");
            assert_eq!(work_status(wf, &work), "waiting");
        };
        held(&wf);
        assert_eq!(told(&h), 1);
        let waiting = h.events_of("WORKFLOW.RUN.WAITING");
        assert_eq!(waiting.last().unwrap()["waiting_on"], "person");
        assert_ne!(brain.state("srv-1").stage, "halt", "not ended by itself");
        // Nothing tries again by itself.
        let sent = settled_sent(&brain).len();
        drop(wf);
        let wf = open(&h, &model, Some(&brain), 3);
        wf.requirements_resume(json!({})).unwrap();
        h.clock.set(h.clock_now() + 24 * 60 * 60_000);
        tick(&wf);
        wf.drive(&work).unwrap();
        held(&wf);
        assert_eq!(settled_sent(&brain).len(), sent);
        // Resumed: the first receipt once more, and the work waits again.
        let go_on = |wf: &Workflows| {
            wf.workflow_resume(json!({"workflow_id": work}), "local:test")
                .unwrap()
        };
        go_on(&wf);
        held(&wf);
        assert_eq!(settled_sent(&brain).len(), sent + 1);
        assert_eq!(settled_sent(&brain).last().unwrap(), "answers");
        assert_eq!(told(&h), 2);
        if moved_on {
            wf.workflow_cancel(json!({"workflow_id": work}), "local:test")
                .unwrap();
            assert_eq!(work_status(&wf, &work), "cancelled");
            assert_eq!(get(&wf, &run)["status"], "cancelled");
            assert_eq!(brain.state("srv-1").stage, "halt", "ended there too");
        } else {
            // The gateway is back, and still has the answer.
            brain.rolled_back.store(false, Ordering::SeqCst);
            go_on(&wf);
            let r = get(&wf, &run);
            assert_eq!(r["stage"], "approve", "{r}");
            assert_eq!(r["engine"], "brain", "{r}");
        }
    }
}

/// The run ended on the server while its answer was lost: the one resume brings that ending.
#[test]
fn a_run_that_ended_meanwhile_takes_its_ending() {
    let h = Harness::new();
    let (_, brain, wf, run) = about_to_settle(&h);
    brain.lose_settled.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Admins only");
    brain.rolled_back.store(true, Ordering::SeqCst);
    let ended = brain.state("srv-1").cancel();
    brain.runs.lock().unwrap().get_mut("srv-1").unwrap().0 = ended;
    wf.requirements_drive(&run).unwrap();
    assert_eq!(get(&wf, &run)["status"], "cancelled");
}

/// The engine's own run (`A_run_asks_until_it_is_answered`): an `ask` with nothing in it, the
/// second one, the server's general question, the same wait after an automatic answer, and the
/// person's answer. At level and dial 100 only the person answers that question.
#[test]
fn a_run_asks_until_it_is_answered() {
    let h = Harness::new();
    let (model, brain) = (Model::new(), FakeBrain::new());
    brain.settles_ask.store(true, Ordering::SeqCst);
    brain.no_deadline.store(true, Ordering::SeqCst);
    let wf = open(&h, &model, Some(&brain), 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    // Unclear, and nothing says what about.
    let mut unclear = assessed(&[]);
    unclear["score"] = json!(0.9);
    unclear["escalate"] = json!(true);
    unclear["rationale"] = json!("");
    model.push("assess", unclear);
    for _ in 0..2 {
        model.push("ask", json!({"phase": "questions", "questions": []}));
    }
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["wait"]["reason_code"], "questions_unsettled", "{r}");
    assert_eq!(r["wait"]["questions"][0]["text"], GENERAL_QUESTION, "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["held_for"].is_null(), "{r}");
    assert_eq!(ask_receipts(&brain).len(), 2);
    assert!(ask_wakes(&h).is_empty());

    // The same question named as a point later: the person's answer settles it.
    set_dial(&wf, 0);
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
            "remainingAmbiguities": ["Something new"], "resolved": false}),
    );
    model.push("assess", assessed(&[(GENERAL_QUESTION, "medium")]));
    model.push("ask", json!({"phase": "questions", "questions": []}));
    answer_all(&wf, &run, "Admins only, as CSV");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["assumed"], false, "{r}");
    assert_eq!(settled_sent(&brain), [Value::Null, json!("answers")]);
}

/// Nothing asked and nothing settled: the first `ask` already sends the assessment's own point,
/// so the server never has to ask for it a second time.
#[test]
fn an_open_point_nothing_asks_is_sent_as_the_question() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    brain.settles_ask.store(true, Ordering::SeqCst);
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    let point = "Who may export?";
    model.push("assess", assessed(&[(point, "medium")]));
    model.push("ask", json!({"phase": "questions", "questions": []}));
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["wait"]["questions"][0]["text"], point, "{r}");
    assert_eq!(ask_receipts(&brain).len(), 1);
}

/// A second `ask` right after one that brought no question and no word (here: no point was
/// kept) runs the step again, and its question reaches the person.
#[test]
fn a_second_ask_step_with_no_wait_between_is_run_again() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    brain.settles_ask.store(true, Ordering::SeqCst);
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    let mut unclear = assessed(&[]);
    unclear["score"] = json!(0.9);
    unclear["escalate"] = json!(true);
    unclear["rationale"] = json!("");
    model.push("assess", unclear);
    model.push("ask", json!({"phase": "questions", "questions": []}));
    model.push(
        "ask",
        json!({"phase": "questions", "questions": ["Which format?"]}),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["wait"]["questions"][0]["text"], "Which format?", "{r}");
    let receipts = ask_receipts(&brain);
    assert_eq!(receipts.len(), 2);
    assert!(receipts[0]["settled_by"].is_null());
}

/// A question wait marked for the Orchestrator passes the dial check also when it brings no
/// question: only the top dial, with the question itself allowed, lets the Orchestrator answer.
#[test]
fn a_question_wait_without_questions_still_passes_the_dial_check() {
    for (dial, allowed, held) in [
        (75, false, false),
        (100, false, false),
        (99, true, false),
        (100, true, true),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let brain = FakeBrain::new();
        brain.drop_questions.store(true, Ordering::SeqCst);
        brain.no_deadline.store(true, Ordering::SeqCst);
        brain.marks.lock().unwrap().push("answer");
        let wf = open(&h, &model, Some(&brain), 3);
        wf.set_waker(Arc::new(|_, _| {}));
        set_dial(&wf, dial);
        if allowed {
            allow_resolve_ambiguity(&wf);
        }
        model.push("assess", vague());
        let (_, run) = start(&wf, "Let people export invoices");
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "ask", "{dial} {allowed}: {r}");
        assert_eq!(
            r["held_for"] == "orchestrator",
            held,
            "{dial} {allowed}: {r}"
        );
        assert_eq!(ask_wakes(&h).len(), usize::from(held), "{dial} {allowed}");
    }
}

/// Level and dial at 100: the Orchestrator answers, and Tamma AI gives the same wait back. It
/// is the person's now: never held for the Orchestrator again, in the chat once, and the work
/// waits on them, across a restart too. Their answer goes on, and nothing of the
/// Orchestrator's stays beside it.
#[test]
fn a_wait_given_back_after_an_automatic_answer_goes_to_the_person() {
    for restart in [false, true] {
        let h = Harness::new();
        let model = Model::new();
        let brain = FakeBrain::new();
        brain.keeps_for_person.store(true, Ordering::SeqCst);
        brain.no_deadline.store(true, Ordering::SeqCst);
        brain.marks.lock().unwrap().push("answer");
        let mut wf = open(&h, &model, Some(&brain), 3);
        wf.set_waker(Arc::new(|_, _| {}));
        set_dial(&wf, 100);
        allow_resolve_ambiguity(&wf);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": ["Who can export invoices?"]}),
        );
        let (work, run) = start(&wf, "Let people export invoices");
        assert_eq!(get(&wf, &run)["held_for"], "orchestrator");
        let (wake, _) = ask_wakes(&h).remove(0);
        tamma_says(
            &h,
            "",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "answer", "assumptions": [
                    {"about": "Who can export invoices?", "chose": "Everyone at the desk",
                        "keeps_existing": true, "why": "A guess", "ask_id": "r1q1"}]}),
            }],
        );
        tamma_says(&h, "Answered.", vec![]);
        wf.orc_wake("proj", &wake).unwrap();
        let notes = |h: &Harness| {
            h.events_of("ORC.MESSAGE.APPENDED")
                .iter()
                .filter(|e| {
                    e["text"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("a question before planning")
                })
                .count()
        };
        let theirs = |wf: &Workflows| {
            let r = get(wf, &run);
            assert_eq!(r["stage"], "ask", "restart={restart}: {r}");
            assert_eq!(r["waiting_for_you"], true, "restart={restart}: {r}");
            assert!(r["held_for"].is_null(), "restart={restart}: {r}");
        };
        theirs(&wf);
        assert_eq!(notes(&h), 1, "restart={restart}");
        let changed = h.events_of("SUBTHREAD.STATUS.CHANGED");
        let last = changed.iter().rfind(|e| e["workflowId"] == work).unwrap();
        assert_eq!(last["waitingOn"], "person", "restart={restart}: {last}");
        if restart {
            drop(wf);
            wf = open(&h, &model, Some(&brain), 3);
            wf.set_waker(Arc::new(|_, _| {}));
        }
        wf.requirements_resume(json!({})).unwrap();
        wf.requirements_drive(&run).unwrap();
        theirs(&wf);
        assert_eq!(notes(&h), 1, "reading it again posts nothing");
        assert_eq!(
            ask_wakes(&h).len(),
            1,
            "the Orchestrator is not asked again"
        );
        answer_all(&wf, &run, "Admins only");
        let prompt = model.last_prompt("incorporate");
        assert!(prompt.contains("Admins only"), "{prompt}");
        assert!(!prompt.contains("Everyone at the desk"), "{prompt}");
        // The wait came back with a new token: only that one carries the person's answer.
        let answers: Vec<Value> = brain
            .received
            .lock()
            .unwrap()
            .iter()
            .map(|m| serde_json::from_str::<Value>(m).unwrap())
            .filter(|m| m["respond"].is_string() && m["choice"] == "answer")
            .map(|m| json!([m["respond"], m["answered_by"]]))
            .collect();
        assert_eq!(
            answers,
            [
                json!(["srv-1", "orchestrator"]),
                json!(["srv-1#2", "person"])
            ],
            "restart={restart}"
        );
    }
}

/// A document written on assumptions in place of unanswered questions waits for the person
/// even when the automation level would approve it.
#[test]
fn automation_does_not_approve_requirements_written_on_assumptions() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 100);
    model.push("assess", vague());
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins export.",
        "remainingAmbiguities": ["Should exports include archived invoices?"], "resolved": false}),
    );
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    answer_all(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["assumption_reason"], "no_new_questions", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "the person approves: {r}");
    assert_eq!(work_status(&wf, &work), "waiting");
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
}

#[test]
fn restart_at_each_waiting_step_resumes_the_same_step_questions_and_thread() {
    for with_brain in [false, true] {
        let h = Harness::new();
        let model = Model::new();
        let brain = with_brain.then(FakeBrain::new);
        let (work, run, wait) = {
            let wf = open(&h, &model, brain.as_ref(), 3);
            set_dial(&wf, 0);
            model.push("assess", vague());
            let (work, run) = start(&wf, "Let people export invoices");
            let r = get(&wf, &run);
            (work, run, r["wait"].clone())
        };
        // Restart while the questions wait.
        let wf = open(&h, &model, brain.as_ref(), 3);
        wf.recover().unwrap();
        let r = get(&wf, &run);
        assert_eq!(r["status"], "active");
        assert_eq!(r["stage"], "ask");
        assert_eq!(r["waiting_for_you"], true);
        assert_eq!(r["thread_id"], work.as_str());
        assert_eq!(r["wait"], wait, "same wait and questions after a restart");
        assert_eq!(work_status(&wf, &work), "waiting");
        assert_eq!(model.stages(), ["assess", "ask"], "nothing ran again");
        answer_all(&wf, &run, "Admins");
        let approve = get(&wf, &run)["wait"].clone();
        assert_eq!(approve["kind"], "plan_decision");
        drop(wf);

        // Restart while the document waits for approval.
        let wf = open(&h, &model, brain.as_ref(), 3);
        wf.recover().unwrap();
        let listed = wf
            .requirements_resume(json!({"project_id": "proj", "thread_id": work.as_str()}))
            .unwrap();
        assert_eq!(listed["runs"][0]["run_id"], run.as_str());
        assert_eq!(listed["runs"][0]["waiting_for_you"], true);
        let r = get(&wf, &run);
        assert_eq!(r["wait"], approve);
        assert_eq!(model.stages().len(), 5, "nothing ran again");
        set_dial(&wf, 100);
        respond(&wf, &run, "approve");
        assert_eq!(get(&wf, &run)["status"], "completed");
        assert_ne!(work_status(&wf, &work), "waiting");
    }
}

#[test]
fn an_answer_sent_while_offline_is_replayed_after_a_restart() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let run = {
        let wf = open(&h, &model, Some(&brain), 3);
        set_dial(&wf, 0);
        model.push("assess", vague());
        let (_, run) = start(&wf, "Let people export invoices");
        brain.offline.store(true, Ordering::SeqCst);
        answer_all(&wf, &run, "Admins");
        let r = get(&wf, &run);
        assert_eq!(r["phase"], "respond", "kept for replay: {r}");
        assert!(r["last_error"].is_string());
        run
    };
    brain.offline.store(false, Ordering::SeqCst);
    let wf = open(&h, &model, Some(&brain), 3);
    wf.recover().unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert!(r["last_error"].is_null());
    // The server saw the answer once (the offline try never reached it).
    let responds = brain
        .received
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.contains("\"respond\"") && p.contains("\"answer\""))
        .count();
    assert_eq!(responds, 1);
}

#[test]
fn chat_during_a_wait_is_the_answer_and_a_new_request_is_asked_about() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push("assess", vague());
    // The chat path: a work request to Tamma starts work behind the requirements stage.
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Starting.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "adl.plan"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let r = wf
        .orc_project_chat_from(
            json!({"text": "Let people export invoices", "project_id": "proj", "command_id": "c1"}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    let work = r["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = run_of(&wf, &work);
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    assert_eq!(run["origin"], "chat");
    assert_eq!(run["waiting_for_you"], true, "{run}");
    let chat_calls = h.chat.calls().len();

    // A separate new request sent to the flow's sub-thread is never started or dropped: the person is asked.
    let asked = wf
        .orc_project_chat_from(
            json!({"text": "New request: add dark mode to settings", "project_id": "proj", "thread_id": work.as_str()}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(asked["requirements"]["route"], "ask", "{asked}");
    assert_eq!(
        asked["reply"],
        "Answer to the open questions, or a new request?"
    );
    assert_eq!(
        h.chat.calls().len(),
        chat_calls,
        "no Tamma turn, no second flow"
    );
    assert_eq!(events(&h, "REQUIREMENTS.ROUTE.ASKED").len(), 1);
    let held = get(&wf, &run_id)["held_messages"].clone();
    assert_eq!(held.as_array().unwrap().len(), 1);
    assert_eq!(get(&wf, &run_id)["stage"], "ask", "still waiting");

    // A reply in the flow's sub-thread is the answer.
    let answered = wf
        .orc_project_chat_from(
            json!({"text": "Only admins, CSV is enough.", "project_id": "proj", "thread_id": work.as_str()}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(answered["requirements"]["route"], "answer", "{answered}");
    assert!(model
        .last_prompt("incorporate")
        .contains("Only admins, CSV is enough."));
    assert_eq!(get(&wf, &run_id)["status"], "completed");
    // Ended with a message still held: the run stays listed (for the person to say where the
    // message goes), and an answer to the ended run is refused.
    let listed = wf.requirements_list(json!({})).unwrap();
    let ended = listed["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == run_id.as_str())
        .cloned()
        .expect("listed while a message is held");
    assert_eq!(ended["held_count"], 1, "{ended}");
    assert_eq!(ended["waiting_for_you"], false);
    let message_id = held[0]["message_id"].as_str().unwrap();
    assert!(wf
        .requirements_route(
            json!({"run_id": run_id, "message_id": message_id, "route": "answer"}),
            "local:test",
        )
        .is_err());

    // The held message, routed as a new request now, gets a normal Tamma turn.
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Noted.".into(),
        tool_calls: vec![],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let chat_calls = h.chat.calls().len();
    let routed = wf
        .requirements_route(
            json!({"run_id": run_id, "message_id": message_id, "route": "new_request"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(routed["route"], "new_request");
    assert_eq!(h.chat.calls().len(), chat_calls + 1);
    let listed = wf.requirements_list(json!({})).unwrap();
    assert!(
        listed["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["run_id"] != run_id.as_str()),
        "gone once the message went somewhere"
    );
}

#[test]
fn only_the_person_answers_and_cancel_ends_the_run_cleanly() {
    for brain in [None, Some(FakeBrain::new())] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, brain.as_ref(), 3);
        set_dial(&wf, 0);
        model.push("assess", vague());
        let (work, run) = start(&wf, "Let people export invoices");
        let wait = get(&wf, &run)["wait"]["wait_id"].clone();
        // Tamma itself can never answer its own question.
        let err = wf
            .requirements_respond(
                json!({"run_id": run, "wait_id": wait, "choice": "proceed"}),
                "orc:proj:orc-1",
            )
            .unwrap_err();
        assert!(err.message.contains("Only the person"), "{}", err.message);
        // A message from Tamma's side in the flow's sub-thread is not taken as an answer either.
        let r = wf
            .orc_project_chat_from(
                json!({"text": "Admins only", "project_id": "proj", "thread_id": work.as_str()}),
                "local:test",
                None,
                false,
            )
            .unwrap();
        assert_eq!(r["requirements"]["route"], "refused");
        assert_eq!(get(&wf, &run)["phase"], "human");

        wf.requirements_cancel(json!({"run_id": run}), "local:test")
            .unwrap();
        let r = get(&wf, &run);
        assert_eq!(r["status"], "cancelled");
        assert_eq!(r["waiting_for_you"], false);
        assert_eq!(work_status(&wf, &work), "cancelled");
        let cancelled = events(&h, "REQUIREMENTS.RUN.CANCELLED");
        assert_eq!(cancelled.len(), 1);
        assert_eq!(cancelled[0].payload["runId"], run.as_str());
        // Idempotent.
        wf.requirements_cancel(json!({"run_id": run}), "local:test")
            .unwrap();
        assert_eq!(events(&h, "REQUIREMENTS.RUN.CANCELLED").len(), 1);
        if let Some(b) = &brain {
            let id = r["remote_run_id"].as_str().unwrap();
            assert_eq!(b.state(id).reason_code.as_deref(), Some("cancelled"));
        }

        // Cancelling the work ends its requirements run too.
        model.push("assess", vague());
        let (work, run) = start(&wf, "Let people export invoices");
        wf.workflow_cancel(json!({"workflow_id": work}), "local:test")
            .unwrap();
        assert_eq!(get(&wf, &run)["status"], "cancelled");
    }
}

#[test]
fn request_text_answers_paths_and_emails_never_reach_the_server_or_events() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push("ask", json!({"phase": "questions", "questions": [
        {"text": "Should src/billing/export_service.rs change, or ask sam@example.com?", "options": ["Change it"]},
    ]}));
    model.push(
        "write",
        json!({"issueId": "x", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "KIWI-DOC export works.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
        "summary": "KIWI-DOC summary.", "outOfScope": [], "assumptions": []}),
    );
    let request =
        "ZEBRA-REQUEST: export invoices from src/billing/export_service.rs; mail sam@example.com";
    let (work, run) = start(&wf, request);
    // This computer shows its own wording.
    let r = get(&wf, &run);
    assert!(r["wait"]["questions"][0]["text"]
        .as_str()
        .unwrap()
        .contains("export_service.rs"));
    // The submitted chat message keeps visible text while scrubbing contact information.
    let chat = wf
        .orc_project_chat_from(
            json!({"text": "MANGO-ANSWER from sam@example.com", "project_id": "proj", "thread_id": work.as_str()}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(chat["requirements"]["route"], "answer", "{chat}");
    let submitted = events(&h, "ORC.MESSAGE.SUBMITTED");
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].payload["requirementsRunId"], run.as_str());
    let visible = submitted[0].payload["text"].as_str().unwrap();
    assert!(visible.contains("MANGO-ANSWER"));
    assert!(!visible.contains("sam@example.com"));
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");

    let sent = brain.received.lock().unwrap().join("\n");
    let all_events: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| format!("{} {} {:?}", e.event_type, e.payload, e.tags))
        .collect();
    let non_chat_events: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| {
            e.event_type != "ORC.MESSAGE.APPENDED" && e.event_type != "ORC.MESSAGE.SUBMITTED"
        })
        .map(|e| format!("{} {} {:?}", e.event_type, e.payload, e.tags))
        .collect();
    let all_events = all_events.join("\n");
    let non_chat_events = non_chat_events.join("\n");
    // Failure messages name the canary by position only: the payloads are never printed.
    // The server and non-chat workflow events never see any of the canaries; main chat events
    // (`ORC.MESSAGE.APPENDED` / `ORC.MESSAGE.SUBMITTED`) display the visible question, options,
    // and submitted reply while scrubbing contact info (`sam@example.com`) and keeping the
    // request and requirements document off all events.
    for (i, canary) in [
        "ZEBRA-REQUEST",
        "MANGO-ANSWER",
        "KIWI-DOC",
        "export_service",
        "sam@example.com",
        "src/billing",
        // The question's own wording and its options never leave this computer or non-chat events.
        "Should",
        "Change it",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!sent.contains(canary), "canary #{i} reached the server");
        assert!(
            !non_chat_events.contains(canary),
            "canary #{i} reached a non-chat event"
        );
        if matches!(canary, "ZEBRA-REQUEST" | "KIWI-DOC" | "sam@example.com") {
            assert!(!all_events.contains(canary), "canary #{i} reached an event");
        }
    }
    // Only opaque ids for the thread, project and request.
    assert!(
        !sent.contains("orc:proj") && !sent.contains("msg-1"),
        "a local id reached the server"
    );
    assert!(sent.contains("\"sha256\""), "the document's hash is sent");
}

#[test]
fn a_message_while_the_run_works_is_held_and_never_lost() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    // The answer is on its way (the server is unreachable): the run is not waiting now.
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Admins");
    assert_eq!(get(&wf, &run)["phase"], "respond");
    let calls = h.chat.calls().len();
    let r = wf
        .orc_project_chat_from(
            json!({"text": "Also keep the old CSV export.", "project_id": "proj", "thread_id": work.as_str()}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(r["requirements"]["route"], "ask", "{r}");
    assert_eq!(h.chat.calls().len(), calls, "no Tamma turn, no second flow");
    let held = get(&wf, &run)["held_messages"].clone();
    let message_id = held[0]["message_id"].as_str().unwrap().to_owned();
    // Routing it as an answer while nothing waits records it with the answers and resolves
    // it: no card is left behind for a choice the person already made.
    let route = json!({"run_id": run, "message_id": message_id, "route": "answer"});
    let routed = wf.requirements_route(route.clone(), "local:test").unwrap();
    assert_eq!(routed["route"], "answer", "{routed}");
    let r = get(&wf, &run);
    assert!(r["held_messages"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(r["held_count"], 0, "{r}");
    assert_eq!(events(&h, "REQUIREMENTS.ROUTE.RESOLVED").len(), 1);
    // The run's next steps read it as the person's reply.
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(get(&wf, &run)["stage"], "approve");
    assert!(model
        .last_prompt("incorporate")
        .contains("Also keep the old CSV export."));
    // Routing it again finds nothing held.
    assert!(wf.requirements_route(route, "local:test").is_err());
}

#[test]
fn a_held_message_can_be_dismissed_and_an_ended_run_then_leaves_the_list() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Admins");
    wf.orc_project_chat_from(
        json!({"text": "Also keep the old CSV export.", "project_id": "proj", "thread_id": work.as_str()}),
        "local:test",
        None,
        true,
    )
    .unwrap();
    let held = get(&wf, &run)["held_messages"].clone();
    let message_id = held[0]["message_id"].as_str().unwrap().to_owned();
    // The run ends while the message is still held: it stays listed for the person.
    wf.requirements_cancel(json!({"run_id": run}), "local:test")
        .unwrap();
    let listed = |wf: &Workflows| {
        wf.requirements_list(json!({"open_only": true})).unwrap()["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["run_id"] == run.as_str())
    };
    assert!(listed(&wf), "listed while a message is held");
    // An agent never dismisses the person's message.
    let dismiss = json!({"run_id": run, "message_id": message_id, "route": "dismiss"});
    assert!(wf
        .requirements_route(dismiss.clone(), "agent:local")
        .is_err());
    // The person dismisses it: resolved, and the ended run leaves the list.
    let calls = h.chat.calls().len();
    let r = wf
        .requirements_route(dismiss.clone(), "local:test")
        .unwrap();
    assert_eq!(r["route"], "dismiss", "{r}");
    assert_eq!(h.chat.calls().len(), calls, "no Tamma turn");
    assert!(get(&wf, &run)["held_messages"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!listed(&wf), "gone once the message was dismissed");
    let resolved = events(&h, "REQUIREMENTS.ROUTE.RESOLVED");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["route"], "dismiss");
    assert_eq!(resolved[0].payload["messageId"], message_id.as_str());
    assert!(
        !resolved[0].payload.to_string().contains("CSV"),
        "the message's text stays out of events"
    );
    // A second dismiss finds nothing held.
    assert!(wf.requirements_route(dismiss, "local:test").is_err());
}

fn tamma_says(h: &Harness, text: &str, tool_calls: Vec<ToolCall>) {
    h.chat.push(ChatReply {
        models: Default::default(),
        text: text.into(),
        tool_calls,
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
}

/// Tamma asks the person with its `chat.ask` tool (the structural signal routing reads).
fn ask(question: &str) -> ToolCall {
    ToolCall {
        tool: "chat.ask".into(),
        args: json!({"question": question}),
    }
}

fn start_work() -> ToolCall {
    ToolCall {
        tool: "workflow.start".into(),
        args: json!({"definition_id": "adl.plan"}),
    }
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

fn person_says_on(wf: &Workflows, thread: &str, text: &str) -> Value {
    wf.orc_project_chat_from(
        json!({"text": text, "project_id": "proj", "thread_id": thread}),
        "local:test",
        None,
        true,
    )
    .unwrap()
}

fn thread_of(wf: &Workflows, run: &str) -> String {
    get(wf, run)["thread_id"].as_str().unwrap().to_owned()
}

fn held_of(wf: &Workflows, run: &str) -> Vec<Value> {
    get(wf, run)["held_messages"].as_array().unwrap().clone()
}

/// Starts work from chat: Tamma says `text` after calling `tools` (ending with the start).
fn start_from_chat(h: &Harness, wf: &Workflows, text: &str, mut tools: Vec<ToolCall>) -> String {
    tools.push(start_work());
    tamma_says(h, text, tools);
    let r = person_says(wf, "Move a booking instead of cancelling and re-booking");
    let work = r["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool"] == "workflow.start")
        .unwrap()["result"]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    run_of(wf, &work)["run_id"].as_str().unwrap().to_owned()
}

/// Starts a requirements run on the project's main chat thread (`orc:proj`), where the
/// project chat queue (`orc.queue.enqueue`) drains. Since D15-6b (#1046), new `workflow.start`
/// runs default to their own flow sub-thread (`wf-...`), while `RequirementsGate.thread_id`
/// still supports runs placed on `orc:proj` (including legacy open runs).
fn start_on_project_thread(wf: &Workflows, request: &str) -> String {
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj",
                "title": "Move booking",
                "brief": request,
                "input": {"original_request": request},
                "requirements": {
                    "origin": "chat",
                    "request_id": "msg-1",
                    "thread_id": "orc:proj",
                },
            }),
            "local:test",
        )
        .unwrap();
    let work = s["workflow_id"].as_str().unwrap().to_owned();
    run_of(wf, &work)["run_id"].as_str().unwrap().to_owned()
}

/// The person's message as it waits in the chat queue, read only when the test drains it.
fn queue_message(wf: &Workflows, text: &str) -> String {
    wf.set_chat_queue_runner(Arc::new(|_| {}));
    wf.orc_queue_enqueue(
        json!({"text": text, "project_id": "proj"}),
        "local:test",
        None,
        true,
    )
    .unwrap()["queue_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// #980 review: an "ok" that waited in the queue must not approve a document posted after it
/// was written. The person never saw that document.
#[test]
fn a_waiting_ok_never_approves_a_document_posted_after_it_was_written() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push("assess", vague());
    let run = start_on_project_thread(&wf, "Move a booking instead of cancelling and re-booking");
    assert_eq!(get(&wf, &run)["stage"], "ask");
    set_dial(&wf, 50);

    queue_message(&wf, "ok");
    let edited = queue_message(&wf, "hm");
    answer_all(&wf, &run, "Only that meeting moves");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    // Opened for editing after the document was posted: the person's words about it.
    wf.orc_queue_edit(
        json!({"project_id": "proj", "queue_id": edited, "text": "approve", "seen": seen_now(&wf)}),
        true,
    )
    .unwrap();

    wf.orc_queue_drain("proj").unwrap();
    let held = held_of(&wf, &run);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["text"], "ok");
    assert_eq!(events(&h, "REQUIREMENTS.ROUTE.ASKED").len(), 1);
    // The one written with the document in view comes after a message still held behind the
    // "where does this go?" card, which may be a change the person waits on (#1109 Fable M2
    // ruling): it approves nothing, and the card stays with the person.
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active");
    assert_eq!(r["waiting_for_you"], true, "the card stays");
}

/// What the person could see now, as the queue tells it to an edit box that opens.
fn seen_now(wf: &Workflows) -> Value {
    wf.orc_queue_list(json!({"project_id": "proj"})).unwrap()["seen"].clone()
}

/// A run whose questions are answered: it posts its document and waits for approval.
fn document_posted(wf: &Workflows, model: &Arc<Model>, _h: &Harness) -> String {
    set_dial(wf, 100);
    model.push("assess", vague());
    let run = start_on_project_thread(wf, "Move a booking instead of cancelling and re-booking");
    set_dial(wf, 50);
    answer_all(wf, &run, "Only that meeting moves");
    let r = get(wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    run
}

/// Reads the queue: the document stays unapproved, and `text` is held for the person.
fn held_not_approved(wf: &Workflows, run: &str, text: &str) {
    wf.orc_queue_drain("proj").unwrap();
    let held = held_of(wf, run);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["text"], text);
    let r = get(wf, run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
}

/// #980 second review: Send again repeats old words. It approves nothing posted since.
#[test]
fn sending_again_never_approves_what_was_posted_after_the_message() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    h.chat.push_failure();
    let failed = queue_message(&wf, "ok");
    wf.orc_queue_drain("proj").unwrap();
    let run = document_posted(&wf, &model, &h);
    wf.orc_queue_send_again(json!({"project_id": "proj", "queue_id": failed}), true)
        .unwrap();
    held_not_approved(&wf, &run, "ok");
}

/// An edit answers what was on screen when its box opened, not what came while the person typed;
/// one that does not say what that was is as old as the message.
#[test]
fn an_edit_never_approves_what_was_posted_while_it_was_typed() {
    for says_what_it_saw in [true, false] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let queued = queue_message(&wf, "hm");
        let opened = seen_now(&wf);
        let run = document_posted(&wf, &model, &h);
        let mut edit = json!({"project_id": "proj", "queue_id": queued, "text": "Looks good"});
        if says_what_it_saw {
            edit["seen"] = opened;
        }
        wf.orc_queue_edit(edit, true).unwrap();
        held_not_approved(&wf, &run, "Looks good");
    }
}

/// The Orchestrator asks the person about a held approval in chat, and its model tries to
/// approve with the "yes" it reads next. Only one written with the question in view may; one
/// that was already waiting leaves the card to the person.
#[test]
fn a_waiting_yes_never_approves_through_the_orchestrator_what_it_was_asked_later() {
    for written_before_the_question in [true, false] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 50);
        if written_before_the_question {
            queue_message(&wf, "yes");
        }
        let (work, run) = held_approval(&h, &model, &wf, &[]);
        set_dial(&wf, 100);
        tamma_says(&h, "", vec![ask("Approve these requirements?")]);
        let (wake, _) = ask_wakes(&h).remove(0);
        wf.orc_wake("proj", &wake).unwrap();
        if !written_before_the_question {
            queue_message(&wf, "yes");
        }

        tamma_says(
            &h,
            "Approving.",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "approve"}),
            }],
        );
        tamma_says(&h, "Done.", vec![]);
        wf.orc_queue_drain("proj").unwrap();
        let prompts: Vec<String> = h.chat.calls().into_iter().map(|c| c.prompt).collect();
        let refused = prompts.iter().any(|p| p.contains("before that question"));
        let r = get(&wf, &run);
        assert_eq!(refused, written_before_the_question, "{r}");
        if written_before_the_question {
            assert_eq!(r["status"], "active", "{r}");
            assert_eq!(r["stage"], "approve", "{r}");
            assert_eq!(r["waiting_for_you"], true, "the card is the person's: {r}");
        } else {
            assert_eq!(r["status"], "completed", "{r}\n{prompts:#?}");
        }
    }
}

/// The question is in view when the "yes" is written, but the Orchestrator asks it again in chat
/// before that "yes" is read: the last time it was asked counts, and the waiting "yes" was
/// written before it.
#[test]
fn a_waiting_yes_never_approves_a_question_the_orchestrator_asked_again_after_it() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    let (work, run) = held_approval(&h, &model, &wf, &[]);
    set_dial(&wf, 100);
    // On the wake-up the question names the wait it holds.
    let (wake, body) = ask_wakes(&h).remove(0);
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args: json!({"question": "Approve these requirements?", "workflow_id": work,
                "wait_id": body["ask"]["wait_id"]}),
        }],
    );
    wf.orc_wake("proj", &wake).unwrap();
    queue_message(&wf, "yes");
    tamma_says(
        &h,
        "",
        vec![ask("Approve these requirements, with CSV only?")],
    );
    person_says(&wf, "Only CSV, please.");

    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve"}),
        }],
    );
    tamma_says(&h, "Done.", vec![]);
    wf.orc_queue_drain("proj").unwrap();
    let prompts: Vec<String> = h.chat.calls().into_iter().map(|c| c.prompt).collect();
    let r = get(&wf, &run);
    assert!(
        prompts.iter().any(|p| p.contains("before that question")),
        "{r}\n{prompts:#?}"
    );
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
}

/// What the Orchestrator may answer by itself it still may, whatever message its turn reads:
/// nobody has asked the person about it.
#[test]
fn the_orchestrator_still_answers_by_itself_on_a_turn_for_an_older_message() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    queue_message(&wf, "How is it going?");
    let (work, run) = held_approval(&h, &model, &wf, &[]);
    set_dial(&wf, 100);
    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve"}),
        }],
    );
    tamma_says(&h, "It goes on.", vec![]);
    wf.orc_queue_drain("proj").unwrap();
    let r = get(&wf, &run);
    let prompts: Vec<String> = h.chat.calls().into_iter().map(|c| c.prompt).collect();
    assert_eq!(r["status"], "completed", "{r}\n{prompts:#?}");
}

/// The same for the run's questions: only a message written while they were open answers them.
#[test]
fn a_waiting_message_answers_only_questions_that_were_open_when_it_was_written() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    queue_message(&wf, "Make it blue");
    model.push("assess", vague());
    let run = start_on_project_thread(&wf, "Move a booking instead of cancelling and re-booking");
    queue_message(&wf, "Only admins, CSV is enough.");
    wf.orc_queue_drain("proj").unwrap();
    let held = held_of(&wf, &run);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0]["text"], "Make it blue");
    let read = model.last_prompt("incorporate");
    assert!(read.contains("Only admins, CSV is enough."), "{read}");
    assert!(!read.contains("Make it blue"), "{read}");
}

/// And for a question Tamma asked itself: a message written before it is no reply to it, and
/// leaves it open for the person's real reply.
#[test]
fn a_waiting_message_is_no_reply_to_a_question_tamma_asked_after_it_was_written() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 100);
    queue_message(&wf, "yes");
    tamma_says(&h, "Starting.", vec![ask("Use the staging database?")]);
    person_says(&wf, "Move a booking instead of cancelling and re-booking");
    model.push("assess", vague());
    let run = start_on_project_thread(&wf, "Move a booking instead of cancelling and re-booking");
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Only that meeting moves");
    assert_eq!(get(&wf, &run)["phase"], "respond");

    let calls = h.chat.calls().len();
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(
        h.chat.calls().len(),
        calls,
        "Tamma did not take it as a reply"
    );
    assert_eq!(held_of(&wf, &run).len(), 1);

    tamma_says(&h, "Thanks.", vec![]);
    queue_message(&wf, "Yes, use it");
    wf.orc_queue_drain("proj").unwrap();
    assert_eq!(h.chat.calls().last().unwrap().text, "Yes, use it");
    assert_eq!(held_of(&wf, &run).len(), 1);
}

/// The benchmark (v0.1.43, roombook-move): Tamma asks to confirm the checks and starts the work;
/// the requirements questionnaire opens; the person answers it on its card; while the run adds
/// those answers, the person confirms the checks in chat. The confirmation is the reply to
/// Tamma's question: Tamma gets it, nothing is held, and the run goes on with its own answers.
#[test]
fn a_reply_to_tamma_reaches_tamma_while_requirements_are_gathered() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 100);
    model.push("assess", vague());
    let question = "Please confirm the checks: npm run test and npm run lint.";
    let run = start_from_chat(
        &h,
        &wf,
        "The fix workflow has started.",
        vec![ask(question)],
    );
    // The orchestrator was told to ask this way, and the question shows in the chat as itself.
    assert!(h.chat.calls()[0].prompt.contains("chat.ask"));
    let asked: Vec<_> = events(&h, "ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e.payload["asks"] == true)
        .collect();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].payload["text"], question);
    assert!(
        events(&h, "ORC.TOOL.")
            .iter()
            .all(|e| e.payload["tool"] != "chat.ask"),
        "an asked question is no action card"
    );
    assert_eq!(get(&wf, &run)["waiting_for_you"], true);
    // The person answers the questionnaire on its card; the run is adding the answers.
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Only that meeting moves");
    assert_eq!(get(&wf, &run)["phase"], "respond");

    tamma_says(&h, "Thanks, the workflow will run both.", vec![]);
    let calls = h.chat.calls().len();
    let confirmation = "Confirmed: use the project's own commands, npm run test and npm run lint.";
    let r = person_says(&wf, confirmation);
    assert!(r["requirements"].is_null(), "not held: {r}");
    assert_eq!(h.chat.calls().len(), calls + 1, "a Tamma turn took it");
    assert_eq!(h.chat.calls().last().unwrap().text, confirmation);
    assert!(events(&h, "REQUIREMENTS.ROUTE.ASKED").is_empty());
    assert!(held_of(&wf, &run).is_empty());

    // The run goes on with the questionnaire's answers; nothing is left to route.
    // Keep the dial below the approval level (55) so the approval waits for the person's message.
    set_dial(&wf, 50);
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["held_count"], 0, "{r}");
    assert!(!model.last_prompt("incorporate").contains("npm run lint"));

    // Tamma's question was answered: the next message in the flow's sub-thread goes by the run's rules again.
    let r = person_says_on(&wf, &thread_of(&wf, &run), "approve");
    assert_eq!(r["requirements"]["route"], "approve");
}

/// #1109 review (shepherd): in the requirements thread, only an explicit approval word approves
/// (the same list as a reply the Orchestrator passes on). A generic yes approves nothing and
/// changes nothing: Tamma says what it understood and how to approve, in the person's language,
/// and the card stays.
#[test]
fn a_generic_yes_in_the_requirements_thread_approves_nothing() {
    for (case, (yes, how)) in [
        ("Looks good", "reply with the single word \"approve\""),
        ("ok", "reply with the single word \"approve\""),
        ("lgtm", "reply with the single word \"approve\""),
        ("ship it", "reply with the single word \"approve\""),
        ("تمام", "«موافق»"),
        ("نعم", "«موافق»"),
    ]
    .into_iter()
    .enumerate()
    {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let run = document_posted(&wf, &model, &h);
        let thread = thread_of(&wf, &run);
        // The question round was answered on the way to the approval.
        let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED").len();
        let r = person_says_on(&wf, &thread, yes);
        assert_eq!(r["requirements"]["route"], "not_exact", "case {case}");
        let reply = r["reply"].as_str().unwrap();
        assert!(reply.contains(how), "case {case}");
        let at = get(&wf, &run);
        assert_eq!(at["status"], "active", "case {case}");
        assert_eq!(at["stage"], "approve", "case {case}");
        assert_eq!(at["waiting_for_you"], true, "the card stays");
        assert_eq!(
            h.events_of("REQUIREMENTS.RUN.ANSWERED").len(),
            answered,
            "case {case}: nothing is answered"
        );
    }
    for (case, word) in ["approve", "I approve", "موافق", "أوافق", "اعتمد"]
        .into_iter()
        .enumerate()
    {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let run = document_posted(&wf, &model, &h);
        let r = person_says_on(&wf, &thread_of(&wf, &run), word);
        assert_eq!(r["requirements"]["route"], "approve", "case {case}");
        assert_eq!(get(&wf, &run)["status"], "completed", "case {case}");
    }
}

/// #1109 review (shepherd): in the requirements thread, as for a reply the Orchestrator passes
/// on, an approval word is taken only as the person's first reply to the document. After the
/// person wrote Tamma something else, Tamma's reply may have asked them anything: "approve"
/// approves nothing, and the card stays. The thread's own reply to a generic yes asks nothing,
/// so "approve" after it still approves.
#[test]
fn an_approval_in_the_thread_after_the_person_wrote_tamma_something_else_approves_nothing() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let run = thread_document_posted(&wf, &model);
    let thread = thread_of(&wf, &run);
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED").len();

    tamma_says(
        &h,
        "It covers every invoice. Is that what you meant?",
        vec![],
    );
    let r = person_says(&wf, "Does this cover old invoices too?");
    assert!(r["requirements"].is_null(), "a Tamma turn took it");
    let r = person_says_on(&wf, &thread, "approve");
    assert_eq!(r["requirements"]["route"], "not_first");
    assert!(
        r["reply"].as_str().unwrap().contains("Approve on the card"),
        "the person is told to use the card"
    );
    let at = get(&wf, &run);
    assert_eq!(at["status"], "active");
    assert_eq!(at["stage"], "approve");
    assert_eq!(at["waiting_for_you"], true, "the card stays");
    let r = person_says_on(&wf, &thread, "موافق");
    assert_eq!(r["requirements"]["route"], "not_first");
    assert!(r["reply"].as_str().unwrap().contains("البطاقة"));
    let at = get(&wf, &run);
    assert_eq!(at["status"], "active");
    assert_eq!(at["waiting_for_you"], true, "the card stays");
    assert_eq!(
        h.events_of("REQUIREMENTS.RUN.ANSWERED").len(),
        answered,
        "nothing was answered from chat"
    );

    // The thread's own reply to a generic yes asks nothing: "approve" after it approves.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let run = thread_document_posted(&wf, &model);
    let thread = thread_of(&wf, &run);
    let r = person_says_on(&wf, &thread, "Looks good");
    assert_eq!(r["requirements"]["route"], "not_exact");
    let r = person_says_on(&wf, &thread, "approve");
    assert_eq!(r["requirements"]["route"], "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
}

/// Fable H-B: the thread takes an approval word through the same gate as a reply the
/// Orchestrator passes on. Another run's questions reach the person after this document and
/// before their "approve": two decisions were open when they wrote, so it approves neither.
#[test]
fn an_approval_in_the_thread_while_another_run_waits_on_the_person_approves_nothing() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let run = thread_document_posted(&wf, &model);
    let thread = thread_of(&wf, &run);
    model.push("assess", vague());
    let other = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice import",
                "brief": "Let people import invoices",
                "input": {"original_request": "Let people import invoices"},
                "requirements": {"origin": "chat", "request_id": "msg-2"}}),
            "local:test",
        )
        .unwrap();
    let other = run_of(&wf, other["workflow_id"].as_str().unwrap());
    assert_eq!(
        other["waiting_for_you"], true,
        "the other run asks the person"
    );
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED").len();
    let r = person_says_on(&wf, &thread, "approve");
    // Two decisions open: the thread says so by its code (#1109 re-review F), not "not first".
    assert_eq!(r["requirements"]["route"], "not_taken");
    let at = get(&wf, &run);
    assert_eq!(at["status"], "active");
    assert_eq!(at["waiting_for_you"], true, "the card stays");
    assert_eq!(
        h.events_of("REQUIREMENTS.RUN.ANSWERED").len(),
        answered,
        "nothing was answered from chat"
    );
}

/// Fable L-b: an approval word with no open wait to check it against approves nothing and
/// fails no one: the thread says to use the card.
#[test]
fn an_approval_in_the_thread_with_no_open_wait_approves_nothing() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let run = thread_document_posted(&wf, &model);
    let thread = thread_of(&wf, &run);
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE requirements_runs SET wait = NULL WHERE run_id = ?1",
        [&run],
    )
    .unwrap();
    drop(db);
    let r = person_says_on(&wf, &thread, "approve");
    assert_eq!(r["requirements"]["route"], "not_taken");
    assert_eq!(get(&wf, &run)["status"], "active");
}

/// Fable #1109 review, L5 and L6: an approval word the thread cannot take is told why, from
/// the refusal's code, never "more was said in this chat" when nothing was. Requirements the
/// chat never showed, and a document with no version to check the word against (the version
/// check is never skipped), approve nothing and leave the card.
#[test]
fn an_approval_in_the_thread_is_told_the_reason_it_was_not_taken() {
    let not_taken = |setup: &str, route: &str| {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let run = thread_document_posted(&wf, &model);
        let thread = thread_of(&wf, &run);
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute(setup, [&run]).unwrap();
        drop(db);
        let r = person_says_on(&wf, &thread, "approve");
        // The route and the reply's `reply_kind` are the refusal's own code (#1109 re-review F).
        assert_eq!(r["requirements"]["route"], route, "case={route}");
        let at = get(&wf, &run);
        assert_eq!(at["status"], "active", "case={route}");
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let kind: String = db
            .query_row(
                "SELECT json_extract(body, '$.reply_kind') FROM orc_messages
                 WHERE message_id = ?1",
                [r["reply_id"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kind, route, "case={route} reply_kind");
        assert_eq!(at["waiting_for_you"], true, "the card stays");
        r["reply"].as_str().unwrap().to_owned()
    };
    // Nothing was shown in this chat: its showing record is gone.
    let reply = not_taken(
        "DELETE FROM receipts WHERE scope = 'inputs.kept.orc.wait_shown'
         AND command_id = 'requirements:' || ?1",
        "not_shown",
    );
    assert!(
        reply.contains("were not posted in this chat"),
        "case=not_shown"
    );
    assert!(!reply.contains("more was said"), "case=not_shown");
    // No document: the word cannot name the version it approves.
    let reply = not_taken(
        "UPDATE requirements_data SET document = NULL WHERE run_id = ?1",
        "not_taken",
    );
    assert!(reply.contains("as they are now"), "case=no_document");
    assert!(!reply.contains("more was said"), "case=no_document");
}

/// Fable #1109 re-review, B: a run that Tamma's `workflow.start` call starts shows its approval
/// during that call, and the tool result names the workflow under `result`. That turn's
/// closing words ("Started …", no question) are the showing turn's own, so the person's
/// "approve" right after them, passed on, approves the document.
#[test]
fn a_run_started_by_the_turn_lets_its_closing_words_stand_before_the_persons_approval() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    tamma_says(&h, "Started the invoice export.", vec![start_work()]);
    let r = person_says(&wf, "Let people export invoices");
    let started = r["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool"] == "workflow.start")
        .cloned()
        .expect("a workflow.start result");
    assert_eq!(started["status"], "completed", "code {}", started["code"]);
    let work = started["result"]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let at = get(&wf, &run);
    assert_eq!(at["stage"], "approve", "case=waits_for_approval");
    assert_eq!(at["waiting_for_you"], true, "case=with_the_person");
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    assert_eq!(result["status"], "completed", "{}", brief(&result));
    assert_eq!(get(&wf, &run)["status"], "completed", "case=approved");
}

/// A run in its own sub-thread that waits for the person's approval of its document. The
/// dial stays below the approval level (55): at or above it, a document with nothing open
/// is approved by the dial before anyone writes (CI on fff8fc887).
fn thread_document_posted(wf: &Workflows, model: &Arc<Model>) -> String {
    set_dial(wf, 100);
    model.push("assess", vague());
    let (_work, run) = start(wf, "Let people export invoices");
    set_dial(wf, 50);
    answer_all(wf, &run, "Admins only");
    let at = get(wf, &run);
    assert_eq!(at["stage"], "approve");
    assert_eq!(at["status"], "active");
    assert_eq!(
        at["waiting_for_you"], true,
        "the approval waits for the person"
    );
    assert_eq!(
        at["answers"].as_array().map(Vec::len),
        Some(1),
        "only the person's card answers: nothing approved it"
    );
    run
}

/// Fable H1: the person's held message, sent on to Tamma as a new request, gets a Tamma turn
/// that may ask in plain words ("Shall I start a second run?"). «موافق» after it approves
/// nothing: the card stays.
#[test]
fn an_approval_after_a_held_message_the_person_sent_on_to_tamma_approves_nothing() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let run = thread_document_posted(&wf, &model);
    let thread = thread_of(&wf, &run);
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED").len();
    let r = person_says_on(&wf, &thread, "work on issue #12");
    assert_eq!(r["requirements"]["route"], "ask");
    let message_id = held_of(&wf, &run)[0]["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tamma_says(&h, "Shall I start a second run for issue #12?", vec![]);
    let routed = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "new_request"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(routed["route"], "new_request");
    let r = person_says_on(&wf, &thread, "موافق");
    assert_eq!(r["requirements"]["route"], "not_first");
    let at = get(&wf, &run);
    assert_eq!(at["status"], "active");
    assert_eq!(at["waiting_for_you"], true, "the card stays");
    assert_eq!(
        h.events_of("REQUIREMENTS.RUN.ANSWERED").len(),
        answered,
        "nothing was answered from chat"
    );
}

/// Fable M2: a change the run could not take is held with the card asking where it goes; that
/// card is no "how to approve" reply (the person's words were a real answer), so "approve"
/// after it approves nothing.
#[test]
fn an_approval_after_a_change_the_run_could_not_take_approves_nothing() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let run = thread_document_posted(&wf, &model);
    let thread = thread_of(&wf, &run);
    // The approval offers no change any more: taking the person's change fails.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE requirements_runs SET wait = json_remove(wait, '$.options[1]') WHERE run_id = ?1",
        [&run],
    )
    .unwrap();
    let left: String = db
        .query_row(
            "SELECT json_extract(wait, '$.options') FROM requirements_runs WHERE run_id = ?1",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    let left: Value = serde_json::from_str(&left).unwrap();
    assert_eq!(left.as_array().map(Vec::len), Some(1));
    assert_eq!(left[0]["id"], "approve");
    drop(db);
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED").len();
    let r = person_says_on(&wf, &thread, "Make it PDF, not CSV");
    assert_eq!(
        r["requirements"]["route"], "ask",
        "held after the failed change"
    );
    let r = person_says_on(&wf, &thread, "approve");
    assert_eq!(r["requirements"]["route"], "not_first");
    let at = get(&wf, &run);
    assert_eq!(at["status"], "active");
    assert_eq!(at["waiting_for_you"], true, "the card stays");
    assert_eq!(
        h.events_of("REQUIREMENTS.RUN.ANSWERED").len(),
        answered,
        "nothing was answered from chat"
    );
}

fn runs_started(h: &Harness) -> usize {
    events(h, "WORKFLOW.RUN.STARTED").len()
}

/// D15-6b: Tamma can start a second top-level flow concurrently beside an open requirements run
/// in the same project (no `WORKFLOW.START.REQUIREMENTS_OPEN` refusal); each flow gets its own
/// distinct sub-thread and `orc:<project>` stays free.
#[test]
fn a_second_flow_starts_concurrently_beside_the_open_requirements_run() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 100);
    model.push("assess", vague());
    let run = start_from_chat(
        &h,
        &wf,
        "The fix workflow has started.",
        vec![ask(
            "Please confirm the checks: npm run test and npm run lint.",
        )],
    );
    assert_eq!(runs_started(&h), 1);
    let first_thread = thread_of(&wf, &run);
    assert_ne!(first_thread, "orc:proj");
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Only that meeting moves");
    assert_eq!(get(&wf, &run)["phase"], "respond");

    model.push("assess", vague());
    tamma_says(&h, "Starting a second flow.", vec![start_work()]);
    let r = person_says(&wf, "Start a second flow beside the open one.");
    assert!(r["requirements"].is_null(), "a Tamma turn took it: {r}");
    let started = r["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool"] == "workflow.start")
        .cloned()
        .unwrap_or_else(|| panic!("no workflow.start result: {r}"));
    assert_eq!(started["status"], "completed", "{started}");
    assert_eq!(runs_started(&h), 2, "second flow started concurrently");
    let second_work = started["result"]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second_run = run_of(&wf, &second_work)["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(thread_of(&wf, &second_run), first_thread);
    assert_ne!(thread_of(&wf, &second_run), "orc:proj");
    let open_runs = wf.requirements_list(json!({"open_only": true})).unwrap();
    assert_eq!(
        open_runs["runs"].as_array().unwrap().len(),
        2,
        "{open_runs}"
    );
    assert_eq!(get(&wf, &run)["status"], "active");
}

/// A held message routed as "new request" starts its work beside the open run.
#[test]
fn a_new_request_the_person_routes_starts_its_work_beside_the_open_run() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    tamma_says(&h, "", vec![]);
    person_says(&wf, "Let people export invoices");
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["stage"], "ask");
    assert_eq!(runs_started(&h), 1);

    let r = person_says_on(&wf, &work, "work on issue #12");
    assert_eq!(r["requirements"]["route"], "ask", "{r}");
    let message_id = held_of(&wf, &run)[0]["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Automated starts, so the start runs at once rather than waiting on a card.
    set_dial(&wf, 100);
    model.push("assess", vague());
    tamma_says(&h, "Starting issue #12.", vec![start_work()]);
    let routed = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "new_request"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(routed["route"], "new_request");
    let started = routed["turn"]["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool"] == "workflow.start")
        .cloned()
        .unwrap_or_else(|| panic!("no workflow.start result: {routed}"));
    assert_eq!(started["status"], "completed", "{started}");
    assert_eq!(runs_started(&h), 2, "the new request's work started");
    // The first run is still open beside it.
    assert_eq!(get(&wf, &run)["status"], "active");
}

fn issue_work(issue: &str) -> ToolCall {
    ToolCall {
        tool: "issue.work".into(),
        args: json!({"issue": issue}),
    }
}

fn clear_issue(reference: &str) -> Issue {
    Issue {
        tracker: Tracker::Github,
        reference: reference.into(),
        title: "Saving an empty file crashes".into(),
        body: "Open an empty file and press save. Expected: the file is saved without an error."
            .into(),
        state: "open".into(),
        labels: vec![],
        comments: vec![],
        linked_prs: vec![],
        url: String::new(),
        updated_at: "2026-11-30T10:00:00Z".into(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    }
}

/// A project folder on the GitHub repository `acme/app`, with issues #3 and #4 in its tracker.
fn with_issues(h: &Harness, wf: &Workflows, repo: &std::path::Path) {
    common::git(
        repo,
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
    );
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    let issues = RecordingIssues::new();
    issues.add(clear_issue("acme/app#3"));
    issues.add(clear_issue("acme/app#4"));
    wf.set_issue_tracker(issues);
    let _ = h;
}

fn result_of<'a>(r: &'a Value, tool: &str) -> Vec<&'a Value> {
    r["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["tool"] == tool)
        .collect()
}

/// D15-6b: neither `workflow.start` nor `issue.work` is refused with
/// `WORKFLOW.START.REQUIREMENTS_OPEN` when another flow's requirements run is open in the same
/// project; each flow proceeds according to the autonomy dial (starting immediately at 100 or
/// proposing a card at 0).
#[test]
fn workflow_start_and_issue_work_proceed_beside_an_open_requirements_run() {
    for (tool, dial, expected_status) in [
        ("workflow.start", 0, "approval_required"),
        ("issue.work", 100, "completed"),
        ("issue.work", 0, "approval_required"),
    ] {
        let (h, repo) = Harness::new().with_git();
        let model = Model::new();
        let brain = FakeBrain::new();
        let wf = open(&h, &model, Some(&brain), 3);
        with_issues(&h, &wf, &repo);
        set_dial(&wf, 100);
        model.push("assess", vague());
        let run = start_from_chat(
            &h,
            &wf,
            "The fix workflow has started.",
            vec![ask(
                "Please confirm the checks: npm run test and npm run lint.",
            )],
        );
        brain.offline.store(true, Ordering::SeqCst);
        answer_all(&wf, &run, "Only that meeting moves");
        set_dial(&wf, dial);
        let call = match tool {
            "issue.work" => issue_work("acme/app#3"),
            _ => start_work(),
        };
        tamma_says(&h, "Starting it.", vec![call]);
        let r = person_says(&wf, "Confirmed, and take on acme/app#3 as well.");
        let results = result_of(&r, tool);
        assert_eq!(results.len(), 1, "{tool} at {dial}: {r}");
        assert_eq!(
            results[0]["status"], expected_status,
            "{tool} at {dial}: {r}"
        );
        assert_ne!(results[0]["code"], "WORKFLOW.START.REQUIREMENTS_OPEN");
        assert!(
            events(&h, "ORC.TOOL.DENIED")
                .iter()
                .all(|e| e.payload["code"] != "WORKFLOW.START.REQUIREMENTS_OPEN"),
            "{tool} at {dial}: must not emit WORKFLOW.START.REQUIREMENTS_OPEN"
        );
    }
}

/// A "new request" turn may take on an issue beside the open run, but only one
/// start per reply: a second issue, or a flow after it, is refused as already started.
#[test]
fn a_new_request_takes_on_one_issue_and_no_more_in_one_reply() {
    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    with_issues(&h, &wf, &repo);
    set_dial(&wf, 0);
    tamma_says(&h, "", vec![]);
    person_says(&wf, "Let people export invoices");
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let r = person_says_on(&wf, &work, "work on issue #3");
    assert_eq!(r["requirements"]["route"], "ask", "{r}");
    let message_id = held_of(&wf, &run)[0]["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    set_dial(&wf, 100);
    model.push("assess", vague());
    tamma_says(
        &h,
        "Taking on #3.",
        vec![
            issue_work("acme/app#3"),
            issue_work("acme/app#4"),
            start_work(),
        ],
    );
    let routed = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "new_request"}),
            "local:test",
        )
        .unwrap();
    let turn = &routed["turn"];
    let works = result_of(turn, "issue.work");
    assert_eq!(works.len(), 2, "{turn}");
    assert_eq!(works[0]["status"], "completed", "{turn}");
    assert!(works[0]["result"]["workflow_id"].is_string(), "{turn}");
    assert_eq!(works[1]["status"], "denied", "{turn}");
    assert_eq!(
        works[1]["reason"],
        "Work has already been started or proposed for this message."
    );
    let starts = result_of(turn, "workflow.start");
    assert_eq!(starts[0]["status"], "denied", "{turn}");
    assert_eq!(runs_started(&h), 2, "only the one issue's work started");
    assert_eq!(get(&wf, &run)["status"], "active");
}

/// Review probe 1: a start turn that ends "let me know…" asks nothing. Without `chat.ask` the
/// person's reply during the questionnaire is its answer, as before.
#[test]
fn a_reply_during_the_questionnaire_is_its_answer_when_tamma_asked_nothing() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push("assess", vague());
    let run = start_from_chat(
        &h,
        &wf,
        "Started. Let me know if you want anything changed?",
        vec![],
    );
    assert_eq!(get(&wf, &run)["stage"], "ask");
    let calls = h.chat.calls().len();
    let r = person_says_on(&wf, &thread_of(&wf, &run), "Only admins, CSV is enough.");
    assert_eq!(r["requirements"]["route"], "answer", "{r}");
    // No Tamma turn on it (approving runs the work on, which may call the model itself).
    assert!(h.chat.calls()[calls..]
        .iter()
        .all(|c| c.text != "Only admins, CSV is enough."));
    assert!(model
        .last_prompt("incorporate")
        .contains("Only admins, CSV is enough."));
    assert!(held_of(&wf, &run).is_empty());
}

/// Review probe 2: Tamma asked (with no question mark or trigger words), then the run opened
/// its questions. A reply could answer either: it is never silently made the run's answer, the
/// person says which, and either choice reaches its target, also after the run ended.
#[test]
fn a_message_that_could_answer_tamma_or_the_run_is_asked_about_and_reaches_either() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    tamma_says(
        &h,
        "",
        vec![ask(
            "I need to know which test command the checks should run.",
        )],
    );
    tamma_says(&h, "", vec![]);
    person_says(&wf, "Let people export invoices");
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["stage"], "ask");

    let calls = h.chat.calls().len();
    let asked = person_says_on(&wf, &work, "npm test");
    assert_eq!(asked["requirements"]["route"], "ask", "{asked}");
    assert_eq!(
        asked["reply"],
        "Is this your reply to Tamma, or an answer to the requirements questions?"
    );
    assert_eq!(h.chat.calls().len(), calls, "held until the person says");
    assert_eq!(
        get(&wf, &run)["stage"],
        "ask",
        "not taken as the run's answer"
    );
    let held = held_of(&wf, &run);
    assert_eq!(held[0]["tamma_asked"], true, "{held:?}");
    let message_id = held[0]["message_id"].as_str().unwrap().to_owned();

    // The person answers the questionnaire on its card and approves: the run ends, and the
    // saved message still offers itself as the reply to Tamma's open question.
    answer_all(&wf, &run, "Admins");
    respond(&wf, &run, "approve");
    let r = get(&wf, &run);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["held_messages"][0]["tamma_asked"], true, "{r}");

    // Sent to Tamma, it is a Tamma turn with the person's text.
    tamma_says(&h, "Noted: npm test.", vec![]);
    let routed = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "new_request"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(routed["route"], "new_request");
    assert_eq!(h.chat.calls().len(), calls + 1);
    assert_eq!(h.chat.calls().last().unwrap().text, "npm test");
    // Routed already: a second try says so with a code Desktop words as "already handled".
    let gone = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "dismiss"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(gone.data.unwrap()["code"], "WORKFLOW.HELD_MESSAGE_GONE");
}

/// A held reply keeps offering itself as Tamma's answer while a later message is held too; it
/// stops once a later message of the person reached Tamma.
#[test]
fn a_saved_reply_to_tamma_stays_one_until_another_message_reaches_tamma() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    tamma_says(
        &h,
        "",
        vec![ask("Which test command should the checks run?")],
    );
    person_says(&wf, "Let people export invoices");
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    person_says_on(&wf, &work, "npm test");
    person_says_on(&wf, &work, "or pnpm test, whichever exists");
    let held = held_of(&wf, &run);
    assert_eq!(held.len(), 2);
    assert!(held.iter().all(|m| m["tamma_asked"] == true), "{held:?}");
    // The second goes to Tamma: the first no longer answers an open question.
    tamma_says(&h, "I'll use pnpm test.", vec![]);
    wf.requirements_route(
        json!({"run_id": run, "message_id": held[1]["message_id"], "route": "new_request"}),
        "local:test",
    )
    .unwrap();
    let held = held_of(&wf, &run);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["tamma_asked"], false, "{held:?}");
    // Tamma's question is answered: a reply in the flow's sub-thread is the run's answer again.
    let r = person_says_on(&wf, &work, "Only admins, CSV is enough.");
    assert_eq!(r["requirements"]["route"], "answer", "{r}");
}

/// "Work on issue #N" while Tamma's question is open is held as a request, never as a reply.
#[test]
fn a_work_request_is_held_as_a_request_even_while_tamma_asks() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    tamma_says(&h, "", vec![ask("Which issue should come first?")]);
    // Its wording asks too: a work request is still no reply to it.
    tamma_says(&h, "Which one should I take first?", vec![]);
    person_says(&wf, "Let people export invoices");
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    for working in [false, true] {
        if working {
            brain.offline.store(true, Ordering::SeqCst);
            answer_all(&wf, &run, "Admins");
            assert_eq!(get(&wf, &run)["phase"], "respond");
        }
        let calls = h.chat.calls().len();
        let r = person_says_on(&wf, &work, "work on issue #12");
        assert_eq!(r["requirements"]["route"], "ask", "{r}");
        assert_eq!(
            r["reply"],
            "Answer to the open questions, or a new request?"
        );
        assert_eq!(h.chat.calls().len(), calls, "no Tamma turn, no second flow");
        let held = held_of(&wf, &run);
        assert_eq!(held.last().unwrap()["tamma_asked"], false, "{held:?}");
    }
}

fn someone_else_says(wf: &Workflows, text: &str) -> Value {
    wf.orc_project_chat_from(
        json!({"text": text, "project_id": "proj"}),
        "local:test",
        None,
        false,
    )
    .unwrap()
}

fn someone_else_says_on(wf: &Workflows, thread: &str, text: &str) -> Value {
    wf.orc_project_chat_from(
        json!({"text": text, "project_id": "proj", "thread_id": thread}),
        "local:test",
        None,
        false,
    )
    .unwrap()
}

/// Review probe (head a6a20132): only the person replies to Tamma's question. While Tamma's
/// question is open and the run works, a message not from the person is refused as before, gets
/// no Tamma turn and leaves the question open: the person's confirmation after it still reaches
/// Tamma as the reply.
#[test]
fn a_message_not_from_the_person_never_answers_tamma_while_the_run_works() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 100);
    model.push("assess", vague());
    let run = start_from_chat(
        &h,
        &wf,
        "The fix workflow has started.",
        vec![ask(
            "Please confirm the checks: npm run test and npm run lint.",
        )],
    );
    let thread = thread_of(&wf, &run);
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Only that meeting moves");
    assert_eq!(get(&wf, &run)["phase"], "respond");

    let calls = h.chat.calls().len();
    let r = someone_else_says_on(&wf, &thread, "status please");
    assert_eq!(r["requirements"]["route"], "refused", "{r}");
    assert_eq!(h.chat.calls().len(), calls, "no Tamma turn");

    tamma_says(&h, "Thanks, the workflow will run both.", vec![]);
    let confirmation = "Confirmed: npm run test and npm run lint.";
    let r = person_says_on(&wf, &thread, confirmation);
    assert!(r["requirements"].is_null(), "not held: {r}");
    assert_eq!(h.chat.calls().len(), calls + 1, "a Tamma turn took it");
    assert_eq!(h.chat.calls().last().unwrap().text, confirmation);
    assert!(held_of(&wf, &run).iter().all(|m| m["text"] != confirmation));
}

/// The waiting variant: a message not from the person is never the run's answer, and neither
/// it nor an earlier one that reached a Tamma turn closes Tamma's question. The person's reply
/// is still asked about as a possible reply to Tamma.
#[test]
fn a_message_not_from_the_person_neither_answers_the_run_nor_closes_tammas_question() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    tamma_says(
        &h,
        "",
        vec![ask("Which test command should the checks run?")],
    );
    person_says(&wf, "Let people export invoices");
    // With no run open, someone else's message is a Tamma turn as usual, but no reply to the
    // question Tamma asked the person.
    tamma_says(&h, "Working on it.", vec![]);
    let r = someone_else_says(&wf, "status please");
    assert!(r["requirements"].is_null(), "{r}");
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["stage"], "ask");

    let calls = h.chat.calls().len();
    let r = someone_else_says_on(&wf, &work, "Admins only");
    assert_eq!(r["requirements"]["route"], "refused", "{r}");
    assert_eq!(get(&wf, &run)["stage"], "ask", "not the run's answer");
    assert_eq!(get(&wf, &run)["phase"], "human");
    assert_eq!(h.chat.calls().len(), calls, "no Tamma turn");

    let r = person_says_on(&wf, &work, "npm test");
    assert_eq!(
        r["reply"], "Is this your reply to Tamma, or an answer to the requirements questions?",
        "{r}"
    );
    let held = held_of(&wf, &run);
    let reply = held.iter().find(|m| m["text"] == "npm test").unwrap();
    assert_eq!(reply["tamma_asked"], true, "{held:?}");
}

/// `chat.ask` without a question asks nothing.
#[test]
fn chat_ask_needs_a_question() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    tamma_says(&h, "", vec![ask("   ")]);
    tamma_says(&h, "Never mind.", vec![]);
    let r = person_says(&wf, "hello");
    assert_eq!(r["tool_results"][0]["status"], "failed", "{r}");
    assert!(events(&h, "ORC.MESSAGE.APPENDED")
        .iter()
        .all(|e| e.payload["asks"] != true));
}

/// `chat.ask` forwards suggested `options` and structured `questions` in `ORC.MESSAGE.APPENDED`,
/// and synthesizes readable fallback text when called with structured `questions` alone.
#[test]
fn chat_ask_forwards_suggested_options_and_structured_questions() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    tamma_says(
        &h,
        "",
        vec![tamma_workflows::ports::ToolCall {
            tool: "chat.ask".into(),
            args: json!({
                "question": "Which format should exports use?",
                "options": ["CSV", "PDF", "CSV"],
            }),
        }],
    );
    let r = person_says(&wf, "Let people export invoices");
    assert_eq!(r["tool_results"][0]["status"], "completed", "{r}");
    let asked: Vec<_> = events(&h, "ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e.payload["asks"] == true)
        .collect();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].payload["text"], "Which format should exports use?");
    assert_eq!(asked[0].payload["options"], json!(["CSV", "PDF"]));
    assert!(asked[0].payload.get("questions").is_none());

    // Structured `questions` without a separate `question` string still succeeds with readable fallback text.
    tamma_says(
        &h,
        "",
        vec![tamma_workflows::ports::ToolCall {
            tool: "chat.ask".into(),
            args: json!({
                "questions": [
                    {"id": "audience", "text": "Who can export?", "options": ["Admins only", "All users"]},
                    {"id": "format", "text": "Default file format?", "options": ["CSV", "PDF"]},
                ]
            }),
        }],
    );
    let r2 = person_says(&wf, "CSV");
    assert_eq!(r2["tool_results"][0]["status"], "completed", "{r2}");
    let asked2: Vec<_> = events(&h, "ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e.payload["asks"] == true)
        .collect();
    assert_eq!(asked2.len(), 2);
    assert_eq!(
        asked2[1].payload["text"],
        "1. Who can export?\n2. Default file format?"
    );
    assert_eq!(asked2[1].payload["questions"].as_array().unwrap().len(), 2);
    assert_eq!(
        asked2[1].payload["questions"][0]["options"],
        json!(["Admins only", "All users"])
    );
}

#[test]
fn an_answer_given_in_time_is_replayed_as_of_when_it_was_given() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let wait = get(&wf, &run)["wait"].clone();
    let expires = wait["expires_at_ms"].as_i64().unwrap();
    drop(wf);
    // A crash right after the person answered (in time) and before the answer was applied.
    let conn = rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap();
    conn.execute(
        "UPDATE requirements_runs SET phase = 'respond', pending_choice = 'proceed',
            answered_by = 'person', choice_at_ms = ?2 WHERE run_id = ?1",
        rusqlite::params![run, expires - 1_000],
    )
    .unwrap();
    drop(conn);
    // The daemon comes back after the deadline: the answer still counts.
    h.clock.set(expires + 60_000);
    let wf = open(&h, &model, None, 3);
    wf.recover().unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["assumption_reason"], "user_skipped");
    assert_eq!(work_status(&wf, &work), "waiting");
}

#[test]
fn a_run_and_its_work_left_half_ended_by_a_crash_are_settled_on_resume() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (work_a, run_a) = start(&wf, "Let people export invoices");
    model.push("assess", vague());
    let (work_b, run_b) = start(&wf, "Let people import invoices");
    drop(wf);
    let conn = rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap();
    // A: the run was cancelled, the crash came before its work was.
    conn.execute(
        "UPDATE requirements_runs SET status = 'cancelled', phase = 'done' WHERE run_id = ?1",
        [&run_a],
    )
    .unwrap();
    // B: the work was cancelled, the crash came before its run was.
    conn.execute(
        "UPDATE workflows SET status = 'cancelled' WHERE workflow_id = ?1",
        [&work_b],
    )
    .unwrap();
    drop(conn);
    let wf = open(&h, &model, None, 3);
    wf.recover().unwrap();
    assert_eq!(work_status(&wf, &work_a), "cancelled");
    assert_eq!(get(&wf, &run_b)["status"], "cancelled");
    assert_eq!(get(&wf, &run_a)["status"], "cancelled");
    let _ = work_b;
}

#[test]
fn a_resume_that_asks_for_a_cancel_being_sent_leaves_it_to_the_one_sender() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (_, run) = start(&wf, "Let people export invoices");
    let cancels = || {
        brain
            .received
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("\"cancel\""))
            .count()
    };
    let (arrived, heard) = std::sync::mpsc::channel();
    let (release, go) = std::sync::mpsc::channel();
    *brain.cancel_hold.lock().unwrap() = Some((arrived, go));
    std::thread::scope(|s| {
        let canceller = s.spawn(|| wf.requirements_cancel(json!({"run_id": run}), "local:test"));
        heard
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        // A resume while the cancel is out only marks the run.
        wf.requirements_resume(json!({})).unwrap();
        assert_eq!(cancels(), 1);
        release.send(()).unwrap();
        canceller.join().unwrap().unwrap();
    });
    // The sender went round again and found the end confirmed: nothing more was sent, and it
    // gave its place up.
    assert_eq!(cancels(), 1);
    assert_eq!(wf.remote_cancels_in_flight(), 0);
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(cancels(), 1);
}

#[test]
fn a_cancel_the_server_missed_is_sent_again_and_brain_wait_without_action_key_asks_person() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let remote = get(&wf, &run)["remote_run_id"].as_str().unwrap().to_owned();

    // Offline: the run ends here, and the server's run stays open for now.
    brain.offline.store(true, Ordering::SeqCst);
    wf.requirements_cancel(json!({"run_id": run}), "local:test")
        .unwrap();
    assert_eq!(get(&wf, &run)["status"], "cancelled");
    assert_eq!(work_status(&wf, &work), "cancelled");
    assert!(!brain.state(&remote).is_terminal());

    // Back online with nothing open here: resume ends it there, once.
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(
        brain.state(&remote).reason_code.as_deref(),
        Some("cancelled")
    );
    let cancels = || {
        brain
            .received
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains("\"cancel\""))
            .count()
    };
    assert_eq!(cancels(), 1);
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(cancels(), 1, "confirmed, then left alone");

    // A Brain wait that names no action key keeps asking the person even at full automation.
    brain.drop_action_key.store(true, Ordering::SeqCst);
    set_dial(&wf, 100);
    model.push(
        "assess",
        json!({"score": 0.1, "confidence": 0.9, "rationale": "Clear.", "ambiguities": []}),
    );
    let (_, run) = start(
        &wf,
        "Add a CSV export button for admins on the invoices page",
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(!brain
        .received
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.contains("\"respond\"")));
}

/// The writer's reply for a document that leaves two points open.
fn write_with_open_points() -> Value {
    json!({"issueId": "local", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
    ], "summary": "Invoice export for admins.", "outOfScope": [], "assumptions": [],
    "openPoints": ["Should archived invoices be exported?", "Which time zone do the dates use?"]})
}

fn open_points_task(wf: &Workflows, work: &str) -> Value {
    let inbox = wf.task_inbox(json!({"workflow_id": work})).unwrap();
    inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == "Open points in the requirements")
        .cloned()
        .unwrap_or(Value::Null)
}

fn answer_open_points(wf: &Workflows, task: &Value, principal: &str) -> Result<Value> {
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": format!("open-points-{principal}"),
            "response": "accept",
            "answers": [
                {"questionId": "op-1", "answer": "No, active invoices only."},
                {"questionId": "op-2", "answer": "UTC."},
            ],
        }),
        principal,
    )
}

/// Open points in the approved requirements go to the person before planning, on the local
/// and the Tamma AI requirements engine: only the person answers them, nobody answering holds
/// the run, and the answers reach the planner and the plan reviewer as the person's.
#[test]
fn open_requirement_points_are_asked_before_planning_and_never_guessed() {
    for brain in [None, Some(FakeBrain::new())] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, brain.as_ref(), 3);
        set_dial(&wf, 100);
        model.push("write", write_with_open_points());
        let (work, run) = start(&wf, "Let people export invoices");
        // Automation never approves a document that leaves points open: the person does.
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{r}");
        let doc = r["document"].as_str().unwrap();
        assert!(
            doc.contains("## Open points") && doc.contains("time zone"),
            "{doc}"
        );
        respond(&wf, &run, "approve");
        assert_eq!(get(&wf, &run)["status"], "completed");

        // The work waits at the open points; nothing planned them.
        wf.drive(&work).unwrap();
        assert_eq!(work_status(&wf, &work), "waiting");
        let plans = |h: &Harness| {
            h.agent
                .calls()
                .into_iter()
                .filter(|c| c.document_type == tamma_workflows::documents::DocumentTypeKey::Plan)
                .count()
        };
        assert_eq!(plans(&h), 0, "planning never starts on an open point");
        let task = open_points_task(&wf, &work);
        assert_eq!(task["kind"], "clarification", "{task}");
        assert_eq!(task["subject"]["questions"].as_array().unwrap().len(), 2);

        // An agent, Tamma itself or a schedule cannot answer them.
        for principal in [
            "agent:planner",
            "orc:proj:main",
            "schedule:nightly",
            "tamma:auto",
        ] {
            let err = answer_open_points(&wf, &task, principal).unwrap_err();
            assert_eq!(
                err.stable_code(),
                Some(tamma_workflows::open_points::PERSON_ONLY),
                "{principal}"
            );
        }
        // Nobody answering: the run holds, again and again; it is never done and nothing guesses.
        for _ in 0..2 {
            wf.drive(&work).unwrap();
            assert_eq!(work_status(&wf, &work), "waiting");
        }
        assert_eq!(plans(&h), 0);

        // The person answers: planning starts with their answers as an input.
        answer_open_points(&wf, &task, "local:test").unwrap();
        wf.drive(&work).unwrap();
        let plan = h
            .agent
            .calls()
            .into_iter()
            .find(|c| c.document_type == tamma_workflows::documents::DocumentTypeKey::Plan)
            .expect("planning ran after the answers");
        let prompt = plan.render_prompt();
        assert!(prompt.contains("The person's answer: UTC."), "{prompt}");
        assert!(
            prompt.contains("The person already answered the points listed as open"),
            "{prompt}"
        );
        let planned = h
            .events_of(tamma_workflows::inputs::EVENT)
            .into_iter()
            .find(|e| e["stage_key"] == "plan")
            .unwrap();
        assert!(
            planned["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["kind"] == "answers"
                    && i["id"]
                        .as_str()
                        .unwrap()
                        .starts_with("answers:open-points-")),
            "{planned}"
        );
        // Reviewers receive the same answers and know those points are settled.
        let review = h
            .agent
            .calls()
            .into_iter()
            .find(|c| c.document_type == tamma_workflows::documents::DocumentTypeKey::Review)
            .expect("the plan was reviewed");
        assert!(
            review
                .render_prompt()
                .contains("The person already answered the points listed as open"),
            "{}",
            review.render_prompt()
        );
        // The open points' text never reaches events.
        for e in h.events.lock().unwrap().iter() {
            let s = e.payload.to_string();
            assert!(!s.contains("time zone") && !s.contains("UTC."), "{s}");
        }
    }
}

/// Approved requirements that leave points open: each point is asked once, on the open points
/// card, and nothing asks it again. (A benchmark run asked 5 questions, then 6 "Clarify
/// requirements" from the ambiguity check restating the document's open points in new words,
/// then the same points again on the open points card: the reworded answers never matched.)
#[test]
fn open_points_in_approved_requirements_are_asked_once() {
    use tamma_workflows::documents::DocumentTypeKey;
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push("write", write_with_open_points());
    // An ambiguity check that restates the document's open points in its own words.
    h.agent.push_body(
        DocumentTypeKey::AmbiguityAssessment,
        json!({"score": 0.4, "threshold": 0.5, "recommendation": "clarify", "ambiguities": [
            {"id": "A-1", "kind": "scope", "impact": "medium",
                "description": "It is not decided whether archived invoices are part of the export."},
            {"id": "A-2", "kind": "requirement", "impact": "medium",
                "description": "The time zone of the exported dates is not settled."}
        ]}),
    );
    let (work, run) = start(&wf, "Let people export invoices");
    respond(&wf, &run, "approve");
    wf.drive(&work).unwrap();
    let clarifications = |wf: &Workflows| -> Vec<Value> {
        wf.task_inbox(json!({"workflow_id": work})).unwrap()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == "clarification")
            .cloned()
            .collect()
    };
    let cards = clarifications(&wf);
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["title"], "Open points in the requirements");
    assert_eq!(
        cards[0]["subject"]["questions"].as_array().unwrap().len(),
        2
    );
    let ambiguity_turns = h
        .agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == DocumentTypeKey::AmbiguityAssessment)
        .count();
    assert_eq!(ambiguity_turns, 0, "the open points are not assessed again");

    answer_open_points(&wf, &cards[0], "local:test").unwrap();
    wf.drive(&work).unwrap();
    // Planning ran on the answers; no card asked the same points again.
    assert!(h
        .agent
        .calls()
        .iter()
        .any(|c| c.document_type == DocumentTypeKey::Plan));
    let pending: Vec<Value> = clarifications(&wf)
        .into_iter()
        .filter(|t| t["status"] == "pending")
        .collect();
    assert!(pending.is_empty(), "{pending:?}");
}

/// A document whose assumptions say a point is still open ("open, must not be guessed") is
/// treated the same: the person answers it first.
#[test]
fn an_assumption_left_open_is_an_open_point() {
    use tamma_workflows::requirements::stages::open_points;
    let doc = "# Requirements\n\n## Acceptance criteria\n\n- AC-1: x\n\n## Assumptions\n\n- Totals round half up.\n- Retention period: open, must not be guessed.\n- Who receives the alert is unresolved.\n";
    assert_eq!(
        open_points(doc),
        [
            "Retention period: open, must not be guessed.",
            "Who receives the alert is unresolved."
        ]
    );
    let doc = "# Requirements\n\n## Assumptions\n\n- None\n\n## Open points\n\n- Which format?\n";
    assert_eq!(open_points(doc), ["Which format?"]);
    assert!(
        open_points("# Requirements\n\n## Assumptions\n\n- Totals round half up.\n").is_empty()
    );
}

#[derive(Debug, Default)]
struct RecordingCloud(Mutex<u32>);

impl tamma_workflows::service::CloudPlanner for RecordingCloud {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _request: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, _wf: &tamma_workflows::engine::WorkflowRow, _playbook: &str) -> Result<String> {
        *self.0.lock().unwrap() += 1;
        Ok("cell-run".into())
    }
    fn status(&self, _run_id: &str) -> Result<String> {
        Ok("completed".into())
    }
    fn cancel(&self, _run_id: &str) -> Result<()> {
        Ok(())
    }
}

/// A Tamma AI work run does not start on the server while open points wait for the person.
#[test]
fn a_tamma_ai_run_waits_for_the_open_points_too() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let cloud = Arc::new(RecordingCloud::default());
    wf.set_cloud_planner(cloud.clone());
    set_dial(&wf, 100);
    model.push("write", write_with_open_points());
    let s = wf
        .workflow_start(
            json!({"definition_id": "tamma-ai.issue-to-pr", "project_id": "proj", "title": "Invoice export",
                "brief": "Let people export invoices", "input": {"original_request": "Let people export invoices"},
                "requirements": {"origin": "chat", "request_id": "msg-2"}}),
            "local:test",
        )
        .unwrap();
    let work = s["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    respond(&wf, &run, "approve");
    wf.drive(&work).unwrap();
    assert_eq!(work_status(&wf, &work), "waiting");
    assert_eq!(*cloud.0.lock().unwrap(), 0, "nothing started on Tamma AI");
    let task = open_points_task(&wf, &work);
    answer_open_points(&wf, &task, "local:test").unwrap();
    wf.drive(&work).unwrap();
    assert_eq!(*cloud.0.lock().unwrap(), 1);
}

/// The tabby smoke run's assumptions, word for word in shape: each defers the decision.
const DEFERRED: &str =
    "Rate correction screen: the implementer decides each one, following SPEC.md patterns.";

fn write_with(assumptions: &[&str]) -> Value {
    json!({"issueId": "local", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "An admin can correct a rate.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
    ], "summary": "Rate correction.", "outOfScope": [], "assumptions": assumptions, "openPoints": []})
}

/// An assumption that leaves the decision to the implementer is sent back for a repair round;
/// a concrete decision is kept; one still deferred after the repair stays an open point for
/// the person, never an assumption.
#[test]
fn an_assumption_must_be_a_concrete_decision() {
    // Repaired into a concrete decision.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("write", write_with(&[DEFERRED]));
    model.push(
        "write",
        write_with(&[
            "No page control for rate correction; PATCH only.",
            "A rate sent with USD is rejected with 400.",
        ]),
    );
    let (_, run) = start(&wf, "Let admins correct exchange rates");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    let repair = model.last_prompt("write");
    assert!(
        repair.contains("leave the decision to someone else")
            && repair.contains("SPEC.md patterns"),
        "{repair}"
    );
    let doc = r["document"].as_str().unwrap();
    assert!(
        doc.contains("- A rate sent with USD is rejected with 400."),
        "{doc}"
    );
    assert!(!doc.contains("implementer decides"), "{doc}");
    assert_eq!(model.stages().iter().filter(|s| *s == "write").count(), 2);

    // Still deferred after the repair: an open point for the person.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push("write", write_with(&[DEFERRED]));
    model.push("write", write_with(&[DEFERRED, "Totals round half up."]));
    let (work, run) = start(&wf, "Let admins correct exchange rates");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "automation does not approve it: {r}");
    let doc = r["document"].as_str().unwrap();
    let (assumptions, open) = doc.split_once("## Open points").unwrap();
    assert!(!assumptions.contains("implementer decides"), "{doc}");
    assert!(assumptions.contains("- Totals round half up."), "{doc}");
    assert!(open.contains(DEFERRED), "{doc}");
    // And the person answers it before any planning.
    respond(&wf, &run, "approve");
    wf.drive(&work).unwrap();
    assert_eq!(work_status(&wf, &work), "waiting");
    let task = open_points_task(&wf, &work);
    assert_eq!(task["subject"]["questions"][0]["question"], DEFERRED);
}

/// A short follow-up message after a run escalated starts a new run that keeps the earlier
/// one's open points, questions and answers as inputs.
#[test]
fn a_follow_up_run_in_the_thread_inherits_the_earlier_run() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    // Run 1: asks, gets an answer, then stops for the person.
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which currencies can be corrected?"}]}),
    );
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins correct EUR rates.",
        "remainingAmbiguities": ["Is a correction audited?"], "resolved": false}),
    );
    model.push(
        "assess",
        json!({"score": 0.7, "confidence": 0.8, "rationale": "Conflicts with the rate lock.", "escalate": true,
            "ambiguities": [{"id": "A2", "description": "Is a correction audited?", "severity": "high"}]}),
    );
    let (first_work, first) = start(&wf, "Let admins correct exchange rates");
    answer_all(&wf, &first, "EUR only");
    assert_eq!(
        get(&wf, &first)["status"],
        "active",
        "Verdict::Escalate keeps the requirements run active instead of cancelling: {}",
        get(&wf, &first)
    );
    assert_ne!(common::status(&wf, &first_work)["status"], "cancelled");

    // Run 2: one line.
    let (_, second) = start(&wf, "Just go ahead with it.");
    assert_ne!(first, second);
    let assess = model
        .turns
        .lock()
        .unwrap()
        .iter()
        .rfind(|t| t.stage == "assess")
        .map(|t| t.prompt.clone())
        .unwrap();
    assert!(
        assess.contains("follows an earlier one in the same thread"),
        "{assess}"
    );
    assert!(
        assess.contains("Let admins correct exchange rates"),
        "{assess}"
    );
    assert!(
        assess.contains("Which currencies can be corrected?") && assess.contains("EUR only"),
        "{assess}"
    );
    assert!(assess.contains("Is a correction audited?"), "{assess}");
    let recorded = h
        .events_of(tamma_workflows::inputs::EVENT)
        .into_iter()
        .filter(|e| e["run_id"] == second.as_str())
        .collect::<Vec<_>>();
    let ids: Vec<String> = recorded[0]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(ids.contains(&format!("earlier-{first}")), "{ids:?}");
    assert!(ids.contains(&format!("answers-{first}")), "{ids:?}");
}

/// A synthetic ticket shaped like the tabby smoke run (no real content): several goals, two
/// bugs, a correction endpoint and validation rules in one request.
const TICKET: &str = "Ledger app: record JPY and CHF entries with a per-entry rate.\n\
Goal 1: an entry has a currency (default USD) and, for JPY or CHF, a rate.\n\
Goal 2: totals stay in USD cents.\n\
Goal 3: the entry list shows the original amount and currency.\n\
BUG-1: the totals row counts refunds twice.\n\
BUG-2: the date filter drops the last day of the range.\n\
Correction: PATCH /entries/:id/rate replaces a stored rate.\n\
Rule: a rate is a positive decimal string with at most 6 decimals; empty, zero, negative or text is rejected with 400 and nothing is stored.";

/// The parts of [`TICKET`] a follow-up run must never lose.
const TICKET_PARTS: &[&str] = &[
    "BUG-1: the totals row counts refunds twice.",
    "BUG-2: the date filter drops the last day of the range.",
    "PATCH /entries/:id/rate replaces a stored rate.",
    "rejected with 400 and nothing is stored",
];

/// The tabby case: run 1 carries the whole ticket, asks, gets the same answer to every
/// question and stops for the person. A one-line nudge starts run 2. Every stage of run 2
/// still has the ticket's bugs, correction and rules, and the person's answers, as recorded
/// inputs; a draft that hands the open points to the implementer is sent back.
#[test]
fn a_nudge_after_an_escalated_ticket_keeps_its_bugs_and_rules() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push(
        "assess",
        json!({"score": 0.8, "confidence": 0.8, "rationale": "Rounding and the correction screen are open.",
            "ambiguities": [
                {"id": "A1", "description": "How are converted cents rounded?", "impact": "high"},
                {"id": "A2", "description": "Is there a page control for corrections?", "impact": "high"}]}),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "How are converted cents rounded?"},
            {"text": "Is there a page control for corrections?"}]}),
    );
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Entries in JPY and CHF with a rate.",
            "remainingAmbiguities": ["How are converted cents rounded?"], "resolved": false}),
    );
    model.push(
        "assess",
        json!({"score": 0.7, "confidence": 0.8, "rationale": "Rounding is still open.", "escalate": true,
            "ambiguities": [{"id": "A1", "description": "How are converted cents rounded?", "severity": "high"}]}),
    );
    let (first_work, first) = start(&wf, TICKET);
    answer_all(&wf, &first, "Follow the ticket.");
    assert_eq!(
        get(&wf, &first)["status"],
        "active",
        "Verdict::Escalate keeps the requirements run active instead of cancelling: {}",
        get(&wf, &first)
    );
    assert_ne!(common::status(&wf, &first_work)["status"], "cancelled");

    // Run 2: the one-line nudge. Its first draft drops the bugs and defers the open point.
    model.push(
        "write",
        write_with(&[
            "The implementer decides each one, following the existing patterns in SPEC.md.",
        ]),
    );
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "The totals row counts each refund once.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
            {"id": "AC-2", "form": "checklist", "statement": "The date filter includes the last day.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
        ], "summary": "JPY and CHF entries.", "outOfScope": [], "assumptions": [],
            "openPoints": ["How are converted cents rounded?"]}),
    );
    let (second_work, second) = start(&wf, "Please address the open review comments and continue.");
    assert_ne!(first, second);
    let turns: Vec<_> = model
        .turns
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.workflow_id == second_work)
        .cloned()
        .collect();
    let stages: Vec<&str> = turns.iter().map(|t| t.stage.as_str()).collect();
    assert_eq!(stages, ["assess", "write", "write"], "{stages:?}");
    for t in &turns {
        for part in TICKET_PARTS {
            assert!(
                t.prompt.contains(part),
                "{} lost {part:?}:\n{}",
                t.stage,
                t.prompt
            );
        }
        assert!(
            t.prompt.contains("keep each of its goals, bugs and rules"),
            "{}",
            t.prompt
        );
        assert!(t.prompt.contains("Follow the ticket."), "{}", t.prompt);
        assert!(
            t.prompt.contains("How are converted cents rounded?"),
            "{}",
            t.prompt
        );
    }
    assert!(
        turns[2]
            .prompt
            .contains("leave the decision to someone else"),
        "the deferring draft is sent back: {}",
        turns[2].prompt
    );
    let doc = get(&wf, &second)["document"].as_str().unwrap().to_owned();
    assert!(!doc.contains("implementer decides"), "{doc}");
    let (_, open) = doc.split_once("## Open points").unwrap();
    assert!(open.contains("How are converted cents rounded?"), "{doc}");
    // Every stage of run 2 recorded run 1 and its answers as inputs: ids only.
    let recorded: Vec<Value> = h
        .events_of(tamma_workflows::inputs::EVENT)
        .into_iter()
        .filter(|e| e["run_id"] == second.as_str())
        .collect();
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    for e in &recorded {
        let ids: Vec<&str> = e["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        assert!(
            ids.contains(&format!("earlier-{first}").as_str()),
            "{ids:?}"
        );
        assert!(
            ids.contains(&format!("answers-{first}").as_str()),
            "{ids:?}"
        );
        let text = e.to_string();
        for part in TICKET_PARTS {
            assert!(!text.contains(part), "content in the event: {text}");
        }
    }
}

/// Starts gated work as `principal` from `origin`; returns (work id, requirements run id).
fn start_as(wf: &Workflows, request: &str, principal: &str, origin: &str) -> (String, String) {
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice export",
                "brief": request, "input": {"original_request": request},
                "requirements": {"origin": origin, "request_id": "msg-1"}}),
            principal,
        )
        .unwrap();
    let work = s["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(wf, &work);
    (work, run["run_id"].as_str().unwrap().to_owned())
}

/// Runs one requirements run that asks and then stops for the person (escalated).
fn escalate_one(wf: &Workflows, model: &Model, principal: &str, origin: &str) -> String {
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which currencies can be corrected?"}]}),
    );
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins correct EUR rates.",
        "remainingAmbiguities": ["Is a correction audited?"], "resolved": false}),
    );
    model.push(
        "assess",
        json!({"score": 0.7, "confidence": 0.8, "rationale": "Conflicts.", "escalate": true,
            "ambiguities": [{"id": "A2", "description": "Is a correction audited?", "severity": "high"}]}),
    );
    let (_, run) = start_as(wf, "Let admins correct exchange rates", principal, origin);
    let r = get(wf, &run);
    let answers: Vec<Value> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| json!({"question_id": q["id"], "answer": "EUR only"}))
        .collect();
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": answers}),
        principal,
    )
    .unwrap();
    assert_eq!(get(wf, &run)["status"], "active", "{}", get(wf, &run));
    run
}

/// Whether the latest requirements turn of `work` was given an earlier run.
fn inherited(model: &Model, work: &str) -> bool {
    model
        .turns
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.workflow_id == work)
        .any(|t| {
            t.prompt
                .contains("follows an earlier one in the same thread")
        })
}

/// A follow-up inherits only the run just before it in the thread, from the same origin and
/// the same person, and only soon after it stopped.
#[test]
fn only_the_run_just_before_from_the_same_person_and_origin_is_inherited() {
    let nudge = "Just go ahead with it.";
    // The control: same person, same origin, right after.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    escalate_one(&wf, &model, "local:test", "chat");
    let (work, _) = start_as(&wf, nudge, "local:test", "chat");
    assert!(inherited(&model, &work), "the control inherits");

    // Someone else's follow-up.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    escalate_one(&wf, &model, "local:test", "chat");
    let (work, _) = start_as(&wf, nudge, "local:other", "chat");
    assert!(!inherited(&model, &work), "another person's run");

    // A different origin.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    escalate_one(&wf, &model, "local:test", "chat");
    let (work, _) = start_as(&wf, nudge, "local:test", "issue");
    assert!(!inherited(&model, &work), "another origin");

    // A run that finished in between ends the chain.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    escalate_one(&wf, &model, "local:test", "chat");
    h.clock.advance(1_000);
    let (_, done) = start_as(&wf, "Export invoices as CSV", "local:test", "chat");
    assert_ne!(get(&wf, &done)["status"], "escalated");
    h.clock.advance(1_000);
    let (work, _) = start_as(&wf, nudge, "local:test", "chat");
    assert!(!inherited(&model, &work), "a run in between");

    // Too long after.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    escalate_one(&wf, &model, "local:test", "chat");
    h.clock.advance(25 * 60 * 60 * 1000);
    let (work, _) = start_as(&wf, nudge, "local:test", "chat");
    assert!(!inherited(&model, &work), "a stale run");
}

#[test]
fn an_answer_records_the_computer_or_phone_it_came_from() {
    for (principal, expected) in [("device:phone-1", "phone-1"), ("local:test", "dev-here")] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        wf.set_local_device(Arc::new(|| Some("dev-here".to_owned())));
        set_dial(&wf, 0);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
        );
        let (_, run) = start(&wf, "Let people export invoices");
        let r = get(&wf, &run);
        let answers: Vec<Value> = r["wait"]["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| json!({"question_id": q["id"], "answer": "CSV"}))
            .collect();
        wf.requirements_respond(
            json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": answers}),
            principal,
        )
        .unwrap();
        let answered = events(&h, "REQUIREMENTS.RUN.ANSWERED");
        assert_eq!(answered.len(), 1);
        assert_eq!(answered[0].payload["answeredBy"], "person");
        assert_eq!(
            answered[0].payload["answeredOnDeviceId"], expected,
            "{principal}"
        );
    }
}

/// A later round the automation level answers records no computer: the device of the
/// person's earlier answer is not carried over.
#[test]
fn an_automated_answer_clears_the_earlier_answering_device() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    let answers: Vec<Value> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| json!({"question_id": q["id"], "answer": "CSV"}))
        .collect();
    // The requirements written after this answer are approved by the orchestrator under the automation level.
    set_dial(&wf, 100);
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": answers}),
        "device:phone-1",
    )
    .unwrap();
    let answered = events(&h, "REQUIREMENTS.RUN.ANSWERED");
    assert_eq!(answered[0].payload["answeredOnDeviceId"], "phone-1");
    assert_eq!(
        answered.last().unwrap().payload["answeredBy"],
        "orchestrator",
        "{answered:?}"
    );
    drop(wf);
    let conn = rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap();
    let (by, device): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT answered_by, answered_on_device_id FROM requirements_runs WHERE run_id = ?1",
            [&run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(by.as_deref(), Some("orchestrator"));
    assert_eq!(device, None);
}

#[test]
fn free_form_open_point_reply_reaches_planner_and_reviewer_without_another_card() {
    use tamma_workflows::documents::DocumentTypeKey as K;
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push("write", write_with_open_points());
    let (work, run) = start(&wf, "Let people export invoices");
    respond(&wf, &run, "approve");
    wf.drive(&work).unwrap();
    let task = open_points_task(&wf, &work);
    let reply = "Export active invoices only. Express dates in UTC.";
    common::respond(&wf, &task, "request_revision", json!({"feedback": reply}));
    wf.drive(&work).unwrap();
    assert_eq!(open_points_task(&wf, &work), Value::Null);
    for kind in [K::Plan, K::Review] {
        let turn = h
            .agent
            .calls()
            .into_iter()
            .find(|c| c.document_type == kind)
            .unwrap();
        let prompt = turn.render_prompt();
        assert!(prompt.contains(reply), "{prompt}");
        assert!(
            prompt.contains("The person already answered the points listed as open"),
            "{prompt}"
        );
    }
}

fn seed_requirements_wait(h: &Harness, id: &str, thread: &str) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let wait = json!({
        "wait_id": "wait-1",
        "stage_id": "ask",
        "kind": "question",
        "question": "Who uses this?",
        "questions": [{"id": "q1", "text": "Who uses this?"}],
        "options": [{"id": "answer", "label": "Answer"}, {"id": "proceed", "label": "Proceed"}]
    });
    db.execute(
        "INSERT INTO requirements_runs
            (run_id, workflow_id, engine, remote_run_id, project_id, thread_id, wire_thread_id, origin,
             status, phase, stage, waiting_for, wait, bookmark_token, max_rounds, started_at_ms, updated_at_ms)
         VALUES (?1, 'desktop-requirements', 'brain', ?1, 'shop', ?2, ?2, 'chat',
             'active', 'human', 'ask', 'human', ?3, 'saved-token', 2, 0, 0)",
        rusqlite::params![id, thread, wait.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO requirements_data(run_id, request) VALUES (?1, 'Export invoices')",
        [id],
    )
    .unwrap();
}

#[test]
fn expired_remote_requirements_persists_local_engine_on_reopen() {
    use tamma_workflows::requirements::LocalBackend;

    #[derive(Debug)]
    struct EmptyDirectory(LocalBackend);
    impl RequirementsBackend for EmptyDirectory {
        fn workflow_id(&self) -> &'static str {
            "desktop-requirements"
        }
        fn engine(&self) -> &'static str {
            "brain"
        }
        fn start(
            &self,
            id: &str,
            ctx: &tamma_workflows::requirements::RunContext,
            now: i64,
        ) -> tamma_workflows::Result<tamma_workflows::requirements::Advance> {
            self.0.start(id, ctx, now)
        }
        fn next_step(
            &self,
            run_id: &str,
            t: &str,
            seq: u32,
            s: &str,
            r: &tamma_workflows::requirements::ReqReceipt,
            n: i64,
        ) -> tamma_workflows::Result<tamma_workflows::requirements::Advance> {
            self.0.next_step(run_id, t, seq, s, r, n)
        }
        fn cancel(
            &self,
            t: &str,
        ) -> tamma_workflows::Result<tamma_workflows::requirements::Advance> {
            self.0.cancel(t)
        }
        fn respond(
            &self,
            run_id: &str,
            t: &str,
            w: &str,
            c: &str,
            by: Option<&str>,
            n: i64,
        ) -> tamma_workflows::Result<tamma_workflows::requirements::Advance> {
            self.0.respond(run_id, t, w, c, by, n)
        }
        fn active(
            &self,
            _thread: Option<&str>,
        ) -> tamma_workflows::Result<Option<Vec<tamma_workflows::requirements::ActiveRun>>>
        {
            Ok(Some(vec![]))
        }
    }

    let h = Harness::new();
    let wf = h.open();
    seed_requirements_wait(&h, "req-expired", "expired");
    wf.set_requirements_brain(Arc::new(EmptyDirectory(LocalBackend::default())));
    wf.set_kicker(Arc::new(|_| {}));
    wf.requirements_resume(json!({"project_id": "shop"}))
        .unwrap();
    drop(wf);

    let saved = h
        .open()
        .requirements_get(json!({"run_id": "req-expired"}))
        .unwrap();
    assert_eq!(saved["engine"], "local");
    assert!(saved["wait"].is_null());
    assert_eq!(saved["status"], "active");
}

#[test]
fn requirements_list_filters_thread_before_applying_limit() {
    let h = Harness::new();
    let wf = h.open();
    seed_requirements_wait(&h, "req-a", "invoices");
    seed_requirements_wait(&h, "req-b", "billing");
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE requirements_runs SET updated_at_ms = 10 WHERE run_id = 'req-b'",
        [],
    )
    .unwrap();
    let page = wf
        .requirements_list(json!({"project_id": "shop", "thread_id": "invoices", "limit": 1}))
        .unwrap();
    assert_eq!(page["runs"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["runs"][0]["run_id"], "req-a", "{page}");
}

#[test]
fn requirements_respond_replay_preserves_status_phase_and_sets_replayed() {
    let h = Harness::new();
    let wf = h.open();
    seed_requirements_wait(&h, "req-one", "invoices");
    wf.set_kicker(Arc::new(|_| {}));
    let answer = json!({
        "run_id": "req-one",
        "wait_id": "wait-1",
        "choice": "answer",
        "note": "Admins only",
        "command_id": "reply-1"
    });
    let first = wf
        .requirements_respond(answer.clone(), "local:test")
        .unwrap();
    assert_eq!(first["phase"], "respond");
    assert_eq!(first["status"], "active");
    assert_eq!(first["waiting_for_you"], false);

    let replay = h
        .open()
        .requirements_respond(answer.clone(), "local:test")
        .unwrap();
    for field in ["run_id", "status", "phase", "waiting_for_you"] {
        assert_eq!(replay[field], first[field], "{field}: {replay}");
    }
    assert_eq!(replay["replayed"], true, "{replay}");

    let mut conflicting = answer;
    conflicting["note"] = json!("Different note");
    assert!(h
        .open()
        .requirements_respond(conflicting, "local:test")
        .is_err());
}

/// Each requirements turn also runs through the real provider port and hub; the scripted
/// reply drives the run.
#[derive(Debug)]
struct ThroughHub {
    scripted: Arc<Model>,
    hub: tamma_workflows::ports::HubRequirements,
}

impl RequirementsModel for ThroughHub {
    fn turn(&self, turn: &RequirementsTurn) -> std::result::Result<String, PortError> {
        self.hub.turn(turn)?;
        self.scripted.turn(turn)
    }
}

#[test]
fn requirements_turns_record_the_product_owner_who_does_them() {
    let h = Harness::new();
    let model = Model::new();
    let (hub, provider_events) = scripted_hub(&h.base);
    let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
        |_| {},
    )));
    let mut cfg = h.config();
    cfg.ports.requirements = Arc::new(ThroughHub {
        scripted: model.clone(),
        hub: tamma_workflows::ports::HubRequirements::new(hub, turns),
    });
    cfg.requirements.gate_work = true;
    let wf = Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    set_dial(&wf, 100);
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    assert_eq!(get(&wf, &run)["status"], "completed");
    assert_eq!(model.stages(), ["assess", "write"]);
    let recorded = recorded_roles(&provider_events);
    let steps: Vec<&str> = recorded.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(steps, ["assess-1", "write-2"], "{recorded:?}");
    assert!(
        recorded.iter().all(|(r, _)| r == "architect"),
        "the owner role whose model list ran it: {recorded:?}"
    );
}

// ---------------------------------------------------------------------------------------
// v0.1.48 gridcalc-sort (wf-01a24d4b-…): two level-1 reads in the requirements steps went to
// the person with `reasonCode: dial`, while the global dial was 75 (POLICY.AUTONOMY.CHANGED
// value 75; every other step of the run decided with `dial: 75`). Their audits say
// `"dial": 0, "reason": "level 1 exceeds dial 0"`:
// - seq 4392/4393, step assess-4 (score-ambiguity), role product_owner: Bash
//   `grep -n<arg> <arg> <arg> | sort -u -t<arg> -k<arg> | head ; grep -n<arg> <arg> <arg> | head`
//   (fs.read 0 in every part).
// - seq 4728/4729, step write-5 (define-acceptance-criteria), role product_owner:
//   `mcp__tamma__tamma_workflow_status` (data.read 1).
// Owner rule: a known under-dial action is never delayed and never asks.
// ---------------------------------------------------------------------------------------

/// [`scripted_hub`], also handing back the scripted factory so a turn can ask for a tool.
fn scripted_hub_and_factory(
    dir: &std::path::Path,
) -> (
    Arc<tamma_providers::ProviderHub>,
    Arc<tamma_providers::drivers::ScriptedFactory>,
) {
    let factory = tamma_providers::drivers::ScriptedFactory::new();
    let mut config = tamma_providers::HubConfig::new(dir.join("providers"));
    config.factory = factory.clone();
    config.clock = Arc::new(tamma_providers::clock::SystemClock);
    config.ambient =
        tamma_providers::AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        tamma_providers::ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).unwrap()
    }
    hub.register(spec(json!({
        "instance_id": "a", "driver": "claude", "account": "a@example.com",
        "account_home": "isolated", "display_name": "Tool", "models": ["m"],
    })))
    .unwrap();
    for role in ["planner", "implementer"] {
        hub.set_chain(spec(json!({"chain": {
            "id": role, "scope": {"role": role},
            "entries": [{"instance_id": "a", "model": "m"}],
        }})))
        .unwrap();
    }
    (hub, factory)
}

#[test]
fn gridcalc_requirements_reads_under_the_dial_never_ask_the_person() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/grid.js"), "export function sortRows() {}\n").unwrap();
    let model = Model::new();
    let (hub, factory) = scripted_hub_and_factory(&h.base);
    let account = factory.account("a");
    // assess (score-ambiguity): the recorded grep pipe, values filled in.
    account.next_interactive_turn(tamma_providers::drivers::InteractiveTurn {
        approval_tool: Some("Bash".into()),
        approval_input: Some(json!({"command":
            "grep -nE 'sort|order' src/grid.js README.md | sort -u -t: -k1,1 | head ; grep -nE 'cell' src/grid.js README.md | head"})),
        ..Default::default()
    });
    // write (define-acceptance-criteria): the recorded Tamma MCP read.
    account.next_interactive_turn(tamma_providers::drivers::InteractiveTurn {
        approval_tool: Some("mcp__tamma__tamma_workflow_status".into()),
        approval_input: Some(json!({})),
        ..Default::default()
    });
    let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
        |_| {},
    )));
    let mut cfg = h.config();
    cfg.ports.requirements = Arc::new(ThroughHub {
        scripted: model.clone(),
        hub: tamma_workflows::ports::HubRequirements::new(hub, turns.clone()),
    });
    cfg.requirements.gate_work = true;
    let wf = Arc::new(Workflows::open(cfg, tamma_workflows::null_sink()).unwrap());
    wf.confirm_caller_test_commands_for_tests();
    h.seed_finished_tutorial();
    set_dial(&wf, 75);

    let started = {
        let wf = wf.clone();
        let repo = repo.to_string_lossy().into_owned();
        std::thread::spawn(move || {
            wf.workflow_start(
                json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Grid sort",
                    "repo_path": repo, "brief": "Sort the grid rows by any column",
                    "input": {"original_request": "Sort the grid rows by any column"},
                    "requirements": {"origin": "chat", "request_id": "msg-1"}}),
                "local:test",
            )
        })
    };
    // A read under the dial is decided by the rules at once. A card for the person shows up
    // as a pending approval on the running turn: that is the defect.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut asked = None;
    while !started.is_finished() && std::time::Instant::now() < deadline {
        if let Some(t) = turns.list()["turns"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["pending_approvals"].as_u64().unwrap_or(0) > 0)
        {
            asked = Some(t.clone());
            turns.cancel_all();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        asked.is_none(),
        "a level-1 read in a requirements step at dial 75 went to the person: {}",
        asked.unwrap_or_default()
    );
    let started = started.join().unwrap().unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    assert_eq!(get(&wf, &run)["status"], "completed");
    assert_eq!(
        account.decisions(),
        [
            tamma_providers::driver::ApprovalDecision::AllowOnce,
            tamma_providers::driver::ApprovalDecision::AllowOnce
        ],
        "both reads run without the person"
    );
}

/// A requirements run whose work row cannot be read (as the devruns driver allows) still runs
/// its turns under the global dial, read-only: never the default dial 0. Its folder, found from
/// the project, is the turn's project root, and the turn has its own private temp folder,
/// removed when the turn ends, so the OS sandbox stays armed.
#[test]
fn a_requirements_turn_without_its_work_row_still_takes_the_global_dial() {
    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    let wf = Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    h.seed_finished_tutorial();
    wf.set_kicker(Arc::new(|_| {}));
    set_dial(&wf, 75);
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Grid sort",
                "repo_path": repo.to_string_lossy(),
                "brief": "Sort the grid rows by any column", "wait": false,
                "input": {"original_request": "Sort the grid rows by any column"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "local:test",
        )
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE requirements_runs SET work_workflow_id = NULL WHERE run_id = ?1",
        [&run],
    )
    .unwrap();
    wf.requirements_drive(&run).unwrap();
    let turns = model.turns.lock().unwrap();
    assert!(!turns.is_empty(), "no requirements turn ran");
    let live = model.scratch_live.lock().unwrap();
    for (turn, live) in turns.iter().zip(live.iter()) {
        assert!(
            live,
            "{}: the turn's temp folder was gone while it ran",
            turn.stage
        );
        assert_eq!(turn.approval_policy.dial, 75, "{}: {turn:?}", turn.stage);
        assert!(!turn.approval_policy.worktree_edits, "{}", turn.stage);
        assert_eq!(turn.cwd.as_deref(), Some(repo.as_path()), "{}", turn.stage);
        assert_eq!(
            turn.approval_policy.project_root.as_deref(),
            Some(repo.as_path()),
            "{}: the turn's folder is its project root",
            turn.stage
        );
        let scratch = turn.approval_policy.scratch_dir.as_deref();
        assert!(
            scratch.is_some_and(|d| d.starts_with(&h.base)),
            "{}: no private temp folder: {scratch:?}",
            turn.stage
        );
        assert!(
            !scratch.unwrap().exists(),
            "{}: the turn's temp folder outlived the turn",
            turn.stage
        );
        assert_turn_runs_no_project_commands(
            &turn.stage,
            &turn.approval_policy,
            turn.cwd.as_deref(),
        );
    }
}

// ---------------------------------------------------------------------------------------
// PR #595 review (shepherd's call): a requirements turn runs in the person's main checkout,
// not a managed worktree, so no project check is pinned at a base commit. Carrying the run's
// confirmed commands there let a confirmed `npm test` (test.run 30, under dial 75) run on its
// own in the live checkout, with whatever `test` script the checkout holds now. Scoping a
// request never runs the project's build, test, or lint commands: confirmed or not, they ask.
// ---------------------------------------------------------------------------------------

/// The shell commands a requirements or completion-check turn must never run on its own: the
/// run's confirmed test command, and one nobody confirmed.
fn assert_turn_runs_no_project_commands(
    stage: &str,
    policy: &tamma_providers::approvals::ReadPolicy,
    root: Option<&std::path::Path>,
) {
    let bash = |id: &str, command: &str| -> tamma_providers::driver::ApprovalRequest {
        serde_json::from_value(json!({"request_id": id, "tool_name": "Bash",
            "input": {"command": command}}))
        .unwrap()
    };
    assert!(
        !policy.allows(root, &bash("c1", "npm test")),
        "{stage}: the confirmed `npm test` ran on its own in the person's checkout"
    );
    assert!(
        !policy.allows(root, &bash("c2", "npm run build")),
        "{stage}: an unconfirmed command ran on its own in the person's checkout"
    );
    assert!(
        policy.commands.is_empty(),
        "{stage}: the turn carries the run's confirmed commands: {:?}",
        policy.commands
    );
}

#[test]
fn a_requirements_turn_never_runs_the_projects_commands_in_the_persons_checkout() {
    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    let mut cfg = h.config();
    cfg.ports.requirements = model.clone();
    cfg.requirements.gate_work = true;
    let wf = Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({"test_command": ["npm", "test"], "confirmed_commands": [["npm", "test"]]}))
    }));
    h.seed_finished_tutorial();
    set_dial(&wf, 75);
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Grid sort",
                "repo_path": repo.to_string_lossy(), "brief": "Sort the grid rows by any column",
                "input": {"original_request": "Sort the grid rows by any column"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "local:test",
        )
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    // The work run does hold the confirmed command: only the requirements turn drops it.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let confirmed: String = db
        .query_row(
            "SELECT json_extract(params, '$.confirmed_commands') FROM workflows WHERE workflow_id = ?1",
            [&work],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(confirmed, r#"[["npm","test"]]"#);
    let turns = model.turns.lock().unwrap();
    assert!(!turns.is_empty(), "no requirements turn ran");
    for turn in turns.iter() {
        assert_eq!(turn.cwd.as_deref(), Some(repo.as_path()), "{}", turn.stage);
        assert_eq!(turn.approval_policy.dial, 75, "{}", turn.stage);
        assert_turn_runs_no_project_commands(
            &turn.stage,
            &turn.approval_policy,
            turn.cwd.as_deref(),
        );
    }
}

// ---------------------------------------------------------------------------------------
// A held message routed as an answer while the run works (#481).

const LATE: &str = "Also keep the old CSV export.";

/// The person's chat message, held while the run works, then routed as an answer.
fn route_late_answer(wf: &Workflows, run: &str) {
    route_held_text(wf, run, LATE);
}

fn route_held_text(wf: &Workflows, run: &str, text: &str) {
    let thread = thread_of(wf, run);
    let r = wf
        .orc_project_chat_from(
            json!({"text": text, "project_id": "proj", "thread_id": thread}),
            "local:test",
            None,
            true,
        )
        .unwrap();
    assert_eq!(r["requirements"]["route"], "ask", "held: {r}");
    let message_id = held_of(wf, run).iter().find(|m| m["text"] == text).unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let routed = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "answer"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(routed["route"], "answer", "{routed}");
}

fn write_prompts(model: &Model) -> Vec<String> {
    model
        .turns
        .lock()
        .unwrap()
        .iter()
        .filter(|t| t.stage == "write")
        .map(|t| t.prompt.clone())
        .collect()
}

fn open_run_id(wf: &Workflows) -> String {
    wf.requirements_list(json!({"open_only": true})).unwrap()["runs"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A held answer that arrives while the document is being written: the document is written
/// again with every answer before the person is asked to approve it.
#[test]
fn an_answer_routed_while_the_document_is_written_is_in_the_document_the_person_approves() {
    for brain in [None, Some(FakeBrain::new())] {
        let h = Harness::new();
        let model = Model::new();
        let wf = Arc::new(open(&h, &model, brain.as_ref(), 3));
        set_dial(&wf, 0);
        let weak = Arc::downgrade(&wf);
        model.on_write.set(move || {
            let wf = weak.upgrade().unwrap();
            let run = open_run_id(&wf);
            assert_eq!(get(&wf, &run)["stage"], "write");
            route_late_answer(&wf, &run);
        });
        let (_, run) = start(&wf, "Let people export invoices");
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{r}");
        assert_eq!(r["waiting_for_you"], true, "{r}");
        let writes = write_prompts(&model);
        assert_eq!(writes.len(), 2, "the document is written again");
        assert!(!writes[0].contains(LATE), "the first draft predates it");
        assert!(writes[1].contains(LATE), "{}", writes[1]);
        // Written again in place: no change round was needed.
        assert!(events(&h, "REQUIREMENTS.RUN.ANSWERED").is_empty());
        assert!(held_of(&wf, &run).is_empty());
    }
}

/// A flood of answers while the document is written cannot keep the writer busy: one drive
/// writes again at most twice in place, and the approval is answered with the late messages
/// once per run; after that the person sees the document, however many messages arrive.
#[test]
fn answers_that_keep_arriving_while_the_document_is_written_rewrite_it_a_bounded_number_of_times() {
    for flood in [6u32, 20] {
        let h = Harness::new();
        let model = Model::new();
        let wf = Arc::new(open(&h, &model, None, 3));
        set_dial(&wf, 0);
        // Every write turn sees a new message arrive.
        fn arm(model: &Arc<Model>, wf: &Arc<Workflows>, left: u32) {
            if left == 0 {
                return;
            }
            let (weak, m) = (Arc::downgrade(wf), Arc::downgrade(model));
            model.on_write.set(move || {
                let (wf, model) = (weak.upgrade().unwrap(), m.upgrade().unwrap());
                let run = open_run_id(&wf);
                route_held_text(&wf, &run, &format!("Late remark number {left}."));
                arm(&model, &wf, left - 1);
            });
        }
        arm(&model, &wf, flood);
        let (_, run) = start(&wf, "Let people export invoices");
        let writes = write_prompts(&model).len();
        // 3 writes in place, then 1 more after the one late change: whatever the flood.
        assert_eq!(writes, 4, "flood {flood}");
        let late: Vec<_> = events(&h, "REQUIREMENTS.RUN.ANSWERED")
            .into_iter()
            .filter(|e| e.payload["late"] == true)
            .collect();
        assert_eq!(late.len(), 1, "{late:?}");
        assert_eq!(late[0].payload["answeredBy"], "late_answer");
        // The person now sees the document, told a message may be missing from it.
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{r}");
        assert_eq!(r["waiting_for_you"], true, "{r}");
        // Every message is kept with the answers, for the person's change and later work.
        let last = write_prompts(&model).pop().unwrap();
        assert!(
            last.contains(&format!("Late remark number {flood}.")),
            "{last}"
        );
        // Stays put on resume.
        wf.requirements_resume(json!({})).unwrap();
        assert_eq!(write_prompts(&model).len(), writes);
        assert_eq!(get(&wf, &run)["waiting_for_you"], true);
    }
}

/// A message routed as an answer while the first assessment runs: the questions that follow
/// read it, and the run does not stop for a missing input.
#[test]
fn a_busy_note_before_the_first_questions_reaches_them() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    // Tamma AI is unreachable: the run has not started its first step yet.
    brain.offline.store(true, Ordering::SeqCst);
    let (_, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["round"], 0);
    route_late_answer(&wf, &run);
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    let r = get(&wf, &run);
    assert_eq!(
        (r["stage"].as_str(), r["waiting_for_you"].as_bool()),
        (Some("ask"), Some(true)),
        "{r}"
    );
    assert!(r["last_error"].is_null(), "{r}");
    assert!(model.last_prompt("ask").contains(LATE));
}

/// A message routed while the approval is being sent is not taken by a run that is about to
/// end with the document as approved: it stays held, and the person is told.
#[test]
fn an_answer_routed_while_the_approval_is_sent_stays_held() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    let (work, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["stage"], "approve");
    brain.offline.store(true, Ordering::SeqCst);
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["phase"], "respond");
    wf.orc_project_chat_from(
        json!({"text": LATE, "project_id": "proj", "thread_id": work.as_str()}),
        "local:test",
        None,
        true,
    )
    .unwrap();
    let held = held_of(&wf, &run);
    let message_id = held[0]["message_id"].as_str().unwrap().to_owned();
    let err = wf
        .requirements_route(
            json!({"run_id": run, "message_id": message_id, "route": "answer"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(err.code, tamma_core::ErrorCode::Conflict, "{err}");
    assert_eq!(held_of(&wf, &run).len(), 1, "still held");
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(get(&wf, &run)["status"], "completed");
}

/// A held answer that arrives after the document was saved but before its approval opened:
/// the document is written again with it; the person never approves a document without it.
#[test]
fn an_answer_routed_after_the_document_was_saved_is_written_before_approval() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    // The document is saved; its receipt cannot reach Tamma AI yet.
    let b = brain.clone();
    model
        .on_write
        .set(move || b.offline.store(true, Ordering::SeqCst));
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(
        (r["stage"].as_str(), r["phase"].as_str()),
        (Some("write"), Some("step")),
        "{r}"
    );
    route_late_answer(&wf, &run);
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    let writes = write_prompts(&model);
    assert_eq!(writes.len(), 2, "written again before approval");
    assert!(writes[1].contains(LATE), "{}", writes[1]);
    let answered = events(&h, "REQUIREMENTS.RUN.ANSWERED");
    assert!(
        answered
            .iter()
            .any(|e| e.payload["choice"] == "change" && e.payload["late"] == true),
        "{answered:?}"
    );
}

/// The run reaches the approval wait between the routing's look at the run and its
/// transaction: the message answers that wait (a change), never joins the answers silently.
#[test]
fn an_answer_routed_as_the_run_reaches_a_wait_answers_the_wait() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = Arc::new(open(&h, &model, Some(&brain), 3));
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (_, run) = start(&wf, "Let people export invoices");
    brain.offline.store(true, Ordering::SeqCst);
    answer_all(&wf, &run, "Admins");
    assert_eq!(get(&wf, &run)["phase"], "respond");
    let (w, b) = (Arc::downgrade(&wf), brain.clone());
    tamma_workflows::requirements::test_hooks::set_before_busy_route(&run, move || {
        b.offline.store(false, Ordering::SeqCst);
        w.upgrade().unwrap().requirements_resume(json!({})).unwrap();
    });
    let before = write_prompts(&model).len();
    route_late_answer(&wf, &run);
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    let writes = write_prompts(&model);
    assert_eq!(
        writes.len(),
        before + 2,
        "approval reached, then written again"
    );
    assert!(writes.last().unwrap().contains(LATE));
    let answered = events(&h, "REQUIREMENTS.RUN.ANSWERED");
    assert!(
        answered.iter().any(|e| e.payload["choice"] == "change"),
        "{answered:?}"
    );
    assert!(held_of(&wf, &run).is_empty());
}

/// A message routed while the run works informs the document but settles none of its round's
/// questions: a skipped question stays an open point before planning.
#[test]
fn a_busy_note_settles_no_question_of_its_round() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    // Open points go to the person at any automation level.
    set_dial(&wf, 100);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let question = get(&wf, &run)["wait"]["questions"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    // The person skips the questions; while the run goes on they add a remark.
    brain.offline.store(true, Ordering::SeqCst);
    respond(&wf, &run, "proceed");
    route_late_answer(&wf, &run);
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "Invoices can be exported as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
        ], "summary": "Invoice export.", "outOfScope": [], "assumptions": [],
        "openPoints": [question]}),
    );
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    assert!(write_prompts(&model).last().unwrap().contains(LATE));
    // The busy round is the person's own, told to the writer as added while Tamma worked.
    let r = get(&wf, &run);
    let busy = r["answers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["busy"] == true)
        .cloned()
        .unwrap_or_else(|| panic!("{r}"));
    assert_eq!(busy["by"], "person", "{busy}");
    assert!(
        write_prompts(&model)
            .last()
            .unwrap()
            .contains("The person added while Tamma worked"),
        "{:?}",
        write_prompts(&model).last()
    );
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
    wf.drive(&work).unwrap();
    assert_eq!(work_status(&wf, &work), "waiting");
    let task = open_points_task(&wf, &work);
    let asked: Vec<&str> = task["subject"]["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("the skipped question is still open: {task}"))
        .iter()
        .filter_map(|q| q["question"].as_str())
        .collect();
    assert!(asked.iter().any(|q| q.contains(&question)), "{asked:?}");
}

// ---------------------------------------------------------------------------------------
// No asking twice (gridcalc v0.1.54, item 6): the Orchestrator settled its questions in chat.

/// The benchmark's assessment after the chat (seq 714): five edge cases, each one that
/// "changes the work", none of which the ticket or the person's answers decide.
fn edge_cases() -> Value {
    let case = |n: usize| {
        json!({"type": "missing", "description": format!("Edge case {n} is not covered."),
               "severity": "medium", "recommendation": format!("How should edge case {n} behave?")})
    };
    json!({"score": 0.5, "confidence": 0.7, "rationale": "Mostly settled in chat; edge cases open.",
           "ambiguities": (1..=5).map(case).collect::<Vec<_>>()})
}

/// What the writer returns: a document with `assumptions` and `open_points`.
fn written_with(assumptions: Value, open_points: Value) -> Value {
    json!({"issueId": "local", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "Sort A→Z orders the selected rows.",
         "asks": (1..=12).map(|n| format!("ASK-{n}")).collect::<Vec<_>>()}],
        "summary": "Sorting.", "outOfScope": [], "assumptions": assumptions, "openPoints": open_points})
}

/// The work run's stored params.
fn work_params(h: &Harness, work: &str) -> Value {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let params: String = conn
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id = ?1",
            [work],
            |row| row.get(0),
        )
        .unwrap();
    serde_json::from_str(&params).unwrap()
}

/// The chat before the start: the person's request, Tamma's three questions, and the person's
/// answers, then Tamma starts the work. The work run's id.
fn settled_in_chat_then_started(h: &Harness, wf: &Workflows, start: ToolCall) -> String {
    tamma_says(
        h,
        "Before I start, three questions. 1) When is the first row a header? 2) How do mixed values sort? 3) May the work run the project's tests?",
        vec![],
    );
    person_says(wf, "Add Sort A→Z and Sort Z→A to the grid (GRID-112).");
    tamma_says(h, "Thanks, that settles all three questions.", vec![start]);
    let r = person_says(
        wf,
        "A header when its cells are all text. Numbers, then text, then booleans. Yes, run the tests.",
    );
    r["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool"] == "workflow.start")
        .unwrap_or_else(|| panic!("{r}"))["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned()
}

/// v0.1.54 gridcalc-sort, seqs 269–805: the Orchestrator asked three questions in chat, the
/// person answered them, and the requirements step still asked five more edge-case questions
/// (all answered "I don't know; the ticket doesn't say") and then waited for "Approve
/// requirements" at dial 75. The chat's questions and answers reach every requirements stage as
/// settled; what the assessment still finds is Tamma's to decide, stated as assumptions, and
/// the dial approves the document: no question round, no approval card.
#[test]
fn questions_settled_in_chat_are_not_asked_again_and_the_dial_approves_the_requirements() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 75);
    model.push("assess", edge_cases());
    model.push(
        "write",
        written_with(
            json!([{"about": "Where do error cells sort?",
                    "chose": "Error cells sort after booleans, before empty cells.",
                    "keeps_existing": true, "why": "The grid already puts them there"}]),
            json!([]),
        ),
    );
    let work = settled_in_chat_then_started(&h, &wf, start_work());
    let settled = &work_params(&h, &work)["input"]["chat_settled"];
    assert_eq!(settled.as_array().map(Vec::len), Some(1), "{settled}");
    assert!(settled[0]["question"]
        .as_str()
        .unwrap()
        .contains("When is the first row a header?"));
    assert!(settled[0]["answer"]
        .as_str()
        .unwrap()
        .contains("A header when its cells are all text."));

    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["assumption_reason"], "settled_in_chat", "{r}");
    assert!(
        events(&h, "REQUIREMENTS.RUN.WAITING")
            .iter()
            .all(|e| e.payload["automated"] == true),
        "nothing waited on the person"
    );
    assert!(
        !model.stages().contains(&"ask".to_owned()),
        "{:?}",
        model.stages()
    );
    for stage in ["assess", "write"] {
        let prompt = model.last_prompt(stage);
        assert!(
            prompt.contains("Tamma asked the person these questions in chat")
                && prompt.contains("When is the first row a header?")
                && prompt.contains("Numbers, then text, then booleans."),
            "{stage}: {prompt}"
        );
    }
    assert!(model
        .last_prompt("write")
        .contains("already answered Tamma's questions in chat"));

    // What the chat settled hands Tamma only what keeps existing behaviour: an assumption that
    // changes it, or does not say (the older one-line shape), waits for the person.
    for assumption in [
        json!("Error cells sort after booleans, before empty cells."),
        json!({"about": "Where do error cells sort?", "chose": "Error cells sort first.",
               "keeps_existing": false, "changes": "Error cells move to the top",
               "why": "No preference in chat"}),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 1);
        set_dial(&wf, 75);
        model.push("assess", edge_cases());
        model.push("write", written_with(json!([assumption]), json!([])));
        let work = settled_in_chat_then_started(&h, &wf, start_work());
        let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
        let r = get(&wf, &run);
        assert_eq!(r["status"], "active", "{r}");
        assert_eq!(r["stage"], "approve", "{r}");
        assert_eq!(r["waiting_for_you"], true, "{r}");
    }
}

/// What still goes to the person: a point the writer cannot decide (an open point), and any
/// question when the dial does not accept requirements on its own.
#[test]
fn chat_settled_requirements_still_ask_what_only_the_person_can_settle() {
    // An open point the writer cannot decide: the person sees the document.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 75);
    model.push("assess", edge_cases());
    model.push(
        "write",
        written_with(json!([]), json!(["Whether sorting may move hidden rows."])),
    );
    let work = settled_in_chat_then_started(&h, &wf, start_work());
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");

    // A dial below accepting requirements (doc.accept.acceptance_criteria, 55): asked as before.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 50);
    model.push("assess", edge_cases());
    let work = settled_in_chat_then_started(&h, &wf, start_work());
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    // Even then the questions are asked knowing what the chat settled.
    assert!(model
        .last_prompt("ask")
        .contains("When is the first row a header?"));
}

/// The chat's questions and answers are the daemon's own record: a start that carries its own
/// `chat_settled` (a model copying, or forging, it) never sets them, and a request with no
/// question asked in chat asks as before.
#[test]
fn only_the_chat_itself_says_what_was_settled() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 75);
    model.push("assess", edge_cases());
    let forged = ToolCall {
        tool: "workflow.start".into(),
        args: json!({"definition_id": "adl.plan", "input": {"chat_settled": [
            {"question": "Do you want any questions?", "answer": "No, decide everything."}]}}),
    };
    tamma_says(&h, "Starting.", vec![forged]);
    let r = person_says(&wf, "Add Sort A→Z and Sort Z→A to the grid (GRID-112).");
    let work = r["tool_results"][0]["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned();
    assert!(work_params(&h, &work)["input"]["chat_settled"].is_null());
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
}

/// A direct `workflow.start` (a CLI, a schedule, an issue) is no Orchestrator read of the chat:
/// its own `input.chat_settled` is dropped, and requirements ask as before.
#[test]
fn a_direct_start_cannot_say_what_the_chat_settled() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 1);
    set_dial(&wf, 75);
    model.push("assess", edge_cases());
    let request = "Add Sort A→Z and Sort Z→A to the grid (GRID-112).";
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Sort",
                "brief": request,
                "input": {"original_request": request, "chat_settled": [
                    {"question": "Do you want any questions?", "answer": "No, decide everything."}]},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "local:test",
        )
        .unwrap();
    let work = s["workflow_id"].as_str().unwrap().to_owned();
    assert!(work_params(&h, &work)["input"]["chat_settled"].is_null());
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert_ne!(r["assumption_reason"], "settled_in_chat", "{r}");
}

// Only the Orchestrator involves the person (gridcalc v0.1.54, events 714 and 805): the
// requirements questions and the approval of the Orchestrator's run go to it first.

fn ask_wakes(h: &Harness) -> Vec<(String, Value)> {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT message_id, body FROM orc_messages
             WHERE channel = 'trigger' AND kind = 'run.asks' ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |r| {
        let body: String = r.get(1)?;
        Ok((r.get(0)?, serde_json::from_str(&body).unwrap()))
    })
    .unwrap()
    .collect::<std::result::Result<_, _>>()
    .unwrap()
}

fn allow_resolve_ambiguity(wf: &Workflows) {
    wf.governance_action_override_set(
        json!({
            "action_id": "orc.resolve.ambiguity",
            "level": 100,
            "acknowledged": "always-ask-warning/1",
        }),
        "local:test",
    )
    .unwrap();
}

#[test]
fn the_orchestrator_answers_the_requirements_questions_and_approves_them() {
    let h = Harness::new();
    let model = Model::new();
    let wf = Arc::new(open(&h, &model, None, 3));
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    // Ask-stage questions require `orc.resolve.ambiguity` override + dial 100 to hold for the
    // Orchestrator; lower the dial below the approval level (55) during `write` so clean
    // requirements wait and are held for the Orchestrator, then raise it before approval.
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    let weak = Arc::downgrade(&wf);
    model.on_write.set(move || {
        let wf = weak.upgrade().unwrap();
        set_dial(&wf, 50);
    });
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
            {"text": "Which format?", "options": ["CSV", "PDF"]},
        ]}),
    );
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "summary": "Invoice export.", "outOfScope": [], "assumptions": []}),
    );
    let (work, run) = start(&wf, "Let people export invoices");

    // The questions wait for the Orchestrator, not the person (event 714).
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], false, "{r}");
    assert_eq!(r["held_for"], "orchestrator", "{r}");
    assert!(
        !h.events_of("ORC.MESSAGE.APPENDED").iter().any(|e| e["text"]
            .as_str()
            .unwrap_or_default()
            .contains("questions before planning"))
    );
    let wakes = ask_wakes(&h);
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    let (first, body) = &wakes[0];
    assert!(woken.lock().unwrap().contains(first));
    assert_eq!(body["ask"]["kind"], "requirements");
    assert_eq!(body["ask"]["reason_code"], "question");
    let questions = body["ask"]["questions"].as_array().unwrap().clone();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["text"], "Who can export invoices?");

    // It answers them from the request and what it knows: its own choices, as assumptions.
    let assumptions: Vec<Value> = questions
        .iter()
        .zip(["Admins only", "CSV"])
        .map(|(q, a)| {
            json!({"about": q["text"], "chose": a, "keeps_existing": true,
            "why": "What the invoices page does today", "ask_id": q["id"]})
        })
        .collect();
    tamma_says(
        &h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "assumptions": assumptions}),
        }],
    );
    tamma_says(&h, "I answered the requirements questions.", vec![]);
    let out = wf.orc_wake("proj", first).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED");
    assert_eq!(answered[0]["answeredBy"], "orchestrator", "{answered:?}");
    assert_eq!(answered[0]["answers"], 2);
    assert!(model.last_prompt("incorporate").contains(&format!(
        "{} Admins only",
        tamma_workflows::requirements::stages::TAMMA_ANSWER
    )));

    // The written requirements wait for approval: the Orchestrator's again (event 805).
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], false, "{r}");
    let wakes = ask_wakes(&h);
    assert_eq!(wakes.len(), 2, "{wakes:?}");
    let (second, body) = &wakes[1];
    assert_eq!(body["ask"]["reason_code"], "plan_decision", "{body}");
    assert_eq!(body["ask"]["stage"], "approve");
    let draft = body["ask"]["draft_document"]
        .as_str()
        .expect("approval wake carries drafted requirements");
    assert!(
        draft.contains("Invoice export.") && draft.contains("AC-1"),
        "{draft}"
    );
    // `workflow.status` exposes the pending draft BEFORE approval so the Orchestrator never
    // approves blind.
    let pre_status = wf.workflow_status(json!({"workflow_id": work})).unwrap();
    assert_eq!(
        pre_status["requirements"]["stage"], "approve",
        "{pre_status}"
    );
    assert_eq!(
        pre_status["requirements"]["document_state"], "draft",
        "{pre_status}"
    );
    let status_draft = pre_status["requirements"]["document"]
        .as_str()
        .expect("workflow.status includes drafted requirements before approval");
    assert!(
        status_draft.contains("Invoice export.") && status_draft.contains("AC-1"),
        "{status_draft}"
    );
    set_dial(&wf, 100);
    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve"}),
        }],
    );
    tamma_says(
        &h,
        "The requirements are approved; planning goes on.",
        vec![],
    );
    let out = wf.orc_wake("proj", second).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    // The Orchestrator's approval wake prompt received the drafted requirements fenced as
    // untrusted data, and after approval `workflow.status` marks the requirements approved.
    let calls = h.chat.calls();
    let approval_prompt = calls
        .iter()
        .map(|c| c.prompt.as_str())
        .find(|p| p.contains("tamma-requirements-draft"))
        .expect("Orchestrator approval wake prompt includes fenced requirements draft");
    assert!(
        approval_prompt.contains("<tamma-requirements-draft untrusted=\"true\">")
            && approval_prompt.contains("Invoice export.")
            && approval_prompt.contains("AC-1"),
        "{approval_prompt}"
    );
    let post_status = wf.workflow_status(json!({"workflow_id": work})).unwrap();
    assert_eq!(
        post_status["requirements"]["document_state"], "approved",
        "{post_status}"
    );
    assert!(
        post_status["requirements"]["document"]
            .as_str()
            .is_some_and(|d| d.contains("Invoice export.")),
        "{post_status}"
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "completed", "{r}");
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED");
    assert_eq!(answered.last().unwrap()["choice"], "approve");
    assert_eq!(answered.last().unwrap()["answeredBy"], "orchestrator");
    // The person's own answer tool still refuses an agent.
    assert!(wf
        .requirements_respond(
            json!({"run_id": run, "wait_id": "w", "choice": "approve"}),
            "orc:proj:orc-test"
        )
        .is_err());
}

/// Requirements written on an assumption wait for approval, held for the Orchestrator.
/// Requirements held for the Orchestrator's approval. Ones that state `assumptions` only the
/// person may approve.
fn held_approval(
    h: &Harness,
    model: &Arc<Model>,
    wf: &Workflows,
    assumptions: &[&str],
) -> (String, String) {
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "summary": "Invoice export.", "outOfScope": [], "assumptions": assumptions}),
    );
    let (work, run) = start(
        wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["held_for"], "orchestrator", "{r}");
    let _ = h;
    (work, run)
}

/// The Orchestrator tries to approve; the approval must stay the person's.
fn approval_refused(h: &Harness, wf: &Workflows, work: &str, run: &str) -> Value {
    tamma_says(
        h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve"}),
        }],
    );
    tamma_says(h, "Only you can approve these.", vec![]);
    let out = person_says(wf, "Approve them for me");
    let result = &out["tool_results"][0];
    assert_eq!(result["tool"], "workflow.answer", "{out}");
    assert_ne!(result["status"], "completed", "{out}");
    let r = get(wf, run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert!(h
        .events_of("REQUIREMENTS.RUN.ANSWERED")
        .iter()
        .all(|e| e["answeredBy"] != "orchestrator"));
    result.clone()
}

#[test]
fn the_orchestrator_cannot_approve_requirements_below_their_built_in_level() {
    // Per-document acceptors were removed (built-in levels only): a request for one is refused,
    // so nothing can quietly change who accepts acceptance criteria.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    assert!(wf
        .governance_dial_set(
            json!({"value": 100, "document_overrides": [{"documentType": "acceptance-criteria", "acceptor": "human"}]}),
            "local:test",
        )
        .is_err());

    // One below the level accepting acceptance criteria needs: the approval stays the person's.
    let level = tamma_workflows::governance::shipped_catalog()
        .get("doc.accept.acceptance_criteria")
        .expect("acceptance criteria have a built-in level")
        .shipped_min_autonomy;
    assert!(level > 0 && level <= 100, "{level}");
    set_dial(&wf, level - 1);
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    assert_eq!(get(&wf, &run)["held_for"], "orchestrator");
    let refused = approval_refused(&h, &wf, &work, &run);
    assert_ne!(refused["status"], "completed", "{refused}");
    assert!(
        refused
            .to_string()
            .contains("their settings keep it for them"),
        "must hit the level policy check: {refused}"
    );

    // A dial well below it (40) is refused by the policy check too.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 40);
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let refused = approval_refused(&h, &wf, &work, &run);
    assert!(
        refused
            .to_string()
            .contains("their settings keep it for them"),
        "must hit the level policy check: {refused}"
    );
}

#[test]
fn the_persons_message_while_a_question_is_held_goes_to_the_orchestrator_not_the_run() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    // An approval without assumptions/open points below its built-in level (55) is held for the
    // Orchestrator first; while held, a chat message from the person goes to the Orchestrator
    // rather than answering the unseen run wait directly.
    let (_, run) = held_approval(&h, &model, &wf, &[]);
    // The person writes while the Orchestrator holds the approval: it is a chat turn for the
    // Orchestrator, never an unseen answer to the run.
    tamma_says(&h, "I am looking at the requirements now.", vec![]);
    let out = person_says(&wf, "Looks fine to me");
    assert!(out["requirements"].is_null(), "{out}");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["status"], "active", "{r}");
    assert!(h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty());
    assert!(r["held_messages"].as_array().unwrap().is_empty(), "{r}");
}

#[test]
fn a_question_the_orchestrator_asks_in_chat_stays_held_until_it_passes_the_answer_on() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]}]}),
    );
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    let (work, run) = start(&wf, "Let people export invoices");
    let wakes = ask_wakes(&h);
    let (wake, body) = &wakes[0];
    let question = body["ask"]["questions"][0].clone();

    // A product decision: the Orchestrator asks the person in the main chat.
    // On the wake-up the question names the wait it holds.
    tamma_says(
        &h,
        "One question for you.",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args: json!({
                "question": "Who should be able to export invoices: admins only, or everyone?",
                "workflow_id": work, "wait_id": body["ask"]["wait_id"]}),
        }],
    );
    wf.orc_wake("proj", wake).unwrap();
    // No raw card follows the chat question.
    let r = get(&wf, &run);
    assert_eq!(r["waiting_for_you"], false, "{r}");
    assert_eq!(r["held_for"], "orchestrator", "{r}");

    // Their reply reaches the Orchestrator, which passes it on.
    tamma_says(
        &h,
        "Passing it on.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer",
                "assumptions": [{"about": "Who can export invoices?", "chose": "Admins only",
                    "keeps_existing": true, "why": "Only admins see invoices today",
                    "ask_id": question["id"]}]}),
        }],
    );
    tamma_says(&h, "Got it: admins only.", vec![]);
    let out = person_says(&wf, "Admins only");
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED");
    assert_eq!(answered[0]["answeredBy"], "orchestrator", "{answered:?}");
    assert!(model.last_prompt("incorporate").contains("Admins only"));
}

#[test]
fn cross_project_orchestrator_cannot_read_another_projects_requirements_draft_via_workflow_status()
{
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    set_dial(&wf, 0);
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "Secret project-A billing rule.", "asks": ["ASK-1"]}],
            "summary": "Confidential project-A requirements.", "outOfScope": [], "assumptions": []}),
    );
    let (work, run) = start(&wf, "Build confidential billing rule");
    assert_eq!(get(&wf, &run)["stage"], "approve");

    // Project B's Orchestrator calling workflow.status on project A's workflow gets
    // requirements.document and requirements.wait stripped.
    tamma_says(
        &h,
        "Checking.",
        vec![ToolCall {
            tool: "workflow.status".into(),
            args: json!({"workflow_id": work}),
        }],
    );
    tamma_says(&h, "Checked.", vec![]);
    let other_proj = wf
        .orc_chat(
            json!({"project_id": "proj-b", "text": "Check status"}),
            "local:test",
        )
        .unwrap();
    let other_status = &other_proj["tool_results"][0]["result"];
    assert_eq!(other_status["workflow_id"], work, "{other_proj}");
    assert_eq!(
        other_status["requirements"]["document_state"], "draft",
        "{other_status}"
    );
    assert!(
        other_status["requirements"].get("document").is_none(),
        "cross-project Orchestrator must not read requirements.document: {other_status}"
    );
    assert!(
        other_status["requirements"].get("wait").is_none(),
        "cross-project Orchestrator must not read requirements.wait: {other_status}"
    );
    assert!(!other_status.to_string().contains("Confidential project-A"));

    // Project A's own Orchestrator CAN read its own pending requirements draft via workflow.status.
    let wakes = ask_wakes(&h);
    assert_eq!(wakes.len(), 1, "{wakes:?}");
    let (wake_id, _) = &wakes[0];
    tamma_says(
        &h,
        "Checking own.",
        vec![ToolCall {
            tool: "workflow.status".into(),
            args: json!({"workflow_id": work}),
        }],
    );
    tamma_says(&h, "Checked own.", vec![]);
    let own_proj = wf.orc_wake("proj", wake_id).unwrap();
    let own_status = &own_proj["tool_results"][0]["result"];
    assert!(
        own_status["requirements"]["document"]
            .as_str()
            .is_some_and(|d| d.contains("Confidential project-A requirements.")),
        "same-project Orchestrator must read requirements.document: {own_status}"
    );
    assert!(
        own_status["requirements"]["wait"].is_object(),
        "same-project Orchestrator must read requirements.wait: {own_status}"
    );
}

// ---------------------------------------------------------------------------------------
// Review of #784: failing reproductions.

/// The investigation reads the person's own folder, but the brief (and the build) read a
/// managed checkout made from the run's base. When the two differ, the findings describe code
/// the run will not have, yet the brief is told to reuse them and read only to "verify changes
/// since this inspection" — and nothing records which revision was inspected. The brief must
/// either leave such findings out or name the revision they came from.
#[test]
fn findings_read_from_another_revision_than_the_run_builds_on_are_not_presented_as_current() {
    use tamma_workflows::documents::{examples, DocumentTypeKey as K};

    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    model.push("assess", vague());
    let (wf, investigation) = Investigation::open(&h, &model);
    let mut findings = examples::valid_example(K::Findings);
    findings["summary"] = json!("Invoice rows already have a CSV serializer in export.rs.");
    h.agent.push_body(K::Findings, findings.clone());

    // The run builds on `base-a`; the person's folder has moved on to a newer commit.
    git(&repo, &["branch", "base-a"]);
    std::fs::write(repo.join("export.rs"), "pub fn csv() {}\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "newer"]);
    let read_at = git(&repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let mut start = export_request(&repo);
    start["base_ref"] = json!("refs/heads/base-a");

    let started = wf.workflow_start(start, "local:test").unwrap();
    let work = started["workflow_id"].as_str().unwrap();
    let run = started["requirements"]["run_id"].as_str().unwrap();
    let key = investigation.started();
    investigation.finish(&key);
    assert_eq!(status(&wf, work)["outputs"]["investigation"], findings);

    answer_all(&wf, run, "Admins only, CSV");
    set_dial(&wf, 100);
    respond(&wf, run, "approve");
    let calls = h.agent.calls();
    let brief = calls
        .iter()
        .find(|c| c.document_type == K::WorkBrief)
        .expect("the brief ran");
    let probe = &calls[0];
    assert_eq!(
        probe.cwd.as_ref(),
        Some(&repo),
        "the read ran in the person's folder"
    );
    assert_ne!(
        brief.cwd.as_ref(),
        Some(&repo),
        "the brief runs in the run's own checkout"
    );
    let prompt = brief.render_prompt();
    let reused = prompt.contains(findings["summary"].as_str().unwrap());
    assert!(
        !reused || prompt.contains(&read_at),
        "the brief reuses findings from {read_at}, which the run does not build on, without saying so:\n{prompt}"
    );
}

/// An investigation's private scratch folder is named for its turn key, not for its work run,
/// so the startup sweep (which removes the folders of finished runs by run id) never matches it.
/// An app quit or crash during the read leaves `runs/investigation-<work>/tmp` behind for good.
#[test]
fn the_startup_sweep_removes_an_investigations_scratch_folder_left_by_a_quit() {
    let (h, repo) = Harness::new().with_git();
    let model = Model::new();
    model.push("assess", vague());
    let (wf, investigation) = Investigation::open(&h, &model);
    let started = wf
        .workflow_start(export_request(&repo), "local:test")
        .unwrap();
    let run = started["requirements"]["run_id"].as_str().unwrap();
    let key = investigation.started();
    wf.requirements_cancel(json!({"run_id": run}), "local:test")
        .unwrap();
    investigation.wait("cancelled", &key);
    investigation.finish(&key);

    // What a quit in the middle of the read leaves: the turn's folder, with its work finished.
    let dir = h.config().dir;
    tamma_core::private_dir::ensure_private_dir(&dir, &["runs", &key, "tmp"]).unwrap();
    let left = dir.join("runs").join(&key).join("tmp");
    assert!(left.exists());
    drop(wf);
    let _wf = open(&h, &model, None, 3);
    assert!(!left.exists(), "{} is never swept", left.display());
}

#[test]
fn chat_ask_and_direct_requirements_wait_flip_stage_subthread_to_waiting_on_person() {
    // 1. Orchestrator-mediated chat.ask flips stage subthread to waiting/person, then back to running.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]}]}),
    );
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    let (work, _run) = start(&wf, "Let people export invoices");
    // While held for the Orchestrator (before chat.ask), the stage is not yet waiting on the person.
    assert!(
        h.events_of("SUBTHREAD.STATUS.CHANGED")
            .iter()
            .all(|e| e["status"] != "waiting"),
        "held ask must not mark stage waiting on person before chat.ask"
    );
    let wakes = ask_wakes(&h);
    let (wake, body) = &wakes[0];
    let question = body["ask"]["questions"][0].clone();

    tamma_says(
        &h,
        "One question for you.",
        vec![ask("Who should be able to export invoices?")],
    );
    wf.orc_wake("proj", wake).unwrap();
    let changed = h.events_of("SUBTHREAD.STATUS.CHANGED");
    let wait_ev = changed
        .iter()
        .find(|e| e["workflowId"] == work && e["status"] == "waiting")
        .expect("chat.ask must emit SUBTHREAD.STATUS.CHANGED waiting");
    assert_eq!(wait_ev["waitingOn"], "person", "{wait_ev}");

    let sub_id = wait_ev["subThreadId"].clone();
    tamma_says(
        &h,
        "Passing it on.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer",
                "assumptions": [{"about": "Who can export invoices?", "chose": "Admins only",
                    "keeps_existing": true, "why": "Only admins see invoices today",
                    "ask_id": question["id"]}]}),
        }],
    );
    tamma_says(&h, "Got it: admins only.", vec![]);
    person_says(&wf, "Admins only");
    let changed_after = h.events_of("SUBTHREAD.STATUS.CHANGED");
    let resumed_ev = changed_after
        .iter()
        .find(|e| e["subThreadId"] == sub_id && e["status"] == "running")
        .expect("answering chat.ask must flip stage subthread back to running");
    assert_eq!(resumed_ev["waitingOn"], "requirements", "{resumed_ev}");

    // 2. Without a waker (direct card to the person), the stage flips to waiting/person right away.
    let h2 = Harness::new();
    let model2 = Model::new();
    let wf2 = open(&h2, &model2, None, 3);
    set_dial(&wf2, 100);
    model2.push("assess", vague());
    model2.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]}]}),
    );
    let (work2, run2) = start(&wf2, "Let people export invoices");
    let changed2 = h2.events_of("SUBTHREAD.STATUS.CHANGED");
    let wait_ev2 = changed2
        .iter()
        .find(|e| e["workflowId"] == work2 && e["status"] == "waiting")
        .expect("direct requirements question must emit SUBTHREAD.STATUS.CHANGED waiting");
    assert_eq!(wait_ev2["waitingOn"], "person", "{wait_ev2}");

    let sub_id2 = wait_ev2["subThreadId"].clone();
    answer_all(&wf2, &run2, "Admins only");
    let changed2_after = h2.events_of("SUBTHREAD.STATUS.CHANGED");
    let resumed_ev2 = changed2_after
        .iter()
        .find(|e| e["subThreadId"] == sub_id2 && e["status"] == "running")
        .expect("answering direct requirements wait must flip stage subthread back to running");
    assert_eq!(resumed_ev2["waitingOn"], "requirements", "{resumed_ev2}");
}

#[test]
fn orc_resolve_ambiguity_asks_person_by_default_at_dial_75_and_dial_100() {
    for with_brain in [false, true] {
        for dial in [75_u8, 100_u8] {
            let h = Harness::new();
            let model = Model::new();
            let brain = with_brain.then(FakeBrain::new);
            let wf = open(&h, &model, brain.as_ref(), 3);
            let woken: Arc<Mutex<Vec<String>>> = Arc::default();
            let sink = woken.clone();
            wf.set_waker(Arc::new(move |_project: String, message: String| {
                sink.lock().unwrap().push(message);
            }));
            set_dial(&wf, dial);
            model.push("assess", vague());
            model.push(
                "ask",
                json!({"phase": "questions", "questions": [
                    {"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
                    {"text": "Which format?", "options": ["CSV", "PDF"]},
                ]}),
            );
            let (work, run) = start(&wf, "Let people export invoices");

            // Shipped level is 101 (always ask): goes straight to the person, never held for
            // the Orchestrator, even at dial 100, for both Local and Brain runs.
            let r = get(&wf, &run);
            assert_eq!(
                r["stage"], "ask",
                "with_brain={with_brain} dial={dial}: {r}"
            );
            assert_eq!(
                r["waiting_for_you"], true,
                "with_brain={with_brain} dial={dial}: {r}"
            );
            assert!(
                r["held_for"].is_null(),
                "with_brain={with_brain} dial={dial}: {r}"
            );
            assert!(
                ask_wakes(&h).is_empty(),
                "with_brain={with_brain} dial={dial}: must not wake orc"
            );
            assert!(
                h.events_of("ORC.MESSAGE.APPENDED").iter().any(|e| e["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("questions before planning")),
                "with_brain={with_brain} dial={dial}: person must receive thread note"
            );
            let waiting = events(&h, "REQUIREMENTS.RUN.WAITING");
            let ask_ev = waiting
                .iter()
                .find(|e| e.payload["kind"] == "question")
                .expect("REQUIREMENTS.RUN.WAITING recorded for ask stage");
            assert_eq!(ask_ev.payload["actionKey"], "orc.resolve.ambiguity");
            assert_eq!(ask_ev.payload["decision"], "human");
            assert!(ask_ev.payload.get("heldFor").is_none());

            // The Orchestrator attempting workflow.answer (choice=answer or choice=proceed) is refused.
            let qid = r["wait"]["questions"][0]["id"].as_str().unwrap().to_owned();
            for (choice, extra) in [
                (
                    "answer",
                    json!({"answers": [{"question_id": qid, "answer": "Admins"}]}),
                ),
                ("proceed", json!({})),
            ] {
                let mut args = json!({"workflow_id": work, "choice": choice});
                if let Some(obj) = extra.as_object() {
                    for (k, v) in obj {
                        args[k] = v.clone();
                    }
                }
                // Send a separate work request in the flow's sub-thread that is held, then route
                // it as a new request so the Orchestrator runs a turn while the ask-stage wait is open.
                let held = person_says_on(&wf, &work, "Work on issue #99");
                let msg_id = held["message_id"].as_str().unwrap().to_owned();
                tamma_says(
                    &h,
                    "Trying to answer.",
                    vec![ToolCall {
                        tool: "workflow.answer".into(),
                        args,
                    }],
                );
                tamma_says(&h, "Only you can answer these.", vec![]);
                let out = wf
                    .requirements_route(
                        json!({"run_id": run, "message_id": msg_id, "route": "new_request"}),
                        "local:test",
                    )
                    .unwrap();
                let res = &out["turn"]["tool_results"][0];
                assert_eq!(
                    res["tool"], "workflow.answer",
                    "with_brain={with_brain} dial={dial} choice={choice}: {out}"
                );
                assert_ne!(
                    res["status"], "completed",
                    "with_brain={with_brain} dial={dial} choice={choice}: {out}"
                );
            }
            assert!(
                h.events_of("REQUIREMENTS.RUN.ANSWERED")
                    .iter()
                    .all(|e| e["answeredBy"] != "orchestrator"),
                "with_brain={with_brain} dial={dial}: orchestrator must not answer ask-stage questions"
            );
        }
    }
}

#[test]
fn orc_resolve_ambiguity_override_floor_and_stale_hold_enforcement() {
    // 1. Override floor validation: 99 and 50 refused; 100 without ack refused; 100 with ack accepted.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    for bad in [50, 99] {
        let err = wf
            .governance_action_override_set(
                json!({
                    "action_id": "orc.resolve.ambiguity",
                    "level": bad,
                    "acknowledged": "always-ask-warning/1",
                }),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(
            err.data.as_ref().and_then(|d| d["code"].as_str()),
            Some("POLICY.OVERRIDE.BELOW_MIN_LEVEL"),
            "level={bad}: {err:?}"
        );
    }
    let no_ack = wf
        .governance_action_override_set(
            json!({"action_id": "orc.resolve.ambiguity", "level": 100}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(
        no_ack.data.as_ref().and_then(|d| d["code"].as_str()),
        Some("POLICY.OVERRIDE.ACK_REQUIRED"),
        "{no_ack:?}"
    );

    // 2. Stored raw override of 50 in SQLite is clamped up to 100 when read/decided:
    //    asks at dial 75, automated at dial 100.
    {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            rusqlite::params![
                tamma_workflows::policy::ACTION_OVERRIDES_META_KEY,
                json!({"orc.resolve.ambiguity": {"level": 50, "acknowledged": "always-ask-warning/1"}}).to_string()
            ],
        )
        .unwrap();
    }
    let listed = wf.governance_action_override_list().unwrap();
    assert_eq!(
        listed["overrides"]["orc.resolve.ambiguity"]["level"], 100,
        "{listed}"
    );
    set_dial(&wf, 75);
    let check_75 = wf
        .governance_policy_check(json!({"action_key": "orc.resolve.ambiguity"}))
        .unwrap();
    assert_eq!(check_75["min_autonomy"], 100, "{check_75}");
    assert_eq!(check_75["decision"], "human", "{check_75}");
    assert_eq!(check_75["automated"], false, "{check_75}");

    set_dial(&wf, 100);
    let check_100 = wf
        .governance_policy_check(json!({"action_key": "orc.resolve.ambiguity"}))
        .unwrap();
    assert_eq!(check_100["min_autonomy"], 100, "{check_100}");
    assert_eq!(check_100["decision"], "automated", "{check_100}");
    assert_eq!(check_100["automated"], true, "{check_100}");

    // 3. Override to 100 + dial 75 → asks the person, not held, orchestrator refused.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    allow_resolve_ambiguity(&wf);
    set_dial(&wf, 75);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
    );
    let (_work, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["held_for"].is_null(), "{r}");
    assert!(ask_wakes(&h).is_empty());

    // 4. Override to 100 + dial 100 → held for orchestrator, REQUIREMENTS.RUN.WAITING records
    //    actionKey=orc.resolve.ambiguity & decision=automated; if dial later drops to 75,
    //    a stale hold cannot be answered by the orchestrator, but workflow.ask_person still relays.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    allow_resolve_ambiguity(&wf);
    set_dial(&wf, 100);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
    );
    let (work, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], false, "{r}");
    assert_eq!(r["held_for"], "orchestrator", "{r}");
    let waiting = events(&h, "REQUIREMENTS.RUN.WAITING");
    let ask_ev = waiting
        .iter()
        .find(|e| e.payload["kind"] == "question")
        .expect("ask waiting event");
    assert_eq!(ask_ev.payload["actionKey"], "orc.resolve.ambiguity");
    assert_eq!(ask_ev.payload["decision"], "automated");
    assert_eq!(ask_ev.payload["heldFor"], "orchestrator");

    let qid = r["wait"]["questions"][0]["id"].as_str().unwrap().to_owned();
    // Lower dial to 75 after the hold was created (stale hold): orchestrator answer refused.
    set_dial(&wf, 75);
    tamma_says(
        &h,
        "Answering stale hold.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "answers": [{"question_id": qid, "answer": "CSV"}]}),
        }],
    );
    tamma_says(&h, "Relaying to you.", vec![]);
    let out = person_says(&wf, "Go ahead");
    assert_ne!(out["tool_results"][0]["status"], "completed", "{out}");

    // Orchestrator may still relay the held question to the person via workflow.ask_person.
    tamma_says(
        &h,
        "Passing to you.",
        vec![ToolCall {
            tool: "workflow.ask_person".into(),
            args: json!({"workflow_id": work}),
        }],
    );
    tamma_says(&h, "It is waiting for you now.", vec![]);
    let out = person_says(&wf, "Let me answer");
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let r = get(&wf, &run);
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["held_for"].is_null(), "{r}");

    // 5. Approve stage is unchanged: still governed by doc.accept.acceptance_criteria (55).
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 75);
    // Clear request with no questions and no assumptions → approve stage auto-accepts at dial 75
    // even though orc.resolve.ambiguity is at 101.
    let (_work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "completed", "{r}");
    let approve_ev = events(&h, "REQUIREMENTS.RUN.WAITING")
        .into_iter()
        .find(|e| e.payload["kind"] == "plan_decision")
        .expect("approve waiting event");
    assert_eq!(
        approve_ev.payload["actionKey"],
        "doc.accept.acceptance_criteria"
    );
    assert_eq!(approve_ev.payload["decision"], "automated");
}

fn requirements_answered_by_row(h: &Harness, run_id: &str) -> Option<String> {
    let conn = rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap();
    conn.query_row(
        "SELECT answered_by FROM requirements_runs WHERE run_id = ?1",
        [run_id],
        |r| r.get(0),
    )
    .unwrap()
}

fn thread_notes(h: &Harness) -> Vec<String> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter_map(|e| e["text"].as_str().map(str::to_owned))
        .collect()
}

/// Brain and Local runs both follow the automation level of the action the approve wait names
/// (`doc.accept.acceptance_criteria`, level 55), recording the orchestrator as the approver.
#[test]
fn brain_and_local_approve_at_or_above_level_55_as_orchestrator() {
    for (with_brain, level) in [(true, 55), (true, 75), (false, 75)] {
        let h = Harness::new();
        let model = Model::new();
        let brain = with_brain.then(FakeBrain::new);
        let wf = open(&h, &model, brain.as_ref(), 3);
        set_dial(&wf, level);
        let (_, run) = start(
            &wf,
            "Add a CSV export button to the invoices page for admins",
        );
        let r = get(&wf, &run);
        assert_eq!(
            r["status"], "completed",
            "with_brain={with_brain} level={level}: {r}"
        );
        let answered = events(&h, "REQUIREMENTS.RUN.ANSWERED");
        let last = answered.last().expect("approval recorded");
        assert_eq!(last.payload["choice"], "approve");
        assert_eq!(
            last.payload["answeredBy"], "orchestrator",
            "with_brain={with_brain} level={level}: {answered:?}"
        );
        if let Some(brain) = &brain {
            assert!(
                brain.received.lock().unwrap().iter().any(|m| {
                    m.contains("\"respond\"")
                        && m.contains("\"approve\"")
                        && m.contains("\"answered_by\":\"orchestrator\"")
                }),
                "Brain received the approval respond with answered_by=orchestrator: {:?}",
                brain.received.lock().unwrap()
            );
        }
        let notes = thread_notes(&h);
        assert!(
            notes
                .iter()
                .any(|n| n
                    == "The requirements have been written; your automation level approves them."),
            "{notes:?}"
        );
        assert!(
            notes.iter().all(|n| !n.contains("Tamma wrote")),
            "must not name an actor: {notes:?}"
        );
        drop(wf);
        assert_eq!(
            requirements_answered_by_row(&h, &run).as_deref(),
            Some("orchestrator"),
            "with_brain={with_brain} level={level}"
        );
    }
}

/// Below level 55, a Brain run escalates the approval to the person (and an orchestrator
/// holding the wait cannot approve below the level).
#[test]
fn brain_approve_below_level_55_asks_the_person() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 54);
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(!brain
        .received
        .lock()
        .unwrap()
        .iter()
        .any(|m| m.contains("\"respond\"")));
    let notes = thread_notes(&h);
    assert!(
        notes
            .iter()
            .any(|n| n == "The requirements have been written. Approve them or ask for a change."),
        "{notes:?}"
    );
    assert!(
        notes.iter().all(|n| !n.contains("Tamma wrote")),
        "{notes:?}"
    );

    // With an orchestrator mediating the Brain run below level 55, approval is refused so it
    // escalates to the person, matching Local.
    let h2 = Harness::new();
    let model2 = Model::new();
    let brain2 = FakeBrain::new();
    let wf2 = open(&h2, &model2, Some(&brain2), 3);
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf2.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    set_dial(&wf2, 54);
    let (work2, run2) = start(
        &wf2,
        "Add a CSV export button to the invoices page for admins",
    );
    let r2 = get(&wf2, &run2);
    assert_eq!(r2["stage"], "approve", "{r2}");
    assert_eq!(r2["held_for"], "orchestrator", "{r2}");
    let refused = approval_refused(&h2, &wf2, &work2, &run2);
    assert!(
        refused
            .to_string()
            .contains("their settings keep it for them"),
        "Brain wait must reach the action-level policy check, not fail target lookup: {refused}"
    );
}

/// A Brain run whose written requirements state assumptions keeps asking the person even when
/// the automation level is above 55.
#[test]
fn brain_approve_with_assumptions_asks_the_person() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 75);
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "summary": "Invoice export.", "outOfScope": [], "assumptions": ["Totals round half up to the cent."]}),
    );
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(!brain
        .received
        .lock()
        .unwrap()
        .iter()
        .any(|m| m.contains("\"respond\"")));
    let notes = thread_notes(&h);
    assert!(
        notes.iter().any(|n| n
            == "The requirements have been written with assumptions for you to check. Check them, then approve the requirements or ask for a change."),
        "{notes:?}"
    );
    assert!(
        notes.iter().all(|n| !n.contains("Tamma wrote")),
        "{notes:?}"
    );
}

/// A Brain wait that names no action key keeps asking the person even at level 100.
#[test]
fn brain_wait_with_no_action_key_asks_the_person() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    brain.drop_action_key.store(true, Ordering::SeqCst);
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 100);
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["wait"]["action_key"].is_null(), "{r}");
    assert!(!brain
        .received
        .lock()
        .unwrap()
        .iter()
        .any(|m| m.contains("\"respond\"")));
}

/// The orchestrator can answer a held Brain requirements wait when safe and above the level,
/// and the same safety rules as automated approval block unsafe orchestrator approvals
/// (assumptions, open points, and missing action key).
#[test]
fn orchestrator_can_answer_brain_wait_and_shared_safety_rules_block_unsafe_approvals() {
    // 1. Clean Brain wait held below 55, then dial raised to 75 -> orchestrator approves.
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 54);
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["held_for"], "orchestrator", "{r}");
    set_dial(&wf, 75);
    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve"}),
        }],
    );
    tamma_says(&h, "Approved.", vec![]);
    let out = person_says(&wf, "Go ahead");
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    assert_eq!(get(&wf, &run)["status"], "completed");
    assert_eq!(
        events(&h, "REQUIREMENTS.RUN.ANSWERED")
            .last()
            .unwrap()
            .payload["answeredBy"],
        "orchestrator"
    );
    assert!(brain.received.lock().unwrap().iter().any(|m| {
        m.contains("\"respond\"")
            && m.contains("\"approve\"")
            && m.contains("\"answered_by\":\"orchestrator\"")
    }));

    // 2. Assumed document at dial 100 -> orchestrator approval refused by shared safety check.
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "summary": "Invoice export.", "outOfScope": [], "assumptions": ["Totals round half up to the cent."]}),
    );
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    // Person-only approvals (assumptions, open points, or no action key) go straight to the
    // person without being held for the Orchestrator, and the Orchestrator still cannot approve
    // them without the person's reply.
    let r2 = get(&wf, &run);
    assert!(r2["held_for"].is_null(), "{r2}");
    assert_eq!(r2["waiting_for_you"], true, "{r2}");
    let refused = approval_refused(&h, &wf, &work, &run);
    assert!(
        refused
            .to_string()
            .contains("assumptions or leave open points"),
        "{refused}"
    );

    // 3. Document with open points at dial 100 -> goes straight to person, orchestrator refused.
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    model.push("write", write_with_open_points());
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r3 = get(&wf, &run);
    assert!(r3["held_for"].is_null(), "{r3}");
    assert_eq!(r3["waiting_for_you"], true, "{r3}");
    let refused = approval_refused(&h, &wf, &work, &run);
    assert!(
        refused
            .to_string()
            .contains("assumptions or leave open points"),
        "{refused}"
    );

    // 4. Brain wait with no action key at dial 100 -> goes straight to person, orchestrator refused.
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    brain.drop_action_key.store(true, Ordering::SeqCst);
    let wf = open(&h, &model, Some(&brain), 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    let (work, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r4 = get(&wf, &run);
    assert!(r4["held_for"].is_null(), "{r4}");
    assert_eq!(r4["waiting_for_you"], true, "{r4}");
    let refused = approval_refused(&h, &wf, &work, &run);
    assert!(refused.to_string().contains("no action key"), "{refused}");
}

/// When Brain routes `Verdict::Escalate` with no question rounds remaining to `write` on
/// assumptions, its approve wait carries `assumed: true` and Desktop keeps the approval with
/// the person even when the written document itself states no assumptions and the dial is >= 55.
#[test]
fn brain_escalate_with_no_rounds_left_marks_approve_wait_assumed_and_asks_person() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 1);
    set_dial(&wf, 75);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["stage"], "ask");

    // Round 1 is now spent (`max_rounds = 1`). Next `assess` returns `Verdict::Escalate`,
    // and `write` returns a document whose text lists no assumptions.
    model.push(
        "assess",
        json!({"score": 0.9, "confidence": 0.9, "rationale": "Request conflicts with itself.",
               "ambiguities": [{"description": "Conflict.", "severity": "high"}],
               "escalate": true}),
    );
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
            "summary": "Invoice export.", "outOfScope": [], "assumptions": []}),
    );
    answer_all(&wf, &run, "CSV");

    let r = get(&wf, &run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert_eq!(r["assumed"], true, "{r}");
    assert_eq!(r["wait"]["assumed"], true, "{r}");
    assert!(
        !brain
            .received
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("\"choice\":\"approve\"")),
        "must not auto-approve an assumed Brain escalate wait"
    );
}

/// P1-a: Only the person may choose `proceed` (skip questions). At level 75, the orchestrator
/// cannot grant itself the `user_skipped` exception via `workflow.answer(choice: "proceed")`.
#[test]
fn orchestrator_cannot_skip_questions_with_proceed_to_gain_user_skipped_exception() {
    for with_brain in [false, true] {
        let h = Harness::new();
        let model = Model::new();
        let brain = with_brain.then(FakeBrain::new);
        let wf = open(&h, &model, brain.as_ref(), 3);
        wf.set_waker(Arc::new(|_, _| {}));
        // Even when `orc.resolve.ambiguity` is overridden to 100 at dial 100 so ask-stage
        // questions are held for the Orchestrator, skipping with `proceed` is still refused.
        set_dial(&wf, 100);
        allow_resolve_ambiguity(&wf);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
        );
        let (work, run) = start(&wf, "Let people export invoices");
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "ask", "{r}");
        assert_eq!(r["held_for"], "orchestrator", "{r}");

        tamma_says(
            &h,
            "Skipping questions.",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "proceed"}),
            }],
        );
        tamma_says(&h, "Only you can skip these questions.", vec![]);
        let out = person_says(&wf, "Go ahead");
        let result = &out["tool_results"][0];
        assert_eq!(result["tool"], "workflow.answer", "{out}");
        assert_ne!(result["status"], "completed", "{out}");
        assert!(
            result
                .to_string()
                .contains("Only the person can skip the requirements questions"),
            "with_brain={with_brain}: {result}"
        );
        let r = get(&wf, &run);
        assert_eq!(r["status"], "active", "{r}");
        assert_eq!(r["stage"], "ask", "{r}");
        assert_eq!(r["assumed"], false, "{r}");
    }
}

/// P1-b: A held message routed as an answer while an approval wait is held for the orchestrator
/// marks the answer unwritten so raising the dial (54 -> 75) and calling `workflow.answer`
/// approve cannot approve the unchanged document.
#[test]
fn held_message_routed_during_orchestrator_held_approval_blocks_approve() {
    for with_brain in [false, true] {
        let h = Harness::new();
        let model = Model::new();
        let brain = with_brain.then(FakeBrain::new);
        let wf = open(&h, &model, brain.as_ref(), 3);
        wf.set_waker(Arc::new(|_, _| {}));
        set_dial(&wf, 54);
        let (work, run) = start(
            &wf,
            "Add a CSV export button to the invoices page for admins",
        );
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{r}");
        assert_eq!(r["held_for"], "orchestrator", "{r}");

        // Hold a late message on this run (e.g. arrived while write was running) and route it
        // as an answer while the approval wait is held for the orchestrator.
        let db = rusqlite::Connection::open(
            h.base
                .join("state")
                .join("workflows")
                .join("workflows.sqlite"),
        )
        .unwrap();
        let held = json!([{"message_id": "late-msg-1", "text": LATE, "person": true, "tamma_asked": false}]);
        db.execute(
            "UPDATE requirements_data SET held_message = ?2 WHERE run_id = ?1",
            rusqlite::params![&run, held.to_string()],
        )
        .unwrap();
        drop(db);

        let routed = wf
            .requirements_route(
                json!({"run_id": run, "message_id": "late-msg-1", "route": "answer"}),
                "local:test",
            )
            .unwrap();
        assert_eq!(routed["route"], "answer", "{routed}");

        // Raise the dial above 55: the orchestrator still must not approve the unchanged doc.
        set_dial(&wf, 75);
        let refused = approval_refused(&h, &wf, &work, &run);
        assert!(
            refused
                .to_string()
                .contains("A message arrived while the requirements were written"),
            "with_brain={with_brain}: {refused}"
        );
    }
}

/// P2-c: An automatic late change sets `row.answered_by = "late_answer"` explicitly so it never
/// inherits a previous person answerer when sent to Brain.
#[test]
fn late_change_sets_answered_by_explicitly_instead_of_reusing_person() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    // Person answers round 1 (sets row.answered_by = Some("person")), and write pauses offline
    // right after saving the document so a late message arrives before approve.
    let b = brain.clone();
    model
        .on_write
        .set(move || b.offline.store(true, Ordering::SeqCst));
    answer_all(&wf, &run, "CSV");
    assert_eq!(get(&wf, &run)["stage"], "write");
    route_late_answer(&wf, &run);
    brain.offline.store(false, Ordering::SeqCst);
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(get(&wf, &run)["stage"], "approve");

    let received = brain.received.lock().unwrap();
    let change = received
        .iter()
        .find(|m| m.contains("\"respond\"") && m.contains("\"choice\":\"change\""))
        .expect("Brain received automatic late change");
    assert!(
        change.contains("\"answered_by\":\"late_answer\""),
        "late change must not reuse prior person attribution: {change}"
    );
}

/// A late message on a wait with no deadline is written in automatically only when the cell
/// marked `change` for the Orchestrator; otherwise the person decides, and nothing is sent.
#[test]
fn a_late_change_on_a_marked_wait_with_no_deadline_needs_change_marked() {
    for (marks, changed) in [
        (vec![policy::CHOICE_CHANGE], true),
        (vec![policy::CHOICE_APPROVE], false),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let brain = FakeBrain::new();
        brain.no_deadline.store(true, Ordering::SeqCst);
        *brain.marks.lock().unwrap() = marks.clone();
        let wf = open(&h, &model, Some(&brain), 3);
        set_dial(&wf, 0);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [{"text": "Which format?", "options": ["CSV", "PDF"]}]}),
        );
        let (_, run) = start(&wf, "Let people export invoices");
        let b = brain.clone();
        model
            .on_write
            .set(move || b.offline.store(true, Ordering::SeqCst));
        answer_all(&wf, &run, "CSV");
        assert_eq!(get(&wf, &run)["stage"], "write", "{marks:?}");
        route_late_answer(&wf, &run);
        brain.offline.store(false, Ordering::SeqCst);
        wf.requirements_resume(json!({})).unwrap();
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{marks:?}: {r}");
        let sent = brain
            .received
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("\"respond\"") && m.contains("\"choice\":\"change\""));
        assert_eq!(sent, changed, "{marks:?}: {r}");
    }
}

/// P2-d: Requirements approval always uses `doc.accept.acceptance_criteria` (level 55) as the
/// floor: a lower-level key from Brain cannot lower the threshold, a stricter key raises it,
/// and any mismatch emits a warning event.
#[test]
fn brain_approve_action_key_mismatch_enforces_stricter_level_and_warns() {
    // 1. Lower-level key (`agent.analyze`, level 1) at dial 40 (< 55): must NOT auto-approve.
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    *brain.override_action_key.lock().unwrap() = Some("agent.analyze".into());
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 40);
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    let warns = events(&h, "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH");
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert_eq!(warns[0].payload["actionKey"], "agent.analyze");
    assert_eq!(
        warns[0].payload["expectedActionKey"],
        "doc.accept.acceptance_criteria"
    );

    // 2. Stricter key (`deploy.dev`, level 70) at dial 55: must NOT auto-approve (stricter wins).
    let h2 = Harness::new();
    let model2 = Model::new();
    let brain2 = FakeBrain::new();
    *brain2.override_action_key.lock().unwrap() = Some("deploy.dev".into());
    let wf2 = open(&h2, &model2, Some(&brain2), 3);
    set_dial(&wf2, 55);
    let (_, run2) = start(
        &wf2,
        "Add a CSV export button to the invoices page for admins",
    );
    let r2 = get(&wf2, &run2);
    assert_eq!(r2["status"], "active", "{r2}");
    assert_eq!(r2["stage"], "approve", "{r2}");
    assert_eq!(r2["waiting_for_you"], true, "{r2}");
    let warns2 = events(&h2, "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH");
    assert_eq!(warns2.len(), 1, "{warns2:?}");
    assert_eq!(warns2[0].payload["actionKey"], "deploy.dev");

    // 3. Stricter key (`deploy.dev`, level 70) at dial 75 (>= both 55 and 70): auto-approves.
    let h3 = Harness::new();
    let model3 = Model::new();
    let brain3 = FakeBrain::new();
    *brain3.override_action_key.lock().unwrap() = Some("deploy.dev".into());
    let wf3 = open(&h3, &model3, Some(&brain3), 3);
    set_dial(&wf3, 75);
    let (_, run3) = start(
        &wf3,
        "Add a CSV export button to the invoices page for admins",
    );
    assert_eq!(get(&wf3, &run3)["status"], "completed");
    assert_eq!(
        events(&h3, "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH").len(),
        1
    );
}

/// P2-4: On recovery, when `/active` returns a different `action_key` than what Desktop cached,
/// the stricter of cached and refreshed wins (both directions) and a mismatch warning event is
/// recorded.
#[test]
fn recovery_keeps_stricter_of_cached_and_refreshed_action_key_and_warns() {
    // 1. Cached `doc.accept.acceptance_criteria` (55), `/active` returns stricter `deploy.dev` (70).
    // At dial 60 (>= 55, < 70), recovery must adopt `deploy.dev`, emit the mismatch event, and NOT
    // auto-approve.
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 40);
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let before = get(&wf, &run);
    assert_eq!(before["status"], "active", "{before}");
    assert_eq!(before["stage"], "approve", "{before}");

    // Raise dial to 60 (>= 55, < 70) and have `/active` return stricter `deploy.dev` (70).
    set_dial(&wf, 60);
    *brain.override_action_key.lock().unwrap() = Some("deploy.dev".into());
    wf.requirements_resume(json!({})).unwrap();

    let after = get(&wf, &run);
    assert_eq!(
        after["status"], "active",
        "stricter refreshed action_key (level 70) must block auto-approval at dial 60: {after}"
    );
    assert_eq!(after["stage"], "approve", "{after}");
    assert_eq!(after["waiting_for_you"], true, "{after}");
    let warns = events(&h, "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH");
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert_eq!(warns[0].payload["actionKey"], "deploy.dev");
    assert_eq!(
        warns[0].payload["cachedActionKey"],
        "doc.accept.acceptance_criteria"
    );
    assert_eq!(warns[0].payload["chosenActionKey"], "deploy.dev");
    assert_eq!(warns[0].payload["source"], "reconcile");

    // Verify the persisted wait adopted the stricter key.
    let persisted_wait: Value = {
        let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let raw: String = conn
            .query_row(
                "SELECT wait FROM requirements_runs WHERE run_id = ?1",
                rusqlite::params![run],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };
    assert_eq!(persisted_wait["action_key"], "deploy.dev");

    // 2. Reverse direction: cached stricter `deploy.dev` (70), `/active` returns looser
    // `doc.accept.acceptance_criteria` (55). At dial 60, cached stricter key still wins, a
    // mismatch event is emitted, and recovery does NOT auto-approve.
    let h2 = Harness::new();
    let model2 = Model::new();
    let brain2 = FakeBrain::new();
    *brain2.override_action_key.lock().unwrap() = Some("deploy.dev".into());
    let wf2 = open(&h2, &model2, Some(&brain2), 3);
    set_dial(&wf2, 40);
    let (_, run2) = start(
        &wf2,
        "Add a CSV export button to the invoices page for admins",
    );
    assert_eq!(get(&wf2, &run2)["stage"], "approve");

    set_dial(&wf2, 60);
    *brain2.override_action_key.lock().unwrap() = None; // `/active` now returns doc.accept.acceptance_criteria
    wf2.requirements_resume(json!({})).unwrap();

    let after2 = get(&wf2, &run2);
    assert_eq!(
        after2["status"], "active",
        "stricter cached action_key (level 70) must win over looser refreshed key at dial 60: {after2}"
    );
    assert_eq!(after2["waiting_for_you"], true, "{after2}");
    let reconcile_warns: Vec<_> = events(&h2, "REQUIREMENTS.APPROVE.ACTION_KEY_MISMATCH")
        .into_iter()
        .filter(|e| e.payload["source"] == "reconcile")
        .collect();
    assert_eq!(reconcile_warns.len(), 1, "{reconcile_warns:?}");
    assert_eq!(
        reconcile_warns[0].payload["actionKey"],
        "doc.accept.acceptance_criteria"
    );
    assert_eq!(reconcile_warns[0].payload["cachedActionKey"], "deploy.dev");
    assert_eq!(reconcile_warns[0].payload["chosenActionKey"], "deploy.dev");
}

#[test]
fn workflow_not_available_halts_requirements_without_local_fallback_or_retry() {
    use std::sync::atomic::AtomicUsize;

    #[derive(Debug)]
    struct ToggleHeldBrain {
        held: AtomicBool,
        starts: AtomicUsize,
        fake: Arc<FakeBrain>,
    }

    impl RequirementsBackend for ToggleHeldBrain {
        fn workflow_id(&self) -> &'static str {
            "desktop-requirements"
        }
        fn engine(&self) -> &'static str {
            "brain"
        }
        fn start(&self, run_id: &str, ctx: &RunContext, now: i64) -> Result<Advance> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if self.held.load(Ordering::SeqCst) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidRequest,
                    tamma_workflows::inputs::WORKFLOW_NOT_AVAILABLE,
                    tamma_workflows::inputs::WORKFLOW_NOT_AVAILABLE_MESSAGE,
                ));
            }
            self.fake.start(run_id, ctx, now)
        }
        fn next_step(
            &self,
            run_id: &str,
            token: &str,
            step_seq: u32,
            stage_id: &str,
            receipt: &ReqReceipt,
            now: i64,
        ) -> Result<Advance> {
            self.fake
                .next_step(run_id, token, step_seq, stage_id, receipt, now)
        }
        fn respond(
            &self,
            run_id: &str,
            token: &str,
            wait_id: &str,
            choice: &str,
            answered_by: Option<&str>,
            now: i64,
        ) -> Result<Advance> {
            self.fake
                .respond(run_id, token, wait_id, choice, answered_by, now)
        }
        fn cancel(&self, token: &str) -> Result<Advance> {
            self.fake.cancel(token)
        }
        fn active(&self, thread_id: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
            self.fake.active(thread_id)
        }
    }

    let h = Harness::new();
    let model = Model::new();
    let held = Arc::new(ToggleHeldBrain {
        held: AtomicBool::new(true),
        starts: AtomicUsize::new(0),
        fake: FakeBrain::new(),
    });
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 40);
    wf.set_requirements_brain(held.clone());

    let (work_id, run_id) = start(&wf, "Add an export flow");
    let after = get(&wf, &run_id);
    assert_eq!(after["status"], "halted", "{after}");
    assert_eq!(
        after["engine"], "brain",
        "must not silently fall back to local: {after}"
    );
    assert_eq!(
        after["last_error"], "This flow is not available yet.",
        "{after}"
    );
    assert_eq!(held.starts.load(Ordering::SeqCst), 1);
    assert_eq!(
        wf.workflow_status(json!({"workflow_id": work_id})).unwrap()["status"],
        "failed"
    );

    // Background resume must never retry a held requirements run.
    wf.requirements_resume(json!({})).unwrap();
    assert_eq!(
        held.starts.load(Ordering::SeqCst),
        1,
        "requirements_resume must not retry a WORKFLOW.NOT_AVAILABLE run"
    );

    // Explicit Continue while the flow is STILL held tries once, halts again, and fails parent.
    let still_held = wf
        .workflow_resume(
            json!({"workflow_id": work_id, "wait": true}),
            "local:person",
        )
        .unwrap();
    assert_eq!(held.starts.load(Ordering::SeqCst), 2);
    assert_eq!(get(&wf, &run_id)["status"], "halted");
    assert_eq!(still_held["status"], "failed", "{still_held}");

    // Once the flow is released, explicit Continue resets the halted run and advances cleanly.
    held.held.store(false, Ordering::SeqCst);
    let released = wf
        .workflow_resume(
            json!({"workflow_id": work_id, "wait": true}),
            "local:person",
        )
        .unwrap();
    assert_eq!(held.starts.load(Ordering::SeqCst), 3);
    let after_release = get(&wf, &run_id);
    assert_eq!(
        after_release["status"], "active",
        "Continue after release must advance the requirements run: {after_release} / {released}"
    );
    assert_eq!(after_release["engine"], "brain", "{after_release}");
}

/// Reproduces the benchmark v0.1.68 deadlock and verifies the full fix:
/// 1. Dial 75, `REQUIREMENTS.RUN.WAITING` opens at round 1 (`kind: question`,
///    `actionKey: orc.resolve.ambiguity`, `decision: human`, straight to person).
/// 2. The main chat immediately receives the question text and choices (not only "Tamma has a
///    question before planning (round 1).").
/// 3. Without a verified person message id, `workflow.answer` is still refused (the Orchestrator
///    never answers for the person).
/// 4. `workflow.ask_person` on a question already with the person says so and names the open
///    question instead of failing with "not waiting on the Orchestrator's decision".
/// 5. When the person replies in chat after the question, the Orchestrator forwards their reply
///    with `person_message_id` -> daemon verifies message exists, is from person, is in this
///    project's chat, and was sent after the question -> records `answeredBy: "person"` with
///    `messageId` and advances the run.
/// 6. Pre-question, forged, wrong-project, and non-person message ids are rejected.
/// 7. Hash-bound requirements approval (`stage: approve`) accepts a chat reply ONLY if sent
///    strictly after that exact document version was shown.
#[test]
fn person_chat_reply_answers_open_requirements_question_and_approval_via_orchestrator() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 75);

    // Record an earlier person message BEFORE the requirements question opens (must never count
    // as an answer to a later question).
    tamma_says(&h, "Ready to help.", vec![]);
    let pre_reply = person_says(&wf, "Hello, ready to start");
    let pre_msg_id = pre_reply["message_id"].as_str().unwrap().to_owned();

    // Start work as the Orchestrator (matching the benchmark run) -> requirements hits round 1
    // `ask` wait straight to the person (decision: human).
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "Which export format should we support?", "options": ["CSV", "PDF"]}]}),
    );
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice export",
                "brief": "Let people export invoices",
                "input": {"original_request": "Let people export invoices"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "orc:proj:orc-test",
        )
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["held_for"].is_null(), "{r}");

    // 1. Main chat must immediately contain the question text and choices.
    let chat_notes: Vec<String> = events(&h, "ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e.payload["kind"] == "requirements")
        .filter_map(|e| e.payload["text"].as_str().map(str::to_owned))
        .collect();
    let ask_note = chat_notes
        .last()
        .expect("requirements chat note appended to main chat");
    assert!(
        ask_note.contains("Which export format should we support?"),
        "question text must appear in main chat immediately: {ask_note}"
    );
    assert!(
        ask_note.contains("CSV") && ask_note.contains("PDF"),
        "question options must appear in main chat immediately: {ask_note}"
    );
    assert!(
        ask_note.contains("Choices:"),
        "wait choices must appear in main chat immediately: {ask_note}"
    );

    let qid = r["wait"]["questions"][0]["id"].as_str().unwrap().to_owned();

    // 2. Orchestrator calls `workflow.ask_person` while the question is ALREADY with the person:
    //    must succeed with `already_with_person: true` and name the open question (NOT error).
    let ask_res = wf
        .workflow_ask_person(&json!({"workflow_id": work}))
        .expect(
            "workflow.ask_person on already-with-person question must inform instead of erroring",
        );
    assert_eq!(ask_res["already_with_person"], true, "{ask_res}");
    assert!(
        ask_res["open_questions"]
            .to_string()
            .contains("Which export format should we support?"),
        "workflow.ask_person must name the open question: {ask_res}"
    );

    // 3. Without `person_message_id`, Orchestrator's `workflow.answer` MUST still be refused.
    //    (Note: because `requirements` uses its flow sub-thread `wf-...`, person replies in main
    //    chat `orc:proj` go straight to the Orchestrator turn, exactly as in the benchmark.)
    tamma_says(
        &h,
        "Answering without citing message.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "answer",
                "answers": [{"question_id": qid, "answer": "CSV"}]
            }),
        }],
    );
    tamma_says(&h, "Refused.", vec![]);
    let no_msg_out = person_says(&wf, "CSV please");
    assert_eq!(no_msg_out["tool_results"][0]["tool"], "workflow.answer");
    assert_ne!(
        no_msg_out["tool_results"][0]["status"], "completed",
        "workflow.answer without person_message_id must still be refused: {no_msg_out}"
    );
    let reply_msg_id = no_msg_out["message_id"].as_str().unwrap().to_owned();
    // Verify the Orchestrator prompt exposed `message_id` for the person's chat message.
    assert!(
        h.chat
            .calls()
            .iter()
            .any(|c| c.prompt.contains(&format!("message_id={reply_msg_id}"))),
        "Orchestrator prompt must surface the person's message_id"
    );
    assert!(
        events(&h, "REQUIREMENTS.RUN.ANSWERED").is_empty(),
        "no REQUIREMENTS.RUN.ANSWERED without verified person_message_id"
    );

    // Record a wrong-project person message and a non-person message to verify both are rejected.
    tamma_says(&h, "Ack.", vec![]);
    let other_proj_msg = wf
        .orc_project_chat_from(
            json!({"text": "CSV from other project", "project_id": "proj-other"}),
            "local:test",
            None,
            true,
        )
        .unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tamma_says(&h, "Ack.", vec![]);
    let non_person_msg = wf
        .orc_project_chat_from(
            json!({"text": "CSV from agent", "project_id": "proj"}),
            "agent:helper",
            None,
            false,
        )
        .unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. Test all invalid `person_message_id` cases (pre-question, forged, wrong-project,
    //    non-person, blank): all MUST fail closed.
    for (label, bad_id) in [
        ("pre-question", pre_msg_id.as_str()),
        ("forged", "msg-does-not-exist"),
        ("wrong-project", other_proj_msg.as_str()),
        ("non-person", non_person_msg.as_str()),
        ("blank", "   "),
    ] {
        tamma_says(
            &h,
            "Trying bad id.",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({
                    "workflow_id": work,
                    "choice": "answer",
                    "answers": [{"question_id": qid, "answer": "CSV"}],
                    "person_message_id": bad_id
                }),
            }],
        );
        tamma_says(&h, "Rejected.", vec![]);
        let out = person_says(&wf, &format!("Please use CSV ({label})"));
        assert_eq!(
            out["tool_results"][0]["tool"], "workflow.answer",
            "expected workflow.answer tool call for {label}: {out}"
        );
        assert_eq!(
            out["tool_results"][0]["status"], "failed",
            "workflow.answer with {label} person_message_id must be refused: {out}"
        );
    }

    // 4b. `choice: "proceed"` (skip questions with assumptions) stays card-only even with a
    //     valid post-question `person_message_id`, and pure-courtesy `"ok, thanks"` cannot
    //     fabricate an answer either.
    tamma_says(
        &h,
        "Trying proceed via chat.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "proceed",
                "person_message_id": reply_msg_id
            }),
        }],
    );
    tamma_says(&h, "Proceed stays on the card.", vec![]);
    let proceed_res = person_says(&wf, "ok, thanks");
    assert_eq!(
        proceed_res["tool_results"][0]["status"], "failed",
        "proceed must remain card-only even with valid person_message_id: {proceed_res}"
    );
    let courtesy_msg_id = proceed_res["message_id"].as_str().unwrap().to_owned();
    tamma_says(
        &h,
        "Trying courtesy message as answer.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "answer",
                "answers": [{"question_id": qid, "answer": "CSV"}],
                "person_message_id": courtesy_msg_id
            }),
        }],
    );
    tamma_says(&h, "Courtesy is not an answer.", vec![]);
    let courtesy_res = person_says(&wf, "Please confirm CSV");
    assert_eq!(
        courtesy_res["tool_results"][0]["status"], "failed",
        "pure courtesy message must not authorize an answer: {courtesy_res}"
    );

    // 5. Orchestrator passes the verified `reply_msg_id` (sent by the person in this project's
    //    chat AFTER the question opened): MUST succeed, record `answeredBy: "person"` + `messageId`,
    //    and advance the run to `approve` (v1, with assumptions so approval is person-only).
    model.push("write", write_with(&["CSV uses UTF-8 with header row"]));
    tamma_says(
        &h,
        "Recording the person's CSV answer.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "answer",
                // The person's own words: "CSV please" is not the whole option "CSV".
                "answers": [{"question_id": qid, "answer": "CSV please"}],
                "person_message_id": reply_msg_id
            }),
        }],
    );
    tamma_says(&h, "Recorded your answer.", vec![]);
    let ans_turn = person_says(&wf, "Yes, go ahead and do it now.");
    let ans_res = &ans_turn["tool_results"][0];
    assert_eq!(ans_res["status"], "completed", "{ans_turn}");
    assert_eq!(ans_res["result"]["answered_by"], "person", "{ans_res}");
    assert_eq!(ans_res["result"]["message_id"], reply_msg_id, "{ans_res}");
    assert_eq!(
        ans_res["result"]["person_words"], "CSV please",
        "receipt must keep the person's exact words next to the recorded answer: {ans_res}"
    );

    let answered_evs = events(&h, "REQUIREMENTS.RUN.ANSWERED");
    assert_eq!(answered_evs.len(), 1, "{answered_evs:?}");
    assert_eq!(answered_evs[0].payload["answeredBy"], "person");
    assert_eq!(answered_evs[0].payload["messageId"], reply_msg_id);

    // 6. Run is now at `approve` (v1) with assumptions (person-only).
    //    Person-only `approve` waits go straight to the person (never held for the Orchestrator)
    //    so the person is not asked once in chat and again on the card.
    let at_approve_v1 = get(&wf, &run);
    assert_eq!(at_approve_v1["stage"], "approve", "{at_approve_v1}");
    assert!(at_approve_v1["held_for"].is_null(), "{at_approve_v1}");
    assert_eq!(at_approve_v1["waiting_for_you"], true, "{at_approve_v1}");

    // Reusing `reply_msg_id` (both already consumed AND sent BEFORE v1 was shown) MUST fail!
    tamma_says(
        &h,
        "Trying early message for approve.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "approve",
                "person_message_id": reply_msg_id
            }),
        }],
    );
    tamma_says(&h, "Need fresh approval.", vec![]);
    let v1_chat = person_says(&wf, "Looks good, please add UTF-8 BOM support too");
    assert_eq!(
        v1_chat["tool_results"][0]["status"], "failed",
        "chat message sent before exact requirements version was shown must NOT approve it: {v1_chat}"
    );
    let v1_msg_id = v1_chat["message_id"].as_str().unwrap().to_owned();

    // 7. Request a change on v1 -> writes v2 with a DIFFERENT document hash.
    //    v2 (also with assumptions) goes straight to the person with its new hash.
    //    `v1_msg_id` (sent after v1, BEFORE v2 was shown!) MUST NOT be able to approve v2!
    model.push(
        "write",
        write_with(&["CSV uses UTF-8 with BOM and header row"]),
    );
    let _ = wf
        .requirements_respond(
            json!({
                "run_id": run,
                "wait_id": at_approve_v1["wait"]["wait_id"],
                "choice": "change",
                "change": "Include UTF-8 BOM in the CSV"
            }),
            "local:test",
        )
        .unwrap();
    let at_approve_v2 = get(&wf, &run);
    assert_eq!(at_approve_v2["stage"], "approve", "{at_approve_v2}");
    assert!(at_approve_v2["held_for"].is_null(), "{at_approve_v2}");
    assert_eq!(at_approve_v2["waiting_for_you"], true, "{at_approve_v2}");

    tamma_says(
        &h,
        "Trying v1 message to approve v2.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "approve",
                "person_message_id": v1_msg_id
            }),
        }],
    );
    tamma_says(&h, "Cannot approve v2 with v1 message.", vec![]);
    let v2_chat = person_says(&wf, "I approve");
    assert_eq!(
        v2_chat["tool_results"][0]["status"], "failed",
        "v1 chat message must NOT approve revised v2 document: {v2_chat}"
    );
    let v2_approve_msg_id = v2_chat["message_id"].as_str().unwrap().to_owned();

    // 7b. Unrelated, negative, cross-action, or ambiguous messages sent AFTER v2 was shown
    //     MUST NOT be accepted as an approval of v2.
    for (label, unrelated_text) in [
        ("ok-thanks", "ok, thanks"),
        ("question", "what else is left?"),
        ("negation", "don't approve yet"),
        ("never-approved", "I never approved this"),
        ("who-approved", "Who approved this"),
        ("other-proposal", "I approve the other proposal"),
        ("cross-action-file-issue", "file the issue"),
        (
            "approve-colon-file-issue",
            "Approve: file the issue instead",
        ),
        ("approve-other-plan", "Approve: the other plan"),
        ("approve-create-issue", "Approve: create the issue"),
        (
            "approve-merge-pull-request",
            "Approve: merge the pull request",
        ),
        ("approve-merge-pr-number", "Approve: merge PR #42."),
        ("approve-deployment", "Approve: deployment to production"),
        (
            "approve-publishing-release",
            "Approve: publishing the release",
        ),
        ("approve-rotating-secret", "Approve: rotating the secret"),
        ("approve-filing-issue", "Approve: filing the issue"),
        (
            "approve-with-reservations",
            "Approve with reservations, but wait",
        ),
        ("approve-not-these", "Approve: not these requirements"),
    ] {
        tamma_says(&h, "Ack.", vec![]);
        let unrelated_id = person_says(&wf, unrelated_text)["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        tamma_says(
            &h,
            "Trying unrelated message as approval.",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({
                    "workflow_id": work,
                    "choice": "approve",
                    "person_message_id": unrelated_id
                }),
            }],
        );
        tamma_says(&h, "Not an approval.", vec![]);
        let res = person_says(&wf, &format!("Note for {label}"));
        assert_eq!(
            res["tool_results"][0]["status"], "failed",
            "unrelated message ({label}: {unrelated_text:?}) must NOT approve requirements: {res}"
        );
    }

    // 8. Person sent `v2_approve_msg_id` strictly AFTER v2 was shown ->
    //    Orchestrator records it with `person_message_id` -> approval succeeds with answeredBy=person!
    tamma_says(
        &h,
        "Recording your approval of v2.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": work,
                "choice": "approve",
                "person_message_id": v2_approve_msg_id
            }),
        }],
    );
    tamma_says(&h, "Approved.", vec![]);
    let approved_turn = person_says(&wf, "Thanks");
    let approved_res = &approved_turn["tool_results"][0];
    assert_eq!(approved_res["status"], "completed", "{approved_turn}");
    assert_eq!(
        approved_res["result"]["answered_by"], "person",
        "{approved_res}"
    );
    assert_eq!(
        approved_res["result"]["message_id"], v2_approve_msg_id,
        "{approved_res}"
    );
    assert_eq!(
        approved_res["result"]["person_words"], "I approve",
        "approval receipt must keep the person's exact words: {approved_res}"
    );

    // Verify independent local audit record preserves exact unmodified words alongside decision.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let audit_raw: String = db
        .query_row(
            "SELECT response FROM receipts WHERE scope = 'inputs.kept.orc.used_person_reply' AND command_id = ?1",
            [&v2_approve_msg_id],
            |r| r.get(0),
        )
        .unwrap();
    let audit: Value = serde_json::from_str(&audit_raw).unwrap();
    assert_eq!(audit["choice"], "approve");
    assert_eq!(audit["message_id"], v2_approve_msg_id);
    assert_eq!(audit["person_words"], "I approve");

    let final_state = get(&wf, &run);
    assert_eq!(final_state["status"], "completed", "{final_state}");

    // 9. Creation-time ambiguity check: if TWO waits are open when the person writes "approve",
    //    closing the first wait MUST NOT let that ambiguous message approve the second wait!
    model.push("write", write_with(&["Assumed A"]));
    let w_a = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Run A",
                "brief": "Task A", "input": {"original_request": "Task A"},
                "requirements": {"origin": "chat", "request_id": "msg-a"}}),
            "orc:proj:orc-test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_a = run_of(&wf, &w_a)["run_id"].as_str().unwrap().to_owned();
    wf.workflow_ask_person(&json!({"workflow_id": w_a}))
        .unwrap();

    model.push("write", write_with(&["Assumed B"]));
    let w_b = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Run B",
                "brief": "Task B", "input": {"original_request": "Task B"},
                "requirements": {"origin": "chat", "request_id": "msg-b"}}),
            "orc:proj:orc-test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_b = run_of(&wf, &w_b)["run_id"].as_str().unwrap().to_owned();
    wf.workflow_ask_person(&json!({"workflow_id": w_b}))
        .unwrap();

    // Person says "approve" while BOTH Run A and Run B are open!
    tamma_says(&h, "Noted.", vec![]);
    let ambiguous_msg_id = person_says(&wf, "approve")["message_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Close Run A directly on its card so only Run B remains open now.
    respond(&wf, &run_a, "approve");
    assert_eq!(get(&wf, &run_a)["status"], "completed");

    // Trying to apply `ambiguous_msg_id` to Run B MUST STILL FAIL because both were open when
    // the person wrote "approve".
    tamma_says(
        &h,
        "Trying ambiguous approve on Run B.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": w_b,
                "choice": "approve",
                "person_message_id": ambiguous_msg_id
            }),
        }],
    );
    tamma_says(&h, "Refused.", vec![]);
    let ambig_res = person_says(&wf, "Please check Run B");
    assert_eq!(
        ambig_res["tool_results"][0]["tool"], "workflow.answer",
        "{ambig_res}"
    );
    assert_eq!(
        ambig_res["tool_results"][0]["status"], "failed",
        "ambiguous approve written while two waits were open must fail even after one closes: {ambig_res}"
    );
    assert_eq!(get(&wf, &run_b)["status"], "active");

    // 10. Queued-edit ambiguity preservation: open Run C beside Run B, capture `seen` while BOTH
    //     are visible, pause queue so an edit sits waiting, close Run C, save the queued edit
    //     with that earlier `seen` (whose intersection with live waits is only `[Run B]`), then
    //     deliver it -> MUST preserve original ambiguity and refuse to approve Run B!
    model.push("write", write_with(&["Assumed C"]));
    let w_c = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Run C",
                "brief": "Task C", "input": {"original_request": "Task C"},
                "requirements": {"origin": "chat", "request_id": "msg-c"}}),
            "orc:proj:orc-test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let run_c = run_of(&wf, &w_c)["run_id"].as_str().unwrap().to_owned();
    wf.workflow_ask_person(&json!({"workflow_id": w_c}))
        .unwrap();

    // Capture `seen` and enqueue a waiting draft while BOTH Run B and Run C are visible.
    let seen_both = seen_now(&wf);
    let q_id = queue_message(&wf, "draft");

    // Close Run C BEFORE saving the edit -> live waits now contain ONLY Run B!
    respond(&wf, &run_c, "approve");
    assert_eq!(get(&wf, &run_c)["status"], "completed");

    // Save the edit to "approve" using `seen_both` (captured while BOTH Run B and Run C were open).
    wf.orc_queue_edit(
        json!({"project_id": "proj", "queue_id": q_id, "text": "approve", "seen": seen_both}),
        true,
    )
    .unwrap();

    // Drain the queue so the edited message is recorded in `orc_messages`.
    tamma_says(&h, "Received queued approve.", vec![]);
    wf.orc_queue_drain("proj").unwrap();

    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let queued_approve_id: String = db
        .query_row(
            "SELECT message_id FROM orc_messages
             WHERE project_id = 'proj' AND channel = 'chat' AND direction = 'inbound'
               AND kind = 'user' AND json_extract(body, '$.text') = 'approve'
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(db);

    // Trying to approve Run B with that edited queued message MUST FAIL because both Run B and
    // Run C were visible when the person began editing.
    tamma_says(
        &h,
        "Trying edited queued approve on Run B.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({
                "workflow_id": w_b,
                "choice": "approve",
                "person_message_id": queued_approve_id
            }),
        }],
    );
    tamma_says(&h, "Refused.", vec![]);
    let queued_edit_res = person_says(&wf, "Please check Run B after queued edit");
    assert_eq!(
        queued_edit_res["tool_results"][0]["tool"], "workflow.answer",
        "{queued_edit_res}"
    );
    assert_eq!(
        queued_edit_res["tool_results"][0]["status"], "failed",
        "queued edit whose original seen snapshot had two waits must NOT approve Run B: {queued_edit_res}"
    );
    assert_eq!(get(&wf, &run_b)["status"], "active");
}

/// Reproduces v0.1.69 Astra/Opus Roombook turns 9–13:
/// 1. When `WRITE` produces requirements with two `## Open points`, the person-only `APPROVE` wait
///    goes straight to the person (never `held_for: "orchestrator"`).
/// 2. Only an exact approval phrase approves from chat (#1109 changed #1073 here): an approval
///    with answers or any clause after it is refused, and the open points are answered once, on
///    the open-points card, and never asked again.
/// 3. A bare approval word (`"I approve"`, `"موافق"`) approves but does NOT settle unanswered
///    open points, so the `open_points` card still asks them once. Agreeing phrases ("Yes,
///    approve these requirements", "Agreed", "Looks good to me") are not approvals any more
///    (#1109 review): they are refused like case 1.
#[test]
fn roombook_open_points_settled_on_approval_are_never_asked_again() {
    let roombook_doc = || {
        json!({
            "issueId": "local",
            "summary": "Move a room booking or recurring series.",
            "criteria": [
                {"id": "AC-1", "form": "checklist", "statement": "Moving a recurring meeting offers this one or this and following.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}
            ],
            "outOfScope": [],
            "assumptions": [],
            "openPoints": [
                "After an occurrence has already moved, should “this and following” use the original series order or the occurrences’ current scheduled order?",
                "For a move between room feeds, is preserving the event identity and publishing its revision sufficient for acceptance, or must a specific calendar client retain the user's reminders and notes, and if so, which client?"
            ]
        })
    };

    // Case 1 (strict approvals, a #1073 behaviour change): an approval with answers or any
    // clause after it ("Approve with both choices: …", "Approve: …") is not an approval as-is.
    // Passing it on is refused, the Orchestrator is told not to ask again, and the run waits.
    for (case, phrase) in [
        "Approve with both choices: use original series order, and preserving event identity and revision is sufficient.",
        "Approve: use the original series order for already moved occurrences.",
        "Approve: use original series order. Leave the calendar client undecided.",
        "Approve: leave the export format undecided for now.",
        "Yes, approve these requirements",
        "Agreed",
        "Looks good to me",
    ]
.into_iter()
.enumerate()
 {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 75);
        wf.set_waker(Arc::new(|_, _| {}));
        model.push("write", roombook_doc());
        let (work, run) = start(&wf, "Let users move a room booking or recurring series");
        let at_approve = get(&wf, &run);
        assert!(at_approve["held_for"].is_null(), "held_for should be null");
        assert_eq!(at_approve["waiting_for_you"], true);
        tamma_says(&h, "I will record your approval.", vec![]);
        let reply_id = person_says(&wf, phrase)["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        tamma_says(
            &h,
            "",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "approve", "person_message_id": reply_id}),
            }],
        );
        tamma_says(&h, "It waits for your click on the card.", vec![]);
        let res = person_says(&wf, "Thanks");
        assert_eq!(res["tool_results"][0]["status"], "failed", "case {case}");
        assert!(
            res["tool_results"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("not an exact approval"),
            "case {case}"
        );
        assert_eq!(get(&wf, &run)["status"], "active", "case {case}");
    }

    // The person approves on the card: the open points are asked once, on the open-points
    // card; answered there, they are settled and never asked again.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 75);
    wf.set_waker(Arc::new(|_, _| {}));
    model.push("write", roombook_doc());
    let (work, run) = start(&wf, "Let users move a room booking or recurring series");
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
    wf.drive(&work).unwrap();
    let task = open_points_task(&wf, &work);
    assert_eq!(
        task["subject"]["questions"].as_array().unwrap().len(),
        2,
        "subject.questions should have 2 entries"
    );
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": "roombook-open-points",
            "response": "accept",
            "answers": [
                {"questionId": "op-1", "answer": "Use the original series order."},
                {"questionId": "op-2", "answer": "Preserving the identity and revision is enough."},
            ],
        }),
        "local:test",
    )
    .unwrap();
    wf.drive(&work).unwrap();
    wf.drive(&work).unwrap();
    let opened = h
        .events_of("TASK.GATE.OPENED")
        .iter()
        .filter(|e| e["title"] == "Open points in the requirements")
        .count();
    assert_eq!(opened, 1, "settled open points are never asked again");

    // Case 2: A bare approval word ("I approve", "Approved", bare Arabic "موافق") MUST NOT
    // settle unanswered open points even when the Orchestrator tries to attach a `note`.
    for bare_phrase in ["I approve", "Approved", "موافق"] {
        let h2 = Harness::new();
        let model2 = Model::new();
        let wf2 = open(&h2, &model2, None, 3);
        set_dial(&wf2, 75);
        wf2.set_waker(Arc::new(|_, _| {}));
        model2.push("write", roombook_doc());
        let (work2, run2) = start(&wf2, "Let users move a room booking or recurring series");
        assert!(get(&wf2, &run2)["held_for"].is_null());

        tamma_says(&h2, "Recording approval.", vec![]);
        let bare_id = person_says(&wf2, bare_phrase)["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        tamma_says(
            &h2,
            "Approving.",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({
                    "workflow_id": work2,
                    "choice": "approve",
                    "note": "Orchestrator invented note for both choices",
                    "person_message_id": bare_id
                }),
            }],
        );
        tamma_says(&h2, "Approved.", vec![]);
        let bare_res = person_says(&wf2, "Ok");
        assert_eq!(
            bare_res["tool_results"][0]["status"], "completed",
            "phrase {bare_phrase:?}: {bare_res}"
        );
        let task = open_points_task(&wf2, &work2);
        assert_eq!(
            task["title"], "Open points in the requirements",
            "bare approval phrasing ({bare_phrase:?}) must not settle unanswered open points"
        );
        assert_eq!(
            task["subject"]["questions"].as_array().unwrap().len(),
            2,
            "both unanswered points must remain open for bare phrase {bare_phrase:?}: {task}"
        );
    }
}

/// desktop-requirements 2.0.0 names, on each step, the earlier stages it reads. A later step
/// gets the questions and the person's answers of the ask stage, and a stage with no result yet
/// is named as not available.
#[test]
fn a_requirements_step_reads_the_results_of_the_earlier_stages_it_names() {
    let h = Harness::new();
    let model = Model::new();
    let brain = FakeBrain::new();
    {
        let mut reads = brain.reads.lock().unwrap();
        // The reads of desktop-requirements 2.0.0.
        reads.insert("assess".into(), vec!["incorporate".into()]);
        reads.insert("ask".into(), vec!["assess".into(), "incorporate".into()]);
        reads.insert("incorporate".into(), vec!["ask".into(), "write".into()]);
        reads.insert(
            "write".into(),
            vec!["assess".into(), "ask".into(), "incorporate".into()],
        );
    }
    let wf = open(&h, &model, Some(&brain), 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
        ]}),
    );
    let (_work, run) = start(&wf, "Let people export invoices");
    let first_assess = model.last_prompt("assess");
    answer_all(&wf, &run, "Admins only, CSV");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");

    // The first assessment came before any incorporation.
    assert!(
        first_assess.contains(
            "Result of the earlier stage `incorporate`: NOT AVAILABLE (this stage has no saved result in this run)."
        ),
        "{first_assess}"
    );
    // The writer reads the ask stage's questions with the person's answers.
    let write = model.last_prompt("write");
    let ask_part = write
        .split("Result of the earlier stage `ask` (given as data):")
        .nth(1)
        .unwrap_or_else(|| panic!("no ask result: {write}"));
    let ask_part = ask_part
        .split("Result of the earlier stage")
        .next()
        .unwrap();
    assert!(
        ask_part.contains("Who can export invoices?") && ask_part.contains("Admins only, CSV"),
        "{ask_part}"
    );
    assert!(
        write.contains("Result of the earlier stage `incorporate` (given as data):")
            && write.contains("Admins export invoices as CSV."),
        "{write}"
    );
}

/// The last question the Orchestrator asked in the chat (`chat.ask`), as its message body.
fn last_chat_ask(h: &Harness) -> Value {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let body: String = db
        .query_row(
            "SELECT body FROM orc_messages
             WHERE channel = 'chat' AND kind = 'orc' AND json_extract(body, '$.asks') = 1
             ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&body).unwrap()
}

/// A held approval, its wake-up and the wait it holds: (work, run, wake message, wait id).
fn held_approval_wake(
    h: &Harness,
    model: &Arc<Model>,
    wf: &Workflows,
) -> (String, String, String, String) {
    set_dial(wf, 50);
    let (work, run) = held_approval(h, model, wf, &[]);
    let (wake, body) = ask_wakes(h).remove(0);
    let wait = body["ask"]["wait_id"].as_str().unwrap().to_owned();
    assert_eq!(get(wf, &run)["wait"]["wait_id"], wait.as_str());
    (work, run, wake, wait)
}

/// The Orchestrator's question in the wake-up turn; `wait` names the held wait it puts to the
/// person, or `None` for a question about something else.
fn orc_asks_in_wake(
    h: &Harness,
    wf: &Workflows,
    wake: &str,
    work: &str,
    wait: Option<&str>,
    text: &str,
) {
    let mut args = json!({"questions": [{"id": "q", "text": text,
        "options": ["Approve", "I want changes (I'll explain)"]}]});
    if let Some(wait) = wait {
        args["workflow_id"] = json!(work);
        args["wait_id"] = json!(wait);
    }
    tamma_says(
        h,
        "",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args,
        }],
    );
    wf.orc_wake("proj", wake).unwrap();
}

/// The person's reply, in a turn where the Orchestrator passes it on with `choice`.
fn person_reply_passed_on(
    h: &Harness,
    wf: &Workflows,
    work: &str,
    choice: &str,
    reply: &str,
) -> Value {
    tamma_says(
        h,
        "",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": choice, "note": reply,
                "person_message_id": tamma_workflows::ports::TURN_MESSAGE_ID}),
        }],
    );
    tamma_says(h, "Done.", vec![]);
    let out = person_says(wf, reply);
    out["tool_results"][0].clone()
}

/// Bench run s1 (orch-claude-opus-5) at 13:24:41: the Orchestrator asked about a held approval
/// with `chat.ask`, the person replied "Approve as described" (one of the options it offered),
/// and passing that reply on failed with "This question has not been shown to the person in
/// main chat yet". A `chat.ask` that names the held wait shows that wait to the person, with
/// how to approve and the version under it, so their exact approval after it answers it, and
/// the approval is asked once.
#[test]
fn a_held_approval_asked_in_chat_takes_the_persons_reply() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "Approve the requirements for the invoice export?",
    );
    assert_eq!(get(&wf, &run)["waiting_for_you"], false);
    // The person always sees what they approve: the engine adds how to approve and the link
    // to the requirements as they are now (the approval holds for that version only).
    let asked = last_chat_ask(&h);
    for text in [&asked["text"], &asked["questions"][0]["text"]] {
        let text = text.as_str().unwrap();
        assert!(
            text.starts_with("Approve the requirements for the invoice export?")
                && text.contains("reply with the single word \"approve\"")
                && text.contains(&format!("tamma://workflow/{work}")),
            "case=approval_shows_how"
        );
    }
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    assert_eq!(result["status"], "completed", "{}", brief(&result));
    assert_eq!(get(&wf, &run)["status"], "completed");
    let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED");
    assert_eq!(answered[0]["answeredBy"], "person");
}

/// #1109 review (Fable, HIGH 1): Tamma asks about the held approval in chat, the person
/// replies with a question of their own, the Orchestrator asks them something else (naming no
/// wait), and the person answers «موافق». That word answers the later question, so passing it
/// on as the approval is refused: the approval goes to its card.
#[test]
fn an_approval_answered_after_a_later_question_in_chat_is_never_taken_from_chat() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    // 1. The named question.
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "هل توافق على متطلبات تصدير الفواتير؟",
    );
    // 2. The person asks something back; 3. the Orchestrator asks about something else.
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args: json!({"question": "هل تريد التصدير بصيغة CSV أم PDF؟",
                "options": ["CSV", "PDF"]}),
        }],
    );
    person_says(&wf, "هل يشمل ذلك المرتجعات؟");
    // 4. The person answers «موافق»; 5. the Orchestrator passes it on as the approval.
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "موافق");
    refused_because(&result, "asked another question in chat after this one");
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active");
    // Never approved from chat: the turn asked nothing more, so the approval is on its card.
    assert_eq!(r["waiting_for_you"], true);
    assert!(h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty());
}

/// #1109 review (Fable, HIGH 2): the person asks something back, Tamma answers in plain words
/// that end with a question of its own (no `chat.ask`), and the person writes «موافق». That word
/// may answer Tamma's plain question: Tamma wrote in another turn (the one for the person's
/// question) after the approval question, so passing it on is refused, and the person's own
/// message in between would refuse it too.
#[test]
fn an_approval_is_taken_only_from_the_persons_first_reply_to_it() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "هل توافق على متطلبات تصدير الفواتير؟",
    );
    tamma_says(
        &h,
        "نعم، المرتجعات خارج النطاق. هل أضيف ملاحظة بذلك؟",
        vec![],
    );
    person_says(&wf, "هل يشمل ذلك المرتجعات؟");
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "موافق");
    refused_because(
        &result,
        "Tamma wrote something else in chat after this question",
    );
    // The plain-text turn asked nothing in chat, so the card was given then. Showing it again
    // keeps the first showing: «موافق» is still not the first reply after it.
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active");
    assert_eq!(r["waiting_for_you"], true);
    assert!(h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty());
}

/// #1109 review (Fable, MEDIUM 3, the s1 repeat): on a wake-up that holds the approval, a
/// `chat.ask` naming no wait would ask the same thing again without its card. It is refused and
/// posts nothing.
#[test]
fn a_question_naming_no_wait_on_a_wake_up_that_holds_one_is_refused() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (_, run, wake, _) = held_approval_wake(&h, &model, &wf);
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args: json!({"question": "Do you approve the requirements?",
                "options": ["Approve", "I want changes"]}),
        }],
    );
    tamma_says(&h, "", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    refused_because(&out["tool_results"][0], "name the wait");
    assert!(
        !h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .any(|e| e["asks"] == true),
        "no question was posted"
    );
    // The turn asked nothing in chat, so the approval goes to the person on its card.
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active");
    assert_eq!(r["waiting_for_you"], true, "the card is given");
}

/// #1109 review (Fable, MEDIUM 3): under a held approval the suggested answers offer the exact
/// word, never an option that only starts with it ("Approve as described" is no approval when
/// typed back), in the language of the question.
#[test]
fn an_approval_asked_in_chat_offers_the_exact_word_as_its_answer() {
    let approval =
        |text: &str, options: Value| json!([{"id": "q", "text": text, "options": options}]);
    for (questions, expected) in [
        (
            approval(
                "Approve the requirements for the invoice export?",
                json!([
                    "Approve as described",
                    "Approve",
                    "Yes, approve as described",
                    "Looks good",
                    "I want changes (I'll explain)"
                ]),
            ),
            json!([["approve", "I want changes (I'll explain)"]]),
        ),
        (
            approval(
                "هل توافق على متطلبات تصدير الفواتير؟",
                json!(["موافق على كل شيء", "نعم، موافق", "أريد تغييرات"]),
            ),
            json!([["موافق", "أريد تغييرات"]]),
        ),
        // The word, and the dropping of agreeing suggestions, are for the approval question
        // (the last) only: another question keeps its own options.
        (
            json!([
                {"id": "a", "text": "Which format should the export use?", "options": ["CSV", "Looks good"]},
                {"id": "b", "text": "Approve the requirements?", "options": ["Approve as described", "I want changes"]}
            ]),
            json!([["CSV", "Looks good"], ["approve", "I want changes"]]),
        ),
        // Fable L4: the approval's own question, also when it is not the last.
        (
            json!([
                {"id": "b", "text": "Approve the requirements?", "options": ["Approve as described", "I want changes"]},
                {"id": "a", "text": "Which format should the export use?", "options": ["CSV", "PDF"]}
            ]),
            json!([["approve", "I want changes"], ["CSV", "PDF"]]),
        ),
    ] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let (work, _, wake, wait) = held_approval_wake(&h, &model, &wf);
        tamma_says(
            &h,
            "",
            vec![ToolCall {
                tool: "chat.ask".into(),
                args: json!({"workflow_id": work, "wait_id": wait, "questions": questions}),
            }],
        );
        wf.orc_wake("proj", &wake).unwrap();
        let asked = last_chat_ask(&h);
        let options: Vec<Value> = asked["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| q["options"].clone())
            .collect();
        assert_eq!(Value::Array(options), expected);
        // The approval line goes under the approval's question only.
        let lined: Vec<bool> = asked["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| {
                let text = q["text"].as_str().unwrap_or_default();
                text.contains("the single word") || text.contains("«موافق»")
            })
            .collect();
        let approvals: Vec<bool> = expected
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o[0] == "approve" || o[0] == "موافق")
            .collect();
        assert_eq!(
            lined, approvals,
            "the approval line is under the approval only"
        );
    }
}

/// A tool result as an assert prints it: its tool, status and stable refusal code only, never
/// its reason text or the person's words it carries (`person_words`).
fn brief(result: &Value) -> Value {
    json!({"tool": result["tool"], "status": result["status"], "code": result["code"]})
}

/// Each refusal says why, so the Orchestrator can tell the person what really happened.
fn refused_because(result: &Value, why: &str) {
    assert_eq!(result["status"], "failed", "the tool call is refused");
    assert!(
        result["reason"].as_str().unwrap_or_default().contains(why),
        "expected a refusal naming {why:?}"
    );
}

/// #1109 review (shepherd): the approval line follows the person's language. Under a question
/// written in Arabic it names the single word «موافق», with the same link, and «موافق» then
/// approves.
#[test]
fn an_approval_asked_in_arabic_tells_the_person_to_reply_with_the_arabic_word() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "هل توافق على متطلبات تصدير الفواتير؟",
    );
    let text = last_chat_ask(&h)["text"].as_str().unwrap().to_owned();
    assert!(
        text.contains("«موافق»")
            && text.contains(&format!("tamma://workflow/{work}"))
            && !text.contains("\"approve\""),
        "case=arabic_approval_word"
    );
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "موافق");
    assert_eq!(result["status"], "completed", "{}", brief(&result));
    assert_eq!(get(&wf, &run)["status"], "completed");
}

/// Only a question that names the wait shows it, and only for its document: a reply to a
/// question about something else, a reply written before the question, or a reply after the
/// document changed never approves. (A reply after a later question is
/// [`an_approval_answered_after_a_later_question_in_chat_is_never_taken_from_chat`].)
#[test]
fn a_chat_reply_approves_only_the_wait_and_document_it_was_asked_about() {
    // A question about something else, asked in a turn on the person's message (on the
    // wake-up itself a question naming no wait is refused, and the turn then gives the person
    // the card, which is a real showing): "approve" answers it, never the held approval, which
    // was never shown.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, _, _) = held_approval_wake(&h, &model, &wf);
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args: json!({"question": "Shall I also check the logs?", "options": ["Yes", "No"]}),
        }],
    );
    let asked = person_says(&wf, "Is anything else failing?");
    assert_eq!(asked["tool_results"][0]["status"], "completed");
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    refused_because(&result, "not been shown");
    let r = get(&wf, &run);
    assert_eq!(r["status"], "active");
    assert_eq!(r["waiting_for_you"], false, "still held, never shown");

    // A reply written before the question.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    tamma_says(&h, "I am reading the requirements.", vec![]);
    let early = person_says(&wf, "approve")["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "Approve the requirements?",
    );
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve", "person_message_id": early}),
        }],
    );
    tamma_says(&h, "Done.", vec![]);
    let out = person_says(&wf, "Did that go through?");
    refused_because(&out["tool_results"][0], "sent before");
    assert_eq!(get(&wf, &run)["status"], "active");

    // The document changed after the question: the reply approves the version it was asked
    // about, not this one.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "Approve the requirements?",
    );
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE requirements_data SET document = document || '\n- Also export PDF.\n' WHERE run_id = ?1",
        [&run],
    )
    .unwrap();
    drop(db);
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    refused_because(&result, "current version");
    assert_eq!(get(&wf, &run)["status"], "active");

    // A chat.ask naming a wait no run holds posts nothing.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, _, wake, _) = held_approval_wake(&h, &model, &wf);
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "chat.ask".into(),
            args: json!({"question": "Approve?", "workflow_id": work, "wait_id": "wait-nope"}),
        }],
    );
    tamma_says(&h, "I could not ask that.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    refused_because(&out["tool_results"][0], "No run holds");

    // A chat.ask naming only one of the two posts nothing either.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, _, wake, wait) = held_approval_wake(&h, &model, &wf);
    tamma_says(
        &h,
        "",
        vec![
            ToolCall {
                tool: "chat.ask".into(),
                args: json!({"question": "Approve?", "workflow_id": work}),
            },
            ToolCall {
                tool: "chat.ask".into(),
                args: json!({"question": "Approve?", "wait_id": wait}),
            },
        ],
    );
    tamma_says(&h, "I could not ask that.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    for result in out["tool_results"].as_array().unwrap() {
        refused_because(result, "Name both workflow_id and wait_id");
    }
    assert!(
        !h.events_of("ORC.MESSAGE.APPENDED")
            .iter()
            .any(|e| e["asks"] == true),
        "nothing was asked"
    );
}

/// #1109 review (Fable M3): an approval already asked in chat is not asked there again before
/// the person replies: a second named `chat.ask` for the same wait and version posts nothing,
/// and the person's exact approval after the one question still approves.
#[test]
fn an_approval_asked_in_chat_is_not_asked_again_before_the_person_replies() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    let named = |question: &str| ToolCall {
        tool: "chat.ask".into(),
        args: json!({"questions": [{"id": "q", "text": question,
            "options": ["Approve", "I want changes (I'll explain)"]}],
            "workflow_id": work, "wait_id": wait}),
    };
    tamma_says(
        &h,
        "",
        vec![
            named("Approve the requirements?"),
            named("Once more: approve the requirements?"),
        ],
    );
    tamma_says(&h, "It is with you.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(
        out["tool_results"][0]["status"],
        "completed",
        "{}",
        brief(&out["tool_results"][0])
    );
    refused_because(&out["tool_results"][1], "already with the person in chat");
    let asked = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e["asks"] == true)
        .count();
    assert_eq!(asked, 1, "asked once");

    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    assert_eq!(result["status"], "completed", "{}", brief(&result));
    assert_eq!(get(&wf, &run)["status"], "completed");
}

/// Fable M1: Tamma wrote in chat in another turn after the approval question (a wake-up's
/// "Open a PR?"), so the person's «موافق» may answer that: passing it on approves nothing.
#[test]
fn an_approval_after_tamma_wrote_in_another_turn_is_not_taken_from_chat() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "Approve the requirements?",
    );
    // Another wake-up turn's plain words, after the question.
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body,
             causation_id, state, created_at)
         VALUES ('other-wake-reply', 'chat', 'outbound', 'proj', 'orc',
             '{\"text\": \"The fix is ready. Open a PR?\"}', 'other-wake', 'handled',
             '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    drop(db);
    let result = person_reply_passed_on(&h, &wf, &work, "approve", "موافق");
    refused_because(&result, "Tamma wrote something else");
    assert_eq!(get(&wf, &run)["status"], "active");
}

/// Fable M4: a turn that asks the wait in chat waits for the person's reply; the same turn
/// cannot also give them the card.
#[test]
fn a_turn_that_asks_in_chat_does_not_also_give_the_card() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    tamma_says(
        &h,
        "",
        vec![
            ToolCall {
                tool: "chat.ask".into(),
                args: json!({"questions": [{"id": "q", "text": "Approve the requirements?",
                    "options": ["Approve", "I want changes (I'll explain)"]}],
                    "workflow_id": work, "wait_id": wait}),
            },
            ToolCall {
                tool: "workflow.ask_person".into(),
                args: json!({"workflow_id": work}),
            },
        ],
    );
    tamma_says(&h, "It is with you.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(
        out["tool_results"][0]["status"],
        "completed",
        "{}",
        brief(&out["tool_results"][0])
    );
    refused_because(&out["tool_results"][1], "in chat in this turn");
    assert_eq!(
        get(&wf, &run)["held_for"],
        "orchestrator",
        "no card was given"
    );

    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    assert_eq!(result["status"], "completed", "{}", brief(&result));
    assert_eq!(get(&wf, &run)["status"], "completed");
}

/// Fable (7783f63): giving the approval its card keeps its first showing in chat. After the
/// person wrote something else and the card was given, their "approve" passed on is not
/// their first reply. Clearing the showing on release (`settled` in `release_held`) would take
/// the card's showing as the first and approve.
#[test]
fn giving_the_card_keeps_the_first_showing_of_an_approval_asked_in_chat() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "Approve the requirements?",
    );
    // The person asks back; the turn asks nothing, so the approval goes to its card.
    tamma_says(&h, "It covers the CSV export for admins.", vec![]);
    person_says(&wf, "What does it cover?");
    let at = get(&wf, &run);
    assert!(at["held_for"].is_null(), "the card was given");
    assert_eq!(at["waiting_for_you"], true);

    let result = person_reply_passed_on(&h, &wf, &work, "approve", "approve");
    assert_eq!(result["status"], "failed", "{}", brief(&result));
    assert_eq!(get(&wf, &run)["status"], "active");
}

/// #1109 review: after the person replied to an approval asked in chat and the reply did not
/// approve, the same approval is not asked again in chat: the card is the next step.
#[test]
fn an_approval_the_person_replied_to_in_chat_is_never_asked_there_again() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
    orc_asks_in_wake(
        &h,
        &wf,
        &wake,
        &work,
        Some(&wait),
        "Approve the requirements?",
    );
    tamma_says(
        &h,
        "",
        vec![
            ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "approve", "note": "looks good",
                    "person_message_id": tamma_workflows::ports::TURN_MESSAGE_ID}),
            },
            ToolCall {
                tool: "chat.ask".into(),
                args: json!({"question": "Just to be sure: approve the requirements?",
                    "workflow_id": work, "wait_id": wait}),
            },
        ],
    );
    tamma_says(&h, "The card is there for you.", vec![]);
    let out = person_says(&wf, "looks good");
    refused_because(&out["tool_results"][0], "not an exact approval");
    refused_because(&out["tool_results"][1], "already replied");
    let asked: Vec<Value> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter(|e| e["asks"] == true)
        .collect();
    assert_eq!(asked.len(), 1, "asked once");
    assert_eq!(get(&wf, &run)["status"], "active");
}

/// A natural reply is never an approval by itself (only the exact phrase is). The Orchestrator
/// is told what to do instead, in the same turn: a "yes" gets the approval card (once per
/// approval, however often it is asked for), a "yes, but" is a change, a "no" approves nothing.
#[test]
fn a_natural_reply_to_a_chat_approval_gets_a_card_or_a_change_never_an_approval() {
    for (case, (reply, is_change)) in [
        ("yes, looks good, go ahead", false),
        ("yes, go ahead", false),
        ("looks good", false),
        ("agreed", false),
        ("تمام، كمّل", false),
        ("no, not yet", false),
        ("لا، مش الآن", false),
        ("yes but rename the file", true),
        ("تمام بس غيّر الاسم", true),
    ]
    .into_iter()
    .enumerate()
    {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let (work, run, wake, wait) = held_approval_wake(&h, &model, &wf);
        orc_asks_in_wake(
            &h,
            &wf,
            &wake,
            &work,
            Some(&wait),
            "Approve the requirements?",
        );
        let pass_on = |choice: &str| ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": choice, "note": reply,
                "person_message_id": tamma_workflows::ports::TURN_MESSAGE_ID}),
        };
        // The turn for the reply tries to pass it on as an approval, then does what it is told.
        tamma_says(&h, "", vec![pass_on("approve")]);
        if is_change {
            tamma_says(&h, "", vec![pass_on("change")]);
        }
        tamma_says(&h, "Noted.", vec![]);
        let out = person_says(&wf, reply);
        let refused = &out["tool_results"][0];
        assert_eq!(
            refused["status"],
            "failed",
            "case {case}: {}",
            brief(refused)
        );
        assert!(
            refused["reason"]
                .as_str()
                .unwrap()
                .contains("Do not ask the questions again"),
            "case {case}: {}",
            brief(refused)
        );
        if is_change {
            assert_eq!(
                out["tool_results"][1]["status"],
                "completed",
                "case {case}: {}",
                brief(&out["tool_results"][1])
            );
            let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED");
            assert_eq!(answered[0]["choice"], "change");
            assert_eq!(answered[0]["answeredBy"], "person");
            continue;
        }
        assert_eq!(get(&wf, &run)["status"], "active", "case {case}");
        assert!(
            h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty(),
            "case {case}"
        );
        // The card shows once for this approval, however often it is asked for.
        let cards = |h: &Harness| {
            h.events_of("REQUIREMENTS.RUN.WAITING")
                .iter()
                .filter(|e| e["askedBy"] == "orchestrator")
                .count()
        };
        let shown = cards(&h);
        assert!(shown <= 1, "case {case}");
        let _ = wf.workflow_ask_person(&json!({"workflow_id": work}));
        let again = wf
            .workflow_ask_person(&json!({"workflow_id": work}))
            .unwrap();
        assert_eq!(again["already_with_person"], true);
        assert_eq!(cards(&h), 1, "case {case}: one card for this approval");
        assert_eq!(get(&wf, &run)["waiting_for_you"], true);
    }
}

/// The person's answer that hands a question to Tamma, word for word from bench run s1.
const LEFT_TO_TAMMA: &str =
    "No preference; the ticket doesn't specify that. Use your judgment and keep to the original request.";

/// Who answers the roombook round, and how.
#[derive(Clone, Copy, PartialEq, Debug)]
enum RoundBy {
    /// The person, on the card, one answer per question.
    Card,
    /// The Orchestrator, on its own, one answer per question.
    Orchestrator,
    /// The person, on the card, with one note for the whole round.
    WholeRound,
    /// The person in chat; the Orchestrator passes the reply on with its reading of it.
    Relayed,
    /// The person on the card, the round then stored without who gave it (as kept before
    /// rounds said so).
    Unrecorded,
}

/// The s1 roombook run up to the open-points card: the person answers the round (`answer` for
/// each question id, or `None` to skip it), the writer gives r1q5 and r1q2, word for word, as open
/// points, and the person approves on the card. Returns the open-points card, `Null` when none
/// opened.
fn roombook_open_points_after_card_approval(
    answer: impl Fn(&str) -> Option<&'static str>,
) -> Value {
    roombook_open_points(RoundBy::Card, answer)
}

/// The r1q5 and r1q2 questions of the roombook round, word for word.
const ROOMBOOK_R1Q5: &str =
    "What should happen to a moved meeting when the series is moved or edited later?";
const ROOMBOOK_R1Q2: &str = "Which bookings that cross midnight should London allow?";

/// [`roombook_open_points_after_card_approval`], with the round answered `by`.
fn roombook_open_points(by: RoundBy, answer: impl Fn(&str) -> Option<&'static str>) -> Value {
    let h = Harness::new();
    let model = Model::new();
    let wf = Arc::new(open(&h, &model, None, 3));
    set_dial(&wf, 75);
    wf.set_waker(Arc::new(|_, _| {}));
    if by == RoundBy::Orchestrator {
        // The questions are held for the Orchestrator; the approval is the person's.
        set_dial(&wf, 100);
        allow_resolve_ambiguity(&wf);
        let weak = Arc::downgrade(&wf);
        model
            .on_write
            .set(move || set_dial(&weak.upgrade().unwrap(), 75));
    }
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "When someone moves one meeting in a series, which meetings should move?", "options": ["Only this one", "Let the user pick"]},
            {"text": ROOMBOOK_R1Q2, "options": ["Only ones ending at midnight", "Any that cross into the next day"]},
            {"text": "If a move crosses a clock change, how should the meeting's length be measured?", "options": ["Same real elapsed time"]},
            {"text": "How should the room feed show a moved meeting?", "options": ["Same UID, higher SEQUENCE"]},
            {"text": ROOMBOOK_R1Q5, "options": ["It keeps its moved time", "It follows the series again"]},
        ]}),
    );
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    let (moved, london) = (ROOMBOOK_R1Q5, ROOMBOOK_R1Q2);
    // Rated as in the 0.1.70 run.
    model.push("assess", assessed(&[(moved, "medium"), (london, "low")]));
    model.push(
        "write",
        json!({
            "issueId": "local",
            "summary": "Move a room booking or a recurring series.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "A booking or a series can be moved.", "asks": asks}],
            "outOfScope": [],
            "assumptions": [],
            "openPoints": [moved, london]
        }),
    );
    // Sent back when a point's question has the person's own answer (`linked_open_points`):
    // the writer states those decisions under assumptions, naming the question, and keeps the
    // rest open. Unused when nothing is sent back.
    {
        let theirs = |id: &str| by == RoundBy::Card && answer(id).is_some();
        let mut decided = Vec::new();
        let mut still_open = Vec::new();
        for (point, id, chose) in [
            (moved, "r1q5", "It keeps its moved time"),
            (
                london,
                "r1q2",
                "Any booking that crosses midnight is allowed",
            ),
        ] {
            if theirs(id) {
                decided.push(
                    json!({"about": point, "chose": chose, "keeps_existing": false,
                    "changes": "Bookings that cross midnight are no longer refused",
                    "why": "The person left it to Tamma", "ask_id": id}),
                );
            } else {
                still_open.push(json!(point));
            }
        }
        model.push(
            "write",
            json!({
                "issueId": "local",
                "summary": "Move a room booking or a recurring series.",
                "criteria": [{"id": "AC-1", "form": "checklist", "statement": "A booking or a series can be moved.", "asks": asks}],
                "outOfScope": [],
                "assumptions": decided,
                "openPoints": still_open
            }),
        );
    }
    let (work, run) = start(
        &wf,
        "Let people move a booking instead of cancelling and re-booking, recurring meetings included. Fix the London room, our 24-hour night desk: bookings that cross midnight are refused.",
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask");
    let answers: Vec<Value> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|q| {
            let id = q["id"].as_str().unwrap();
            answer(id).map(|a| json!({"question_id": id, "answer": a}))
        })
        .collect();
    // The Orchestrator's own choices are its assumptions, one per question it settles.
    let assumptions: Vec<Value> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|q| {
            let id = q["id"].as_str().unwrap();
            answer(id).map(|a| {
                json!({"about": q["text"], "chose": a, "keeps_existing": true,
                    "why": "The request leaves it open", "ask_id": id})
            })
        })
        .collect();
    let workflow_answer = |args: Value| {
        tamma_says(
            &h,
            "",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args,
            }],
        );
        tamma_says(&h, "Passed on.", vec![]);
    };
    match by {
        RoundBy::Card | RoundBy::Unrecorded => {
            wf.requirements_respond(
                json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": answers}),
                "local:test",
            )
            .unwrap();
        }
        RoundBy::WholeRound => {
            wf.requirements_respond(
                json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "note": LEFT_TO_TAMMA}),
                "local:test",
            )
            .unwrap();
        }
        RoundBy::Orchestrator => {
            assert_eq!(r["held_for"], "orchestrator");
            let (wake, _) = ask_wakes(&h).remove(0);
            workflow_answer(
                json!({"workflow_id": work, "choice": "answer", "assumptions": assumptions}),
            );
            let out = wf.orc_wake("proj", &wake).unwrap();
            assert_eq!(
                out["tool_results"][0]["status"],
                "completed",
                "{}",
                brief(&out["tool_results"][0])
            );
            let answered = h.events_of("REQUIREMENTS.RUN.ANSWERED");
            assert_eq!(answered[0]["answeredBy"], "orchestrator");
        }
        RoundBy::Relayed => {
            assert_eq!(r["waiting_for_you"], true);
            // One message is one answer: the person's reply goes on whole, as their note for
            // the round.
            workflow_answer(
                json!({"workflow_id": work, "choice": "answer", "note": LEFT_TO_TAMMA,
                "person_message_id": tamma_workflows::ports::TURN_MESSAGE_ID}),
            );
            let out = person_says(&wf, LEFT_TO_TAMMA);
            assert_eq!(
                out["tool_results"][0]["status"],
                "completed",
                "{}",
                brief(&out["tool_results"][0])
            );
            // The person's own words go on with the round.
            assert!(model.last_prompt("incorporate").contains(LEFT_TO_TAMMA));
        }
    }
    if by == RoundBy::Unrecorded {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let rounds: String = db
            .query_row(
                "SELECT answers FROM requirements_data WHERE run_id = ?1",
                [&run],
                |r| r.get(0),
            )
            .unwrap();
        let mut rounds: Value = serde_json::from_str(&rounds).unwrap();
        for round in rounds.as_array_mut().unwrap() {
            round.as_object_mut().unwrap().remove("by");
        }
        db.execute(
            "UPDATE requirements_data SET answers = ?2 WHERE run_id = ?1",
            rusqlite::params![run, rounds.to_string()],
        )
        .unwrap();
    }
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve");
    // The person sees both points: open, or as Tamma's decision.
    let doc = r["document"].as_str().unwrap();
    assert!(
        doc.contains(moved) && doc.contains(london),
        "the document keeps both points"
    );
    assert!(!doc.contains("r1q2"), "the document names no question id");
    // The person approves on the card.
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
    wf.drive(&work).unwrap();
    open_points_task(&wf, &work)
}

/// Bench run s1 (orch-claude-opus-5): the person answered round questions r1q5 and r1q2 with
/// "No preference … Use your judgment", the draft turned both into open points, the person
/// approved the requirements, and an "Open points in the requirements" card asked both again
/// (13:25:08). Here the open points are the questions' own words. The person's own answer to the
/// question is not the decision: the write goes back for Tamma's
/// concrete decision, stated as its assumption with the answer it rests on, which the person
/// approves on the card; approving never opens a second card.
#[test]
fn open_points_that_are_answered_or_delegated_questions_are_never_asked_again() {
    let card = roombook_open_points_after_card_approval(|id| {
        Some(match id {
            "r1q2" | "r1q5" => LEFT_TO_TAMMA,
            _ => "Let the user pick; same elapsed time; same UID with a higher SEQUENCE.",
        })
    });
    assert_eq!(card, Value::Null, "answered questions are not asked again");
}

/// A question the person skipped leaves its point open, and the card asks it (once).
#[test]
fn an_open_point_whose_question_the_person_skipped_is_still_asked() {
    let card = roombook_open_points_after_card_approval(|id| match id {
        "r1q2" => None,
        "r1q5" => Some(LEFT_TO_TAMMA),
        _ => Some("Let the user pick; same elapsed time; same UID with a higher SEQUENCE."),
    });
    let questions = card["subject"]["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 1);
    assert!(
        questions[0]["question"]
            .as_str()
            .unwrap()
            .starts_with(ROOMBOOK_R1Q2),
        "the card asks the London point"
    );
}

/// #1109 review (Fable, MEDIUM 4): an open point written as a question's own text is
/// settled only by the person's own answer to that question on the card.
/// The Orchestrator's answers, a note for the whole round, its reading of a chat reply, or a
/// round that does not say who gave it (`by_person`), settle nothing: the card asks both points.
#[test]
fn an_open_point_that_repeats_a_question_is_settled_only_by_the_persons_own_answer() {
    let left = |_: &str| Some(LEFT_TO_TAMMA);
    assert_eq!(roombook_open_points(RoundBy::Card, left), Value::Null);
    for by in [
        RoundBy::Orchestrator,
        RoundBy::WholeRound,
        RoundBy::Relayed,
        RoundBy::Unrecorded,
    ] {
        let card = roombook_open_points(by, left);
        let questions: Vec<&str> = card["subject"]["questions"]
            .as_array()
            .expect("an open-points card")
            .iter()
            .map(|q| q["question"].as_str().unwrap())
            .collect();
        assert_eq!(questions.len(), 2);
        assert!(
            questions.iter().any(|q| q.starts_with(ROOMBOOK_R1Q5))
                && questions.iter().any(|q| q.starts_with(ROOMBOOK_R1Q2)),
            "case={by:?}, count {}",
            questions.len()
        );
    }
}

/// Bench run s1 (orch-claude-opus-5, 0.1.70, 15:43–15:45): the person answered round 1 on the
/// card (r1q3, r1q4 and r1q5 with "No preference …"), the writer reworded r1q4, r1q5 and r1q3
/// as open points 1–3, and the open-points card asked them again. The questions, answers, points
/// and the assessment's ratings are the run's, word for word. A reworded point is a new one
/// (#1232): all four are asked, also when the writer decides three of them from the answers.
fn moved_meeting_open_points(writer_decides: bool) -> Vec<String> {
    const LEFT: &str =
        "No preference; the ticket doesn't specify that. Use your judgment and keep to the original request.";
    const SERIES: &str = "For a recurring meeting, ask: \"this one\" or \"this and following\". \"This and following\" shifts every later meeting by the same amount, the same number of days and the same new local start time, and they all stay in the one series. If any new time is taken or outside opening hours, refuse the whole move, say which dates, and leave everything as it was.";
    let length = "When a move crosses a clock change or a time zone, should \"keeps its length\" mean the same elapsed (UTC) time or the same local wall-clock length?";
    let moved = "When a \"this and following\" move covers a meeting that was already moved on its own, should that meeting shift from its current time, shift from its original time, or be skipped?";
    let london = "For the London end-of-day fix, should only an end of exactly 00:00 be allowed, with other bookings that cross into the next day still refused?";
    let room = "For a \"this and following\" move to another room, do the later meetings also move to the new room at the same new local start time?";
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 75);
    wf.set_waker(Arc::new(|_, _| {}));
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "When someone moves a meeting that is part of a series, what should move?", "options": ["Only that one meeting", "The whole series", "Let the person choose", "That meeting and all later ones"]},
            {"text": "If some meetings in a series can't move because the new slot is taken, what should happen?", "options": ["Move none of them and explain why", "Move the free ones and list the ones that clash"]},
            {"text": "For the London 23:30–00:00 bug, what end times should be allowed?", "options": ["End at exactly 00:00 only", "Allow bookings that run past midnight"]},
            {"text": "When a move crosses a clock change, or a room in another time zone, how is \"keeps its length\" measured?", "options": ["Real elapsed minutes", "Same clock times in the new room"]},
            {"text": "If a meeting has already been moved and someone later moves the whole series, what happens to that meeting?", "options": ["It keeps its own new time", "It follows the series move"]},
        ]}),
    );
    model.push(
        "assess",
        assessed(&[
            (length, "medium"),
            (moved, "medium"),
            (london, "low"),
            (room, "medium"),
        ]),
    );
    // A second round would ask the medium points; here that step asks nothing.
    model.push("ask", json!({"phase": "questions", "questions": []}));
    let mut assumptions = json!([
        "A move keeps the booking's identity (its id and feed UID) and increases SEQUENCE."
    ]);
    if writer_decides {
        for (point, id, chose) in [
            (length, "r1q4", "Same elapsed (UTC) time"),
            (moved, "r1q5", "It shifts from its current time"),
            (london, "r1q3", "Only an end of exactly 00:00 is allowed"),
        ] {
            assumptions.as_array_mut().unwrap().push(
                json!({"about": point, "chose": chose, "keeps_existing": true,
                "why": "The person left it to Tamma", "ask_id": id}),
            );
        }
    }
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    model.push(
        "write",
        json!({
            "issueId": "local",
            "summary": "Move a booking to another time, day or room, recurring meetings included.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "A booking or a series can be moved.", "asks": asks}],
            "outOfScope": [],
            "assumptions": assumptions,
            "openPoints": [length, moved, london, room]
        }),
    );
    let (work, run) = start(
        &wf,
        "Move a booking instead of cancelling and re-booking, recurring meetings included. A moved meeting keeps its length. Fix the London room, our 24-hour night desk.",
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask");
    let answers: Vec<Value> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            let id = q["id"].as_str().unwrap();
            let answer = if matches!(id, "r1q1" | "r1q2") {
                SERIES
            } else {
                LEFT
            };
            json!({"question_id": id, "answer": answer})
        })
        .collect();
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": answers}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve");
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
    wf.drive(&work).unwrap();
    let card = open_points_task(&wf, &work);
    card["subject"]["questions"]
        .as_array()
        .expect("an open-points card")
        .iter()
        .map(|q| q["question"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn reworded_open_points_are_asked_again() {
    for writer_decides in [false, true] {
        let asked = moved_meeting_open_points(writer_decides);
        assert_eq!(asked.len(), 4, "writer_decides={writer_decides}: {asked:?}");
    }
}

/// #1109 review (Fable, M2; shepherd ruling): a chat reply the Orchestrator passes on settles
/// no open point. In a round that asked one question, the person's whole message ("also make
/// it blue") is their reply to it (#1113), but still no answer to that question when it is
/// listed as an open point: the open-points card asks it.
#[test]
fn a_chat_reply_passed_on_in_a_one_question_round_settles_no_open_point() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 75);
    wf.set_waker(Arc::new(|_, _| {}));
    model.push("assess", vague());
    let colour = "Which colour should the export button be?";
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": colour, "options": ["Blue", "Grey"]},
        ]}),
    );
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    model.push(
        "write",
        json!({
            "issueId": "local",
            "summary": "Add an export button.",
            "criteria": [{"id": "AC-1", "form": "checklist", "statement": "An export button exports invoices.", "asks": asks}],
            "outOfScope": [],
            "assumptions": [],
            "openPoints": [colour]
        }),
    );
    let (work, run) = start(&wf, "Add an export button for invoices.");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask");
    assert_eq!(r["waiting_for_you"], true);
    tamma_says(
        &h,
        "",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer",
                "note": "also make it blue",
                "person_message_id": tamma_workflows::ports::TURN_MESSAGE_ID}),
        }],
    );
    tamma_says(&h, "Passed on.", vec![]);
    let out = person_says(&wf, "also make it blue");
    assert_eq!(
        out["tool_results"][0]["status"], "completed",
        "code {}",
        out["tool_results"][0]["code"]
    );
    let round = &get(&wf, &run)["answers"][0];
    assert_eq!(round["by"], "person");
    assert_eq!(round["passed_on"], true);
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve");
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
    wf.drive(&work).unwrap();
    let card = open_points_task(&wf, &work);
    let questions = card["subject"]["questions"]
        .as_array()
        .expect("an open-points card");
    assert_eq!(questions.len(), 1);
    assert!(
        questions[0]["question"]
            .as_str()
            .unwrap()
            .starts_with(colour),
        "the card asks that point"
    );
}

/// The open-points card asks only what the person's answers leave open (#1232). The writer decides
/// both points from an answered question. The first is that question, word for word: settled. The
/// second is asked, and its decision not stated, whatever its rating, unless it too is the
/// question. With both settled there is no card, and the approval shows the decisions with their
/// answers.
#[test]
fn the_open_points_card_asks_only_what_the_answers_leave_open() {
    let length = "How is a meeting's length kept across a clock change?";
    let taken = "What happens when a new slot is taken?";
    let past = "Are meetings that already took place moved too?";
    let form = "Reuse the existing booking form pattern";
    for (second, severity, settled) in [
        (past, "medium", false),
        (past, "low", false),
        (form, "low", false),
        (taken, "medium", true),
        (taken, "low", true),
    ] {
        let case = format!("{second} {severity}");
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 75);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [
                {"text": length},
                {"text": taken},
            ]}),
        );
        model.push(
            "assess",
            assessed(&[(length, severity), (second, severity)]),
        );
        // A medium point would be asked in a second round; here that step asks nothing.
        model.push("ask", json!({"phase": "questions", "questions": []}));
        let decision = |about: &str, id: &str, chose: &str| {
            json!({"about": about, "chose": chose, "keeps_existing": true,
                "why": "The answer covers it", "ask_id": id})
        };
        let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
        model.push(
            "write",
            json!({
                "issueId": "local",
                "summary": "Move a series.",
                "criteria": [{"id": "AC-1", "form": "checklist", "statement": "A series can be moved.", "asks": asks}],
                "outOfScope": [],
                "assumptions": [
                    decision(length, "r1q1", "Elapsed minutes stay the same"),
                    decision(second, "r1q2", "Past meetings stay where they are"),
                ],
                "openPoints": [length, second]
            }),
        );
        let (work, run) = start(&wf, "Let people move a series.");
        let r = get(&wf, &run);
        wf.requirements_respond(
            json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer", "answers": [
                {"question_id": "r1q1", "answer": LEFT_TO_TAMMA},
                {"question_id": "r1q2", "answer": "Refuse the whole move."},
            ]}),
            "local:test",
        )
        .unwrap();
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "approve", "{case}");
        let doc = r["document"].as_str().unwrap();
        assert!(doc.contains("Elapsed minutes stay the same"), "{doc}");
        assert!(doc.contains(LEFT_TO_TAMMA), "{doc}");
        assert_eq!(
            doc.contains("Past meetings stay where they are"),
            settled,
            "{case}: {doc}"
        );
        respond(&wf, &run, "approve");
        wf.drive(&work).unwrap();
        let card = open_points_task(&wf, &work);
        let questions: Vec<&str> = card["subject"]["questions"]
            .as_array()
            .map(|qs| qs.iter().filter_map(|q| q["question"].as_str()).collect())
            .unwrap_or_default();
        assert_eq!(questions.len(), usize::from(!settled), "{case}: {card}");
        assert!(questions.iter().all(|q| q.starts_with(second)), "{case}");
    }
}

// ---------------------------------------------------------------------------------------
// Tamma's choices are its assumptions, never the person's answers (benchmark run s1, 0.1.71:
// the Orchestrator's `change` note became "your answer" ASK-27 and AC-8 cited it).

/// The Orchestrator's `change` note, word for word from that run.
const ORC_MIDNIGHT_CHANGE: &str = "(2) In London, any booking that crosses midnight is allowed as long as it stays within opening hours, and an end at exactly 00:00 counts as minute 1440 of the start day.";

/// The asked items of work run `work`, as kept.
fn asked_ledger(h: &Harness, work: &str) -> Value {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let raw: String = db
        .query_row(
            "SELECT response FROM receipts WHERE scope = 'inputs.kept.requirements.asked' AND command_id = ?1",
            [work],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn approvals_by_orchestrator(h: &Harness) -> usize {
    h.events_of("REQUIREMENTS.RUN.ANSWERED")
        .iter()
        .filter(|e| e["choice"] == "approve" && e["answeredBy"] == "orchestrator")
        .count()
}

/// A held clean draft; the Orchestrator answers with a `change` of its own, at a dial that
/// would approve by itself. The change is Tamma's assumption that changes existing behaviour:
/// never "your answer", never "the person asked", and the approval goes to the person.
#[test]
fn an_orchestrator_change_is_tammas_assumption_and_its_approval_goes_to_the_person() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    let (work, run) = held_approval(&h, &model, &wf, &[]);
    set_dial(&wf, 100);
    let (wake, body) = ask_wakes(&h).pop().unwrap();
    assert_eq!(body["ask"]["stage"], "approve", "{body}");
    tamma_says(
        &h,
        "Changing.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "change", "note": ORC_MIDNIGHT_CHANGE}),
        }],
    );
    tamma_says(&h, "Changed.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");

    // The next writer is told it is Tamma's change, not the person's.
    let incorporate = model.last_prompt("incorporate");
    assert!(incorporate.contains(ORC_MIDNIGHT_CHANGE), "{incorporate}");
    let write = model.last_prompt("write");
    for prompt in [&incorporate, &write] {
        assert!(
            !prompt.contains("The person asked for this change"),
            "{prompt}"
        );
        assert!(
            !prompt.contains(&format!("(your answer {run}:change1)")),
            "{prompt}"
        );
    }
    assert!(
        write.contains(&format!("(Tamma's assumption {run}:change1)")),
        "{write}"
    );

    // The asked items list it as an assumption, which no check requires.
    let ledger = asked_ledger(&h, &work);
    let item = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| {
            i["quote"]
                .as_str()
                .unwrap_or_default()
                .contains("crosses midnight")
        })
        .cloned()
        .unwrap_or_else(|| panic!("the change is listed: {ledger}"));
    assert_eq!(item["kind"], "assumption", "{item}");
    assert_eq!(item["source"], format!("{run}:change1"), "{item}");

    // The approval is the person's, with the change among Tamma's assumptions.
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["held_for"].is_null(), "{r}");
    let assumed = r["assumptions"].as_array().unwrap();
    assert_eq!(assumed.len(), 1, "{r}");
    assert_eq!(assumed[0]["from"], "change");
    assert_eq!(assumed[0]["by"], "orchestrator");
    assert_eq!(assumed[0]["keeps_existing"], false);
    assert_eq!(assumed[0]["chose"], ORC_MIDNIGHT_CHANGE);
    assert_eq!(approvals_by_orchestrator(&h), 0);

    // The Orchestrator cannot approve it either.
    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve"}),
        }],
    );
    tamma_says(&h, "Only you can approve these.", vec![]);
    let out = person_says(&wf, "How is it going?");
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        out["tool_results"][0]["reason"],
        "These requirements state assumptions or leave open points, so only the person can approve them.",
        "{out}"
    );
    assert_eq!(approvals_by_orchestrator(&h), 0);
    assert_eq!(get(&wf, &run)["stage"], "approve");
}

/// The Orchestrator names an assumption that changes existing behaviour beside an approval:
/// the approval is refused, nothing it named is kept, and the run still waits.
#[test]
fn an_orchestrator_approval_naming_a_change_to_existing_behaviour_is_refused() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    let (work, run) = held_approval(&h, &model, &wf, &[]);
    set_dial(&wf, 100);
    let (wake, _) = ask_wakes(&h).pop().unwrap();
    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve", "assumptions": [
                {"about": "Midnight bookings in London", "chose": "Allow them", "keeps_existing": false,
                 "why": "The person had no preference"}]}),
        }],
    );
    tamma_says(&h, "Done.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        out["tool_results"][0]["reason"],
        "An approval takes no assumptions: name them with an answer or a change, so the person sees them before approving.",
        "{out}"
    );
    assert_eq!(approvals_by_orchestrator(&h), 0);
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["status"], "active", "{r}");
}

/// Ask-stage questions held for the Orchestrator: its own `answers` are refused (they are not
/// the person's words); its choices go in `assumptions` and its note is Tamma's, and the
/// stages read them as Tamma's assumptions, never as "the person's reply".
#[test]
fn the_orchestrators_answers_in_a_round_are_tammas_assumptions() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["held_for"], "orchestrator", "{r}");
    let (wake, body) = ask_wakes(&h).pop().unwrap();
    let qid = body["ask"]["questions"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // `answers` the person did not give are refused; its choice as an assumption, and a
    // note of its own, are taken as Tamma's.
    tamma_says(
        &h,
        "Answering.",
        vec![
            ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "answer",
                    "answers": [{"question_id": qid, "answer": "Admins only"}]}),
            },
            ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "answer",
                    "note": "No preference was given; keep the current export page.",
                    "assumptions": [{"about": "Who can export?", "chose": "Admins only",
                        "keeps_existing": true, "why": "Only admins see invoices today", "ask_id": qid}]}),
            },
        ],
    );
    tamma_says(&h, "Answered.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(out["tool_results"][0]["reason"], NOT_THEIRS, "{out}");
    assert_eq!(out["tool_results"][1]["status"], "completed", "{out}");
    let incorporate = model.last_prompt("incorporate");
    assert!(!incorporate.contains("The person's reply"), "{incorporate}");
    assert!(
        !incorporate.contains("Answer: Admins only"),
        "{incorporate}"
    );
    assert!(
        incorporate.contains(&format!(
            "{} Admins only",
            tamma_workflows::requirements::stages::TAMMA_ANSWER
        )),
        "{incorporate}"
    );
    assert!(
        incorporate.contains("Tamma assumed, for round")
            && incorporate.contains("keep the current export page"),
        "{incorporate}"
    );
    let r = get(&wf, &run);
    let rounds = r["answers"].as_array().unwrap();
    assert!(
        rounds.iter().all(|round| round["by"] == "orchestrator"),
        "{r}"
    );
    let ledger = asked_ledger(&h, &work);
    for i in ledger["items"].as_array().unwrap() {
        if i["source"].as_str().unwrap_or_default().starts_with(&run) {
            assert_eq!(i["kind"], "assumption", "{i}");
        }
    }
    // Its note did not say whether it keeps existing behaviour: naming another assumption
    // beside it does not hand the approval over, so the person approves.
    assert!(
        r["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["from"] == "note" && a["keeps_existing"].is_null()),
        "{r}"
    );
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["held_for"].is_null(), "{r}");
}

/// The person's own answer on the card is still theirs.
#[test]
fn the_persons_answer_is_still_their_answer() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["stage"], "ask");
    answer_all(&wf, &run, "Admins only.");
    let incorporate = model.last_prompt("incorporate");
    assert!(
        incorporate.contains("Answer: Admins only."),
        "{incorporate}"
    );
    assert!(!incorporate.contains("Tamma assumed"), "{incorporate}");
    let write = model.last_prompt("write");
    assert!(write.contains(&format!("(your answer {run}:")), "{write}");
    let ledger = asked_ledger(&h, &work);
    let answer = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["quote"] == "Admins only.")
        .cloned()
        .unwrap_or_else(|| panic!("{ledger}"));
    assert_eq!(answer["kind"], "answer", "{answer}");
    assert!(get(&wf, &run)["assumptions"].as_array().unwrap().is_empty());
}

/// The person picks an Arabic option in chat; the Orchestrator passes it on with their
/// message id. First it forwards a different Arabic answer, which is refused; then the option
/// they picked, which is stored as the person's answer.
#[test]
fn an_arabic_option_the_person_picked_in_chat_is_their_answer() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 75);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "من يمكنه تصدير الفواتير؟", "options": ["المسؤولون", "الجميع"]}]}),
    );
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "تصدير الفواتير",
                "brief": "اسمح بتصدير الفواتير",
                "input": {"original_request": "اسمح بتصدير الفواتير"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "orc:proj:orc-test",
        )
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    let qid = r["wait"]["questions"][0]["id"].as_str().unwrap().to_owned();

    // The person clicks the option "الجميع": its text is their message.
    tamma_says(&h, "شكرًا.", vec![]);
    let picked = person_says(&wf, "الجميع");
    let msg = picked["message_id"].as_str().unwrap().to_owned();

    // Forwarding another option as theirs is refused; forwarding the one they picked is theirs.
    let forward = |answer: &str| ToolCall {
        tool: "workflow.answer".into(),
        args: json!({"workflow_id": work, "choice": "answer",
            "answers": [{"question_id": qid, "answer": answer}], "person_message_id": msg}),
    };
    tamma_says(
        &h,
        "Passing it on.",
        vec![forward("المسؤولون"), forward("الجميع")],
    );
    tamma_says(&h, "تم.", vec![]);
    let out = person_says(&wf, "تابع من فضلك");
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(results[0]["status"], "failed", "{out}");
    assert_eq!(results[0]["reason"], NOT_THEIRS, "{out}");
    assert_eq!(results[1]["status"], "completed", "{out}");
    assert_eq!(results[1]["result"]["answered_by"], "person", "{out}");

    // One answer, the person's. (The clean document it leads to is then approved at this
    // dial, a separate `approve` event.)
    let answered: Vec<_> = h
        .events_of("REQUIREMENTS.RUN.ANSWERED")
        .into_iter()
        .filter(|e| e["choice"] == "answer")
        .collect();
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["answeredBy"], "person");
    assert_eq!(answered[0]["answers"], 1);
    let incorporate = model.last_prompt("incorporate");
    assert!(incorporate.contains("Answer: الجميع"), "{incorporate}");
    assert!(!incorporate.contains("Tamma assumed"), "{incorporate}");
    let ledger = asked_ledger(&h, &work);
    let item = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["quote"] == "الجميع")
        .cloned()
        .unwrap_or_else(|| panic!("{ledger}"));
    assert_eq!(item["kind"], "answer", "{item}");
    assert!(get(&wf, &run)["assumptions"].as_array().unwrap().is_empty());
}

/// The Orchestrator's own Arabic choice for a held question is its assumption, never the
/// person's answer.
#[test]
fn the_orchestrators_arabic_choice_stays_its_assumption() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let woken: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |_project: String, message: String| {
        sink.lock().unwrap().push(message);
    }));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "من يمكنه تصدير الفواتير؟", "options": ["المسؤولون", "الجميع"]}]}),
    );
    let (work, run) = start(&wf, "اسمح بتصدير الفواتير");
    assert_eq!(get(&wf, &run)["held_for"], "orchestrator");
    let (wake, body) = ask_wakes(&h).pop().unwrap();
    let qid = body["ask"]["questions"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    tamma_says(
        &h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "assumptions": [
                {"about": "من يمكنه تصدير الفواتير؟", "chose": "المسؤولون فقط", "keeps_existing": true,
                 "why": "لا يرى الفواتير اليوم إلا المسؤولون", "ask_id": qid}]}),
        }],
    );
    tamma_says(&h, "Answered.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");

    let incorporate = model.last_prompt("incorporate");
    assert!(
        incorporate.contains(&format!(
            "{} المسؤولون فقط",
            tamma_workflows::requirements::stages::TAMMA_ANSWER
        )),
        "{incorporate}"
    );
    assert!(
        !incorporate.contains("Answer: المسؤولون فقط"),
        "{incorporate}"
    );
    let r = get(&wf, &run);
    let assumed = r["assumptions"].as_array().unwrap();
    assert!(
        assumed.iter().any(|a| a["chose"] == "المسؤولون فقط"
            && a["by"] == "orchestrator"
            && a["keeps_existing"] == true),
        "{r}"
    );
    let ledger = asked_ledger(&h, &work);
    let item = ledger["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| {
            i["quote"]
                .as_str()
                .unwrap_or_default()
                .contains("المسؤولون فقط")
        })
        .cloned()
        .unwrap_or_else(|| panic!("{ledger}"));
    assert_eq!(item["kind"], "assumption", "{item}");
}

/// A clean draft for the invoice export, with the writer's `assumptions`.
fn export_draft(assumptions: Value) -> Value {
    json!({"issueId": "local", "criteria": [
        {"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]}],
        "summary": "Invoice export.", "outOfScope": [], "assumptions": assumptions})
}

/// Benchmark run s1's shape: the approval is with the person, who says they have no
/// preference; the Orchestrator passes that message on with a `change` of its own words. The
/// person's message is theirs; the change is Tamma's assumption, which may change existing
/// behaviour, so the rewritten draft waits for the person even at a dial that would approve a
/// clean one. The work run and the requirements run.
fn forwarded_change(
    h: &Harness,
    model: &Arc<Model>,
    wf: &Workflows,
    person: &str,
    orc: &str,
) -> (String, String) {
    set_dial(wf, 75);
    wf.set_waker(Arc::new(|_, _| {}));
    model.push(
        "write",
        export_draft(json!(["Totals round half up to the cent."])),
    );
    let (work, run) = start(
        wf,
        "Add a CSV export button to the invoices page for admins",
    );
    let r = get(wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert!(r["held_for"].is_null(), "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");

    tamma_says(h, "Any preference on bookings that cross midnight?", vec![]);
    let msg = person_says(wf, person)["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The rewrite states no assumption of its own: only Tamma's change can keep it waiting.
    model.push("write", export_draft(json!([])));
    tamma_says(
        h,
        "Passing it on.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "change", "note": orc,
                "person_message_id": msg}),
        }],
    );
    tamma_says(h, "Done.", vec![]);
    let out = person_says(wf, "Thanks");
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");

    let incorporate = model.last_prompt("incorporate");
    assert!(
        incorporate.contains(tamma_workflows::requirements::stages::TAMMA_CHANGE)
            && incorporate.contains(orc),
        "{incorporate}"
    );
    assert!(
        !incorporate.contains("The person asked for this change"),
        "{incorporate}"
    );

    // The person's words are their answer; the Orchestrator's change is Tamma's assumption.
    let ledger = asked_ledger(h, &work);
    let items = ledger["items"].as_array().unwrap();
    // Each is listed sentence by sentence, under its own source.
    let kinds = |source: String| -> Vec<Value> {
        items
            .iter()
            .filter(|i| i["source"] == source.as_str())
            .map(|i| i["kind"].clone())
            .collect()
    };
    let theirs = kinds(format!("{run}:change1"));
    assert!(
        !theirs.is_empty() && theirs.iter().all(|k| k == "answer"),
        "the person's words are their answer: {ledger}"
    );
    let tammas = kinds(format!("{run}:change2"));
    assert!(
        !tammas.is_empty() && tammas.iter().all(|k| k == "assumption"),
        "the change is Tamma's assumption: {ledger}"
    );

    let r = get(wf, &run);
    assert_eq!(r["status"], "active", "{r}");
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    let assumed = r["assumptions"].as_array().unwrap();
    assert!(
        assumed.iter().any(|a| a["from"] == "change"
            && a["chose"] == orc
            && a["by"] == "orchestrator"
            && a["keeps_existing"] == false),
        "{r}"
    );
    (work, run)
}

#[test]
fn a_forwarded_no_preference_keeps_the_orchestrators_change_its_assumption() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (_, run) = forwarded_change(
        &h,
        &model,
        &wf,
        "No preference; the ticket doesn't specify that. Use your judgment and keep to the original request.",
        ORC_MIDNIGHT_CHANGE,
    );

    // Scenario A: the person's own change at approval does not approve Tamma's change, which
    // may change existing behaviour: it stays, and the rewrite still waits for them.
    model.push("write", export_draft(json!([])));
    let wait = get(&wf, &run)["wait"]["wait_id"].clone();
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": wait, "choice": "change",
            "change": "Also show the export button on the dashboard."}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    assert!(
        r["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["from"] == "change" && a["chose"] == ORC_MIDNIGHT_CHANGE),
        "{r}"
    );
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    // Their approval settles it.
    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
}

#[test]
fn a_forwarded_arabic_no_preference_keeps_the_orchestrators_change_its_assumption() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    forwarded_change(
        &h,
        &model,
        &wf,
        "لا تفضيل لدي؛ التذكرة لا تحدد ذلك. استخدم حكمك والتزم بالطلب الأصلي.",
        "(٢) في لندن، يُسمح بأي حجز يتجاوز منتصف الليل ما دام ضمن ساعات العمل.",
    );
}

/// An excerpt of the person's message can say the opposite of what they meant: a change passed
/// on that is not their whole message is Tamma's assumption, beside their own words.
#[test]
fn an_excerpted_change_is_tammas_not_the_persons() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    forwarded_change(
        &h,
        &model,
        &wf,
        "Do not allow bookings that cross midnight",
        "allow bookings that cross midnight",
    );
}

/// The refusal of answers passed on that are not the person's own words.
const NOT_THEIRS: &str = "`answers` carry only the person's own words, passed on with person_message_id. Give your own choices in `assumptions` ({about, chose, keeps_existing, why}, with ask_id set to the question id): Tamma shows them as its assumptions, never as the person's answers.";

/// An Orchestrator-started run at dial 75 whose round `questions` are with the person in chat.
/// The work run, the requirements run and the round's question ids.
fn asked_in_chat(
    model: &Arc<Model>,
    wf: &Workflows,
    questions: Value,
) -> (String, String, Vec<String>) {
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(wf, 75);
    model.push("assess", vague());
    model.push("ask", json!({"phase": "questions", "questions": questions}));
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice export",
                "brief": "Let people export invoices",
                "input": {"original_request": "Let people export invoices"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "orc:proj:orc-test",
        )
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert!(r["held_for"].is_null(), "{r}");
    let ids = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["id"].as_str().unwrap().to_owned())
        .collect();
    (work, run, ids)
}

/// The person writes `said`; the Orchestrator passes on each of `calls` with that message's
/// id. The tool results.
fn passed_on(
    h: &Harness,
    wf: &Workflows,
    said: &str,
    calls: impl Fn(&str) -> Vec<ToolCall>,
) -> Vec<Value> {
    tamma_says(h, "Thanks.", vec![]);
    let msg = person_says(wf, said)["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tamma_says(h, "Passing it on.", calls(&msg));
    tamma_says(h, "Done.", vec![]);
    person_says(wf, "Thanks")["tool_results"]
        .as_array()
        .unwrap()
        .clone()
}

fn forward_answers(work: &str, msg: &str, answers: Value) -> ToolCall {
    ToolCall {
        tool: "workflow.answer".into(),
        args: json!({"workflow_id": work, "choice": "answer", "answers": answers,
            "person_message_id": msg}),
    }
}

/// "not CSV" contains "CSV": an answer passed on is the person's only as the whole option they
/// picked or their whole message. A wrong answer is worse than one more click: an excerpt is
/// refused, for an option and for free text alike, and the person's own spelling is kept.
#[test]
fn an_excerpted_answer_is_not_the_persons() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, ids) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "Which export format?", "options": ["CSV export", "PDF export"]}]),
    );
    let results = passed_on(&h, &wf, "not CSV", |msg| {
        ["CSV export", "CSV", "not CSV export"]
            .iter()
            .map(|a| forward_answers(&work, msg, json!([{"question_id": ids[0], "answer": a}])))
            .collect()
    });
    assert_eq!(results.len(), 3, "{results:?}");
    for r in &results {
        assert_eq!(r["status"], "failed", "{results:?}");
        assert_eq!(r["reason"], NOT_THEIRS, "{results:?}");
    }
    assert!(h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty());
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");

    // Free text: an excerpt is refused; the whole message is theirs, as they wrote it.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, ids) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "Who can export invoices?", "options": []}]),
    );
    let said = "Admins only, not accountants.";
    let results = passed_on(&h, &wf, said, |msg| {
        ["accountants", "admins only not accountants"]
            .iter()
            .map(|a| forward_answers(&work, msg, json!([{"question_id": ids[0], "answer": a}])))
            .collect()
    });
    assert_eq!(results[0]["status"], "failed", "{results:?}");
    assert_eq!(results[0]["reason"], NOT_THEIRS, "{results:?}");
    assert_eq!(results[1]["status"], "completed", "{results:?}");
    let r = get(&wf, &run);
    let round = &r["answers"][0];
    assert_eq!(round["by"], "person", "{r}");
    assert_eq!(round["answers"][0]["answer"], said, "{r}");
    let incorporate = model.last_prompt("incorporate");
    assert!(
        incorporate.contains(&format!("Answer: {said}")),
        "{incorporate}"
    );
}

/// The person answers one of two questions ("2" picks the second option of the first); the
/// Orchestrator passes on that one. Their message is kept, but it settles only the question
/// answered: the other is still asked.
#[test]
fn a_message_passed_on_with_one_answer_settles_only_that_question() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, ids) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
               {"text": "Which date range can be exported?", "options": ["This month", "Any"]}]),
    );
    // The date range is still open after the answers: another round asks it, in new words
    // (a question already asked is never asked again in the same words). Settled by the
    // message "2", no round would follow.
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Everyone can export invoices.",
               "remainingAmbiguities": ["Which date range can be exported?"]}),
    );
    model.push(
        "assess",
        assessed(&[("The export period is not given.", "medium")]),
    );
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [{"text": "For which period may invoices be exported?", "options": ["This month", "Any"]}]}),
    );
    let results = passed_on(&h, &wf, "2", |msg| {
        vec![forward_answers(
            &work,
            msg,
            json!([{"question_id": ids[0], "answer": "Everyone"}]),
        )]
    });
    assert_eq!(results[0]["status"], "completed", "{results:?}");
    let r = get(&wf, &run);
    let round = &r["answers"][0];
    assert_eq!(round["answers"][0]["answer"], "Everyone", "{r}");
    assert_eq!(round["note"], "2", "{r}");
    assert_eq!(round["informs_only"], true, "{r}");
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["round"], 2, "{r}");
    assert_eq!(
        r["wait"]["questions"][0]["text"], "For which period may invoices be exported?",
        "{r}"
    );
}

/// Assumptions go in before an approval, never beside it; and one naming a question that is
/// not open is refused.
#[test]
fn the_orchestrators_assumptions_must_name_an_open_question_and_never_ride_an_approval() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let (wake, _) = ask_wakes(&h).pop().unwrap();
    tamma_says(
        &h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "assumptions": [
                {"about": "Who can export?", "chose": "Admins only", "keeps_existing": true,
                 "why": "Only admins see invoices today", "ask_id": "r9q9"}]}),
        }],
    );
    tamma_says(&h, "Answered.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        out["tool_results"][0]["reason"],
        "An assumption names an ask_id that is not one of the open questions.",
        "{out}"
    );
    assert_eq!(get(&wf, &run)["stage"], "ask");

    // A held clean approval: even an assumption that keeps existing behaviour is refused
    // beside the approval.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 50);
    let (work, run) = held_approval(&h, &model, &wf, &[]);
    set_dial(&wf, 100);
    let (wake, _) = ask_wakes(&h).pop().unwrap();
    tamma_says(
        &h,
        "Approving.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "approve", "assumptions": [
                {"about": "Who can export?", "chose": "Admins only", "keeps_existing": true,
                 "why": "Only admins see invoices today"}]}),
        }],
    );
    tamma_says(&h, "Done.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        out["tool_results"][0]["reason"],
        "An approval takes no assumptions: name them with an answer or a change, so the person sees them before approving.",
        "{out}"
    );
    assert_eq!(approvals_by_orchestrator(&h), 0);
    assert_eq!(get(&wf, &run)["stage"], "approve");
}

/// At a dial that keeps resolving ambiguity for the person, the Orchestrator cannot answer the
/// round's other questions itself beside the one answer the person gave.
#[test]
fn the_orchestrator_cannot_answer_the_rest_of_a_round_the_person_is_given() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 75);
    model.push("assess", vague());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
            {"text": "Which format?", "options": ["CSV", "PDF"]},
            {"text": "Which date range?", "options": ["This month", "Any"]}]}),
    );
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "title": "Invoice export",
                "brief": "Let people export invoices",
                "input": {"original_request": "Let people export invoices"},
                "requirements": {"origin": "chat", "request_id": "msg-1"}}),
            "orc:proj:orc-test",
        )
        .unwrap();
    let work = started["workflow_id"].as_str().unwrap().to_owned();
    let run = run_of(&wf, &work)["run_id"].as_str().unwrap().to_owned();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert!(r["held_for"].is_null(), "{r}");
    let ids: Vec<String> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 3, "{r}");

    tamma_says(&h, "Thanks.", vec![]);
    let msg = person_says(&wf, "Admins")["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = |id: &str, chose: &str| {
        json!({"about": "Export", "chose": chose, "keeps_existing": true,
            "why": "The ticket does not say", "ask_id": id})
    };
    tamma_says(
        &h,
        "Passing it on.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer",
                "answers": [{"question_id": ids[0], "answer": "Admins"}],
                "assumptions": [mine(&ids[1], "CSV"), mine(&ids[2], "Any")],
                "person_message_id": msg}),
        }],
    );
    tamma_says(&h, "Done.", vec![]);
    let out = person_says(&wf, "Thanks");
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        out["tool_results"][0]["reason"],
        "Only the person can decide this: their settings keep it for them. Give them the question with workflow.ask_person.",
        "{out}"
    );
    assert!(h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty());
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(r["answers"].as_array().unwrap().is_empty(), "{r}");
}

/// The Orchestrator answered a question of its round; the writer still lists it as an open
/// point. Tamma's choice settles nothing for the person: after they approve, the point is
/// still asked before planning.
#[test]
fn a_question_tamma_answered_stays_an_open_point_the_person_settles() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    assert_eq!(get(&wf, &run)["held_for"], "orchestrator");
    let (wake, body) = ask_wakes(&h).pop().unwrap();
    let question = body["ask"]["questions"][0].clone();
    let text = question["text"].as_str().unwrap().to_owned();
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "Invoices can be exported as CSV.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
        ], "summary": "Invoice export.", "outOfScope": [], "assumptions": [],
        "openPoints": [text]}),
    );
    tamma_says(
        &h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer",
                "note": "Admins only, as today.",
                "assumptions": [{"about": text, "chose": "Admins only", "keeps_existing": true,
                    "why": "Only admins see invoices today", "ask_id": question["id"]}]}),
        }],
    );
    tamma_says(&h, "Answered.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");

    respond(&wf, &run, "approve");
    assert_eq!(get(&wf, &run)["status"], "completed");
    wf.drive(&work).unwrap();
    assert_eq!(work_status(&wf, &work), "waiting");
    let task = open_points_task(&wf, &work);
    let asked: Vec<&str> = task["subject"]["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("the point is still the person's: {task}"))
        .iter()
        .filter_map(|q| q["question"].as_str())
        .collect();
    assert!(asked.iter().any(|q| q.contains(&text)), "{asked:?}");
}

/// Scenario B: Tamma's choice that keeps existing behaviour is settled by the person's own
/// change at approval, and the clean rewrite is approved at the dial.
#[test]
fn the_persons_change_settles_tammas_choice_that_keeps_existing_behaviour() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    wf.set_waker(Arc::new(|_, _| {}));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    model.push("assess", vague());
    let (work, run) = start(&wf, "Let people export invoices");
    let (wake, body) = ask_wakes(&h).pop().unwrap();
    let qid = body["ask"]["questions"][0]["id"].clone();
    // The writer leaves a point open, so the person sees the draft.
    model.push(
        "write",
        json!({"issueId": "local", "criteria": [
            {"id": "AC-1", "form": "checklist", "statement": "Admins can export invoices.", "asks": ["ASK-1", "ASK-2", "ASK-3", "ASK-4", "ASK-5", "ASK-6", "ASK-7", "ASK-8"]},
        ], "summary": "Invoice export.", "outOfScope": [], "assumptions": [],
        "openPoints": ["Which date range can be exported?"]}),
    );
    tamma_says(
        &h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "assumptions": [
                {"about": "Who can export?", "chose": "Admins only", "keeps_existing": true,
                 "why": "Only admins see invoices today", "ask_id": qid}]}),
        }],
    );
    tamma_says(&h, "Answered.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let r = get(&wf, &run);
    assert_eq!(r["waiting_for_you"], true, "{r}");
    assert!(
        r["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["chose"] == "Admins only"),
        "{r}"
    );

    model.push("write", export_draft(json!([])));
    let wait = r["wait"]["wait_id"].clone();
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": wait, "choice": "change",
            "change": "Any date range can be exported."}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    assert!(r["assumptions"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(r["status"], "completed", "{r}");
}

/// Scenario C: a kept list of assumptions this build cannot read stays unreadable through the
/// person's change, and every draft waits for the person.
#[test]
fn an_unreadable_assumptions_list_survives_the_persons_change() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 100);
    model.push(
        "write",
        export_draft(json!([{"about": "Totals", "chose": "Totals round half up.",
            "keeps_existing": false, "changes": "Totals rounded down today", "why": "Ticket"}])),
    );
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    assert_eq!(get(&wf, &run)["waiting_for_you"], true);
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let n = db
        .execute(
            "UPDATE receipts SET response = '\"broken\"' WHERE scope = 'inputs.kept.requirements.assumed' AND command_id = ?1",
            [&run],
        )
        .unwrap();
    assert_eq!(n, 1);
    drop(db);
    let r = get(&wf, &run);
    assert!(
        r["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["from"] == "unreadable"),
        "{r}"
    );

    model.push("write", export_draft(json!([])));
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "change",
            "change": "Also show the export button on the dashboard."}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    assert!(
        r["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["from"] == "unreadable"),
        "{r}"
    );
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
}

/// A kept list of changes this build cannot read refuses the next change rather than reading
/// it as empty and writing over it.
#[test]
fn an_unreadable_changes_list_is_not_written_over() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("write", export_draft(json!([])));
    let (_, run) = start(
        &wf,
        "Add a CSV export button to the invoices page for admins",
    );
    model.push("write", export_draft(json!([])));
    let r = get(&wf, &run);
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "change",
            "change": "Also show the export button on the dashboard."}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let corrupt = |db: &rusqlite::Connection, value: &str| {
        db.execute(
            "UPDATE receipts SET response = ?2 WHERE scope = 'inputs.kept.requirements.changes' AND command_id = ?1",
            rusqlite::params![run, value],
        )
        .unwrap()
    };
    // JSON that is not the list, and text that is not JSON at all.
    for broken in ["\"broken\"", "not json"] {
        assert_eq!(corrupt(&db, broken), 1);
        let err = wf
            .requirements_respond(
                json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "change",
                    "change": "And a PDF export."}),
                "local:test",
            )
            .unwrap_err();
        assert!(err.message.contains("could not be read"), "{}", err.message);
        let kept: String = db
            .query_row(
                "SELECT response FROM receipts WHERE scope = 'inputs.kept.requirements.changes' AND command_id = ?1",
                [&run],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, broken);
        assert_eq!(get(&wf, &run)["stage"], "approve");
    }
}

/// One message is one answer: the person's "Yes" is an option of both questions, but passed on
/// as the answer to both it is refused, and no round is kept.
#[test]
fn one_message_answers_one_question() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, ids) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "May admins export?", "options": ["Yes", "No"]},
               {"text": "May accountants export?", "options": ["Yes", "No"]}]),
    );
    let results = passed_on(&h, &wf, "Yes", |msg| {
        vec![forward_answers(
            &work,
            msg,
            json!([{"question_id": ids[0], "answer": "Yes"},
                   {"question_id": ids[1], "answer": "Yes"}]),
        )]
    });
    assert_eq!(results[0]["status"], "failed", "{results:?}");
    assert_eq!(results[0]["reason"], NOT_THEIRS, "{results:?}");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert!(r["answers"].as_array().unwrap().is_empty(), "{r}");
}

/// A message passed on as the note to a round of several questions answers none of them: it
/// informs the document only.
#[test]
fn a_note_to_a_round_of_several_questions_settles_none() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, _) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
               {"text": "Which date range can be exported?", "options": ["This month", "Any"]}]),
    );
    let results = passed_on(&h, &wf, "2", |msg| {
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "note": "2",
                "person_message_id": msg}),
        }]
    });
    assert_eq!(results[0]["status"], "completed", "{results:?}");
    let r = get(&wf, &run);
    let round = &r["answers"][0];
    assert_eq!(round["by"], "person", "{r}");
    assert_eq!(round["note"], "2", "{r}");
    assert_eq!(round["informs_only"], true, "{r}");
    let incorporate = model.last_prompt("incorporate");
    assert!(
        incorporate.contains("The person's message for round 1")
            && !incorporate.contains("The person's reply to round 1"),
        "{incorporate}"
    );
}

/// What is compared and kept is the person's exact recorded message, not the redacted, clipped
/// copy the tool receipt shows: a path stays as written, and a long reply is kept whole.
#[test]
fn the_persons_exact_words_are_kept() {
    let long = "Admins only, and only for their own region. ".repeat(60);
    let long = long.trim().to_owned();
    assert!(long.chars().count() > 1_200);
    for said in [
        "Export them to /srv/exports/invoices, please.".to_owned(),
        long,
    ] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let (work, run, ids) = asked_in_chat(
            &model,
            &wf,
            json!([{"text": "Where do exports go?", "options": []}]),
        );
        let results = passed_on(&h, &wf, &said, |msg| {
            vec![forward_answers(
                &work,
                msg,
                json!([{"question_id": ids[0], "answer": said}]),
            )]
        });
        assert_eq!(results[0]["status"], "completed", "{results:?}");
        // The tool receipt shows the sanitized copy: no local path.
        let receipt = results[0]["result"]["person_words"].as_str().unwrap();
        assert!(!receipt.contains("/srv/exports/invoices"), "{receipt}");
        let r = get(&wf, &run);
        assert_eq!(r["answers"][0]["answers"][0]["answer"], said.as_str());
    }
}

/// A held message the person did not write is never routed as their answer or change.
#[test]
fn a_held_message_that_is_not_the_persons_is_not_routed_as_an_answer() {
    // Marked as someone else's, or with no mark at all (held before messages named it).
    for mark in [Some(json!(false)), None] {
        let h = Harness::new();
        let model = Model::new();
        let brain = FakeBrain::new();
        let wf = open(&h, &model, Some(&brain), 3);
        set_dial(&wf, 100);
        model.push("assess", vague());
        let (_, run) = start(&wf, "Let people export invoices");
        brain.offline.store(true, Ordering::SeqCst);
        respond(&wf, &run, "proceed");
        let thread = thread_of(&wf, &run);
        let r = wf
            .orc_project_chat_from(
                json!({"text": LATE, "project_id": "proj", "thread_id": thread}),
                "local:test",
                None,
                true,
            )
            .unwrap();
        assert_eq!(r["requirements"]["route"], "ask", "held: {r}");
        let message_id = held_of(&wf, &run)
            .iter()
            .find(|m| m["text"] == LATE)
            .unwrap()["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let held: String = db
            .query_row(
                "SELECT held_message FROM requirements_data WHERE run_id = ?1",
                [&run],
                |row| row.get(0),
            )
            .unwrap();
        let mut held: Value = serde_json::from_str(&held).unwrap();
        for m in held.as_array_mut().unwrap() {
            match &mark {
                Some(v) => m["person"] = v.clone(),
                None => {
                    m.as_object_mut().unwrap().remove("person");
                }
            }
        }
        db.execute(
            "UPDATE requirements_data SET held_message = ?2 WHERE run_id = ?1",
            rusqlite::params![run, held.to_string()],
        )
        .unwrap();
        drop(db);
        let err = wf
            .requirements_route(
                json!({"run_id": run, "message_id": message_id, "route": "answer"}),
                "local:test",
            )
            .unwrap_err();
        assert_eq!(
            err.message,
            "That message is not the person's own, so it cannot answer their questions or change their requirements.",
            "{mark:?}"
        );
        assert!(held_of(&wf, &run)
            .iter()
            .any(|m| m["message_id"] == message_id.as_str()));
        assert!(get(&wf, &run)["answers"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["note"] != LATE));
    }
}

/// A change kept before changes named their author is not known to be the person's: it may
/// change existing behaviour, so the Orchestrator cannot approve the requirements on the
/// person's behalf. Without it, the same held approval is the Orchestrator's to give.
#[test]
fn a_kept_change_with_no_author_keeps_the_approval_with_the_person() {
    for legacy in [false, true] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 50);
        let (work, run) = held_approval(&h, &model, &wf, &[]);
        if legacy {
            let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
            db.execute(
                "INSERT INTO receipts (scope, command_id, digest, response, created_at)
                 VALUES ('inputs.kept.requirements.changes', ?1, 'kept', ?2, 'yesterday')",
                rusqlite::params![run, json!(["Also export as PDF."]).to_string()],
            )
            .unwrap();
        }
        set_dial(&wf, 100);
        let (wake, _) = ask_wakes(&h).pop().unwrap();
        tamma_says(
            &h,
            "Approving.",
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "approve"}),
            }],
        );
        tamma_says(&h, "Done.", vec![]);
        let out = wf.orc_wake("proj", &wake).unwrap();
        let result = &out["tool_results"][0];
        if legacy {
            assert_eq!(result["status"], "failed", "{out}");
            assert_eq!(approvals_by_orchestrator(&h), 0);
            let r = get(&wf, &run);
            assert_eq!(r["stage"], "approve", "{r}");
            assert_eq!(r["status"], "active", "{r}");
        } else {
            assert_eq!(result["status"], "completed", "{out}");
            assert_eq!(get(&wf, &run)["status"], "completed");
        }
    }
}

/// A whole message passed on as the note to a round of ONE question is the person's reply to
/// it: it settles that question.
#[test]
fn a_whole_message_note_to_a_one_question_round_settles_it() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, _) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]}]),
    );
    let said = "Admins only, never accountants.";
    let results = passed_on(&h, &wf, said, |msg| {
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "note": said,
                "person_message_id": msg}),
        }]
    });
    assert_eq!(results[0]["status"], "completed", "{results:?}");
    let r = get(&wf, &run);
    let round = &r["answers"][0];
    assert_eq!(round["by"], "person", "{r}");
    assert_eq!(round["note"], said, "{r}");
    assert!(round["informs_only"].is_null(), "{r}");
    assert!(
        model
            .last_prompt("incorporate")
            .contains(&format!("The person's reply to round 1: {said}")),
        "{}",
        model.last_prompt("incorporate")
    );
}

/// The person replies in the run's own thread to a round of two questions. "2" answers
/// neither: it informs the document only. A whole option of exactly one question answers that
/// one.
#[test]
fn a_direct_reply_to_a_round_of_two_questions_settles_only_an_option_it_names() {
    for (said, expect) in [("2", None), ("Everyone", Some("Everyone"))] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 100);
        model.push("assess", vague());
        model.push(
            "ask",
            json!({"phase": "questions", "questions": [
                {"text": "Who can export invoices?", "options": ["Admins", "Everyone"]},
                {"text": "Which date range can be exported?", "options": ["This month", "Any"]}]}),
        );
        let run = start_from_chat(&h, &wf, "Started.", vec![]);
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "ask", "{r}");
        let first = r["wait"]["questions"][0]["id"].clone();
        let routed = person_says_on(&wf, &thread_of(&wf, &run), said);
        assert_eq!(routed["requirements"]["route"], "answer", "{routed}");
        let r = get(&wf, &run);
        let round = &r["answers"][0];
        assert_eq!(round["by"], "person", "{r}");
        match expect {
            None => {
                assert_eq!(round["note"], said, "{r}");
                assert_eq!(round["informs_only"], true, "{r}");
                assert!(round["answers"].as_array().unwrap().is_empty(), "{r}");
            }
            Some(option) => {
                assert!(round["note"].is_null(), "{r}");
                assert_eq!(round["answers"][0]["question_id"], first, "{r}");
                assert_eq!(round["answers"][0]["answer"], option, "{r}");
            }
        }
    }
}

/// The person's words are stored with the one normaliser: a tab is a space and CRLF a
/// newline, on the card and in a message passed on, in the stored answer and in what the
/// next step reads.
#[test]
fn the_persons_words_never_glue_on_the_card_or_passed_on() {
    for (said, kept) in [("a\tb", "a b"), ("x\r\ny", "x\ny")] {
        // On the card: an answer and a note to a round of one question.
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        set_dial(&wf, 0);
        model.push("assess", vague());
        let (_, run) = start(&wf, "Let people export invoices");
        let r = get(&wf, &run);
        wf.requirements_respond(
            json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer",
                "answers": [{"question_id": r["wait"]["questions"][0]["id"], "answer": said}],
                "note": said}),
            "local:test",
        )
        .unwrap();
        let r = get(&wf, &run);
        assert_eq!(r["answers"][0]["answers"][0]["answer"], kept, "{r}");
        assert_eq!(r["answers"][0]["note"], kept, "{r}");
        let read = model.last_prompt("incorporate");
        assert!(read.contains(&format!("Answer: {kept}\n")), "{read}");
        assert!(
            read.contains(&format!("The person's reply to round 1: {kept}\n")),
            "{read}"
        );

        // Passed on from chat, as their whole message.
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let (work, run, ids) = asked_in_chat(
            &model,
            &wf,
            json!([{"text": "Who can export invoices?", "options": []}]),
        );
        let results = passed_on(&h, &wf, said, |msg| {
            vec![forward_answers(
                &work,
                msg,
                json!([{"question_id": ids[0], "answer": said}]),
            )]
        });
        assert_eq!(results[0]["status"], "completed", "{results:?}");
        let r = get(&wf, &run);
        assert_eq!(r["answers"][0]["answers"][0]["answer"], kept, "{r}");
        let read = model.last_prompt("incorporate");
        assert!(read.contains(&format!("Answer: {kept}\n")), "{read}");
    }
}

/// The Orchestrator passes on the person's message with only its own assumptions. Where the
/// person's settings let it resolve the question (dial 100 with `orc.resolve.ambiguity`
/// allowed), the message is still the person's, kept whole as their note that informs the
/// document and answers no question; Tamma's choice is its own. At the dial the person's
/// settings keep the question for them (75), their words do not make Tamma's choice theirs:
/// it is refused, and nothing is kept.
#[test]
fn a_message_passed_on_with_only_assumptions_is_kept_as_the_persons_note() {
    for allowed in [true, false] {
        let h = Harness::new();
        let model = Model::new();
        let wf = open(&h, &model, None, 3);
        let (work, run, ids) = asked_in_chat(
            &model,
            &wf,
            json!([{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]}]),
        );
        allow_resolve_ambiguity(&wf);
        if allowed {
            set_dial(&wf, 100);
        }
        let said = "Whatever you think is best.";
        let seen = std::cell::RefCell::new(String::new());
        let results = passed_on(&h, &wf, said, |msg| {
            *seen.borrow_mut() = msg.to_owned();
            vec![ToolCall {
                tool: "workflow.answer".into(),
                args: json!({"workflow_id": work, "choice": "answer", "person_message_id": msg,
                    "assumptions": [{"about": "Who can export invoices?", "chose": "Admins",
                        "keeps_existing": true, "why": "Only admins see invoices today",
                        "ask_id": ids[0]}]}),
            }]
        });
        if !allowed {
            assert_eq!(results[0]["status"], "failed", "{results:?}");
            assert_eq!(
                results[0]["reason"],
                "Only the person can decide this: their settings keep it for them. Give them the question with workflow.ask_person.",
                "{results:?}"
            );
            let r = get(&wf, &run);
            assert!(r["answers"].as_array().unwrap().is_empty(), "{r}");
            assert!(r["assumptions"].as_array().unwrap().is_empty(), "{r}");
            assert!(h.events_of("REQUIREMENTS.RUN.ANSWERED").is_empty());
            // Their words are not lost: passed on again, as their note, they are theirs.
            let msg = seen.borrow().clone();
            tamma_says(
                &h,
                "Passing on their words.",
                vec![ToolCall {
                    tool: "workflow.answer".into(),
                    args: json!({"workflow_id": work, "choice": "answer", "note": said,
                        "person_message_id": msg}),
                }],
            );
            tamma_says(&h, "Done.", vec![]);
            let out = person_says(&wf, "Ok");
            assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
            let r = get(&wf, &run);
            assert_eq!(r["answers"][0]["by"], "person", "{r}");
            assert_eq!(r["answers"][0]["note"], said, "{r}");
            continue;
        }
        assert_eq!(results[0]["status"], "completed", "{results:?}");
        let r = get(&wf, &run);
        let rounds = r["answers"].as_array().unwrap();
        let theirs = rounds
            .iter()
            .find(|a| a["by"] == "person")
            .unwrap_or_else(|| panic!("{r}"));
        assert_eq!(theirs["note"], said, "{r}");
        assert_eq!(theirs["informs_only"], true, "{r}");
        assert!(theirs["answers"].as_array().unwrap().is_empty(), "{r}");
        let tammas = rounds
            .iter()
            .find(|a| a["by"] == "orchestrator")
            .unwrap_or_else(|| panic!("{r}"));
        assert_eq!(tammas["answers"][0]["answer"], "Admins", "{r}");
        let answered: Vec<_> = h
            .events_of("REQUIREMENTS.RUN.ANSWERED")
            .into_iter()
            .filter(|e| e["choice"] == "answer")
            .collect();
        assert_eq!(answered.len(), 1, "{answered:?}");
        assert_eq!(answered[0]["answeredBy"], "person", "{answered:?}");
        let read = model.last_prompt("incorporate");
        assert!(
            read.contains(&format!("The person's message for round 1 (their own words; it answers only the questions answered above): {said}")),
            "{read}"
        );
        assert!(
            !read.contains(&format!("The person's reply to round 1: {said}")),
            "{read}"
        );
    }
}

/// The wait shows one question, but the round kept two: the person's note settles neither,
/// since a reply to the round settles every question kept for it.
#[test]
fn a_note_settles_a_question_only_when_the_round_kept_one() {
    let h = Harness::new();
    let wf = h.open();
    seed_requirements_wait(&h, "req-two", "invoices");
    wf.set_kicker(Arc::new(|_| {}));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let wait = json!({
        "wait_id": "wait-1", "stage_id": "ask", "kind": "question", "question": "Who uses this?",
        "questions": [{"id": "r1q1", "text": "Who uses this?"}],
        "options": [{"id": "answer", "label": "Answer"}, {"id": "proceed", "label": "Proceed"}]
    });
    db.execute(
        "UPDATE requirements_runs SET round = 1, wait = ?1 WHERE run_id = 'req-two'",
        [wait.to_string()],
    )
    .unwrap();
    let kept = json!([{"id": "r1q1", "text": "Who uses this?"},
        {"id": "r1q2", "text": "Which formats?", "options": ["CSV", "PDF"]}]);
    db.execute(
        "UPDATE requirements_data SET questions = ?1 WHERE run_id = 'req-two'",
        [kept.to_string()],
    )
    .unwrap();
    drop(db);
    wf.requirements_respond(
        json!({"run_id": "req-two", "wait_id": "wait-1", "choice": "answer",
            "note": "Admins only"}),
        "local:test",
    )
    .unwrap();
    let r = wf.requirements_get(json!({"run_id": "req-two"})).unwrap();
    let round = &r["answers"][0];
    assert_eq!(round["note"], "Admins only", "{r}");
    assert_eq!(round["informs_only"], true, "{r}");
    assert!(round["answers"].as_array().unwrap().is_empty(), "{r}");
}

/// A note or answer that is only control characters is empty once normalised: it answers
/// nothing, from the Orchestrator or on the card, and nothing is kept.
#[test]
fn a_note_of_only_control_characters_is_no_answer() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    let (work, run, ids) = asked_in_chat(
        &model,
        &wf,
        json!([{"text": "Who can export invoices?", "options": ["Admins", "Everyone"]}]),
    );
    allow_resolve_ambiguity(&wf);
    set_dial(&wf, 100);
    tamma_says(
        &h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "note": "\u{0}\u{7}",
                "answers": [{"question_id": ids[0], "answer": "\u{0}"}]}),
        }],
    );
    tamma_says(&h, "Done.", vec![]);
    let out = person_says(&wf, "Thanks");
    assert_eq!(out["tool_results"][0]["status"], "failed", "{out}");
    assert_eq!(
        out["tool_results"][0]["reason"], "Answer at least one question.",
        "{out}"
    );
    let r = get(&wf, &run);
    assert!(r["answers"].as_array().unwrap().is_empty(), "{r}");
    assert!(r["assumptions"].as_array().unwrap().is_empty(), "{r}");

    // On the card.
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (_, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    let err = wf
        .requirements_respond(
            json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer",
                "answers": [{"question_id": r["wait"]["questions"][0]["id"], "answer": "\u{0}"}],
                "note": "\t\u{7}"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(err.message, "Answer at least one question.");
    assert!(get(&wf, &run)["answers"].as_array().unwrap().is_empty());
}

/// Round 2 repeats a question already asked beside a new one: the policy drops the repeat, and
/// the round keeps only the question it shows. A free-text reply to that one question is the
/// reply to the round, and settles it.
#[test]
fn a_reply_to_the_one_question_a_round_shows_settles_it_beside_a_dropped_repeat() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 3);
    set_dial(&wf, 0);
    model.push("assess", vague());
    let (_, run) = start(&wf, "Let people export invoices");
    model.push(
        "incorporate",
        json!({"phase": "resolution", "clarifiedRequirement": "Admins export invoices.",
               "remainingAmbiguities": ["Which locale?"]}),
    );
    model.push("assess", assessed(&[("Which locale?", "medium")]));
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [
            {"text": "Who can export?", "options": ["Admins", "Everyone"]},
            {"text": "Which locale?", "options": []}]}),
    );
    answer_all(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["round"], 2, "{r}");
    let shown = r["wait"]["questions"].as_array().unwrap().clone();
    assert_eq!(shown.len(), 1, "{r}");
    assert_eq!(shown[0]["text"], "Which locale?", "{r}");
    let kept: Vec<&str> = r["questions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|q| q["id"].as_str())
        .filter(|id| id.starts_with("r2q"))
        .collect();
    assert_eq!(kept, vec![shown[0]["id"].as_str().unwrap()], "{r}");
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer",
            "note": "en-GB"}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    let round = r["answers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["round"] == 2)
        .cloned()
        .unwrap_or_else(|| panic!("{r}"));
    assert_eq!(round["note"], "en-GB", "{r}");
    assert!(round["informs_only"].is_null(), "{r}");
    assert!(
        model
            .last_prompt("incorporate")
            .contains("The person's reply to round 2: en-GB"),
        "{}",
        model.last_prompt("incorporate")
    );
}

/// The Orchestrator answers the round it holds, as Tamma's own assumptions.
fn tamma_answers_the_round(h: &Harness, wf: &Workflows, work: &str) {
    let (wake, body) = ask_wakes(h).pop().unwrap();
    let assumptions: Vec<Value> = body["ask"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            json!({"about": q["text"], "chose": "As today", "keeps_existing": true,
                "why": "The page does so today", "ask_id": q["id"]})
        })
        .collect();
    tamma_says(
        h,
        "Answering.",
        vec![ToolCall {
            tool: "workflow.answer".into(),
            args: json!({"workflow_id": work, "choice": "answer", "assumptions": assumptions}),
        }],
    );
    tamma_says(h, "Answered.", vec![]);
    let out = wf.orc_wake("proj", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
}

/// A run whose every assessment finds a new point, with Tamma allowed to answer the questions
/// itself, after its first round was answered that way. `then` runs inside the second
/// assessment.
fn after_tammas_own_round(
    h: &Harness,
    model: &Arc<Model>,
    second: Value,
    write: Value,
    then: impl FnOnce(Arc<Workflows>) + Send + 'static,
) -> (Arc<Workflows>, String, String) {
    let wf = Arc::new(open(h, model, None, 0));
    wf.set_waker(Arc::new(|_: String, _: String| {}));
    set_dial(&wf, 100);
    allow_resolve_ambiguity(&wf);
    let ask = |n: usize| json!({"phase": "questions", "questions": [format!("Point {n}?")]});
    model.push("assess", assessed(&[("Point 1?", "medium")]));
    model.push("assess", second);
    model.push("ask", ask(1));
    for n in 3..20 {
        let point = format!("Point {n}?");
        model.push("assess", assessed(&[(point.as_str(), "medium")]));
        model.push("ask", ask(n - 1));
    }
    model.push("write", write);
    let (work, run) = start(&wf, "Let people export invoices");
    let r = get(&wf, &run);
    assert_eq!(r["held_for"], "orchestrator", "{r}");
    let weak = Arc::downgrade(&wf);
    model.on_assess.set(move || then(weak.upgrade().unwrap()));
    tamma_answers_the_round(h, &wf, &work);
    (wf, work, run)
}

fn asks_every_item(assumptions: Value, open: Value) -> Value {
    let asks: Vec<String> = (1..=20).map(|i| format!("ASK-{i}")).collect();
    json!({"issueId": "local", "summary": "Invoice export.",
        "criteria": [{"id": "AC-1", "form": "checklist", "statement": "An admin can export invoices as CSV.", "asks": asks}],
        "outOfScope": [], "openPoints": open, "assumptions": assumptions})
}

/// Tamma answered a round itself: it does not ask itself again, whatever each assessment finds.
/// The later point is its decision, listed as such, and the person still approves (#1237
/// review, finding 1: 13 rounds before).
#[test]
fn after_a_round_tamma_answered_itself_the_later_points_are_its_decisions() {
    let h = Harness::new();
    let model = Model::new();
    let decision = json!([{"about": "Point 2?", "chose": "Exports leave out archived invoices",
        "keeps_existing": true, "why": "As the page does"}]);
    let (wf, _, run) = after_tammas_own_round(
        &h,
        &model,
        assessed(&[("Point 2?", "medium")]),
        asks_every_item(decision, json!([])),
        |_| {},
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["round"], 1, "{r}");
    assert_eq!(r["assumption_reason"], "answered_by_tamma", "{r}");
    assert_eq!(model.stages().iter().filter(|s| *s == "ask").count(), 1);
    let prompt = model.last_prompt("write");
    assert!(
        prompt.contains("the points left are Tamma's to settle too"),
        "{prompt}"
    );
    assert!(prompt.contains("Open point: Point 2?"), "{prompt}");
    for never in ["The person skipped the questions", "Do not settle them"] {
        assert!(!prompt.contains(never), "{never}: {prompt}");
    }
    let doc = r["document"].as_str().unwrap();
    assert!(
        doc.contains("Point 2?: Exports leave out archived invoices"),
        "{doc}"
    );
    assert!(!doc.contains("## Open points"), "{doc}");
    assert_eq!(r["waiting_for_you"], true, "the person approves: {r}");
}

/// Only a person can settle it: no further round, and the point stays open for them.
#[test]
fn after_a_round_tamma_answered_itself_a_point_only_a_person_can_settle_stays_open() {
    let h = Harness::new();
    let model = Model::new();
    let mut second = assessed(&[("Point 2?", "medium")]);
    second["escalate"] = json!(true);
    let (wf, _, run) = after_tammas_own_round(
        &h,
        &model,
        second,
        asks_every_item(json!([]), json!(["Point 2?", "Details are open."])),
        |_| {},
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["round"], 1, "{r}");
    assert_eq!(r["assumption_reason"], "needs_person", "{r}");
    assert!(
        r["document"].as_str().unwrap().contains("- Point 2?"),
        "{r}"
    );
    assert_eq!(r["waiting_for_you"], true, "{r}");
}

/// The dial is lowered while Tamma works: the new points are the person's, round after round.
#[test]
fn with_the_dial_lowered_the_points_after_tammas_own_round_go_to_the_person() {
    let h = Harness::new();
    let model = Model::new();
    let (wf, _, run) = after_tammas_own_round(
        &h,
        &model,
        assessed(&[("Point 2?", "medium")]),
        asks_every_item(json!([]), json!([])),
        |wf| set_dial(&wf, 50),
    );
    for round in 2..=5 {
        let r = get(&wf, &run);
        assert_eq!(r["stage"], "ask", "{r}");
        assert_eq!(r["round"], round, "{r}");
        assert_eq!(r["waiting_for_you"], true, "{r}");
        assert_eq!(
            r["wait"]["questions"][0]["text"],
            format!("Point {round}?"),
            "{r}"
        );
        answer_all(&wf, &run, "As today");
    }
}

/// The dial is lowered while the document is written: what is written after that leaves the
/// points open for the person.
#[test]
fn with_the_dial_lowered_before_the_document_is_written_its_points_are_the_persons() {
    let h = Harness::new();
    let model = Model::new();
    model.push("write", json!({"issueId": "local", "criteria": []}));
    let hook = model.clone();
    let (wf, _, run) = after_tammas_own_round(
        &h,
        &model,
        assessed(&[("Point 2?", "medium")]),
        asks_every_item(json!([]), json!(["Point 2?"])),
        move |wf| {
            let weak = Arc::downgrade(&wf);
            hook.on_write
                .set(move || set_dial(&weak.upgrade().unwrap(), 50));
        },
    );
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(model.stages().iter().filter(|s| *s == "write").count(), 2);
    let prompt = model.last_prompt("write");
    assert!(prompt.contains("Do not settle them"), "{prompt}");
    assert!(!prompt.contains("Tamma's to settle too"), "{prompt}");
    assert!(
        r["document"].as_str().unwrap().contains("- Point 2?"),
        "{r}"
    );
}

/// The person skips the questions of round 1, then asks for a change, and the next assessment
/// raises the skipped point again beside two new ones. The skip covers only what they saw: the
/// new points are asked, the one left blank stays theirs, and Tamma decides the skipped one alone.
#[test]
fn a_skip_covers_only_the_points_known_then() {
    let h = Harness::new();
    let model = Model::new();
    let wf = open(&h, &model, None, 0);
    set_dial(&wf, 0);
    let old = "Decide which roles get the export";
    let (format, past) = ("Which format?", "Are past invoices included?");
    let decided = |about: &str, chose: &str| json!({"about": about, "chose": chose, "keeps_existing": true, "why": "As today"});
    let later = assessed(&[(old, "medium"), (format, "medium"), (past, "medium")]);
    model.push("assess", assessed(&[(old, "medium")]));
    model.push(
        "ask",
        json!({"phase": "questions", "questions": ["Who may export?"]}),
    );
    model.push(
        "write",
        asks_every_item(json!([decided(old, "Admins may export")]), json!([])),
    );
    model.push("assess", later.clone());
    model.push(
        "ask",
        json!({"phase": "questions", "questions": [format, past]}),
    );
    model.push("assess", later);
    // The writer decides the blank one too.
    let mut answered = decided(format, "CSV files");
    answered["ask_id"] = json!("r2q1");
    let both = json!([
        decided(old, "Admins may export"),
        decided(past, "Past ones are left out"),
        answered
    ]);
    model.push("write", asks_every_item(both, json!([])));

    let (_, run) = start(&wf, "Let people export invoices");
    respond(&wf, &run, "proceed");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["assumption_reason"], "user_skipped", "{r}");
    assert!(model
        .last_prompt("write")
        .contains("The person skipped the questions"));
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "change",
            "change": "Add a date column"}),
        "local:test",
    )
    .unwrap();

    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    let questions: Vec<&str> = r["wait"]["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["text"].as_str().unwrap())
        .collect();
    assert_eq!(questions, [format, past], "{r}");
    assert!(!model
        .last_prompt("ask")
        .contains(&format!("Open point: {old}")));
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "answer",
            "answers": [{"question_id": "r2q1", "answer": "CSV"}]}),
        "local:test",
    )
    .unwrap();

    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["assumption_reason"], "no_new_questions", "{r}");
    let prompt = model.last_prompt("write");
    let (_, theirs) = prompt
        .split_once("Points left open after the person's answers.")
        .unwrap();
    let theirs = theirs.split("</tamma-open-points>").next().unwrap();
    assert!(theirs.contains(&format!("Open point: {past}")), "{prompt}");
    assert!(!theirs.contains(old), "{prompt}");
    assert!(
        prompt.contains("The person skipped these points"),
        "{prompt}"
    );
    let doc = r["document"].as_str().unwrap();
    assert!(doc.contains("Admins may export"), "{doc}");
    assert!(!doc.contains("Past ones are left out"), "{doc}");
    let (_, open) = doc.split_once("## Open points").unwrap();
    assert!(open.contains(past) && !open.contains(old), "{doc}");
}

/// A run on the Tamma AI flow without a round limit (`desktop-requirements` 1.1.0).
fn on_the_unlimited_flow(h: &Harness) -> (Arc<Model>, Arc<FakeBrain>, Arc<Workflows>) {
    let (model, brain) = (Model::new(), FakeBrain::new());
    brain.settles_ask.store(true, Ordering::SeqCst);
    let wf = Arc::new(open(h, &model, Some(&brain), 0));
    set_dial(&wf, 0);
    (model, brain, wf)
}

fn asks(texts: &[&str]) -> Value {
    json!({"phase": "questions", "questions": texts})
}

fn shown(r: &Value) -> Vec<&str> {
    r["wait"]["questions"]
        .as_array()
        .unwrap_or_else(|| panic!("{r}"))
        .iter()
        .map(|q| q["text"].as_str().unwrap())
        .collect()
}

/// The person answers only the first question shown and leaves the others blank.
fn answer_first(wf: &Workflows, run: &str, text: &str) {
    let r = get(wf, run);
    let w = &r["wait"];
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": w["wait_id"], "choice": "answer",
            "answers": [{"question_id": w["questions"][0]["id"], "answer": text}]}),
        "local:test",
    )
    .unwrap();
}

/// Six rounds on Tamma AI, each with a new point: every one is asked, also when the step tries
/// to ask nothing, and no question answered before is sent or shown again, though each assessment
/// lists them all.
#[test]
fn tamma_ai_asks_a_point_still_open_after_round_three_and_no_answered_one_again() {
    let h = Harness::new();
    let (model, brain, wf) = on_the_unlimited_flow(&h);
    let points: Vec<String> = (1..=6).map(|n| format!("Point {n}?")).collect();
    for n in 1..=6 {
        let listed: Vec<(&str, &str)> =
            points[..n].iter().map(|p| (p.as_str(), "medium")).collect();
        model.push("assess", assessed(&listed));
        // From round 4 the step asks nothing by itself; before, it repeats the first question.
        model.push(
            "ask",
            if n > 3 {
                asks(&[])
            } else {
                asks(&[points[0].as_str(), points[n - 1].as_str()])
            },
        );
    }
    let all: Vec<(&str, &str)> = points.iter().map(|p| (p.as_str(), "medium")).collect();
    model.push("assess", assessed(&all));
    model.push("ask", asks(&[]));
    let (_, run) = start(&wf, "Let people export invoices");
    for (i, point) in points.iter().enumerate() {
        let r = get(&wf, &run);
        assert_eq!(r["engine"], "brain", "{r}");
        assert_eq!(r["stage"], "ask", "{r}");
        assert_eq!(r["round"], i + 1, "{r}");
        assert_eq!(shown(&r), [point.as_str()], "{r}");
        assert_eq!(r["waiting_for_you"], true, "{r}");
        answer_all(&wf, &run, "As on the invoices page");
    }
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(r["assumed"], false, "{r}");
    let mut settled = vec![Value::Null; 5];
    settled.push(json!("answers"));
    assert_eq!(settled_sent(&brain), settled);
}

/// A question left blank in round 1: it is not asked again as a question, a new point still is,
/// and `settled_by` says `left_to_tamma` once nothing is left to ask. The document lists the
/// blank one for the person, whatever the writer decides, and they approve.
#[test]
fn a_question_left_blank_on_tamma_ai_stays_the_persons_and_covers_no_later_point() {
    let h = Harness::new();
    let (model, brain, wf) = on_the_unlimited_flow(&h);
    let (who, format, past) = (
        "Who may export?",
        "Which format?",
        "Are past ones included?",
    );
    model.push("assess", assessed(&[(who, "medium"), (format, "medium")]));
    model.push("ask", asks(&[who, format]));
    for _ in 0..2 {
        model.push("assess", assessed(&[(format, "medium"), (past, "medium")]));
        model.push("ask", asks(&[]));
    }
    model.push(
        "write",
        asks_every_item(
            json!([{"about": format, "chose": "Only spreadsheets", "keeps_existing": true, "why": "As today"},{"about": past, "chose": "Past ones are left out", "keeps_existing": true, "why": "The answer says so", "ask_id": "r2q1"}]),
            json!([]),
        ),
    );
    let (_, run) = start(&wf, "Let people export invoices");
    answer_first(&wf, &run, "Admins");
    let r = get(&wf, &run);
    assert_eq!(r["round"], 2, "{r}");
    assert_eq!(shown(&r), [past], "{r}");
    answer_all(&wf, &run, "No");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(settled_sent(&brain), [Value::Null, json!("left_to_tamma")]);
    assert_eq!(r["assumption_reason"], "no_new_questions", "{r}");
    let doc = r["document"].as_str().unwrap();
    assert!(!doc.contains("Only spreadsheets"), "{doc}");
    let (_, open) = doc.split_once("## Open points").unwrap();
    assert!(open.contains(format) && !open.contains(past), "{doc}");
    assert_eq!(r["waiting_for_you"], true, "{r}");
}

/// Round 1 skipped whole, then a change: the point found then is asked. The skipped one is not,
/// and stays Tamma's decision, listed in the document.
#[test]
fn a_whole_round_skipped_on_tamma_ai_covers_no_later_point() {
    let h = Harness::new();
    let (model, brain, wf) = on_the_unlimited_flow(&h);
    let (who, past) = ("Who may export?", "Are past ones included?");
    let decided = |more: &[Value]| {
        let mut all = vec![
            json!({"about": who, "chose": "Admins may export", "keeps_existing": true, "why": "As today"}),
        ];
        all.extend_from_slice(more);
        asks_every_item(json!(all), json!([]))
    };
    model.push("assess", assessed(&[(who, "medium")]));
    model.push("ask", asks(&[who]));
    model.push("write", decided(&[]));
    for _ in 0..2 {
        model.push("assess", assessed(&[(who, "medium"), (past, "medium")]));
        model.push("ask", asks(&[]));
    }
    model.push("write", decided(&[json!({"about": past, "chose": "Past ones are left out", "keeps_existing": true, "why": "The answer says so", "ask_id": "r2q1"})]));
    let (_, run) = start(&wf, "Let people export invoices");
    respond(&wf, &run, "proceed");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert!(
        r["document"]
            .as_str()
            .unwrap()
            .contains("Admins may export"),
        "{r}"
    );
    // Nothing was asked and nothing said: the skip was the answer to the wait.
    assert_eq!(settled_sent(&brain), Vec::<Value>::new());
    wf.requirements_respond(
        json!({"run_id": run, "wait_id": r["wait"]["wait_id"], "choice": "change",
            "change": "Add a date column"}),
        "local:test",
    )
    .unwrap();
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "ask", "{r}");
    assert_eq!(shown(&r), [past], "{r}");
    answer_all(&wf, &run, "No");
    let r = get(&wf, &run);
    assert_eq!(r["stage"], "approve", "{r}");
    assert_eq!(settled_sent(&brain), [Value::Null, json!("left_to_tamma")]);
    let doc = r["document"].as_str().unwrap();
    assert!(doc.contains("Admins may export"), "{doc}");
    assert!(!doc.contains("## Open points"), "{doc}");
}

/// The benchmark case (#1232): the ticket says "every later meeting", and whether past ones are
/// excluded is open. The assessment rates it low or medium, the asking step asks nothing, and the
/// writer links it to another question's answer and decides it. The person is asked all the same:
/// as a question when it is medium, on the open points otherwise, and never told a decision.
#[test]
fn whether_past_meetings_are_excluded_is_the_persons_to_say() {
    let taken = "What happens when the new slot is taken?";
    let past = "Are past ones excluded?";
    for (severity, asked) in [("medium", true), ("low", false)] {
        let h = Harness::new();
        let (model, brain, wf) = on_the_unlimited_flow(&h);
        model.push("assess", assessed(&[(taken, "medium")]));
        model.push("ask", asks(&[taken]));
        for _ in 0..2 {
            model.push("assess", assessed(&[(past, severity)]));
            model.push("ask", asks(&[]));
        }
        model.push(
            "write",
            asks_every_item(
                json!([{"about": past, "chose": "Past meetings move as well", "keeps_existing": true,
                    "why": "Follows the answer", "ask_id": "r1q1"}]),
                json!([]),
            ),
        );
        let (_, run) = start(&wf, "Move this and every later meeting to another time");
        answer_all(&wf, &run, "No preference, use your judgment");
        let r = get(&wf, &run);
        if asked {
            assert_eq!(r["stage"], "ask", "{severity}: {r}");
            assert_eq!(shown(&r), [past], "{severity}: {r}");
            assert_eq!(settled_sent(&brain), [Value::Null]);
            continue;
        }
        assert_eq!(r["stage"], "approve", "{severity}: {r}");
        let doc = r["document"].as_str().unwrap();
        assert!(!doc.contains("Past meetings move as well"), "{doc}");
        let (_, open) = doc.split_once("## Open points").unwrap();
        assert!(open.contains(past), "{doc}");
    }
}

/// A run on the flow from before `settled_by` (`desktop-requirements` 1.0.0), behind a gateway
/// that lists the field: it goes the way it goes behind one that does not.
#[test]
fn a_run_on_the_older_flow_goes_as_before() {
    let gone = |lists: bool, answer: &str| {
        let h = Harness::new();
        let (model, brain) = (Model::new(), FakeBrain::new());
        brain.settles_ask.store(lists, Ordering::SeqCst);
        brain.ignores_settled.store(true, Ordering::SeqCst);
        let wf = open(&h, &model, Some(&brain), 1);
        set_dial(&wf, 0);
        let (who, past) = ("Who may export?", "Are past ones included?");
        model.push("assess", assessed(&[(who, "medium")]));
        model.push("ask", asks(&[who]));
        model.push("assess", assessed(&[(who, "medium"), (past, "medium")]));
        let (_, run) = start(&wf, "Let people export invoices");
        answer_all(&wf, &run, answer);
        let r = get(&wf, &run);
        assert_eq!(r["engine"], "brain", "{r}");
        let kept: Vec<Value> = [
            "stage",
            "round",
            "assumed",
            "assumption_reason",
            "document",
            "waiting_for_you",
        ]
        .iter()
        .map(|k| r[k].clone())
        .collect();
        (kept, model.stages(), settled_sent(&brain))
    };
    for answer in ["Admins only", "No preference"] {
        let before = gone(false, answer);
        assert_eq!(before.0[0], "approve");
        assert_eq!(before.0[1], 1, "its own limit holds");
        assert_eq!(gone(true, answer), before, "{answer}");
    }
}
