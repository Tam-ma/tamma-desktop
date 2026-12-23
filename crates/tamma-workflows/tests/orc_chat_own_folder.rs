//! The Orchestrator chat of a project outside Git, end to end (`orc_chat` → `HubChat` → the
//! hub → the live turn): it runs in a folder of its own, where a command runs without a card,
//! while a write outside that folder puts a card to the person. When that folder cannot be made
//! (`orc-chat` is a link), the turn names no folder and every call asks.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::turns::{ActiveTurnRegistry, ApprovalChoice};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};
use tamma_workflows::ports::HubChat;

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

struct Rig {
    _providers: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    turns: Arc<ActiveTurnRegistry>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
    wf: tamma_workflows::Workflows,
    state: std::path::PathBuf,
    _harness: common::Harness,
}

impl Rig {
    /// `before_open` runs on the workflows folder before the service opens.
    fn new(before_open: impl FnOnce(&std::path::Path)) -> Rig {
        let providers = tempfile::tempdir().unwrap();
        let factory = ScriptedFactory::new();
        let sink: EventSink = Arc::new(|_| {});
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    providers_dir: providers.path().join("providers"),
                    factory: factory.clone(),
                    clock: Arc::new(SystemClock),
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: Vec::new(),
                    secrets: None,
                    env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
                },
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(spec(json!({
            "instance_id": "first", "driver": "claude", "account": "first",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
        hub.set_chain(spec(json!({"chain": {
            "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
            "entries": [{"instance_id": "first", "model": "m"}]
        }})))
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let store = events.clone();
        let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(
            move |e: ProviderEvent| {
                store.lock().unwrap().push(e);
            },
        )));
        let harness = common::Harness::new();
        let mut cfg = harness.config();
        let state = cfg.dir.clone();
        std::fs::create_dir_all(&state).unwrap();
        before_open(&state);
        cfg.ports.chat = Arc::new(HubChat::new(hub, turns.clone()));
        let wf =
            common::open_after_tutorial(cfg, Arc::new(|_: &tamma_workflows::WorkflowEvent| Ok(())))
                .unwrap();
        Rig {
            _providers: providers,
            factory,
            turns,
            events,
            wf,
            state,
            _harness: harness,
        }
    }

    /// One chat message whose turn asks for `tool` with `input`. Any card put to the person is
    /// answered "deny" meanwhile. Returns how many cards there were.
    fn chat_asking(&self, tool: &str, input: Value) -> usize {
        self.factory
            .account("first")
            .next_interactive_turn(InteractiveTurn {
                text_before: "Looking".into(),
                approval_tool: Some(tool.into()),
                approval_input: Some(input),
                text_after: " done".into(),
                ..Default::default()
            });
        let stop = Arc::new(AtomicBool::new(false));
        let answering = {
            let turns = self.turns.clone();
            let stop = stop.clone();
            std::thread::spawn(move || answer_every_card(&turns, &stop))
        };
        self.wf
            .orc_chat(json!({"text": "go", "project_id": "proj"}), "local:test")
            .unwrap();
        stop.store(true, Ordering::SeqCst);
        answering.join().unwrap()
    }

    /// Cards put to the person so far (`DECISION.APPROVAL.REQUESTED`).
    fn cards(&self) -> usize {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == tamma_core::act_events::APPROVAL_REQUESTED)
            .count()
    }
}

/// Answers every pending card "deny" until `stop`; returns how many it answered.
fn answer_every_card(turns: &ActiveTurnRegistry, stop: &AtomicBool) -> usize {
    let mut answered = 0;
    while !stop.load(Ordering::SeqCst) {
        let list = turns.list();
        for turn in list["turns"].as_array().into_iter().flatten() {
            if turn["pending_approvals"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            let id = turn["turn_id"].as_str().unwrap().to_owned();
            let Ok(page) = turns.events(&id, 0, 100, Duration::ZERO) else {
                continue;
            };
            for pending in page["pending_approvals"].as_array().into_iter().flatten() {
                let request = pending["request"]["request_id"].as_str().unwrap();
                if turns
                    .respond(&id, request, ApprovalChoice::Deny, None, "person")
                    .is_ok()
                {
                    answered += 1;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    answered
}

#[test]
fn in_its_own_folder_the_chat_runs_a_command_and_a_write_outside_it_puts_a_card() {
    let rig = Rig::new(|_| {});
    let outside = tempfile::tempdir().unwrap();
    let account = rig.factory.account("first");

    // A command in the chat's own folder runs: no card, and the driver is told yes.
    assert_eq!(
        rig.chat_asking("Bash", json!({"command": "echo scripted"})),
        0
    );
    assert_eq!(rig.cards(), 0, "no card for a command in the folder");
    assert!(account.decisions()[0].is_allow(), "the command ran");
    let folder = account.cwd_seen()[0]
        .clone()
        .expect("the turn has a folder");
    assert!(
        folder.starts_with(rig.state.join("orc-chat")),
        "its own folder"
    );

    // A write outside it: one card, and the person's "deny" reaches the driver.
    let target = outside.path().join("notes.md");
    let cards = rig.chat_asking("Write", json!({"file_path": target, "content": "x"}));
    assert_eq!(cards, 1, "one card for a write outside the folder");
    assert_eq!(rig.cards(), 1);
    assert!(
        !account.decisions()[1].is_allow(),
        "the write was not allowed"
    );
    assert!(!target.exists(), "nothing written");
}

#[cfg(unix)]
#[test]
fn with_orc_chat_planted_as_a_link_the_chat_names_no_folder_and_every_call_asks() {
    let away = tempfile::tempdir().unwrap();
    let away_path = away.path().to_path_buf();
    let rig = Rig::new(move |state| {
        std::os::unix::fs::symlink(&away_path, state.join("orc-chat")).unwrap();
    });
    let account = rig.factory.account("first");

    // The same command that runs in the chat's own folder asks here: there is no folder to
    // scope it to.
    assert_eq!(
        rig.chat_asking("Bash", json!({"command": "echo scripted"})),
        1
    );
    assert_eq!(rig.cards(), 1, "a card for every call");
    assert!(!account.decisions()[0].is_allow());
    // Nothing was made behind the link, and the turn ran in a folder the hub made for it.
    assert!(std::fs::read_dir(away.path()).unwrap().next().is_none());
    let folder = account.cwd_seen()[0].clone().expect("the hub's own folder");
    assert!(!folder.starts_with(away.path()), "never behind the link");
}
