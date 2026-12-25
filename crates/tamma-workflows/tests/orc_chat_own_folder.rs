//! The Orchestrator chat of a project outside Git, end to end (`orc_chat` → `HubChat` → the
//! hub → the live turn): it runs in a folder of its own, where a command runs without a card,
//! while a write outside that folder is never made: the owner's own-project rule refuses it
//! outright, recorded and told to the driver. An always-ask command puts a card to the person. When that folder cannot be made
//! (`orc-chat` is a link), the turn names no folder and every call asks.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::ApprovalDecision;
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

impl Rig {
    /// The last decision recorded (`DECISION.AUDIT.MADE`), its payload.
    fn last_audit(&self) -> Option<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e.event_type == tamma_decide::decision::DECISION_MADE_EVENT)
            .map(|e| e.payload.clone())
    }

    /// The route codes of the last decision recorded (`DECISION.AUDIT.MADE`): who answered,
    /// by which rule, with which answer, and the reason code. Codes only, for assert messages.
    fn last_route(&self) -> String {
        let events = self.events.lock().unwrap();
        let Some(e) = events
            .iter()
            .rev()
            .find(|e| e.event_type == tamma_decide::decision::DECISION_MADE_EVENT)
        else {
            return "no decision recorded".into();
        };
        let r = &e.payload["routing"];
        format!(
            "to {} rule {} answer {} reason {}",
            r["to"], r["rule"], r["answer"], e.payload["reasonCode"]
        )
    }
}

/// A file in the home folder that is not there: outside the project. Built at run time.
fn home_target() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .expect("a home folder");
    std::path::PathBuf::from(home)
        .join(format!(".tamma-orc-chat-test-{}", uuid::Uuid::new_v4()))
        .join("notes.md")
}

#[test]
fn in_its_own_folder_the_chat_runs_a_command_and_a_write_outside_it_never_happens() {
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

    // A write outside it is never made, and the driver is told no.
    let target = outside.path().join("notes.md");
    let cards = rig.chat_asking("Write", json!({"file_path": target, "content": "x"}));
    let route = rig.last_route();
    assert!(!target.exists(), "nothing written: {route}");
    assert!(
        !account.decisions()[1].is_allow(),
        "the write was refused: {route}, {cards} cards"
    );
    assert!(cards <= 1, "{route}, {cards} cards");
}

/// The owner's own-project rule (`own_scope`): a project's Tamma changes only its own
/// project, so a write anywhere else is refused at every dial, before any routing. The person
/// is not asked, because no answer of theirs could allow it: the work belongs in the other
/// project's own thread. The refusal is recorded (`DECISION.AUDIT.MADE`, `refuse`,
/// `outside_project`) and the driver is told why.
#[test]
fn a_write_from_the_chat_outside_the_project_is_refused_outright_recorded_and_told() {
    let rig = Rig::new(|_| {});
    let account = rig.factory.account("first");
    let target = home_target();
    let cards = rig.chat_asking("Write", json!({"file_path": target, "content": "x"}));
    let route = rig.last_route();
    assert!(!target.exists(), "nothing written: {route}");
    assert_eq!(cards, 0, "no card: {route}");
    assert_eq!(rig.cards(), 0, "{route}");
    let audit = rig.last_audit().expect("the refusal is recorded");
    assert_eq!(audit["outcome"], "refuse", "{route}");
    assert_eq!(audit["reasonCode"], "outside_project", "{route}");
    assert_eq!(audit["actionId"], "fs.write.outside", "{route}");
    match &account.decisions()[0] {
        ApprovalDecision::Deny { reason } => assert!(
            reason.starts_with(tamma_providers::turns::OUTSIDE_REFUSAL),
            "the driver is told the own-project rule refused it: {route}"
        ),
        _ => panic!("the driver is told no: {route}"),
    }
}

/// An always-ask action that is no write (`sudo`) at the same dial: one card, and the
/// person's no reaches the driver.
#[test]
fn an_always_ask_command_from_the_chat_puts_one_card_and_the_persons_no_reaches_the_driver() {
    let rig = Rig::new(|_| {});
    let account = rig.factory.account("first");
    let cards = rig.chat_asking("Bash", json!({"command": "sudo true"}));
    let route = rig.last_route();
    assert_eq!(cards, 1, "one card: {route}");
    assert_eq!(rig.cards(), 1, "{route}");
    assert!(
        !account.decisions()[0].is_allow(),
        "the person's no: {route}"
    );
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
