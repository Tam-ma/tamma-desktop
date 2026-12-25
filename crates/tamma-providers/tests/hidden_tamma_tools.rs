//! #677: a harness whose own plugin or config hides Tamma's MCP tools from the model. The hub
//! notices it on completed turns (the harness's inventory, or `tamma mcp`'s tool-list
//! handshake), marks the account (`account_health`, `provider.quota.snapshot`) and clears it
//! once a turn sees the tools again. Never on a turn without the `tamma` server, a failed
//! turn, or a restricted tool set.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::{
    ErrorKind, McpServerSpec, ProviderError, SessionInventory, TurnEvent, TurnExecutionContext,
    TurnOutcome, TurnRequest,
};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::health::HealthIssue;
use tamma_providers::mcp_visibility::HANDSHAKE_ENV;
use tamma_providers::{events as ev, AmbientEnv, EventSink, HubConfig, ProviderHub};

const T0: i64 = 1_800_000_000_000;

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

struct Rig {
    dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
    events: Arc<Mutex<Vec<(String, Value)>>>,
}

/// One account `a` on `driver`, with Tamma's MCP server injected into every session when
/// `with_tamma`.
fn rig(driver: &str, with_tamma: bool) -> Rig {
    let rig = open(tempfile::tempdir().unwrap(), with_tamma);
    rig.hub
        .register(spec(json!({
            "instance_id": "a", "driver": driver, "account": "work",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    rig.hub
        .set_chain(spec(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"},
            "entries": [{"instance_id": "a", "model": "m"}],
        }})))
        .unwrap();
    rig
}

fn open(dir: tempfile::TempDir, with_tamma: bool) -> Rig {
    let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let seen = events.clone();
    let sink: EventSink = Arc::new(move |e| {
        seen.lock()
            .unwrap()
            .push((e.event_type.to_owned(), e.payload.clone()));
    });
    let factory = ScriptedFactory::new();
    let tamma = McpServerSpec::new("tamma", "/opt/tamma/bin/tamma").arg("mcp");
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(ManualClock::new(T0)),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: if with_tamma { vec![tamma] } else { Vec::new() },
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    Rig {
        dir,
        factory,
        hub,
        events,
    }
}

fn inventory(tamma_status: Option<&str>, tamma_tools: usize) -> TurnEvent {
    let mut mcp_servers = vec![("github".to_owned(), "connected".to_owned())];
    if let Some(status) = tamma_status {
        mcp_servers.push(("tamma".into(), status.into()));
    }
    let mut mcp_tools = vec![("github".to_owned(), 3)];
    if tamma_tools > 0 {
        mcp_tools.push(("tamma".into(), tamma_tools));
    }
    TurnEvent::SessionInventory(SessionInventory {
        mcp_servers,
        mcp_tools,
        tools: 20 + tamma_tools,
        ..SessionInventory::default()
    })
}

impl Rig {
    /// Tamma stops and starts again on the same accounts.
    fn reopened(self) -> Rig {
        let Rig { dir, hub, .. } = self;
        drop(hub);
        open(dir, true)
    }

    fn streamed_turn(&self, events: Vec<TurnEvent>) -> Result<Value, String> {
        self.streamed_turn_with(events, json!({}))
    }

    fn streamed_turn_with(&self, events: Vec<TurnEvent>, extra: Value) -> Result<Value, String> {
        self.factory.account("a").stream_next_turn(events);
        let mut turn = json!({"workflow_id": "wf", "role": "coder", "input": "work"});
        for (k, v) in extra.as_object().unwrap() {
            turn[k] = v.clone();
        }
        self.hub
            .run_turn_streaming(spec(turn), &TurnExecutionContext::default())
            .map_err(|e| e.to_string())
    }

    fn issue(&self) -> Option<HealthIssue> {
        self.hub.account_health("a").unwrap().issue
    }

    fn snapshot_hidden(&self) -> Value {
        self.hub.quota_snapshot(Some("a")).unwrap()["accounts"][0]["tools_hidden"].clone()
    }

    fn hidden_events(&self) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == ev::ACCOUNT_TOOLS_HIDDEN)
            .map(|(_, p)| json!({"accountId": p["accountId"], "hidden": p["hidden"], "reason": p["reason"]}))
            .collect()
    }

    /// The next turn's handshake nonce reaches `tamma mcp`, which lists `tools` (as the
    /// daemon's `provider.mcp.handshake` does).
    fn handshake_next_turn(&self, tools: usize) {
        let hub = self.hub.clone();
        self.factory
            .account("a")
            .next_turn_from(move |req: &TurnRequest| {
                let nonce = req
                    .mcp_servers
                    .iter()
                    .find(|s| s.name == "tamma")
                    .and_then(|s| s.env.get(HANDSHAKE_ENV))
                    .expect("the attempt's tamma server carries a handshake nonce")
                    .clone();
                hub.note_mcp_handshake(&nonce, tools);
                done()
            });
    }
}

fn done() -> TurnOutcome {
    serde_json::from_value(json!({"output": "done"})).unwrap()
}

#[test]
fn hooks_that_do_not_run_are_told_once_per_account_and_change_nothing_else() {
    let rig = rig("claude", true);
    let told = || {
        rig.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == ev::ACCOUNT_HOOKS_OFF)
            .map(|(_, p)| p["accountId"].clone())
            .collect::<Vec<_>>()
    };
    let turn = |hooks: bool| {
        let exec = TurnExecutionContext::default();
        if hooks {
            exec.note_hooks_off();
        }
        let v = rig
            .hub
            .run_turn_streaming(
                spec(json!({"workflow_id": "wf", "role": "coder", "input": "work"})),
                &exec,
            )
            .unwrap();
        assert_eq!(v["status"], "completed");
    };
    turn(false);
    assert!(told().is_empty());
    turn(true);
    turn(true);
    assert_eq!(told(), [json!("a")]);
    // Tamma restarts before there is a chat to post it in: it is said again, until it is posted.
    let rig = rig.reopened();
    let turn = |rig: &Rig| {
        let exec = TurnExecutionContext::default();
        exec.note_hooks_off();
        exec.note_files_left_out(&["CLAUDE.md".to_owned()]);
        rig.hub
            .run_turn_streaming(
                spec(json!({"workflow_id": "wf", "role": "coder", "input": "work"})),
                &exec,
            )
            .unwrap();
        let count = |t: &str| {
            rig.events
                .lock()
                .unwrap()
                .iter()
                .filter(|(e, _)| e == t)
                .count()
        };
        (
            count(ev::ACCOUNT_HOOKS_OFF),
            count(ev::ACCOUNT_FILES_LEFT_OUT),
        )
    };
    assert_eq!(turn(&rig), (1, 1));
    rig.hub.notice_posted("a", None);
    rig.hub.notice_posted("a", Some(&["CLAUDE.md".to_owned()]));
    let rig = rig.reopened();
    assert_eq!(turn(&rig), (0, 0));
    assert_eq!(rig.issue(), None, "the account keeps its work");
}

#[test]
fn files_left_out_of_a_turn_are_told_once_until_they_change() {
    let rig = rig("claude", true);
    let turn = |files: &[&str]| {
        let exec = TurnExecutionContext::default();
        exec.note_files_left_out(&files.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>());
        rig.hub
            .run_turn_streaming(
                spec(json!({"workflow_id": "wf", "role": "coder", "input": "work"})),
                &exec,
            )
            .unwrap();
    };
    turn(&[]);
    turn(&["CLAUDE.md"]);
    turn(&["CLAUDE.md"]);
    turn(&["a", "b", "c", "d", "e", "f", "g"]);
    let told: Vec<_> = rig
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == ev::ACCOUNT_FILES_LEFT_OUT)
        .map(|(_, p)| (p["files"].clone(), p["more"].clone()))
        .collect();
    assert_eq!(
        told,
        [
            (json!(["CLAUDE.md"]), json!(0)),
            (json!(["a", "b", "c", "d", "e"]), json!(2)),
        ]
    );
}

#[test]
fn stripped_tools_mark_the_account_until_a_turn_sees_them() {
    let rig = rig("claude", true);
    rig.streamed_turn(vec![inventory(Some("connected"), 0)])
        .unwrap();
    assert_eq!(rig.issue(), Some(HealthIssue::ToolsHidden));
    let h = rig.hub.account_health("a").unwrap();
    // Tamma keeps using the account: no fallback is named for it.
    assert_eq!(h.fallback, None);
    assert_eq!(rig.snapshot_hidden()["reason"], "tools_stripped");
    assert_eq!(rig.snapshot_hidden()["since_ms"], T0);
    assert_eq!(
        rig.hidden_events(),
        vec![json!({"accountId": "a", "hidden": true, "reason": "tools_stripped"})]
    );
    // The same again: no new event.
    rig.streamed_turn(vec![inventory(Some("connected"), 0)])
        .unwrap();
    assert_eq!(rig.hidden_events().len(), 1);
    // The person fixed their config: the next turn sees Tamma's tools.
    rig.streamed_turn(vec![inventory(Some("connected"), 14)])
        .unwrap();
    assert_eq!(rig.issue(), None);
    assert!(rig.snapshot_hidden().is_null());
    assert_eq!(
        rig.hidden_events().last().unwrap(),
        &json!({"accountId": "a", "hidden": false, "reason": null})
    );
}

#[test]
fn a_missing_or_disabled_tamma_server_is_hidden_and_a_tamma_tool_call_clears_it() {
    let rig = rig("claude", true);
    rig.streamed_turn(vec![inventory(None, 0)]).unwrap();
    assert_eq!(rig.snapshot_hidden()["reason"], "not_loaded");
    rig.streamed_turn(vec![inventory(Some("disabled"), 0)])
        .unwrap();
    assert_eq!(rig.snapshot_hidden()["reason"], "disabled");
    rig.streamed_turn(vec![TurnEvent::ToolCallStarted {
        call_id: "c1".into(),
        name: "mcp__tamma__tamma_workflow_status".into(),
        input: json!({}),
        tool_set: None,
    }])
    .unwrap();
    assert_eq!(rig.issue(), None);
}

#[test]
fn no_false_alarm_without_the_tamma_server_a_failed_turn_or_a_restricted_tool_set() {
    // No `tamma` server configured (scripted tests, direct HTTP turns).
    let rig_without = rig("claude", false);
    rig_without.streamed_turn(vec![inventory(None, 0)]).unwrap();
    assert_eq!(rig_without.issue(), None);

    let rig = rig("claude", true);
    // A turn that failed (or was cancelled) says nothing.
    rig.factory
        .account("a")
        .fail_next_turn(ProviderError::new(ErrorKind::Cancelled, "cancelled"));
    let _ = rig.streamed_turn(vec![inventory(Some("connected"), 0)]);
    assert_eq!(rig.issue(), None);
    // Still connecting: unclear.
    rig.streamed_turn(vec![inventory(Some("pending"), 0)])
        .unwrap();
    assert_eq!(rig.issue(), None);
    // A turn with its own tool allowlist leaves Tamma's tools out on purpose.
    let _ = rig.streamed_turn_with(
        vec![inventory(Some("connected"), 0)],
        json!({"allowed_tools": ["Read"]}),
    );
    assert_eq!(rig.issue(), None);
    assert!(rig.hidden_events().is_empty());
}

#[test]
fn opencode_is_marked_after_two_turns_that_never_listed_tamma_tools() {
    let rig = rig("opencode", true);
    // The first turn without a handshake is not enough on its own.
    rig.streamed_turn(Vec::new()).unwrap();
    assert_eq!(rig.issue(), None);
    rig.streamed_turn(Vec::new()).unwrap();
    assert_eq!(rig.issue(), Some(HealthIssue::ToolsHidden));
    assert_eq!(rig.snapshot_hidden()["reason"], "never_listed");
    // The harness asks `tamma mcp` for its tools again: cleared.
    rig.handshake_next_turn(14);
    rig.streamed_turn(Vec::new()).unwrap();
    assert_eq!(rig.issue(), None);
    // Each attempt gets its own nonce.
    let nonces: Vec<String> = rig
        .factory
        .account("a")
        .requests()
        .iter()
        .filter_map(|r| {
            r.mcp_servers
                .iter()
                .find(|s| s.name == "tamma")
                .and_then(|s| s.env.get(HANDSHAKE_ENV).cloned())
        })
        .collect();
    assert_eq!(nonces.len(), 3);
    assert_ne!(nonces[0], nonces[1]);
}

#[test]
fn the_handshake_nonce_is_only_given_to_harnesses_judged_by_it() {
    let rig = rig("claude", true);
    rig.streamed_turn(Vec::new()).unwrap();
    let req = rig.factory.account("a").requests().pop().unwrap();
    assert!(req
        .mcp_servers
        .iter()
        .all(|s| !s.env.contains_key(HANDSHAKE_ENV)));
    // And a Claude turn without an inventory changes nothing.
    assert_eq!(rig.issue(), None);
}

#[test]
fn an_account_that_only_hides_tamma_tools_is_still_named_as_the_fallback() {
    let rig = rig("claude", true);
    rig.hub
        .register(spec(json!({
            "instance_id": "b", "driver": "claude", "account": "spare",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    let chain = |first: &str, second: &str| {
        rig.hub
            .set_chain(spec(json!({"chain": {
                "id": "coding", "scope": {"role": "coder"},
                "entries": [{"instance_id": first, "model": "m"}, {"instance_id": second, "model": "m"}],
            }})))
            .unwrap();
    };
    // `b` runs a turn whose harness strips Tamma's tools.
    chain("b", "a");
    rig.factory
        .account("b")
        .stream_next_turn(vec![inventory(Some("connected"), 0)]);
    let ran = rig
        .hub
        .run_turn_streaming(
            spec(json!({"workflow_id": "wf", "role": "coder", "input": "work"})),
            &TurnExecutionContext::default(),
        )
        .unwrap();
    assert_eq!(ran["selected"]["instance_id"], "b");
    assert_eq!(
        rig.hub.account_health("b").unwrap().issue,
        Some(HealthIssue::ToolsHidden)
    );
    // `a` runs out: work goes to `b`, and the notice must say so.
    chain("a", "b");
    rig.factory
        .account("a")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            tamma_providers::usage::WindowKind::Weekly,
            Some(T0 + 3_600_000),
        ));
    let ran = rig
        .hub
        .run_turn(spec(
            json!({"workflow_id": "wf2", "role": "coder", "input": "work"}),
        ))
        .unwrap();
    assert_eq!(ran["selected"]["instance_id"], "b");
    let a = rig.hub.account_health("a").unwrap();
    assert_eq!(a.issue, Some(HealthIssue::Out));
    assert_eq!(a.fallback.expect("b takes the work").account_id, "b");
}
