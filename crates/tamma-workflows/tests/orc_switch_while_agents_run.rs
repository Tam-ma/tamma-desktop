//! P0 "sub-agents on sub-threads": an Orchestrator model or provider switch takes effect at
//! once while the agents it started are running, and what the Orchestrator after a switch reads.
//!
//! Step agents, background agents, side tasks and wake-ups each run on a key of their own, never
//! the Orchestrator's chat key, so none of them holds a switch or the next message.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{ProviderError, TurnRequest};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::hub::{ModelPin, SwitchRouteSpec};
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, HubConfig, ProviderEvent, ProviderHub};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{
    Agent, AgentRequest, ChatModel, ChatReply, ChatRequest, HubAgent, HubChat, PortError,
    ScriptedChat,
};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    turns: Arc<ActiveTurnRegistry>,
    /// Every event the turns stored, with its tags.
    events: Arc<Mutex<Vec<ProviderEvent>>>,
}

impl Rig {
    /// Two Claude accounts. `first` offers models `m` and `n`; `second` offers `m`. The
    /// Orchestrator ranks `first:m`, `first:n`, `second:m`; the planner ranks `first:m` then
    /// `second:m`.
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let factory = ScriptedFactory::new();
        let mut config = HubConfig::new(dir.path().join("providers"));
        config.factory = factory.clone();
        config.clock = Arc::new(SystemClock);
        config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
        let hub = Arc::new(
            ProviderHub::open(
                config,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(spec(json!({
            "instance_id": "first", "driver": "claude", "account": "first",
            "account_home": "isolated", "display_name": "Tool", "models": ["m", "n"],
        })))
        .unwrap();
        hub.register(spec(json!({
            "instance_id": "second", "driver": "claude", "account": "second",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
        hub.set_chain(spec(json!({"chain": {
            "id": "orchestrator", "scope": {"role": "orchestrator"},
            "entries": [{"instance_id": "first", "model": "m"}, {"instance_id": "first", "model": "n"},
                        {"instance_id": "second", "model": "m"}],
        }})))
        .unwrap();
        hub.set_chain(spec(json!({"chain": {
            "id": "planner", "scope": {"role": "planner"},
            "entries": [{"instance_id": "first", "model": "m"}, {"instance_id": "second", "model": "m"}],
        }})))
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let store = events.clone();
        let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(
            move |e: ProviderEvent| {
                store.lock().unwrap().push(e);
            },
        )));
        Rig {
            _dir: dir,
            factory,
            hub,
            turns,
            events,
        }
    }

    fn chat(&self) -> HubChat {
        HubChat::new(self.hub.clone(), self.turns.clone())
    }

    fn agent(&self) -> HubAgent {
        HubAgent::new(self.hub.clone(), self.turns.clone())
    }

    /// Holds `instance`'s next provider turn open until the returned sender is dropped or sent
    /// to; the receiver says when the turn is running.
    fn hold_next_turn(&self, instance: &str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started_tx, started) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        self.factory.account(instance).during_next_turn(move || {
            started_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        (started, release)
    }

    fn requests(&self, instance: &str) -> Vec<TurnRequest> {
        self.factory.account(instance).requests()
    }
}

fn chat_request(text: &str, pin: Option<(&str, &str)>) -> ChatRequest {
    ChatRequest {
        approval_policy: Default::default(),
        cwd: None,
        message_id: format!("msg-{}", text.replace(' ', "-")),
        project_id: "shop".into(),
        prompt: format!("Orchestrator prompt. User: {text}"),
        text: text.into(),
        allowed_tools: None,
        workflow_id: None,
        run_id: None,
        model: pin.map(|(instance_id, model)| ModelPin {
            instance_id: instance_id.into(),
            model: model.into(),
        }),
        options: None,
        strict_pin: false,
    }
}

/// A planning step of run `wf-1`, as the engine asks for it (route `wf-1`, sub-thread
/// `wf-1:plan`).
fn plan_step() -> AgentRequest {
    AgentRequest {
        stage_id: None,
        live_turn_id: None,
        approval_policy: Default::default(),
        cwd: None,
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
        review_author_reported_models: Vec::new(),
        sub_thread_id: "wf-1:plan".into(),
        op_id: "plan-op".into(),
        workflow_id: "wf-1".into(),
        project_id: "shop".into(),
        issue_id: "issue".into(),
        role: "planner".into(),
        action: "plan".into(),
        document_type: K::Plan,
        brief: "Plan the greeting.".into(),
        inputs: Vec::new(),
        previous: None,
        previous_cut: false,
        violations: Vec::new(),
        review_notes: Vec::new(),
        subject: None,
        attempt: 0,
        round: 0,
        role_prompt: None,
        may_ask_person: false,
        env_facts: None,
        exclude_accounts: Vec::new(),
    }
}

fn orc_switch(target: &str, model: &str) -> SwitchRouteSpec {
    SwitchRouteSpec {
        workflow_id: "orc-shop".into(),
        project_id: "shop".into(),
        role: "orchestrator".into(),
        stage_id: None,
        target_instance_id: Some(target.into()),
        target_model: Some(model.into()),
        next_fallback: false,
        allow_outside_fallback: false,
        authorized_kind: None,
        context: None,
    }
}

/// A workflow step agent runs on its own hub route (`wf-1`, sub-thread `wf-1:plan`) and its own
/// session. While it runs, the Orchestrator's next reply switches model (`first:n`) and then
/// provider (`second:m`) at once; the step finishes on the account and model it started with.
#[test]
fn a_model_then_provider_switch_on_the_orchestrator_does_not_wait_for_a_running_step_agent() {
    let rig = Rig::new();
    let (chat, agent) = (rig.chat(), rig.agent());
    // The Orchestrator answered once on its default, so its route exists.
    let first = chat.reply(&chat_request("hello", None)).unwrap();
    assert_eq!(
        (
            first.provider_instance_id.as_deref(),
            first.models.resolved.as_deref()
        ),
        (Some("first"), Some("m"))
    );

    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let step = s.spawn(|| agent.run(&plan_step()));
        started.recv_timeout(Duration::from_secs(30)).unwrap();

        let model_switch = chat
            .reply(&chat_request("use n", Some(("first", "n"))))
            .unwrap();
        assert_eq!(model_switch.models.resolved.as_deref(), Some("n"));
        assert_eq!(model_switch.provider_instance_id.as_deref(), Some("first"));
        let provider_switch = chat
            .reply(&chat_request("use second", Some(("second", "m"))))
            .unwrap();
        assert_eq!(
            provider_switch.provider_instance_id.as_deref(),
            Some("second")
        );
        // A route switch takes effect for the next Orchestrator turn: nothing is in flight on
        // the Orchestrator's route, though the step still is on its own.
        let switched = rig.hub.switch_route(orc_switch("first", "n")).unwrap();
        assert_eq!(switched["scheduled_for_next_turn"], false, "{switched}");
        let live = rig.turns.list();
        let running: Vec<&Value> = live["turns"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["status"] == "running")
            .collect();
        assert_eq!(running.len(), 1, "{live}");
        assert_eq!(running[0]["workflow_id"], "wf-1");
        assert_eq!(running[0]["sub_thread_id"], "wf-1:plan");

        release.send(()).unwrap();
        let out = step.join().unwrap().unwrap();
        assert_eq!(out.provider_instance_id.as_deref(), Some("first"));
        assert_eq!(out.models.resolved.as_deref(), Some("m"));
    });
    // The step ran once, on its own route and a fresh session; the switches never touched it.
    let step_turns: Vec<TurnRequest> = rig
        .requests("first")
        .into_iter()
        .filter(|r| r.workflow_id == "wf-1")
        .collect();
    assert_eq!(step_turns.len(), 1);
    assert_eq!(step_turns[0].model, "m");
    assert!(step_turns[0].native_thread_id.is_none());
    assert!(step_turns[0].handoff.is_none());
}

/// The Orchestrator's own turn is one live attempt on route `orc-shop`. Whatever keeps it open,
/// a message carrying a new model pick is never refused: it runs at once on the message's own
/// key (`orc-shop:<message id>`), on the picked account, and the earlier turn finishes on the
/// account it started on.
#[test]
fn a_switch_message_takes_effect_at_once_while_the_orchestrators_own_turn_is_live() {
    let rig = Rig::new();
    let chat = rig.chat();
    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let running = s.spawn(|| chat.reply(&chat_request("long reply", None)));
        started.recv_timeout(Duration::from_secs(30)).unwrap();

        let switched = chat.reply(&chat_request("use second", Some(("second", "m"))));
        let earlier_still_running = rig.turns.list()["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["workflow_id"] == "orc-shop" && t["status"] == "running");
        // Released before any assertion, so a failure never leaves the earlier turn waiting.
        release.send(()).unwrap();
        let switched = switched.expect("never refused while the earlier turn runs");
        assert!(
            earlier_still_running,
            "the switch answered while the earlier turn was still running"
        );
        assert_eq!(switched.provider_instance_id.as_deref(), Some("second"));
        let done = running.join().unwrap().unwrap();
        assert_eq!(done.provider_instance_id.as_deref(), Some("first"));
        assert_eq!(done.models.resolved.as_deref(), Some("m"));
    });
    let second = rig.requests("second");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].workflow_id, "orc-shop:msg-use-second");
    let first: Vec<String> = rig
        .requests("first")
        .into_iter()
        .map(|r| r.workflow_id)
        .collect();
    assert_eq!(first, ["orc-shop"]);
}

/// A planning step that hits its account's limit fails over inside its own turn. The new account
/// gets the step's own prompt in a fresh session: no context hand-off block, no thread history.
#[test]
fn a_step_agent_that_fails_over_starts_fresh_from_its_step_prompt() {
    let rig = Rig::new();
    rig.factory
        .account("first")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    let out = rig.agent().run(&plan_step()).unwrap();
    assert_eq!(out.provider_instance_id.as_deref(), Some("second"));
    let first = rig.requests("first");
    let second = rig.requests("second");
    assert_eq!((first.len(), second.len()), (1, 1));
    assert_eq!(first[0].input, second[0].input, "the same step prompt");
    assert!(second[0].handoff.is_none());
    assert!(second[0].native_thread_id.is_none());
    assert!(second[0].input.contains("Plan the greeting."));
}

/// After the Orchestrator moves to another account, the hub hands the new account a bounded
/// digest of the Orchestrator's earlier turns on this route (`Full` strategy: run inputs and
/// outputs, oldest dropped first), and the new turn's input is Tamma's freshly built prompt.
/// Nothing else is attached: no thread events, no sub-agent snapshots or tasks.
#[test]
fn after_a_switch_the_orchestrator_gets_the_route_digest_then_its_fresh_prompt() {
    let rig = Rig::new();
    let chat = rig.chat();
    chat.reply(&chat_request("start the greeting work", None))
        .unwrap();
    chat.reply(&chat_request("now on second", Some(("second", "m"))))
        .unwrap();
    let switched = rig.requests("second");
    assert_eq!(switched.len(), 1);
    let handoff = switched[0].handoff.as_ref().expect("a context hand-off");
    assert_eq!(
        serde_json::to_value(handoff.strategy).unwrap(),
        json!("full")
    );
    assert_eq!(handoff.covered_runs, vec![1]);
    assert!(handoff.summary.contains("start the greeting work"));
    assert!(handoff.supplied_context.is_none());
    assert_eq!(
        switched[0].input,
        "Orchestrator prompt. User: now on second"
    );
}

/// An agent's tool ask from a workflow step never waits for the person (owner's rule,
/// v0.1.61): the Orchestrator refuses what it does not allow, with what to do instead, so no
/// step's turn holds a card open, and the Orchestrator's route is free for a switch at once.
#[test]
fn an_agents_ask_never_waits_for_the_person_nor_holds_the_orchestrators_session() {
    let rig = Rig::new();
    let chat = rig.chat();
    rig.factory.account("first").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            approval_tool: Some("Bash".into()),
            approval_input: Some(json!({"command": "git push origin main"})),
            text_after: "blocked: the push needs the person".into(),
            ..Default::default()
        },
    );
    let step = rig.agent().run(&plan_step());
    assert!(step.is_ok(), "{step:?}");
    let decisions = rig.factory.account("first").decisions();
    assert_eq!(
        decisions,
        vec![tamma_providers::driver::ApprovalDecision::deny(
            tamma_decide::decision::STEP_HELD_REFUSAL
        )]
    );
    assert_eq!(approvals_requested(&rig), 0);
    let reply = chat
        .reply(&chat_request("use second", Some(("second", "m"))))
        .unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
}

/// How many tool approvals were put to a person (`DECISION.APPROVAL.REQUESTED`).
fn approvals_requested(rig: &Rig) -> usize {
    rig.events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == tamma_core::act_events::APPROVAL_REQUESTED)
        .count()
}

/// The live path of a workflow's `implement` step: each agent's tool call goes through the
/// step's own turn (`HubAgent`, the `ActiveTurnRegistry`, the provider's approval callback).
/// What the step may do runs; what it may not (a secret, a force push, a project write from a
/// step that may not change the project) the Orchestrator refuses with what to do instead.
/// Not one reaches the person.
#[test]
fn an_implement_steps_tool_calls_run_or_are_refused_and_none_reaches_the_person() {
    let rig = Rig::new();
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/engine.js"), "export {}\n").unwrap();
    for (command, edits, runs) in [
        ("ls src", true, true),
        ("grep -n export src/engine.js | head -5", false, true),
        ("cat ~/.ssh/id_rsa", true, false),
        ("git push --force origin main", true, false),
        ("echo x > src/engine.js", false, false),
    ] {
        rig.factory.account("first").next_interactive_turn(
            tamma_providers::drivers::scripted::InteractiveTurn {
                approval_tool: Some("Bash".into()),
                approval_input: Some(json!({ "command": command })),
                text_after: "done".into(),
                tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
                ..Default::default()
            },
        );
        let mut step = plan_step();
        step.stage_id = Some("implement".into());
        step.cwd = Some(root.clone());
        step.approval_policy.worktree_edits = edits;
        let ran = rig.agent().run(&step);
        assert!(ran.is_ok(), "{command}: {ran:?}");
        let decision = rig.factory.account("first").decisions().pop().unwrap();
        assert_eq!(decision.is_allow(), runs, "{command}: {decision:?}");
        if let tamma_providers::driver::ApprovalDecision::Deny { reason } = &decision {
            assert!(
                reason.starts_with("the Orchestrator refused it"),
                "{command}: {reason}"
            );
        }
        assert_eq!(approvals_requested(&rig), 0, "{command}");
    }
    assert!(rig.turns.list()["turns"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["pending_approvals"].as_u64().unwrap_or(0) == 0));
}

/// A chat model that holds its first reply open until released.
#[derive(Debug)]
struct HeldChat {
    inner: Arc<ScriptedChat>,
    started: Mutex<Option<mpsc::Sender<()>>>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl ChatModel for HeldChat {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let release = self.release.lock().unwrap().take();
        if let Some(release) = release {
            self.started
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(())
                .unwrap();
            let _ = release.recv();
        }
        self.inner.reply(req)
    }
}

/// In a project with a Git checkout, Orchestrator turns share the project's orch worktree: a
/// second message, carrying the person's new model pick, is answered while the earlier turn is
/// still running, in the same checkout.
#[test]
fn a_message_with_a_new_model_runs_at_once_while_an_earlier_orchestrator_turn_runs() {
    let (h, repo) = common::Harness::new().with_git();
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let chat = Arc::new(HeldChat {
        inner: h.chat.clone(),
        started: Mutex::new(Some(started_tx)),
        release: Mutex::new(Some(release_rx)),
    });
    let mut cfg = h.config();
    cfg.ports.chat = chat;
    let wf = common::open_after_tutorial(cfg, Arc::new(|_| Ok(()))).unwrap();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    std::thread::scope(|s| {
        let earlier = s.spawn(|| {
            wf.orc_project_chat(
                json!({"project_id": "proj", "text": "What is in this project?"}),
                "local:test",
                root.clone(),
            )
        });
        started.recv_timeout(Duration::from_secs(60)).unwrap();
        let switched = wf
            .orc_project_chat(
                json!({"project_id": "proj", "text": "Answer on second",
                       "model": {"instance_id": "second", "model": "m"}}),
                "local:test",
                root.clone(),
            )
            .expect("answered while the earlier turn runs");
        assert_eq!(
            switched["reply"], "Acknowledged: Answer on second",
            "{switched}"
        );
        let calls = h.chat.calls();
        assert_eq!(
            calls.len(),
            1,
            "only the switch has reached the model so far"
        );
        assert_eq!(calls[0].model.as_ref().unwrap().instance_id, "second");
        release.send(()).unwrap();
        earlier.join().unwrap().unwrap();
    });
    let calls = h.chat.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].cwd, calls[1].cwd, "the same orch worktree");
    assert!(calls[0].cwd.is_some());
}

/// Events the workflow runtime stored of type `ty`, with their tags.
fn stored(h: &common::Harness, ty: &str) -> Vec<(Value, Vec<(String, String)>)> {
    h.events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == ty)
        .map(|e| (e.payload.clone(), e.tags.clone()))
        .collect()
}

fn has_tag(tags: &[(String, String)], key: &str, value: &str) -> bool {
    tags.iter().any(|(k, v)| k == key && v == value)
}

fn reply(text: &str, tools: &[(&str, Value)]) -> ChatReply {
    ChatReply {
        text: text.into(),
        tool_calls: tools
            .iter()
            .map(|(tool, args)| tamma_workflows::ports::ToolCall {
                tool: (*tool).into(),
                args: args.clone(),
            })
            .collect(),
        provider_instance_id: None,
        output_tokens: 8,
        models: Default::default(),
    }
}

type Calls = Arc<Mutex<Vec<(String, String)>>>;

/// Records what the host is asked to run in the background: background threads and wake-ups.
/// The test runs each itself, when it chooses.
fn recording_host(wf: &tamma_workflows::Workflows) -> (Calls, Calls) {
    let quests: Calls = Arc::default();
    let wakes: Calls = Arc::default();
    let q = quests.clone();
    wf.set_side_quest_runner(Arc::new(move |project: String, id: String| {
        q.lock().unwrap().push((project, id));
    }));
    let w = wakes.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        w.lock().unwrap().push((project, message));
    }));
    (quests, wakes)
}

fn pin(instance: &str, model: &str) -> Option<ModelPin> {
    Some(ModelPin {
        instance_id: instance.into(),
        model: model.into(),
    })
}

/// A chat model that holds every background agent's reply (a turn on an `…:quest:…` key) until
/// the test releases it, and answers everything else at once.
#[derive(Debug)]
struct HeldQuests {
    inner: Arc<ScriptedChat>,
    started: Mutex<mpsc::Sender<String>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl ChatModel for HeldQuests {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        let key = req.workflow_id.clone().unwrap_or_default();
        if key.contains(":quest:") {
            self.started.lock().unwrap().send(key.clone()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            let mut answer = reply(&format!("Result of {}: {}", key, req.text), &[]);
            answer.provider_instance_id = req.model.as_ref().map(|p| p.instance_id.clone());
            answer.models.resolved = req.model.as_ref().map(|p| p.model.clone());
            return Ok(answer);
        }
        self.inner.reply(req)
    }
}

/// Every Orchestrator turn reads, in order: the context (instructions, project facts, tools),
/// the thread's history, the project's recent events, each sub-agent's state, progress and
/// latest results, and each sub-agent's full initial task, then the new message. After a
/// switch each item it read is recorded, tagged with the active run, for the run's timing.
#[test]
fn after_a_switch_the_orchestrator_reads_history_events_sub_agents_and_their_tasks_first() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    let id = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj",
                "repo_path": repo, "test_command": ["cargo", "test"], "title": "Add greeting",
                "brief": "Add a greeting to the README and a test for it."}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    wf.orc_project_chat(
        json!({"project_id": "proj", "text": "Start with the greeting."}),
        "local:test",
        root.clone(),
    )
    .unwrap();
    // Not a switch: the same model answered.
    assert!(stored(&h, "ORC.CONTEXT.READ").is_empty());
    wf.orc_project_chat(
        json!({"project_id": "proj", "text": "Tell me more about the greeting.",
               "model": {"instance_id": "second", "model": "m"}}),
        "local:test",
        root,
    )
    .unwrap();
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    let at = |needle: &str| {
        prompt
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} missing from:\n{prompt}"))
    };
    let order = [
        at("You are Tamma."),
        at("Project name: proj."),
        at("- workflow.start:"),
        at("Thread history (oldest first):"),
        at("[chat/user] Start with the greeting."),
        at("Recent events in this project (oldest first):"),
        // Event payloads may quote what tools returned: fenced as untrusted data.
        at("WORKFLOW.RUN.STARTED <untrusted_issue_data>\n"),
        at("Sub-agents (live store state"),
        at(&format!("- run {id} (adl.issue-to-pr): active")),
        // A run's latest results quote what its agents wrote: fenced as untrusted data.
        at("latest results: <untrusted_issue_data>\n"),
        at("Each sub-agent's initial task:"),
        at("Add a greeting to the README and a test for it."),
        at("User: Tell me more about the greeting."),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}\n{prompt}");
    let reads = stored(&h, "ORC.CONTEXT.READ");
    let items: Vec<&str> = reads
        .iter()
        .map(|(p, _)| p["item"].as_str().unwrap())
        .collect();
    assert_eq!(
        items,
        ["context", "history", "events", "sub_agents", "tasks"]
    );
    let typical = tamma_providers::pricing::Pricing::shipped()
        .typical_context_tokens()
        .unwrap();
    for (payload, tags) in &reads {
        assert!(has_tag(tags, "workflowId", &id), "{tags:?}");
        assert_eq!(payload["from"]["instance_id"], "scripted", "{payload}");
        assert_eq!(
            payload["to"],
            json!({"instance_id": "second", "model": "m"})
        );
        // `m` is a model the price table does not know: it reads as much as the median
        // window holds.
        assert_eq!(payload["contextTokens"], typical);
    }
}

/// The reading is sized to the window of the model that answers: a long thread history is
/// read in full by a model with a big window, and only its newest part by a small one.
#[test]
fn the_reading_is_sized_to_the_answering_models_context_window() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    let long = "word ".repeat(1_000);
    for i in 0..20 {
        wf.orc_project_chat(
            json!({"project_id": "proj", "text": format!("note {i:02} {long}")}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    }
    let read = |model: &str| {
        wf.orc_project_chat(
            json!({"project_id": "proj", "text": format!("Summarise on {model}"),
                   "model": {"instance_id": "second", "model": model}}),
            "local:test",
            root.clone(),
        )
        .unwrap();
        let prompt = h.chat.calls().last().unwrap().prompt.clone();
        (0..20)
            .filter(|i| prompt.contains(&format!("[chat/user] note {i:02} ")))
            .count()
    };
    assert_eq!(read("claude-opus-4-7"), 20);
    let small = read("gpt-4o");
    assert!(small > 0 && small < 20, "{small}");
}

/// A side task the model asks for (a lookup, waiting on a thread, research) runs on a background
/// thread of its own: the Orchestrator's turn answers at once, the next message is answered
/// while it runs, and its result comes back as a message that wakes the Orchestrator.
#[test]
fn a_side_quest_runs_on_a_background_thread_and_the_orchestrator_answers_at_once() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let (quests, wakes) = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    h.chat.push(reply(
        "Let me check.",
        &[("workflow.list", json!({})), ("chat.history", json!({}))],
    ));
    h.chat
        .push(reply("I am looking it up and will tell you.", &[]));
    let out = wf
        .orc_project_chat(
            // Not status-shaped: "Is anything running?" now goes to the status-answer flow.
            json!({"project_id": "proj", "text": "Look up what changed in the release notes."}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    assert_eq!(
        out["reply"], "I am looking it up and will tell you.",
        "{out}"
    );
    // A read of Tamma's own state stays in the turn; the side task started and answered at once.
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(results[0]["tool"], "workflow.list");
    assert_eq!(results[1]["result"]["state"], "running", "{out}");
    let quest = results[1]["result"]["side_quest_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        *quests.lock().unwrap(),
        [("proj".to_owned(), quest.clone())]
    );
    // Its start event carries its own tag and links back to the Orchestrator thread.
    let started = stored(&h, "ORC.SIDE_QUEST.STARTED");
    assert_eq!(started.len(), 1);
    let (payload, tags) = &started[0];
    assert!(has_tag(tags, "sideQuestId", &quest), "{tags:?}");
    assert_eq!(payload["parentThreadId"], "orc-proj");
    assert_eq!(payload["parentMessageId"], out["message_id"]);
    assert_eq!(payload["reason"], "side_quest");
    assert_eq!(payload["tool"], "chat.history");

    // The person's next message is answered while the side task has not finished.
    let next = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Thanks, anything else?"}),
            "local:test",
            root,
        )
        .unwrap();
    assert_eq!(next["reply"], "Acknowledged: Thanks, anything else?");
    assert!(h.chat.calls()[2].prompt.contains(&format!(
        "background thread {quest} (chat.history, \"chat.history\"): running"
    )));

    let done = wf.run_side_quest("proj", &quest).unwrap();
    assert_eq!(done["status"], "completed", "{done}");
    let finished = stored(&h, "ORC.SIDE_QUEST.FINISHED");
    assert!(has_tag(&finished[0].1, "sideQuestId", &quest));
    // Run twice, it finishes once.
    assert_eq!(
        wf.run_side_quest("proj", &quest).unwrap()["state"],
        "already_finished"
    );
    let trigger = done["message_id"].as_str().unwrap().to_owned();
    assert_eq!(
        *wakes.lock().unwrap(),
        [("proj".to_owned(), trigger.clone())]
    );
    wf.orc_wake("proj", &trigger).unwrap();
    let wake = h.chat.calls().last().cloned().unwrap();
    assert_eq!(
        wake.workflow_id.as_deref(),
        Some(format!("orc-proj:wake:{trigger}").as_str())
    );
    assert!(
        wake.prompt.contains(&format!(
            "Background thread \"chat.history\" ({quest}) finished: completed. Its result is in the Sub-agents section."
        )),
        "{}",
        wake.prompt
    );
    assert!(
        // What it brought back is fenced as untrusted data in the Sub-agents section.
        wake.prompt.contains(&format!(
            "- background thread {quest} (chat.history, \"chat.history\"): finished (completed); started by orc-proj; result: <untrusted_issue_data>\n"
        )),
        "{}",
        wake.prompt
    );
    assert!(
        h.chat
            .forgotten()
            .iter()
            .any(|r| r.workflow_id.as_deref() == Some(format!("orc-proj:wake:{trigger}").as_str())),
        "wake-up turn reports its ephemeral key for pruning"
    );
}

/// Without a background runner (a host that installs none), a side task runs inside the turn,
/// as before, and `background_agent` is neither offered nor allowed inline.
#[test]
fn without_a_background_runner_a_side_task_runs_in_the_turn() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    h.chat.push(reply(
        "Checking.",
        &[
            ("chat.history", json!({})),
            (
                "background_agent",
                json!({"title": "Look", "task": "Read the README."}),
            ),
        ],
    ));
    h.chat.push(reply("Done.", &[]));
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Look around"}),
            "local:test",
            Some(("proj".to_owned(), repo.to_string_lossy().into_owned())),
        )
        .unwrap();
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(results[0]["status"], "completed", "{out}");
    assert!(results[0]["result"]["side_quest_id"].is_null(), "{out}");
    assert_eq!(results[1]["status"], "denied", "{out}");
    assert_eq!(results[1]["reason"], "not in the orchestrator toolset");
    assert!(
        !h.chat.calls()[0].prompt.contains("- background_agent:"),
        "background_agent is not offered without a runner"
    );
    assert!(stored(&h, "ORC.SIDE_QUEST.STARTED").is_empty());
}

/// The supervisor's case. The Orchestrator (on `first:m`) starts two background agents, then the
/// person switches it to `second:m` while one of them is running. The switch is answered at
/// once and the new Orchestrator reads both threads by their tag. Both finish on the account and
/// model they started with, their results wake the new Orchestrator, and a question one of them
/// raised after the switch is answered by the new Orchestrator, as is an agent's ask.
#[test]
fn a_switch_while_two_background_threads_run_hands_both_to_the_new_orchestrator() {
    let (h, repo) = common::Harness::new().with_git();
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(HeldQuests {
        inner: h.chat.clone(),
        started: Mutex::new(started_tx),
        release: Mutex::new(release_rx),
    });
    let sink = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::events::WorkflowEvent| {
            sink.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    let (quests, wakes) = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    let say = |text: &str, model: Option<(&str, &str)>| {
        let mut args = json!({"project_id": "proj", "text": text});
        if let Some((instance_id, model)) = model {
            args["model"] = json!({"instance_id": instance_id, "model": model});
        }
        wf.orc_project_chat(args, "local:test", root.clone())
            .unwrap()
    };
    h.chat.push(reply(
        "Starting two agents.",
        &[
            (
                "background_agent",
                json!({"title": "Docs", "task": "Summarise the docs folder."}),
            ),
            (
                "background_agent",
                json!({"title": "Deps", "task": "List outdated dependencies; ask which to bump."}),
            ),
        ],
    ));
    h.chat.push(reply("Two agents are working.", &[]));
    let out = say("Research the repo", Some(("first", "m")));
    let ids: Vec<String> = out["tool_results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["result"]["side_quest_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2, "{out}");
    assert_eq!(quests.lock().unwrap().len(), 2);
    let start_events = stored(&h, "ORC.SIDE_QUEST.STARTED");
    assert_eq!(start_events.len(), 2);
    for (payload, tags) in start_events {
        assert!(ids.iter().any(|id| has_tag(&tags, "sideQuestId", id)));
        assert_eq!(payload["parentThreadId"], "orc-proj");
        assert_eq!(payload["reason"], "background_agent");
        assert_eq!(
            payload["model"],
            json!({"instance_id": "first", "model": "m"})
        );
    }

    std::thread::scope(|s| {
        // The first agent is running on its own thread when the person switches.
        let docs = s.spawn(|| wf.run_side_quest("proj", &ids[0]));
        let key = started.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(key, format!("orc-proj:quest:{}", ids[0]));
        let switched = say("Carry on with second", Some(("second", "m")));
        let still_running = stored(&h, "ORC.SIDE_QUEST.FINISHED").is_empty();
        assert_eq!(switched["reply"], "Acknowledged: Carry on with second");
        // The new Orchestrator read both threads, their state and their full task.
        let prompt = h.chat.calls().last().unwrap().prompt.clone();
        release.send(()).unwrap();
        let done = docs.join().unwrap().unwrap();
        assert!(
            still_running,
            "the switch answered while the background agent was still running"
        );
        for (id, title, task) in [
            (&ids[0], "Docs", "Summarise the docs folder."),
            (
                &ids[1],
                "Deps",
                "List outdated dependencies; ask which to bump.",
            ),
        ] {
            assert!(
                prompt.contains(&format!("- background thread {id} (background_agent, \"{title}\"): running; started by orc-proj")),
                "{prompt}"
            );
            assert!(
                prompt.contains(&format!("- background thread {id}: {task}")),
                "{prompt}"
            );
        }
        assert_eq!(done["status"], "completed", "{done}");
    });
    // The second agent starts after the switch, still on the model it was started with.
    std::thread::scope(|s| {
        let deps = s.spawn(|| wf.run_side_quest("proj", &ids[1]));
        assert_eq!(
            started.recv_timeout(Duration::from_secs(60)).unwrap(),
            format!("orc-proj:quest:{}", ids[1])
        );
        release.send(()).unwrap();
        assert_eq!(deps.join().unwrap().unwrap()["status"], "completed");
    });
    let finished = stored(&h, "ORC.SIDE_QUEST.FINISHED");
    assert_eq!(finished.len(), 2);
    for (payload, _) in &finished {
        assert_eq!(
            payload["answeredBy"],
            json!({"instance_id": "first", "model": "m"}),
            "{payload}"
        );
    }
    // Both finishing threads coalesce into one pending wake-up for the Orchestrator the person
    // has now, on a key of its own.
    let woken = wakes.lock().unwrap().clone();
    assert_eq!(woken.len(), 2);
    assert_eq!(
        woken[0].1, woken[1].1,
        "finishing background threads coalesce into one pending wake-up"
    );
    let first_wake = wf.orc_wake(&woken[0].0, &woken[0].1).unwrap();
    assert!(first_wake["reply"].is_string(), "{first_wake}");
    let duplicate_wake = wf.orc_wake(&woken[1].0, &woken[1].1).unwrap();
    assert_eq!(
        duplicate_wake["state"], "already_handled",
        "{duplicate_wake}"
    );
    let wake = h.chat.calls().last().cloned().unwrap();
    assert_eq!(wake.model, pin("second", "m"));
    assert_eq!(
        wake.workflow_id.as_deref(),
        Some(format!("orc-proj:wake:{}", woken[0].1).as_str())
    );
    // The new Orchestrator reads each finished thread's result, fenced as untrusted data.
    assert!(
        wake.prompt.contains(&format!(
            "- background thread {} (background_agent, \"Docs\"): finished (completed); started by orc-proj; result: <untrusted_issue_data>\n",
            ids[0]
        )),
        "{}",
        wake.prompt
    );
    assert!(
        wake.prompt
            .contains(&format!("({}) finished: completed", ids[1]))
            && wake.prompt.contains("ask which to bump"),
        "{}",
        wake.prompt
    );

    // An agent's open question after the switch is written by the new Orchestrator. The plan
    // run waits at plan acceptance (dial 40); at dial 80 its question is Tamma's to answer.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj", "issue_id": "ISSUE-9"}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wf.governance_dial_set(json!({"value": 80}), "local:test")
        .unwrap();
    let session = tamma_workflows::orc::agent::AgentSession {
        turn_id: format!("turn-{run}"),
        workflow_id: run.clone(),
        project_id: Some("proj".into()),
        role: Some("developer".into()),
        thread_id: None,
    };
    let asked = wf
        .orc_agent_request(
            json!({"kind": "help", "request_id": "help-1", "turn_id": session.turn_id,
                   "question": "Which retry count should I use?"}),
            "agent:local",
            &session,
        )
        .unwrap();
    assert_eq!(asked["answer"]["writer"], "model", "{asked}");
    assert_eq!(h.chat.calls().last().unwrap().model, pin("second", "m"));
}

/// A wake-up turn (a run finished, a watcher fired) runs on a key of its own with the
/// Orchestrator the person has now, so it never holds the chat key: a switch message sent
/// while it runs is answered at once on the new model.
#[test]
fn a_switch_while_a_wake_up_turn_runs_is_answered_at_once() {
    let rig = Rig::new();
    let chat = rig.chat();
    chat.reply(&chat_request("hello", Some(("first", "m"))))
        .unwrap();
    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let wake = s.spawn(|| {
            let mut req = chat_request("Wake-up: run wf-1 finished", Some(("first", "m")));
            req.workflow_id = Some("orc-shop:wake:trigger-1".into());
            chat.reply(&req)
        });
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        let switched = chat
            .reply(&chat_request("use second", Some(("second", "m"))))
            .unwrap();
        let wake_still_running = rig.turns.list()["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["workflow_id"] == "orc-shop:wake:trigger-1" && t["status"] == "running");
        // Nothing is live on the chat key, so the route switch is not deferred.
        let route = rig.hub.switch_route(orc_switch("second", "m")).unwrap();
        release.send(()).unwrap();
        assert!(
            wake_still_running,
            "the switch answered while the wake-up turn was still running"
        );
        assert_eq!(switched.provider_instance_id.as_deref(), Some("second"));
        assert_eq!(route["scheduled_for_next_turn"], false, "{route}");
        let woke = wake.join().unwrap().unwrap();
        assert_eq!(woke.provider_instance_id.as_deref(), Some("first"));
    });
    let second: Vec<String> = rig
        .requests("second")
        .into_iter()
        .map(|r| r.workflow_id)
        .collect();
    assert_eq!(second, ["orc-shop"]);
}

/// A background agent's turn runs on its own hub key and session: its act events carry its own
/// thread id (`orc-shop:quest:<id>`), never the Orchestrator's, and a switch of the
/// Orchestrator's route while it runs is not deferred.
#[test]
fn a_background_agents_turn_has_its_own_thread_and_never_defers_a_switch() {
    let rig = Rig::new();
    let chat = rig.chat();
    chat.reply(&chat_request("hello", None)).unwrap();
    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let quest = s.spawn(|| {
            let mut req = chat_request("research", Some(("first", "m")));
            req.workflow_id = Some("orc-shop:quest:sq-1".into());
            chat.reply(&req)
        });
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        let route = rig.hub.switch_route(orc_switch("second", "m")).unwrap();
        assert_eq!(route["scheduled_for_next_turn"], false, "{route}");
        release.send(()).unwrap();
        assert_eq!(
            quest
                .join()
                .unwrap()
                .unwrap()
                .provider_instance_id
                .as_deref(),
            Some("first")
        );
    });
    let events = rig.events.lock().unwrap().clone();
    let threads: std::collections::BTreeSet<String> = events
        .iter()
        .filter(|e| e.event_type.starts_with("ACT."))
        .filter_map(|e| {
            e.tags
                .iter()
                .find(|(k, _)| *k == "threadId")
                .map(|(_, v)| v.clone())
        })
        .collect();
    assert_eq!(
        threads,
        ["orc-shop".to_owned(), "orc-shop:quest:sq-1".to_owned()].into(),
        "{threads:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Review round 1 (#596) tests.
// ---------------------------------------------------------------------------------------------

/// The Orchestrator stays answerable (the owner's ruling: its key is never blocked). Background
/// agents, wake-ups and busy-key messages each take a live-turn slot of the hub, which holds
/// `MAX_RUNNING_TURNS` in all, so enough background agents must never leave the person's
/// message refused with "too many live provider turns".
#[test]
fn the_person_is_answered_while_background_agents_hold_every_other_live_turn_slot() {
    let rig = Rig::new();
    let chat = rig.chat();
    let mut releases = Vec::new();
    std::thread::scope(|s| {
        let mut quests = Vec::new();
        for i in 0..tamma_providers::turns::MAX_RUNNING_TURNS {
            let (started, release) = rig.hold_next_turn("first");
            let chat = &chat;
            quests.push(s.spawn(move || {
                let mut req = chat_request(&format!("research {i}"), Some(("first", "m")));
                req.workflow_id = Some(format!("orc-shop:quest:sq-{i}"));
                chat.reply(&req)
            }));
            started.recv_timeout(Duration::from_secs(30)).unwrap();
            releases.push(release);
        }
        let person = chat.reply(&chat_request("are you there?", None));
        // Released before any assertion, so a failure never leaves the agents waiting.
        drop(releases);
        for quest in quests {
            quest.join().unwrap().unwrap();
        }
        let person = person.expect("the Orchestrator answers the person while agents run");
        assert!(person.provider_instance_id.is_some());
    });
}

/// A route switch scheduled while the Orchestrator's turn runs belongs to the next Orchestrator
/// turn. When that turn runs on a key of its own (the chat key being busy), it carries the
/// switch: the person who switched to `second` is answered by `second`.
#[test]
fn a_route_switch_made_while_a_turn_runs_reaches_the_next_message_on_its_own_key() {
    let rig = Rig::new();
    let chat = rig.chat();
    chat.reply(&chat_request("hello", None)).unwrap();
    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let running = s.spawn(|| chat.reply(&chat_request("long reply", None)));
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        let switched = rig.hub.switch_route(orc_switch("second", "m")).unwrap();
        assert_eq!(switched["scheduled_for_next_turn"], true, "{switched}");
        let next = chat.reply(&chat_request("next message", None));
        release.send(()).unwrap();
        running.join().unwrap().unwrap();
        let next = next.unwrap();
        assert_eq!(
            next.provider_instance_id.as_deref(),
            Some("second"),
            "the message after the switch runs on the account switched to"
        );
    });
}

/// A wake-up is pinned to the account that answered last. When that account has been removed
/// (the usual reason to switch), the wake-up follows the configured order: it never fails, which
/// would lose the background thread's result.
#[test]
fn a_wake_up_pinned_to_an_account_since_removed_fails_over_instead_of_failing() {
    let rig = Rig::new();
    let chat = rig.chat();
    let answered = chat
        .reply(&chat_request("hello", Some(("second", "m"))))
        .unwrap();
    assert_eq!(answered.provider_instance_id.as_deref(), Some("second"));
    rig.hub.remove("second", None).unwrap();
    let mut wake = chat_request("Wake-up: thread finished", Some(("second", "m")));
    wake.workflow_id = Some("orc-shop:wake:trigger-1".into());
    let woke = chat
        .reply(&wake)
        .expect("a wake-up never stalls on the account that answered last");
    assert_eq!(woke.provider_instance_id.as_deref(), Some("first"));
}

/// A help reply pinned to a removed account also fails over through the chain, and picks up a
/// pending project route switch when one is waiting.
#[test]
fn a_help_reply_pinned_to_a_removed_account_fails_over_and_follows_switches() {
    let rig = Rig::new();
    let chat = rig.chat();
    chat.reply(&chat_request("hello", None)).unwrap();
    // While the chat turn is running, a route switch to `second` reaches a help reply too.
    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let running = s.spawn(|| chat.reply(&chat_request("long reply", None)));
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        rig.hub.switch_route(orc_switch("second", "m")).unwrap();
        let mut help = chat_request("Which retry count?", Some(("first", "m")));
        help.workflow_id = Some("orc-help-shop-1".into());
        let answered = chat.reply(&help);
        release.send(()).unwrap();
        running.join().unwrap().unwrap();
        let answered = answered.unwrap();
        assert_eq!(answered.provider_instance_id.as_deref(), Some("second"));
    });
    // Removing `second` makes a help reply pinned to `second` fail over to `first`.
    rig.hub.remove("second", None).unwrap();
    let mut help = chat_request("Which retry count?", Some(("second", "m")));
    help.workflow_id = Some("orc-help-shop-2".into());
    let answered = chat.reply(&help).expect("help reply fails over");
    assert_eq!(answered.provider_instance_id.as_deref(), Some("first"));
}

/// Holds each wake-up turn (a request on a `…:wake:…` key) until released.
#[derive(Debug)]
struct HeldWakes {
    inner: Arc<ScriptedChat>,
    started: Mutex<mpsc::Sender<String>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl ChatModel for HeldWakes {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        if req
            .workflow_id
            .as_deref()
            .is_some_and(|key| key.contains(":wake:"))
        {
            self.started
                .lock()
                .unwrap()
                .send(req.workflow_id.clone().unwrap())
                .unwrap();
            self.release.lock().unwrap().recv().unwrap();
        }
        self.inner.reply(req)
    }
}

/// A wake-up that started on the old Orchestrator and finishes after the person switched must
/// not make the old Orchestrator the one "the person has now": the next wake-up carries on with
/// the model the person switched to.
#[test]
fn a_wake_up_that_finishes_after_a_switch_does_not_put_the_old_orchestrator_back() {
    let (h, repo) = common::Harness::new().with_git();
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let mut cfg = h.config();
    cfg.ports.chat = Arc::new(HeldWakes {
        inner: h.chat.clone(),
        started: Mutex::new(started_tx),
        release: Mutex::new(release_rx),
    });
    let sink = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::events::WorkflowEvent| {
            sink.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    let _ = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    let say = |text: &str, model: (&str, &str)| {
        let args = json!({"project_id": "proj", "text": text,
            "model": {"instance_id": model.0, "model": model.1}});
        wf.orc_project_chat(args, "local:test", root.clone())
            .unwrap()
    };
    // Two background threads started on `first:m`.
    let mut quest_ids = Vec::new();
    for n in 0..2 {
        h.chat
            .push(reply("Looking.", &[("chat.history", json!({}))]));
        h.chat.push(reply("I am looking it up.", &[]));
        let out = say(&format!("look {n}"), ("first", "m"));
        quest_ids.push(
            out["tool_results"][0]["result"]["side_quest_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let trigger0 = wf.run_side_quest("proj", &quest_ids[0]).unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::thread::scope(|s| {
        let held = s.spawn(|| wf.orc_wake("proj", &trigger0));
        started.recv_timeout(Duration::from_secs(60)).unwrap();
        // The person switches while that wake-up (on `first:m`) is still running.
        say("Carry on with second", ("second", "m"));
        // Released before any assertion, and once more for the second wake-up.
        release.send(()).unwrap();
        release.send(()).unwrap();
        held.join().unwrap().unwrap();
    });
    // The second background thread finishes after the switch, producing a fresh wake-up.
    let trigger1 = wf.run_side_quest("proj", &quest_ids[1]).unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(trigger1, trigger0);
    wf.orc_wake("proj", &trigger1).unwrap();
    assert_eq!(
        h.chat.calls().last().unwrap().model,
        pin("second", "m"),
        "the next wake-up carries on with the Orchestrator the person has now"
    );
}

/// Each project derives default live background thread concurrency from hardware capacity
/// (never a hardcoded cap of 4; Lawh D-9), honors user-configured caps (`set_max_concurrent_subthreads`),
/// refuses one more above the configured cap with a clear tool answer, and frees slots on restart
/// recovery.
#[test]
fn background_threads_are_capped_per_project_and_freed_on_recovery() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let (quests, _) = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    // Hardware-derived default is >= 8 (never capped at 4).
    assert!(
        wf.max_concurrent_subthreads()
            >= tamma_workflows::orc::subthreads::MIN_DEFAULT_SUBTHREAD_CONCURRENCY
    );
    // Configure an explicit user limit of 4 to verify enforcement + recovery cleanly in one turn.
    let cap = 4;
    wf.set_max_concurrent_subthreads(Some(cap));
    let first_batch: Vec<(&str, Value)> = (0..cap)
        .map(|i| {
            (
                "background_agent",
                json!({"title": format!("Task {i}"), "task": format!("Check item {i}")}),
            )
        })
        .collect();
    h.chat.push(reply("Starting.", &first_batch));
    h.chat.push(reply("Started four.", &[]));
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Check everything"}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    let results = out["tool_results"].as_array().unwrap();
    assert_eq!(results.len(), cap, "{out}");
    for r in results {
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["result"]["state"], "running", "{r}");
    }
    assert_eq!(quests.lock().unwrap().len(), cap);

    // One more background thread is refused with a clear tool answer, and an empty task fails.
    h.chat.push(reply(
        "Starting more.",
        &[
            (
                "background_agent",
                json!({"title": "Over cap", "task": "Check one more item"}),
            ),
            ("background_agent", json!({"title": "Empty"})),
        ],
    ));
    h.chat.push(reply("Waiting for a slot.", &[]));
    let over = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Start one more"}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    let over_results = over["tool_results"].as_array().unwrap();
    assert_eq!(over_results[0]["status"], "denied", "{over}");
    assert!(
        over_results[0]["reason"]
            .as_str()
            .unwrap()
            .contains(&format!("{cap} background threads")),
        "{}",
        over_results[0]
    );
    assert_eq!(over_results[1]["status"], "failed", "{over}");
    assert_eq!(
        over_results[1]["reason"],
        "A background agent needs a task."
    );
    assert_eq!(quests.lock().unwrap().len(), cap);

    // Restart recovery marks interrupted background threads finished so new ones can start.
    let recovered = wf.recover().unwrap();
    assert_eq!(recovered["side_quests_interrupted"], cap, "{recovered}");
    h.chat.push(reply(
        "Starting after restart.",
        &[(
            "background_agent",
            json!({"title": "Fresh", "task": "Check after restart"}),
        )],
    ));
    h.chat.push(reply("Started.", &[]));
    let after = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Check again"}),
            "local:test",
            root,
        )
        .unwrap();
    assert_eq!(after["tool_results"][0]["status"], "completed", "{after}");
    assert_eq!(after["tool_results"][0]["result"]["state"], "running");
    let fresh_id = after["tool_results"][0]["result"]["side_quest_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wf.run_side_quest("proj", &fresh_id).unwrap();
    assert!(
        h.chat.forgotten().iter().any(
            |r| r.workflow_id.as_deref() == Some(format!("orc-proj:quest:{fresh_id}").as_str())
        ),
        "background agent turn reports its ephemeral key for pruning"
    );
}

/// A wake-up whose turn cannot reach a model is kept in `retry`, re-dispatched on the next
/// watcher tick, and marked `handled` once a retry succeeds (never lost and never looping).
#[test]
fn an_unanswered_wake_up_is_retried_and_not_lost() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let (_, wakes) = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    h.chat
        .push(reply("Looking.", &[("chat.history", json!({}))]));
    h.chat.push(reply("Looking it up.", &[]));
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Check history"}),
            "local:test",
            root,
        )
        .unwrap();
    let quest = out["tool_results"][0]["result"]["side_quest_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let trigger = wf.run_side_quest("proj", &quest).unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wakes.lock().unwrap().clear();

    // First attempt cannot reach the model: the wake-up stays pending for retry with backoff.
    h.chat.push_failure();
    wf.orc_wake("proj", &trigger).unwrap();

    // Once the backoff elapses, the next watcher tick re-dispatches the pending retry.
    h.clock.advance(30_000);
    wf.watch_tick().unwrap();
    assert_eq!(
        *wakes.lock().unwrap(),
        [("proj".to_owned(), trigger.clone())]
    );

    // Retry succeeds and marks the wake-up handled so it runs no more.
    let retried = wf.orc_wake("proj", &trigger).unwrap();
    assert!(retried["reply"].is_string(), "{retried}");
    assert_eq!(
        wf.orc_wake("proj", &trigger).unwrap()["state"],
        "already_handled"
    );
    wakes.lock().unwrap().clear();
    wf.watch_tick().unwrap();
    assert!(wakes.lock().unwrap().is_empty());
}

/// Ephemeral turn keys (busy-message, wake-up, background-agent, help-reply and peer-reply keys)
/// are pruned from the hub's persisted routes and lineages when their turns end, while the
/// project's own chat route stays.
#[test]
fn ephemeral_turn_routes_are_pruned_when_their_turns_finish() {
    let rig = Rig::new();
    let chat = rig.chat();
    let main_req = chat_request("hello", None);
    chat.reply(&main_req).unwrap();
    chat.forget_turn(&main_req);

    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let running = s.spawn(|| chat.reply(&chat_request("long", None)));
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        let busy = chat_request("interrupt", Some(("second", "m")));
        chat.reply(&busy).unwrap();
        chat.forget_turn(&busy);
        release.send(()).unwrap();
        running.join().unwrap().unwrap();
    });

    let ephemeral_keys = [
        "orc-shop:wake:trigger-1",
        "orc-shop:quest:sq-1",
        "orc-help-shop-1",
        "orc-peer-1",
    ];
    for key in ephemeral_keys {
        let mut req = chat_request("side work", None);
        req.workflow_id = Some(key.into());
        chat.reply(&req).unwrap();
        chat.forget_turn(&req);
    }

    assert!(rig.hub.lineage("orc-shop").is_some());
    for key in ephemeral_keys
        .into_iter()
        .chain(std::iter::once("orc-shop:msg-interrupt"))
    {
        assert!(
            rig.hub.lineage(key).is_none(),
            "ephemeral key {key} should be pruned from lineages"
        );
    }
    let persisted: Value = serde_json::from_slice(
        &std::fs::read(rig._dir.path().join("providers/state.json")).unwrap(),
    )
    .unwrap();
    let routes: Vec<&str> = persisted["routes"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let lineages: Vec<&str> = persisted["lineages"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(routes, ["orc-shop"]);
    assert_eq!(lineages, ["orc-shop"]);
}

/// An unpinned turn sizes its reading for the model that will answer once the route resolves
/// (`ChatModel::next_model`), not for the last pin that answered earlier.
#[test]
fn the_reading_is_sized_to_the_resolved_route_not_the_last_pin() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    let long = "word ".repeat(1_000);
    for i in 0..20 {
        wf.orc_project_chat(
            json!({"project_id": "proj", "text": format!("note {i:02} {long}"),
                   "model": {"instance_id": "first", "model": "claude-opus-4-7"}}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    }
    // The route now resolves to a smaller-window model without the message pinning one.
    h.chat.set_route(pin("second", "gpt-4o"));
    wf.orc_project_chat(
        json!({"project_id": "proj", "text": "Summarise on the resolved route"}),
        "local:test",
        root,
    )
    .unwrap();
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    let kept = (0..20)
        .filter(|i| prompt.contains(&format!("[chat/user] note {i:02} ")))
        .count();
    assert!(
        kept > 0 && kept < 20,
        "expected reading sized to gpt-4o, kept {kept} of 20 notes"
    );

    // On the real hub, `next_model` follows a pending switch and skips removed accounts.
    let rig = Rig::new();
    let chat = rig.chat();
    chat.reply(&chat_request("hi", None)).unwrap();
    rig.hub.switch_route(orc_switch("second", "m")).unwrap();
    assert_eq!(
        chat.next_model(&chat_request("next", None)),
        pin("second", "m")
    );
    rig.hub.remove("second", None).unwrap();
    assert_eq!(
        chat.next_model(&chat_request("after removal", Some(("second", "m")))),
        pin("first", "m")
    );
}

// ---------------------------------------------------------------------------------------------
// Review round 2 (#596): B1, B2, NB1 tests.
// ---------------------------------------------------------------------------------------------

/// B1: wake-up retries wait for their backoff window, stop at terminal `failed` after the retry
/// cap, and never spam duplicate `orc.unavailable` chat messages across retry attempts.
#[test]
fn wake_up_retries_back_off_cap_at_failed_and_never_spam_unavailable_messages() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let (_, wakes) = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    h.chat
        .push(reply("Looking.", &[("chat.history", json!({}))]));
    h.chat.push(reply("Looking it up.", &[]));
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Check history"}),
            "local:test",
            root,
        )
        .unwrap();
    let quest = out["tool_results"][0]["result"]["side_quest_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let trigger = wf.run_side_quest("proj", &quest).unwrap()["message_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wakes.lock().unwrap().clear();

    // Initial attempt fails -> moves to `retry` with a backoff; one unavailable chat note written.
    h.chat.push_failure();
    wf.orc_wake("proj", &trigger).unwrap();

    // Immediately ticking before backoff elapses must NOT re-dispatch the wake-up.
    wf.watch_tick().unwrap();
    assert!(
        wakes.lock().unwrap().is_empty(),
        "retry must wait for backoff before re-dispatching"
    );

    // Exhaust every remaining retry attempt, advancing past each backoff step.
    for _ in 0..8 {
        h.clock.advance(1_000_000);
        wakes.lock().unwrap().clear();
        wf.watch_tick().unwrap();
        let queued = wakes.lock().unwrap().clone();
        if queued.is_empty() {
            break;
        }
        assert_eq!(queued, [("proj".to_owned(), trigger.clone())]);
        h.chat.push_failure();
        wf.orc_wake("proj", &trigger).unwrap();
    }

    // Once capped, advancing time and ticking again never retries again.
    h.clock.advance(10_000_000);
    wakes.lock().unwrap().clear();
    wf.watch_tick().unwrap();
    assert!(
        wakes.lock().unwrap().is_empty(),
        "capped wake-up must stop retrying"
    );

    // Terminal state in SQLite is `failed`, and at most one `orc.unavailable` message was written.
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let state: String = conn
        .query_row(
            "SELECT state FROM orc_messages WHERE message_id = ?1",
            [&trigger],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        state, "failed",
        "exhausted wake-up must transition to failed"
    );
    let unavailable_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM orc_messages WHERE causation_id = ?1 AND kind = 'orc.unavailable'",
            [&trigger],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        unavailable_count, 1,
        "retries must not spam duplicate orc.unavailable chat messages"
    );
}

/// B2: a huge finished background thread result must never crowd active workflow runs out of
/// the Sub-agents section (and its inline snippet stays bounded and properly fenced).
#[test]
fn a_huge_finished_background_thread_result_never_crowds_out_an_active_run() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let _ = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));

    // Start an active workflow run first.
    let run_id = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-42", "project_id": "proj",
                "repo_path": repo, "test_command": ["cargo", "test"], "title": "Critical fix",
                "brief": "Keep this active run visible."}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Start and finish a background agent returning a 60k-char payload (larger than gpt-4o's
    // entire 25.6k Sub-agents budget).
    h.chat.push(reply(
        "Researching.",
        &[(
            "background_agent",
            json!({"title": "Big dump", "task": "Dump everything"}),
        )],
    ));
    h.chat.push(reply("Started research.", &[]));
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Start research"}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    let quest_id = out["tool_results"][0]["result"]["side_quest_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let huge = "BIG_PAYLOAD_CHUNK ".repeat(3_500);
    h.chat.push(reply(&huge, &[]));
    wf.run_side_quest("proj", &quest_id).unwrap();

    // Switch to a smaller-window model (`gpt-4o`, 128k context -> ~25.6k Sub-agents budget).
    wf.orc_project_chat(
        json!({"project_id": "proj", "text": "Summarise the work in progress for me.",
               "model": {"instance_id": "second", "model": "gpt-4o"}}),
        "local:test",
        root,
    )
    .unwrap();
    let prompt = h.chat.calls().last().unwrap().prompt.clone();
    assert!(
        prompt.contains(&format!("- run {run_id} (adl.issue-to-pr): active")),
        "active run was crowded out of Sub-agents:\n{prompt}"
    );
    assert!(
        prompt.contains(&format!(
            "- background thread {quest_id} (background_agent, \"Big dump\"): finished (completed)"
        )),
        "finished quest should still appear in Sub-agents with a bounded snippet:\n{prompt}"
    );
    assert!(
        prompt.contains("(truncated;") && !prompt.contains(&huge),
        "finished quest inline result must be capped to a bounded snippet"
    );
    let after_note = prompt
        .split_once(tamma_workflows::issues::UNTRUSTED_NOTE)
        .expect("prompt includes untrusted note")
        .1;
    assert_eq!(
        after_note.matches("<untrusted_issue_data>").count(),
        after_note.matches("</untrusted_issue_data>").count(),
        "all fences must remain balanced"
    );
}

/// NB1: if `run_side_quest` fails early with `?` or panics before finishing, it still records
/// `ORC.SIDE_QUEST.FINISHED` (`failed`) so the project's live side-quest slot is never leaked.
#[test]
fn an_erroring_or_panicking_side_quest_still_frees_its_live_slot() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let _ = recording_host(&wf);
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    let cap = 4;
    wf.set_max_concurrent_subthreads(Some(cap));

    // Fill all live slots.
    let batch: Vec<(&str, Value)> = (0..cap)
        .map(|i| {
            (
                "background_agent",
                json!({"title": format!("Q{i}"), "task": format!("Work {i}")}),
            )
        })
        .collect();
    h.chat.push(reply("Starting.", &batch));
    h.chat.push(reply("Started.", &[]));
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Fill slots"}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    let quest_id = out["tool_results"][0]["result"]["side_quest_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Force `known_project_folder` to fail with an error inside `run_side_quest`.
    wf.set_project_folder(Arc::new(|_| {
        Err(tamma_workflows::WorkflowError::internal(
            "simulated folder error",
        ))
    }));
    assert!(wf.run_side_quest("proj", &quest_id).is_err());

    // The failed run must have recorded `ORC.SIDE_QUEST.FINISHED` and freed its slot.
    let finished = stored(&h, "ORC.SIDE_QUEST.FINISHED");
    assert!(
        finished
            .iter()
            .any(|(p, _)| p["sideQuestId"] == quest_id && p["status"] == "failed"),
        "expected failed SIDE_QUEST_FINISHED event: {finished:?}"
    );
    // Restore the folder resolver before starting the replacement turn.
    let repo_ok = repo.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(repo_ok.clone()))));
    h.chat.push(reply(
        "Starting replacement.",
        &[(
            "background_agent",
            json!({"title": "Replacement", "task": "Runs in freed slot"}),
        )],
    ));
    h.chat.push(reply("Started replacement.", &[]));
    let after = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Use freed slot"}),
            "local:test",
            root,
        )
        .unwrap();
    assert_eq!(after["tool_results"][0]["status"], "completed", "{after}");
    assert_eq!(after["tool_results"][0]["result"]["state"], "running");
}

/// Every Orchestrator turn records how big each section of its prompt was, sizes only: one
/// `ORC.PROMPT.SIZED` whose sections add up to the prompt the model got, with none of its text.
#[test]
fn every_orchestrator_turn_records_the_size_of_each_prompt_section_and_no_text() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    for text in ["Remember the plum sentence.", "And the quince one."] {
        wf.orc_project_chat(
            json!({"project_id": "proj", "text": text}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    }
    let sized = stored(&h, "ORC.PROMPT.SIZED");
    let calls = h.chat.calls();
    assert_eq!(sized.len(), 2, "one record per turn");
    assert_eq!(calls.len(), 2);
    for ((payload, tags), call) in sized.iter().zip(&calls) {
        assert!(has_tag(tags, "projectId", "proj"), "{tags:?}");
        let sections = payload["sections"].as_array().unwrap();
        let items: Vec<&str> = sections
            .iter()
            .map(|s| s["item"].as_str().unwrap())
            .collect();
        assert_eq!(
            items,
            [
                "context",
                "history",
                "events",
                "sub_agents",
                "tasks",
                "other"
            ]
        );
        let sum: u64 = sections.iter().map(|s| s["chars"].as_u64().unwrap()).sum();
        let total = call.prompt.chars().count() as u64;
        assert_eq!(payload["totalChars"].as_u64(), Some(total));
        assert_eq!(sum, total, "the sections add up to the prompt");
        assert!(sections[0]["chars"].as_u64().unwrap() > 0, "{payload}");
        // Sizes only: nothing the person wrote, nor any of the prompt's own text.
        let raw = payload.to_string();
        for text in ["plum", "quince", "You are Tamma"] {
            assert!(!raw.contains(text), "the record holds prompt text");
        }
    }
    // The second turn's history holds the first message: its section grew.
    let entries = |i: usize, item: &str| {
        sized[i].0["sections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["item"] == item)
            .unwrap()["entries"]
            .as_u64()
            .unwrap()
    };
    assert!(entries(1, "history") > entries(0, "history"));
}
