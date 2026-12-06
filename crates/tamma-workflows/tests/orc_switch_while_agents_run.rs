//! Survey (P0 "sub-agents on sub-threads"): what an Orchestrator model or provider switch does
//! today while the agents it started are running, and what the agent after a switch receives.
//!
//! Each test states today's behaviour. The ones named `today_…` pin a behaviour the P0 changes.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
        let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(move |e: ProviderEvent| {
            store.lock().unwrap().push(e);
        })));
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
        message_id: format!("msg-{text}"),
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
        approval_policy: Default::default(),
        cwd: None,
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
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
        violations: Vec::new(),
        review_notes: Vec::new(),
        subject: None,
        attempt: 0,
        round: 0,
        role_prompt: None,
        may_ask_person: false,
        env_facts: None,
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
        (first.provider_instance_id.as_deref(), first.model.as_deref()),
        (Some("first"), Some("m"))
    );

    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let step = s.spawn(|| agent.run(&plan_step()));
        started.recv_timeout(Duration::from_secs(30)).unwrap();

        let at = Instant::now();
        let model_switch = chat
            .reply(&chat_request("use n", Some(("first", "n"))))
            .unwrap();
        assert_eq!(model_switch.model.as_deref(), Some("n"));
        assert_eq!(model_switch.provider_instance_id.as_deref(), Some("first"));
        let provider_switch = chat
            .reply(&chat_request("use second", Some(("second", "m"))))
            .unwrap();
        assert_eq!(provider_switch.provider_instance_id.as_deref(), Some("second"));
        assert!(at.elapsed() < Duration::from_secs(10), "{:?}", at.elapsed());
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
        assert_eq!(out.model.as_deref(), Some("m"));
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

/// The Orchestrator's own turn is one live attempt on route `orc-shop`. Whatever keeps it open
/// (a native sub-agent such as Claude's `Task`, a long tool call, a wake-up turn) blocks the
/// next chat turn on that route: a message carrying a new model pick is refused, not queued.
#[test]
fn today_a_switch_message_is_refused_while_the_orchestrators_own_turn_is_live() {
    let rig = Rig::new();
    let chat = rig.chat();
    let (started, release) = rig.hold_next_turn("first");
    std::thread::scope(|s| {
        let running = s.spawn(|| chat.reply(&chat_request("long reply", None)));
        started.recv_timeout(Duration::from_secs(30)).unwrap();

        let err = chat
            .reply(&chat_request("use second", Some(("second", "m"))))
            .unwrap_err();
        assert!(
            err.message.contains("`orc-shop` already has a live turn"),
            "{}",
            err.message
        );
        // A hub route switch is accepted but only scheduled for the turn after the live one.
        let switched = rig.hub.switch_route(orc_switch("second", "m")).unwrap();
        assert_eq!(switched["scheduled_for_next_turn"], true, "{switched}");

        release.send(()).unwrap();
        let done = running.join().unwrap().unwrap();
        assert_eq!(done.provider_instance_id.as_deref(), Some("first"));
    });
    assert!(rig.requests("second").is_empty(), "the switch never ran");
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

/// An agent's tool ask that waits for the person keeps only the agent's own turn open: the
/// Orchestrator's route is free, so its switch runs at once.
#[test]
fn an_agents_pending_ask_does_not_hold_the_orchestrators_session() {
    let rig = Rig::new();
    let chat = rig.chat();
    rig.factory.account("first").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            approval_tool: Some("Bash".into()),
            approval_input: Some(json!({"command": "git push origin main"})),
            text_after: "pushed".into(),
            ..Default::default()
        },
    );
    std::thread::scope(|s| {
        let step = s.spawn(|| rig.agent().run(&plan_step()));
        let pending_turn = wait_for(|| {
            rig.turns.list()["turns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["status"] == "running" && t["pending_approvals"] == 1)
                .map(|t| t["turn_id"].as_str().unwrap().to_owned())
        });
        let reply = chat
            .reply(&chat_request("use second", Some(("second", "m"))))
            .unwrap();
        assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
        rig.turns.cancel(&pending_turn).unwrap();
        let _ = step.join().unwrap();
    });
}

fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < until, "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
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
            self.started.lock().unwrap().take().unwrap().send(()).unwrap();
            let _ = release.recv();
        }
        self.inner.reply(req)
    }
}

/// In a project with a Git checkout, every Orchestrator turn holds the project's orch worktree
/// lease for its whole length (all model rounds and tool calls). A second message, carrying the
/// person's new model pick, waits in line until the earlier turn ends.
#[test]
fn today_a_message_with_a_new_model_waits_for_the_whole_earlier_orchestrator_turn() {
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
        let (sent_tx, sent) = mpsc::channel();
        let root = &root;
        let wf = &wf;
        let switch = s.spawn(move || {
            let out = wf.orc_project_chat(
                json!({"project_id": "proj", "text": "Answer on second",
                       "model": {"instance_id": "second", "model": "m"}}),
                "local:test",
                root.clone(),
            );
            sent_tx.send(()).unwrap();
            out
        });
        assert!(
            sent.recv_timeout(Duration::from_millis(1500)).is_err(),
            "the switch waits for the earlier turn"
        );
        assert_eq!(h.chat.calls().len(), 0, "only the held turn has started");
        release.send(()).unwrap();
        earlier.join().unwrap().unwrap();
        switch.join().unwrap().unwrap();
    });
    let calls = h.chat.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].model.as_ref().unwrap().instance_id, "second");
}

/// What the Orchestrator's prompt carries on every turn, switched or not, in this order: the
/// instructions and project facts, the tool list, its last 12 mailbox messages (each clipped to
/// 400 characters), up to 8 runs with id, workflow, title and status, then the new message.
/// It has no thread events, no sub-agent progress or results, and no sub-agent's full task.
#[test]
fn the_orchestrator_prompt_has_recent_messages_and_run_titles_but_no_sub_agent_snapshot() {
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
        json!({"project_id": "proj", "text": "How is the greeting going?",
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
        at("Recent context (oldest first):"),
        at("Current runs for this project"),
        at("User: How is the greeting going?"),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}\n{prompt}");
    assert!(prompt.contains(&format!("- {id} (adl.issue-to-pr, \"Add greeting\"): active")));
    // The plan the planner wrote, and the step's brief beyond the title, are not in it.
    let plan_summary = tamma_workflows::documents::examples::valid_example(K::Plan)["summary"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!plan_summary.is_empty());
    assert!(!prompt.contains(&plan_summary), "{prompt}");
    assert!(!prompt.contains("a test for it"), "{prompt}");
}

/// Event tags today. A turn's act events carry `threadId`: the step's sub-thread
/// (`wf-1:plan`), or the hub route for a turn with none (the Orchestrator's `orc-shop`).
/// Streamed turn events carry only `workflowId`. No tag names a background thread of its own,
/// or the Orchestrator that started it.
#[test]
fn today_events_carry_the_route_and_sub_thread_but_no_background_thread_tag() {
    let rig = Rig::new();
    rig.chat().reply(&chat_request("hello", None)).unwrap();
    rig.agent().run(&plan_step()).unwrap();
    let events = rig.events.lock().unwrap().clone();
    let tag = |e: &ProviderEvent, key: &str| {
        e.tags
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
    };
    // The stored act event leaves `workflowId` to the reader (`act::slim`): its thread tag is
    // the only id it is stored under.
    let act: std::collections::BTreeSet<Option<String>> = events
        .iter()
        .filter(|e| e.event_type.starts_with("ACT."))
        .map(|e| tag(e, "threadId"))
        .collect();
    assert_eq!(
        act,
        [Some("orc-shop".to_owned()), Some("wf-1:plan".to_owned())].into(),
        "{act:?}"
    );
    let keys: std::collections::BTreeSet<&str> = events
        .iter()
        .flat_map(|e| e.tags.iter().map(|(k, _)| *k))
        .collect();
    assert!(
        keys.iter()
            .all(|k| ["workflowId", "threadId", "projectId", "decisionId", "providerInstanceId"]
                .contains(k)),
        "{keys:?}"
    );
    for e in events
        .iter()
        .filter(|e| e.event_type == "PROVIDER_RUN.TURN.STREAMED")
    {
        let keys: Vec<&str> = e.tags.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["workflowId"], "{e:?}");
    }
}

/// Side quests run inside the Orchestrator's own turn today: a lookup the model asks for
/// (`workflow.list`, `chat.history`, `issue.read`, `thread_wait`, …) runs between two model
/// rounds of the same turn, while that turn holds the project's orch worktree lease, and the
/// person's message is answered only after it.
#[test]
fn today_a_lookup_runs_inside_the_orchestrators_turn() {
    let (h, repo) = common::Harness::new().with_git();
    let wf = h.open();
    h.chat.push(ChatReply {
        text: "Let me check the runs.".into(),
        tool_calls: vec![
            tamma_workflows::ports::ToolCall {
                tool: "workflow.list".into(),
                args: json!({}),
            },
            tamma_workflows::ports::ToolCall {
                tool: "chat.history".into(),
                args: json!({}),
            },
        ],
        provider_instance_id: None,
        output_tokens: 8,
        model: None,
    });
    h.chat.push(ChatReply {
        text: "Nothing is running.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: None,
        output_tokens: 8,
        model: None,
    });
    let out = wf
        .orc_project_chat(
            json!({"project_id": "proj", "text": "Is anything running?"}),
            "local:test",
            Some(("proj".to_owned(), repo.to_string_lossy().into_owned())),
        )
        .unwrap();
    assert_eq!(out["reply"], "Nothing is running.", "{out}");
    let calls = h.chat.calls();
    assert_eq!(calls.len(), 2, "two model rounds in one turn");
    assert_eq!(calls[0].message_id, calls[1].message_id);
    assert!(
        calls[1].prompt.contains("\"tool\":\"workflow.list\"")
            && calls[1].prompt.contains("\"tool\":\"chat.history\""),
        "{}",
        calls[1].prompt
    );
}
