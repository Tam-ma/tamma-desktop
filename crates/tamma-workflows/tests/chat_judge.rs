//! `ChatJudge`: the Orchestrator's model judging an unclear agent ask, on the ask's own turn
//! key with no tools. The Orchestrator's chat (`orc-<project>`) stays free, so a switch of its
//! provider or model is not refused while a judge runs.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::orchestrator_judge::{judge_key, ApprovalJudge, JudgeRequest};
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};
use tamma_workflows::ports::{ChatJudge, ChatModel, ChatReply, ChatRequest, HubChat, PortError};

fn spec<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// A hub with two accounts on the Orchestrator's order, and the project chat over it.
fn hub() -> (
    tempfile::TempDir,
    Arc<ScriptedFactory>,
    Arc<ProviderHub>,
    HubChat,
    Arc<ActiveTurnRegistry>,
) {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                secrets: None,
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["first", "second"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": id, "account_home": "isolated",
            "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    }
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "m"}, {"instance_id": "second", "model": "m"}]
    }})))
    .unwrap();
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let chat = HubChat::new(hub.clone(), turns.clone());
    (dir, factory, hub, chat, turns)
}

fn judge_request(key: &str) -> JudgeRequest {
    JudgeRequest {
        project_id: "shop".into(),
        key: key.into(),
        prompt: "decide".into(),
    }
}

/// The person switches the Orchestrator chat to the second account.
fn switch_orchestrator(hub: &ProviderHub) -> Result<serde_json::Value, String> {
    hub.select(spec(json!({
        "workflow_id": "orc-shop", "project_id": "shop", "role": "orchestrator",
        "task_type": "chat", "target_instance_id": "second", "target_model": "m",
    })))
    .map_err(|e| e.message)
}

/// A chat model that records each request: the fake `HubChat` port.
#[derive(Debug, Default)]
struct Recorded(Mutex<Vec<ChatRequest>>);

impl ChatModel for Recorded {
    fn reply(&self, req: &ChatRequest) -> Result<ChatReply, PortError> {
        self.0.lock().unwrap().push(req.clone());
        Ok(ChatReply {
            text: r#"{"cannot_map":"Not sure."}"#.into(),
            tool_calls: Vec::new(),
            provider_instance_id: None,
            output_tokens: 0,
            models: Default::default(),
        })
    }
}

#[test]
fn a_judge_turn_runs_on_its_own_key_with_no_tools() {
    let chat = Arc::new(Recorded::default());
    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let judge = ChatJudge::new(chat.clone(), turns);
    let key = judge_key();
    let reply = judge.judge(&judge_request(&key), &|| false).unwrap();
    assert_eq!(reply.text, r#"{"cannot_map":"Not sure."}"#);
    let seen = chat.0.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].workflow_id.as_deref(), Some(key.as_str()));
    assert_ne!(seen[0].workflow_id.as_deref(), Some("orc-shop"));
    assert_eq!(seen[0].allowed_tools.as_deref(), Some(&[][..]));
    assert_eq!(seen[0].project_id, "shop");
    assert_eq!(seen[0].prompt, "decide");
}

/// While a judge turn is out on the provider, the person switches the Orchestrator chat's
/// account and model: the switch is accepted. The same switch during a turn on the chat's
/// own key is refused, which is what a judge on `orc-<project>` would cause.
#[test]
fn switching_the_orchestrator_s_model_is_not_refused_while_a_judge_runs() {
    let (_dir, factory, hub, chat, turns) = hub();
    let hold = |factory: &ScriptedFactory, account: &str| {
        let (started_tx, started) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        factory.account(account).during_next_turn(move || {
            started_tx.send(()).unwrap();
            let _ = held.recv();
        });
        (started, release)
    };

    // A judge holds a turn on its own key, on the chat's first account.
    let (started, release) = hold(&factory, "first");
    let key = judge_key();
    let judge = ChatJudge::new(Arc::new(chat.clone()), turns.clone());
    let request = judge_request(&key);
    let running = std::thread::spawn(move || judge.judge(&request, &|| false));
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    let switched = switch_orchestrator(&hub);
    release.send(()).unwrap();
    running.join().unwrap().unwrap();
    assert!(switched.is_ok(), "{switched:?}");
    let seen = factory.account("first").requests();
    let last = seen.last().unwrap();
    assert_eq!(last.workflow_id, key);
    assert_eq!(last.allowed_tools.as_deref(), Some(&[][..]));

    // The same switch while the chat's own key has a turn out (now on the second account,
    // which the switch chose) is refused.
    let (started, release) = hold(&factory, "second");
    let on_chat_key = chat.clone();
    let running = std::thread::spawn(move || {
        let mut request = ChatRequest {
            approval_policy: Default::default(),
            cwd: None,
            message_id: "m-1".into(),
            project_id: "shop".into(),
            prompt: "hello".into(),
            text: "hello".into(),
            allowed_tools: None,
            workflow_id: None,
            run_id: None,
            model: None,
            options: None,
            strict_pin: false,
            private_folder: false,
            require_approval_gate: false,
        };
        request.allowed_tools = Some(Vec::new());
        on_chat_key.reply(&request)
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    let refused = switch_orchestrator(&hub);
    release.send(()).unwrap();
    let _ = running.join().unwrap();
    assert!(
        refused.as_ref().is_err_and(|e| e.contains("live attempt")),
        "{refused:?}"
    );
}

/// A judge turn the asking turn gave up on is cancelled by its key: the turn ends without a
/// reply, as cancelled.
#[test]
fn a_judge_turn_is_cancelled_by_its_key() {
    let (_dir, factory, _hub, chat, turns) = hub();
    factory.account("first").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        },
    );
    let judge = Arc::new(ChatJudge::new(Arc::new(chat), turns.clone()));
    let key = judge_key();
    let request = judge_request(&key);
    let running = {
        let judge = judge.clone();
        std::thread::spawn(move || judge.judge(&request, &|| false))
    };
    // The scripted turn waits 20 s for a steer unless it is cancelled.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !running.is_finished() {
        assert!(
            std::time::Instant::now() < until,
            "the turn was never cancelled"
        );
        judge.cancel(&key);
        std::thread::sleep(Duration::from_millis(10));
    }
    let reply = running.join().unwrap();
    assert!(reply.is_err(), "{reply:?}");
}

/// The asking turn gives up after the judge checked it was still wanted but before its turn
/// started: the cancel still reaches the turn, which ends at once instead of running on.
#[test]
fn a_judge_turn_cancelled_before_it_starts_does_not_run_on() {
    let (_dir, factory, _hub, chat, turns) = hub();
    factory.account("first").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        },
    );
    let judge = ChatJudge::new(Arc::new(chat), turns.clone());
    let key = judge_key();
    let started = std::time::Instant::now();
    // The cancel lands between the check and the turn's start.
    let reply = judge.judge(&judge_request(&key), &|| {
        judge.cancel(&key);
        false
    });
    assert!(reply.is_err(), "{reply:?}");
    // The scripted turn waits 20 s for a steer unless it is cancelled.
    assert!(started.elapsed() < Duration::from_secs(10), "it ran on");
    // The key's drive ends with the judge turn.
    assert!(!turns.is_driving(&key));
    // A stop seen at the check never starts a turn at all.
    let recorded = Arc::new(Recorded::default());
    let judge = ChatJudge::new(recorded.clone(), turns.clone());
    let key = judge_key();
    assert!(judge.judge(&judge_request(&key), &|| true).is_err());
    assert!(recorded.0.lock().unwrap().is_empty());
    assert!(!turns.is_driving(&key));
}

/// A judge turn is one turn on a key of its own: when it ends, answered or not, the hub keeps
/// no route or lineage for its key (as for help, peer, wake-up and background-agent keys),
/// while the project chat's own route stays.
#[test]
fn a_judge_turn_leaves_no_route_behind() {
    let (_dir, factory, hub, chat, turns) = hub();
    let judge = ChatJudge::new(Arc::new(chat.clone()), turns.clone());
    let main = ChatRequest {
        approval_policy: Default::default(),
        cwd: None,
        message_id: "m-1".into(),
        project_id: "shop".into(),
        prompt: "hello".into(),
        text: "hello".into(),
        allowed_tools: Some(Vec::new()),
        workflow_id: None,
        run_id: None,
        model: None,
        options: None,
        strict_pin: false,
        private_folder: false,
        require_approval_gate: false,
    };
    chat.reply(&main).unwrap();
    let answered = judge_key();
    judge.judge(&judge_request(&answered), &|| false).unwrap();
    factory.account("first").next_interactive_turn(
        tamma_providers::drivers::scripted::InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        },
    );
    let cancelled = judge_key();
    let reply = judge.judge(&judge_request(&cancelled), &|| {
        judge.cancel(&cancelled);
        false
    });
    assert!(reply.is_err(), "{reply:?}");
    assert!(hub.lineage("orc-shop").is_some());
    for key in [answered, cancelled] {
        assert!(hub.lineage(&key).is_none(), "{key} kept a lineage");
    }
}

/// A judge turn is never the person's own chat with the Orchestrator, so it never takes the
/// live-turn slots kept for the person's messages.
#[test]
fn a_judge_key_is_not_the_person_s_chat() {
    assert!(tamma_providers::hub::is_person_chat_key("orc-shop"));
    assert!(!tamma_providers::hub::is_person_chat_key(&judge_key()));
}
