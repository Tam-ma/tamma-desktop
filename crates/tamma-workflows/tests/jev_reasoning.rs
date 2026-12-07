//! `jev.decide`: Jev as the orchestrator's reasoning step. Off by default per project; when on,
//! `full` context mode (the default) sends real text with secrets kept out, `abstract` mode
//! sends only abstract requests, and a Jev failure is a typed result the turn carries on past.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{open_after_tutorial, Harness};
use serde_json::{json, Value};
use tamma_decide::{
    ContextMode, DecisionEngine, DecisionPoint, DecisionState, Evaluation, ReasoningAnswer,
    ReasoningError, ReasoningRequest, RulesEngine, RunJev, RunJevError, UsageScope,
};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::{WorkflowEvent, Workflows};

/// Stands in for the daemon's Fast decisions service.
#[derive(Debug, Default)]
struct FakeJev {
    asked: Mutex<Vec<(ReasoningRequest, UsageScope)>>,
    no_key: bool,
    mode: ContextMode,
    /// `Some` in a benchmark folder: the runs started there.
    runs: Option<Mutex<Vec<(String, RunJev)>>>,
    /// The active benchmark run, kept like `DecisionService` keeps it.
    active: Mutex<Option<String>>,
}

impl DecisionEngine for FakeJev {
    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        RulesEngine.evaluate(point, state)
    }
    // Same rules as `DecisionService`: a named run uses only its own settings, no id uses
    // the active run's.
    fn context_mode(&self, run_id: Option<&str>) -> ContextMode {
        let active = self.active.lock().unwrap().clone();
        let started = self.runs.as_ref().and_then(|runs| {
            let id = run_id.or(active.as_deref())?;
            let runs = runs.lock().unwrap();
            runs.iter()
                .rev()
                .find(|(r, _)| r == id)
                .map(|(_, jev)| jev.context_mode)
        });
        started.unwrap_or(self.mode)
    }
    fn start_run(&self, run_id: &str, jev: &RunJev) -> Result<(), RunJevError> {
        let runs = self.runs.as_ref().ok_or(RunJevError::NotBenchmark)?;
        jev.validate()?;
        runs.lock().unwrap().push((run_id.to_owned(), jev.clone()));
        *self.active.lock().unwrap() = Some(run_id.to_owned());
        Ok(())
    }
    fn enter_run(&self, run_id: Option<&str>) {
        let started = |id: &&str| {
            self.runs
                .as_ref()
                .is_some_and(|runs| runs.lock().unwrap().iter().any(|(r, _)| r == id))
        };
        *self.active.lock().unwrap() = run_id.filter(started).map(str::to_owned);
    }
    fn reason(
        &self,
        request: &ReasoningRequest,
        usage: &UsageScope,
    ) -> Result<ReasoningAnswer, ReasoningError> {
        if self.no_key {
            return Err(ReasoningError::NoKey);
        }
        self.asked
            .lock()
            .unwrap()
            .push((request.clone(), usage.clone()));
        Ok(ReasoningAnswer {
            yes: Some(0.9),
            choice: None,
            confidence: None,
            probabilities: Default::default(),
        })
    }
}

fn open(h: &Harness, jev: Arc<FakeJev>, enabled: bool) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.decisions = jev;
    let events = h.events.clone();
    let wf = open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.set_project_config(Arc::new(move |_| Ok(json!({ "jev_reasoning": enabled }))));
    wf
}

/// One orc turn in which the model calls `jev.decide` with `args`, then answers.
fn ask(h: &Harness, repo: &std::path::Path, wf: &Workflows, args: Value) -> Value {
    ask_in(
        h,
        repo,
        wf,
        args,
        json!({"project_id": "shop", "text": "Keep going."}),
    )
}

fn ask_in(h: &Harness, repo: &std::path::Path, wf: &Workflows, args: Value, chat: Value) -> Value {
    h.chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "jev.decide".into(),
            args,
        }],
        provider_instance_id: None,
        output_tokens: 1,
    });
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Done.".into(),
        tool_calls: vec![],
        provider_instance_id: None,
        output_tokens: 1,
    });
    let root = ("shop".to_owned(), repo.to_string_lossy().into_owned());
    let reply = wf.orc_project_chat(chat, "local:test", Some(root)).unwrap();
    assert_eq!(reply["reply"], "Done.", "the turn carries on: {reply}");
    reply["tool_results"][0].clone()
}

fn last_prompt(h: &Harness) -> String {
    h.chat.calls().last().unwrap().prompt.clone()
}

#[test]
fn off_by_default_the_tool_is_absent_and_refused() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev::default());
    let wf = open(&h, jev.clone(), false);
    let r = ask(&h, &repo, &wf, json!({"question": "Retry a flaky step?"}));
    assert_eq!(r["status"], "denied");
    assert_eq!(r["error"], "jev.disabled");
    assert!(!h.chat.calls()[0].prompt.contains("jev.decide"));
    // No per-turn run key is minted for projects without Jev reasoning.
    assert!(h.chat.calls().iter().all(|c| c.run_id.is_none()));
    assert!(jev.asked.lock().unwrap().is_empty());
}

#[test]
fn concrete_requests_never_reach_jev_and_abstract_ones_are_answered() {
    let (h, repo) = Harness::new().with_git();
    // `abstract` is the opt-in privacy mode: it keeps `check_abstract`.
    let jev = Arc::new(FakeJev {
        mode: ContextMode::Abstract,
        ..FakeJev::default()
    });
    let wf = open(&h, jev.clone(), true);

    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Should I rewrite /home/sam/shop/src/cart.rs?"}),
    );
    assert_eq!(r["status"], "failed");
    assert_eq!(r["error"], "jev.not_abstract");
    let fake_secret = format!("{}-ant-{}", "sk", "fake0".repeat(8));
    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Is this key usable?", "context": fake_secret}),
    );
    assert_eq!(r["error"], "jev.not_abstract");
    assert!(jev.asked.lock().unwrap().is_empty(), "nothing was sent");
    // Neither the refused text nor the secret reached events.
    let events = format!("{:?}", h.events.lock().unwrap());
    assert!(!events.contains("cart.rs") && !events.contains(&fake_secret));

    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "A step failed twice with the same error. Retry once more?"}),
    );
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["result"]["yes"], 0.9);
    assert!(last_prompt(&h).contains("jev.decide"));
    let asked = jev.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.project_id.as_deref(), Some("shop"));
    // The `jev` row and the orchestrator's own rows share this turn's run key.
    let run = asked[0].1.run_id.clone().unwrap();
    assert!(run.starts_with("orc-turn-"), "{run}");
    assert_eq!(
        h.chat.calls().last().unwrap().run_id.as_deref(),
        Some(run.as_str())
    );
}

#[test]
fn a_benchmark_run_id_spans_turns_for_both_usage_rows() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev::default());
    let wf = open(&h, jev.clone(), true);
    let chat = |n: u32| json!({"project_id": "shop", "text": format!("Step {n}."), "run_id": "bench-4-run-1"});
    for n in 0..2 {
        let r = ask_in(
            &h,
            &repo,
            &wf,
            json!({"question": "Retry once more?"}),
            chat(n),
        );
        assert_eq!(r["status"], "completed", "{r}");
    }
    let asked = jev.asked.lock().unwrap();
    assert!(asked
        .iter()
        .all(|(_, u)| u.run_id.as_deref() == Some("bench-4-run-1")));
    assert!(h
        .chat
        .calls()
        .iter()
        .all(|c| c.run_id.as_deref() == Some("bench-4-run-1")));
    // A run id must be a stable identifier.
    let bad = wf.orc_project_chat(
        json!({"project_id": "shop", "text": "Go.", "run_id": "../x y"}),
        "local:test",
        None,
    );
    assert!(bad.is_err());
}

#[test]
fn missing_key_is_a_typed_error_and_the_turn_carries_on() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev {
        no_key: true,
        ..FakeJev::default()
    });
    let wf = open(&h, jev, true);
    let r = ask(&h, &repo, &wf, json!({"question": "Retry a flaky step?"}));
    assert_eq!(r["status"], "failed");
    assert_eq!(r["error"], "jev.no_key");
    assert!(last_prompt(&h).contains("Continue without Jev"));
}

#[test]
fn full_context_is_the_default_and_sends_real_text_without_secrets() {
    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev::default());
    let wf = open(&h, jev.clone(), true);
    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Should I rewrite cart.rs before adding tests?", "context": "fn total() -> u64 { 0 }"}),
    );
    assert_eq!(r["status"], "completed", "{r}");
    // The model is told it may send real text.
    assert!(last_prompt(&h).contains("real code and text"));
    // A secret file is never sent; a known credential shape is redacted.
    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Is the key in .env still valid?"}),
    );
    assert_eq!(r["error"], "jev.sensitive");
    let fake_secret = format!("{}-ant-{}", "sk", "fake0".repeat(8));
    let r = ask(
        &h,
        &repo,
        &wf,
        json!({"question": "Is this key usable?", "context": format!("the call used {fake_secret}")}),
    );
    assert_eq!(r["status"], "completed", "{r}");
    let asked = jev.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].0.mode(), ContextMode::Full);
    let sent = format!("{:?}", asked[1].0.point());
    assert!(!sent.contains(&fake_secret), "the credential was redacted");
    // No question or context text reaches events.
    let events = format!("{:?}", h.events.lock().unwrap());
    assert!(!events.contains("cart.rs") && !events.contains("fn total"));
    assert!(!events.contains(&fake_secret));
}

#[test]
fn a_benchmark_run_sets_its_jev_context_mode_only_in_a_benchmark_folder() {
    let (h, _repo) = Harness::new().with_git();
    let chat = json!({"project_id": "shop", "text": "Go.", "run_id": "bench-5-run-1",
        "jev": {"context_mode": "abstract", "thresholds": {"P4": {"ask": 0.7}}}});
    // A normal folder refuses per-run settings.
    let normal = open(&h, Arc::new(FakeJev::default()), true);
    let err = normal
        .orc_project_chat(chat.clone(), "local:test", None)
        .unwrap_err();
    assert!(err.to_string().contains("jev.not_benchmark"), "{err}");
    // They need a run id.
    let no_run = json!({"project_id": "shop", "text": "Go.", "jev": {}});
    assert!(normal.orc_project_chat(no_run, "local:test", None).is_err());

    let (h, repo) = Harness::new().with_git();
    let jev = Arc::new(FakeJev {
        runs: Some(Mutex::default()),
        ..FakeJev::default()
    });
    let wf = open(&h, jev.clone(), true);
    let r = ask_in(
        &h,
        &repo,
        &wf,
        json!({"question": "Should I edit /home/sam/shop/src/cart.rs first?"}),
        chat,
    );
    // The run's abstract mode applies to its `jev.decide` calls, and the model is told so.
    assert_eq!(r["error"], "jev.not_abstract");
    assert!(last_prompt(&h).contains("an abstract question"));
    {
        let runs = jev.runs.as_ref().unwrap().lock().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].0, "bench-5-run-1");
        assert_eq!(runs[0].1.thresholds["P4"]["ask"], 0.7);
    }
    // A later turn of the same run (no `jev` param) keeps the run's settings.
    let follow_up = json!({"project_id": "shop", "text": "Go on.", "run_id": "bench-5-run-1"});
    let r = ask_in(
        &h,
        &repo,
        &wf,
        json!({"question": "Should I edit /home/sam/shop/src/cart.rs first?"}),
        follow_up,
    );
    assert_eq!(r["error"], "jev.not_abstract");
    assert!(last_prompt(&h).contains("an abstract question"));
    assert_eq!(jev.active.lock().unwrap().as_deref(), Some("bench-5-run-1"));
    // A run without Jev settings gets today's behaviour: full context, in the prompt too,
    // and the benchmark run is no longer active.
    let other = json!({"project_id": "shop", "text": "Go.", "run_id": "plain-6"});
    let r = ask_in(
        &h,
        &repo,
        &wf,
        json!({"question": "Should I edit /home/sam/shop/src/cart.rs first?"}),
        other,
    );
    assert_eq!(r["status"], "completed", "{r}");
    assert!(last_prompt(&h).contains("real code and text"));
    assert_eq!(*jev.active.lock().unwrap(), None);
    assert_eq!(jev.context_mode(None), ContextMode::Full);
    let asked = jev.asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.run_id.as_deref(), Some("plain-6"));
    assert_eq!(asked[0].0.mode(), ContextMode::Full);
}
