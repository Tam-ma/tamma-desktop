//! `HubChat` runs one chat reply on the model the message box pinned, and opens the reply with
//! the hub's sentence when that account could not answer and another one did.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use serde_json::json;
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::hub::ModelPin;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};
use tamma_workflows::ports::{ChatModel, ChatRequest, HubChat};

fn spec<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn chat() -> (Arc<ScriptedFactory>, HubChat) {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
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
    let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
        |_| {},
    )));
    (factory, HubChat::new(hub, turns))
}

fn request(pin: Option<ModelPin>) -> ChatRequest {
    ChatRequest {
        approval_policy: Default::default(),
        cwd: None,
        message_id: "m-1".into(),
        project_id: "shop".into(),
        prompt: "hello".into(),
        text: "hello".into(),
        allowed_tools: None,
        workflow_id: None,
        run_id: None,
        model: pin,
        options: None,
        strict_pin: false,
        private_folder: false,
    }
}

#[test]
fn a_pinned_reply_runs_on_its_model_and_keeps_the_next_turn_on_the_order() {
    let (factory, chat) = chat();
    let reply = chat
        .reply(&request(Some(ModelPin {
            instance_id: "second".into(),
            model: "m".into(),
        })))
        .unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
    assert!(reply.text.starts_with("[second:m]"), "{}", reply.text);
    let reply = chat.reply(&request(None)).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("first"));
    assert_eq!(factory.account("first").counters().turns, 1);
    assert_eq!(factory.account("second").counters().turns, 1);
}

#[test]
fn a_reply_that_fell_back_opens_with_the_reason() {
    let (factory, chat) = chat();
    factory
        .account("second")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    let reply = chat
        .reply(&request(Some(ModelPin {
            instance_id: "second".into(),
            model: "m".into(),
        })))
        .unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("first"));
    assert_eq!(
        reply.text,
        "Your chosen account Tool (second) is out of quota; switched to Tool (first) m instead.\n\n[first:m] done: hello"
    );
}

/// A strict pin (a team member's settle vote) is answered by its own account or not at all:
/// the same failure that falls back above fails the turn.
#[test]
fn a_strict_pin_never_falls_back_to_another_account() {
    let (factory, chat) = chat();
    factory
        .account("second")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    let mut req = request(Some(ModelPin {
        instance_id: "second".into(),
        model: "m".into(),
    }));
    req.strict_pin = true;
    assert!(chat.reply(&req).is_err());
    assert_eq!(factory.account("first").counters().turns, 0);
    // Strict and available: it runs there, and the reply says which account and model.
    let (_, chat) = self::chat();
    let reply = chat.reply(&req).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
    assert_eq!(reply.models.resolved.as_deref(), Some("m"));
    assert_eq!(reply.models.reported, None);
}

#[test]
fn a_fallback_reply_names_the_options_it_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["first", "second"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": id, "account_home": "isolated",
            "display_name": "Tool", "models": ["sonnet", "opus"],
        })))
        .unwrap();
    }
    // Opus has Fast mode; the Sonnet account it falls back to has not.
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "sonnet"}, {"instance_id": "second", "model": "opus"}]
    }})))
    .unwrap();
    let chat = HubChat::new(
        hub,
        Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
            |_| {},
        ))),
    );
    factory
        .account("second")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    let mut req = request(Some(ModelPin {
        instance_id: "second".into(),
        model: "opus".into(),
    }));
    req.options = Some(tamma_providers::driver::TurnOptions {
        reasoning_effort: None,
        fast_mode: Some(false),
    });
    let reply = chat.reply(&req).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("first"));
    assert_eq!(
        reply.text,
        "Your chosen account Tool (second) is out of quota; switched to Tool (first) sonnet instead; Fast mode isn't available there.\n\n[first:sonnet] done: hello"
    );
}

/// The chat's account runs out mid-conversation: the chat moves on its own to the next ranked
/// account and the reply opens with why and until when. No switch is offered or waited for.
#[test]
fn an_out_of_usage_chat_says_why_until_when_and_continues_on_the_next_account() {
    tamma_providers::limits::set_local_offset_secs(0);
    let (factory, chat) = chat();
    let now = tamma_providers::clock::Clock::now_ms(&SystemClock);
    let resets = now + 3 * 24 * 3_600_000;
    assert_eq!(
        chat.reply(&request(None))
            .unwrap()
            .provider_instance_id
            .as_deref(),
        Some("first")
    );
    factory
        .account("first")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(resets),
        ));
    let reply = chat.reply(&request(None)).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
    assert_eq!(
        reply.text,
        format!(
            "Tool (first) is out until {}; continuing on Tool (second).\n\n[second:m] done: hello",
            tamma_providers::limits::local_time_label_at(resets, 0)
        )
    );
    assert_eq!(factory.account("second").counters().turns, 1);
}

/// `chat()` with the hub's events kept, to see what the status bar is told.
fn chat_with_events() -> (
    Arc<ScriptedFactory>,
    HubChat,
    Arc<std::sync::Mutex<Vec<tamma_providers::ProviderEvent>>>,
) {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = seen.clone();
    let sink: EventSink = Arc::new(move |e| kept.lock().unwrap().push(e));
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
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
    let turns = Arc::new(tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(
        |_| {},
    )));
    (factory, HubChat::new(hub, turns), seen)
}

/// The chat's account runs out and another ranked account has usage left: the chat moves on
/// its own, the reply opens with why, and the fallback is recorded for the status bar
/// (`QUOTA.FELL_BACK`, automatic). Nothing is offered: no switch waits for the person.
#[test]
fn a_chat_whose_account_runs_out_continues_on_the_fallback_and_says_so() {
    tamma_providers::limits::set_local_offset_secs(0);
    let (factory, chat, seen) = chat_with_events();
    let resets = 4_102_444_800_000; // 2100-01-01
    factory
        .account("first")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(resets),
        ));
    let reply = chat.reply(&request(None)).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
    let note = format!(
        "Tool (first) is out until {}; continuing on Tool (second).",
        tamma_providers::limits::local_time_label_at(resets, 0)
    );
    assert_eq!(reply.text, format!("{note}\n\n[second:m] done: hello"));
    let seen = seen.lock().unwrap();
    let fell_back: Vec<_> = seen
        .iter()
        .filter(|e| e.event_type == "PROVIDER_FAILOVER.QUOTA.FELL_BACK")
        .collect();
    assert_eq!(fell_back.len(), 1, "{fell_back:?}");
    assert_eq!(fell_back[0].payload["mode"], "automatic");
    assert_eq!(fell_back[0].payload["fromAccountId"], "first");
    assert_eq!(fell_back[0].payload["toAccountId"], "second");
    assert!(
        !seen
            .iter()
            .any(|e| e.event_type == "PROVIDER_FAILOVER.QUOTA.SWITCH_OFFERED"),
        "the chat offered a switch"
    );
    drop(seen);
    // The next message stays on the fallback, with no note: the move was told once.
    let reply = chat.reply(&request(None)).unwrap();
    assert_eq!(reply.provider_instance_id.as_deref(), Some("second"));
    assert_eq!(reply.text, "[second:m] done: hello");
}

/// Every ranked account is out: the chat stops with the real reason and offers no account.
#[test]
fn a_chat_with_no_account_left_stops_with_the_reason_and_offers_nothing() {
    let (factory, chat, seen) = chat_with_events();
    for id in ["first", "second"] {
        factory.account(id).fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(4_102_444_800_000),
        ));
    }
    assert!(chat.can_answer(&request(None)));
    let err = chat.reply(&request(None)).unwrap_err();
    assert_eq!(err.reason.as_deref(), Some("quota_exhausted"), "{err:?}");
    // What a paused chat queue asks before it reads on.
    assert!(!chat.can_answer(&request(None)));
    assert!(err.message.contains("out of weekly usage until"), "{err:?}");
    let data = err.data.expect("the quota notice");
    assert!(data["switch_to"].is_null(), "{data}");
    assert!(!seen
        .lock()
        .unwrap()
        .iter()
        .any(|e| e.event_type == "PROVIDER_FAILOVER.QUOTA.SWITCH_OFFERED"));
}

/// PROBE (review r4): a cancel that lands after the turn already ended (the timeout race:
/// the worker's `forget_turn` ran just before the caller's `cancel_turn`) is never cleared,
/// so a later turn on the same key (a re-run of visual_verify reuses
/// `<wf>:<stage>:flow:<turn>`) is cancelled before it starts.
#[test]
fn probe_r4_stale_cancel_poisons_next_turn_on_same_key() {
    let (_factory, chat) = chat();
    let mut req = request(None);
    req.workflow_id = Some("wf-1:visual_verify:flow:1".into());
    // First run: turn ends, worker forgets, THEN the timed-out caller cancels.
    let first = chat.reply(&req);
    assert!(first.is_ok(), "{first:?}");
    chat.forget_turn(&req);
    chat.cancel_turn(&req);
    // Second run of visual_verify, same key.
    let second = chat.reply(&req);
    assert!(
        second.is_ok(),
        "a stale cancel must not cancel a later turn on the same key: {second:?}"
    );
}

/// The chat's private-folder flag reaches the driver, for that chat only. Each turn runs in a
/// folder of its own, flag or not, and it is gone afterwards.
#[test]
fn a_private_folder_request_reaches_the_driver_as_one() {
    let (factory, chat) = chat();
    let mut req = request(None);
    chat.reply(&req).unwrap();
    req.private_folder = true;
    chat.reply(&req).unwrap();
    let account = factory.account("first");
    let flags: Vec<bool> = account
        .requests()
        .iter()
        .map(|r| r.private_folder)
        .collect();
    assert_eq!(flags, [false, true]);
    let cwd = account.cwd_seen();
    assert_eq!(cwd.len(), 2);
    assert!(cwd
        .iter()
        .all(|c| c.as_deref().is_some_and(|c| !c.exists())));
    assert_ne!(cwd[0], cwd[1]);
}

// ---- review r5 probes ----

/// R5-1: the caller's per-call flag is set before the turn registers (cancel arrives between
/// thread spawn and the `live_turns` insert): the turn must not run on the provider.
#[test]
fn probe_r5_external_flag_set_before_registration_stops_turn() {
    let (factory, chat) = chat();
    let mut req = request(None);
    req.workflow_id = Some("wf-1:visual_verify:flow:1:a".into());
    let flag = std::sync::atomic::AtomicBool::new(true);
    let res = chat.reply_cancellable(&req, &flag);
    assert!(
        res.is_err(),
        "pre-set cancel flag must stop the turn: {res:?}"
    );
    let turns =
        factory.account("first").counters().turns + factory.account("second").counters().turns;
    assert_eq!(
        turns, 0,
        "no provider turn may run after a pre-registration cancel"
    );
}

/// R5-2: cancel_turn while the driver turn is live must reach the driver (TurnControl), so the
/// CLI process is stopped; the reply ends as an error, not as a completed answer.
#[test]
fn probe_r5_cancel_turn_mid_turn_reaches_driver() {
    let (factory, chat) = chat();
    let mut req = request(None);
    req.workflow_id = Some("wf-1:visual_verify:flow:1:b".into());
    factory
        .account("first")
        .next_interactive_turn(tamma_providers::drivers::InteractiveTurn {
            text_before: "working".into(),
            wait_for_steer: true,
            ..Default::default()
        });
    let c2 = chat.clone();
    let r2 = req.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        c2.cancel_turn(&r2);
    });
    let started = std::time::Instant::now();
    let flag = std::sync::atomic::AtomicBool::new(false);
    let res = chat.reply_cancellable(&req, &flag);
    t.join().unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "driver was not stopped: {:?}",
        started.elapsed()
    );
    assert!(
        res.is_err(),
        "a mid-turn cancel must stop the reply: {res:?}"
    );
    assert_eq!(
        factory.account("second").counters().turns,
        0,
        "cancel must not fail over"
    );
}

/// R5-3: live_turns entry is removed after the turn (RAII), even on error; a later cancel_turn
/// is a no-op and the next turn on the same key runs.
#[test]
fn probe_r5_live_entry_dropped_after_error_turn() {
    let (factory, chat) = chat();
    let mut req = request(None);
    req.workflow_id = Some("wf-1:visual_verify:flow:1:c".into());
    let c2 = chat.clone();
    let r2 = req.clone();
    factory
        .account("first")
        .during_next_turn(move || c2.cancel_turn(&r2));
    let _ = chat.reply(&req);
    chat.forget_turn(&req);
    chat.cancel_turn(&req);
    let again = chat.reply(&req);
    assert!(again.is_ok(), "{again:?}");
    assert!(
        format!("{chat:?}").contains("live_turns: Mutex { data: {}"),
        "live_turns must be empty: {chat:?}"
    );
}

/// What Claude Code printed for the account the benchmark of 2026-12-19 failed over to.
const PAST_DUE: &str = "Claude Code can't use your Claude subscription, usually because a payment is past due · Pay or renew at https://claude.ai/settings/billing (if you just paid, try again shortly), or use an Anthropic API key instead";

fn refused(text: &str) -> ProviderError {
    tamma_providers::drivers::harness::classify_text(text)
}

fn states(e: &tamma_workflows::ports::PortError) -> Vec<(String, String)> {
    e.data.as_ref().unwrap()["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["account_id"].as_str().unwrap().to_owned(),
                a["code"]
                    .as_str()
                    .or_else(|| a["state"].as_str())
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect()
}

/// Benchmark of 2026-12-19: the chat's account ran out and the next one refused for its
/// billing. The reply says which accounts are out (and until when) and which can't run, per
/// provider, never "check your provider connection".
#[test]
fn every_account_out_or_refused_is_listed_in_the_reply() {
    let (factory, chat) = chat();
    factory
        .account("first")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(i64::MAX / 2),
        ));
    factory.account("second").fail_next_turn(refused(PAST_DUE));
    let e = chat.reply(&request(None)).unwrap_err();
    assert_eq!(
        e.reason.as_deref(),
        Some(tamma_workflows::ports::QUOTA_EXHAUSTED),
        "{:?}",
        e.reason
    );
    assert_eq!(
        states(&e),
        [
            ("first".to_owned(), "out".to_owned()),
            ("second".to_owned(), "billing_past_due".to_owned()),
        ]
    );
    assert!(e.message.contains("Claude: "), "{:?}", e.reason);
    assert!(e.message.contains("(payment past due)"), "{:?}", e.reason);
    // The refused account is not asked again on the next message: the reply comes at once.
    let e = chat.reply(&request(None)).unwrap_err();
    assert_eq!(
        factory.account("second").counters().turns,
        1,
        "{:?}",
        e.reason
    );
    assert_eq!(states(&e).len(), 2, "{:?}", e.reason);
}

/// No account is out of usage, but each one's tool refused (billing, sign-in): the reply says
/// so for each, instead of a retryable "the provider did not complete the reply".
#[test]
fn accounts_refused_for_billing_and_sign_in_are_listed_not_blamed_on_the_connection() {
    let (factory, chat) = chat();
    factory.account("first").fail_next_turn(refused(PAST_DUE));
    factory
        .account("second")
        .fail_next_turn(refused("Not logged in · Please run /login"));
    let e = chat.reply(&request(None)).unwrap_err();
    assert_eq!(
        e.reason.as_deref(),
        Some(tamma_workflows::ports::PROVIDERS_UNAVAILABLE),
        "{:?}",
        e.reason
    );
    assert!(!e.retryable, "{:?}", e.reason);
    assert_eq!(
        states(&e),
        [
            ("first".to_owned(), "billing_past_due".to_owned()),
            ("second".to_owned(), "sign_in".to_owned()),
        ]
    );
    assert!(e.message.contains("needs sign-in"), "{:?}", e.reason);
}

#[test]
fn the_chat_of_a_project_outside_git_resumes_its_session_in_a_folder_of_its_own() {
    let (factory, chat) = chat();
    let h = common::Harness::new();
    let mut cfg = h.config();
    let state = cfg.dir.clone();
    cfg.ports.chat = Arc::new(chat);
    let wf =
        common::open_after_tutorial(cfg, Arc::new(|_: &tamma_workflows::WorkflowEvent| Ok(())))
            .unwrap();
    let account = factory.account("first");
    for _ in 0..2 {
        account.next_turn_from(|req| tamma_providers::driver::TurnOutcome {
            output: "Hello.".into(),
            native_thread_id: Some(
                req.native_thread_id
                    .clone()
                    .unwrap_or_else(|| "chat-session".into()),
            ),
            ..Default::default()
        });
    }
    for text in ["hello", "and again"] {
        wf.orc_chat(json!({"text": text, "project_id": "proj"}), "local:test")
            .unwrap();
    }

    // The chat's own turns (its route), with the folder each ran in.
    let turns: Vec<_> = account
        .requests()
        .into_iter()
        .zip(account.cwd_seen())
        .filter(|(req, _)| req.workflow_id == "orc-proj")
        .collect();
    assert_eq!(turns.len(), 2, "two chat turns");
    assert_eq!(turns[0].0.native_thread_id, None);
    assert_eq!(
        turns[1].0.native_thread_id.as_deref(),
        Some("chat-session"),
        "the second turn resumes the first one's session"
    );
    // Both ran in the same private folder of the chat's own, not one made per attempt.
    let folder = turns[0].1.clone().expect("the chat has a folder");
    assert!(turns.iter().all(|(_, cwd)| cwd.as_ref() == Some(&folder)));
    let chats = tamma_core::paths::canonicalize(state.join("orc-chat")).unwrap();
    assert_eq!(folder.parent(), Some(chats.as_path()), "under orc-chat");
    let name = folder.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("proj-"), "named for its project");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
