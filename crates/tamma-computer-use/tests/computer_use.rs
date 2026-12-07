//! D11-3 / D11-4 broker behavior: leases, semantic refs, hard exclusions, focus / overlay
//! races, human auto-pause, the kill switch, policy modes, replay and crash reconciliation.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_computer_use::computer::{
    AxElement, FakeDesktop, FakeEffect, HistoryEvent, HumanSignal, ProcessInstance, Rect,
    SafetyHooks, WindowInfo, WindowRole,
};
use tamma_computer_use::{
    codes, AuditEvent, AuditSink, Backends, CallContext, CuError, ManualClock, NativeRuntime,
    RuntimeConfig, RuntimeMode,
};

fn window(id: u64, app_id: &str, name: &str, role: WindowRole) -> WindowInfo {
    WindowInfo {
        window_id: id,
        process: ProcessInstance {
            pid: 100 + u32::try_from(id).unwrap(),
            start_id: format!("boot-{id}"),
        },
        app_id: app_id.into(),
        app_name: name.into(),
        title: name.into(),
        role,
        bounds: Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        },
        on_screen: true,
        secure_input_active: false,
    }
}

fn el(id: &str, role: &str, label: &str, secure: bool, y: i32) -> AxElement {
    AxElement {
        element_id: id.into(),
        role: role.into(),
        label: label.into(),
        value: None,
        secure,
        enabled: true,
        bounds: Rect {
            x: 10,
            y,
            width: 200,
            height: 30,
        },
    }
}

struct Fixture {
    rt: NativeRuntime,
    desktop: FakeDesktop,
    clock: ManualClock,
    log: Arc<Mutex<Vec<AuditEvent>>>,
    sink_up: Arc<AtomicBool>,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    fixture_with_audit(|_, _| {})
}

fn fixture_with_audit(
    observer: impl Fn(&AuditEvent, &FakeDesktop) + Send + Sync + 'static,
) -> Fixture {
    let desktop = FakeDesktop::new();
    desktop.add_window(
        window(1, "com.apple.dt.Xcode", "Xcode", WindowRole::Standard),
        vec![
            el("run", "button", "Run", false, 10),
            el("search", "text_field", "Filter", false, 50),
            el("secret", "secure_text_field", "Password", true, 90),
        ],
    );
    desktop.add_window(
        window(
            2,
            "com.1password.1password",
            "1Password",
            WindowRole::Standard,
        ),
        vec![],
    );
    desktop.add_window(
        window(
            3,
            "com.apple.SecurityAgent",
            "SecurityAgent",
            WindowRole::SecurePrompt,
        ),
        vec![],
    );
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink_up = Arc::new(AtomicBool::new(true));
    let (l, up) = (log.clone(), sink_up.clone());
    let observed = desktop.clone();
    let sink: AuditSink = Arc::new(move |e: &AuditEvent| {
        observer(e, &observed);
        if up.load(Ordering::SeqCst) {
            l.lock().unwrap().push(e.clone());
            Ok(())
        } else {
            Err("down".into())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(0);
    let mut cfg = RuntimeConfig::new(dir.path().to_owned());
    let mut b = Backends::platform_default();
    b.desktop = Arc::new(desktop.clone());
    cfg.backends = b;
    cfg.clock = Arc::new(clock.clone());
    Fixture {
        rt: NativeRuntime::open(cfg, sink).unwrap(),
        desktop,
        clock,
        log,
        sink_up,
        _dir: dir,
    }
}

impl Fixture {
    fn call(&self, m: &str, p: Value) -> Result<Value, CuError> {
        self.rt.dispatch(m, &p, &CallContext::human(""))
    }
    fn types(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.event_type.clone())
            .collect()
    }
    fn acquire(&self, window: u64) -> Result<Value, CuError> {
        self.call("computer_use.lease.acquire", json!({"thread_id": "t", "window_id": window, "allowed_actions": ["inspect", "capture", "press", "set_value", "pointer", "key"], "approved_by_human": true}))
    }
}

#[test]
fn lease_semantic_action_and_hard_exclusions() {
    let f = fixture();
    // Exclusions are hard, regardless of approval.
    assert_eq!(f.acquire(2).unwrap_err().code, codes::EXCLUDED_TARGET);
    assert_eq!(f.acquire(3).unwrap_err().code, codes::EXCLUDED_TARGET);
    assert_eq!(f.acquire(99).unwrap_err().code, codes::UNLISTED_WINDOW);
    let e = f
        .call(
            "computer_use.lease.acquire",
            json!({"thread_id": "t", "window_id": 1, "allowed_actions": ["press"]}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::LEASE_REQUIRED);
    let e = f.call("computer_use.lease.acquire", json!({"thread_id": "t", "window_id": 1, "allowed_actions": ["press"], "approved_by_human": true, "entry_point": "terminal"})).unwrap_err();
    assert_eq!(e.code, codes::ENTRY_POINT_FORBIDDEN);

    let lease = f.acquire(1).unwrap();
    let lid = lease["lease_id"].as_str().unwrap().to_owned();
    assert_eq!(lease["border_visible"], true);
    let snap = f
        .call(
            "computer_use.snapshot",
            json!({"thread_id": "t", "lease_id": lid}),
        )
        .unwrap();
    let run = snap["elements"][0]["ref"].as_str().unwrap().to_owned();
    assert!(run.starts_with("ax-ref="));
    assert!(
        snap["elements"][2]["ref"].is_null(),
        "secure fields get no ref"
    );
    let out = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed");
    let types = f.types();
    let admitted = types
        .iter()
        .position(|t| t == "COMPUTER_USE.ACTION.ADMITTED")
        .unwrap();
    let completed = types
        .iter()
        .position(|t| t == "COMPUTER_USE.ACTION.COMPLETED")
        .unwrap();
    assert!(
        admitted < completed,
        "admission is durable before the effect"
    );

    // A child thread inherits nothing.
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "child", "lease_id": lid, "kind": "press", "target": {"ref": run}}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::NOT_CONTROLLER);

    // Focus race and overlay fail closed.
    f.desktop.focus(2);
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::FOCUS_RACE);
    f.desktop.focus(1);
    f.desktop.cover(1, 77);
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::OVERLAY);
    f.desktop.uncover(1);

    // Vision fallback needs the latest approved frame.
    let frame = f
        .call(
            "computer_use.capture",
            json!({"thread_id": "t", "lease_id": lid}),
        )
        .unwrap();
    let seq = frame["frame"]["seq"].as_u64().unwrap();
    f.call("computer_use.act", json!({"thread_id": "t", "lease_id": lid, "kind": "pointer", "target": {"x": 20, "y": 20, "frame_seq": seq}})).unwrap();
    let e = f.call("computer_use.act", json!({"thread_id": "t", "lease_id": lid, "kind": "pointer", "target": {"x": 20, "y": 95, "frame_seq": seq + 5}})).unwrap_err();
    assert_eq!(e.code, codes::STALE_REF);
    let e = f.call("computer_use.act", json!({"thread_id": "t", "lease_id": lid, "kind": "pointer", "target": {"x": 20, "y": 95, "frame_seq": seq}})).unwrap_err();
    assert_eq!(e.code, codes::SECURE_FIELD);

    // Process replacement revokes the lease.
    f.desktop.replace_process(
        1,
        ProcessInstance {
            pid: 555,
            start_id: "new".into(),
        },
    );
    let e = f
        .call(
            "computer_use.snapshot",
            json!({"thread_id": "t", "lease_id": lid}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::TARGET_CHANGED);
}

#[test]
fn human_mouse_pauses_and_kill_switch_revokes_everything() {
    let f = fixture();
    f.desktop.add_window(
        window(4, "com.example.editor", "Editor", WindowRole::Standard),
        vec![el("ok", "button", "OK", false, 10)],
    );
    let l1 = f.acquire(1).unwrap()["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let snap = f
        .call(
            "computer_use.snapshot",
            json!({"thread_id": "t", "lease_id": l1}),
        )
        .unwrap();
    let run = snap["elements"][0]["ref"].as_str().unwrap().to_owned();
    let search = snap["elements"][1]["ref"].as_str().unwrap().to_owned();

    // Queue two actions, then the human moves the mouse before they drain.
    f.call(
        "computer_use.enqueue",
        json!({"thread_id": "t", "lease_id": l1, "kind": "press", "target": {"ref": run}}),
    )
    .unwrap();
    f.call("computer_use.enqueue", json!({"thread_id": "t", "lease_id": l1, "kind": "set_value", "target": {"ref": search}, "value": "Tests"})).unwrap();
    f.desktop.human(HumanSignal::MouseMoved { x: 5, y: 5 });
    let drained = f.call("computer_use.drain", json!({})).unwrap();
    assert!(
        drained["outcomes"].as_array().unwrap().is_empty(),
        "paused input is held, not dispatched"
    );
    assert!(f.desktop.effects().is_empty());
    assert_eq!(f.rt.counts().computer_queued_actions, 2);
    assert!(f.types().contains(&"COMPUTER_USE.LEASE.PAUSED".to_owned()));
    let e = f
        .call(
            "computer_use.lease.resume",
            json!({"thread_id": "t", "lease_id": l1}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::PAUSED, "only the person resumes");
    let resumed = f
        .call(
            "computer_use.lease.resume",
            json!({"thread_id": "t", "lease_id": l1, "by_human": true}),
        )
        .unwrap();
    assert_eq!(
        resumed["stale_actions_dropped"], 2,
        "scope revalidation expires queued work"
    );
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": l1, "kind": "press", "target": {"ref": run}}),
        )
        .unwrap_err();
    assert_eq!(
        e.code,
        codes::STALE_REF,
        "refs from before the pause expired"
    );

    // Kill switch: all leases across apps revoked, queue flushed, synthetic keys released.
    let l2 = f.acquire(4).unwrap()["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.desktop.focus(4);
    let snap4 = f
        .call(
            "computer_use.snapshot",
            json!({"thread_id": "t", "lease_id": l2}),
        )
        .unwrap();
    let ok = snap4["elements"][0]["ref"].as_str().unwrap().to_owned();
    f.call(
        "computer_use.enqueue",
        json!({"thread_id": "t", "lease_id": l2, "kind": "press", "target": {"ref": ok}}),
    )
    .unwrap();
    f.desktop.simulate_pressed(&["cmd", "shift"]);
    f.sink_up.store(false, Ordering::SeqCst);
    let kill = f
        .call(
            "computer_use.kill_switch",
            json!({"source": "cmd_shift_esc"}),
        )
        .unwrap();
    assert_eq!(kill["leases_revoked"], 2);
    assert_eq!(kill["queued_flushed"], 1);
    assert_eq!(kill["released"], json!(["cmd", "shift"]));
    assert!(f.desktop.pressed().is_empty());
    assert_eq!(
        f.rt.outbox_len(),
        1,
        "the revocation applied even though audit was down"
    );
    f.sink_up.store(true, Ordering::SeqCst);
    assert_eq!(f.rt.retry_outbox(true).delivered, 1);
    assert!(f
        .types()
        .contains(&"COMPUTER_USE.KILL_SWITCH.ACTIVATED".to_owned()));
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": l2, "kind": "press", "target": {"ref": ok}}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::LEASE_REVOKED);
    assert_eq!(f.rt.counts().computer_leases_active, 0);

    // Admission refuses the effect when audit is down.
    let l3 = f.acquire(4).unwrap()["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let s3 = f
        .call(
            "computer_use.snapshot",
            json!({"thread_id": "t", "lease_id": l3}),
        )
        .unwrap();
    let ok3 = s3["elements"][0]["ref"].as_str().unwrap().to_owned();
    let before = f.desktop.effects().len();
    f.sink_up.store(false, Ordering::SeqCst);
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": l3, "kind": "press", "target": {"ref": ok3}}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::AUDIT_FAILED);
    assert_eq!(f.desktop.effects().len(), before);
    f.sink_up.store(true, Ordering::SeqCst);

    // Expiry is monotonic.
    f.clock.advance(11 * 60 * 1000);
    assert_eq!(f.rt.sweep_expired().computer_leases_expired, 1);
}

#[test]
fn policy_modes_replay_and_uncertain_effects() {
    let f = fixture();
    // Confirm-each-mutation: single-use confirmations.
    f.call(
        "computer_use.mode.set",
        json!({"mode": "confirm_each_mutation"}),
    )
    .unwrap();
    let lid = f.acquire(1).unwrap()["lease_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let snap = f
        .call(
            "computer_use.snapshot",
            json!({"thread_id": "t", "lease_id": lid}),
        )
        .unwrap();
    let run = snap["elements"][0]["ref"].as_str().unwrap().to_owned();
    let e = f
        .call(
            "computer_use.act",
            json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}}),
        )
        .unwrap_err();
    assert_eq!(e.code, codes::CONFIRMATION_REQUIRED);
    let c = f
        .call(
            "computer_use.confirm",
            json!({"thread_id": "t", "lease_id": lid, "by_human": true}),
        )
        .unwrap();
    let conf = c["confirmation"].as_str().unwrap().to_owned();
    f.call("computer_use.act", json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}, "confirmation": conf})).unwrap();
    let e = f.call("computer_use.act", json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}, "confirmation": conf})).unwrap_err();
    assert_eq!(
        e.code,
        codes::CONFIRMATION_REQUIRED,
        "confirmations are single-use"
    );

    // Isolated-desktop-only refuses the host.
    f.call(
        "computer_use.mode.set",
        json!({"mode": "isolated_desktop_only"}),
    )
    .unwrap();
    assert_eq!(f.acquire(1).unwrap_err().code, codes::POLICY_REFUSED);
    f.desktop.set_isolated(true);
    assert!(f.acquire(1).is_ok());
    f.call("computer_use.mode.set", json!({"mode": "scoped_leases"}))
        .unwrap();

    // Hosts without kill / pause / capture hooks withhold control.
    f.desktop.set_hooks(SafetyHooks {
        kill_switch: false,
        pause_on_human_input: true,
        capture_boundary: true,
    });
    assert_eq!(f.acquire(1).unwrap_err().code, codes::SAFETY_HOOKS_MISSING);
    f.desktop.set_hooks(SafetyHooks {
        kill_switch: true,
        pause_on_human_input: true,
        capture_boundary: true,
    });

    // Replay never injects.
    let history: Vec<HistoryEvent> = f
        .log
        .lock()
        .unwrap()
        .iter()
        .map(|e| HistoryEvent {
            event_type: e.event_type.clone(),
            payload: e.payload.clone(),
        })
        .collect();
    let effects_before = f.desktop.effects().len();
    f.rt.set_mode(RuntimeMode::Replay);
    let report = f.rt.replay_history(&history);
    assert_eq!(report.injected, 0);
    assert!(report.actions_admitted >= 1);
    assert_eq!(f.acquire(1).unwrap_err().code, codes::REPLAY_NEVER_INJECTS);
    assert_eq!(f.desktop.effects().len(), effects_before);
    f.rt.set_mode(RuntimeMode::Live);

    // Crash: an admitted action with no outcome is uncertain and blocks control.
    let mut crashed = history.clone();
    crashed.push(HistoryEvent {
        event_type: "COMPUTER_USE.ACTION.ADMITTED".into(),
        payload: json!({"action_id": "ca_lost", "lease_id": "cl_x", "window_id": 1, "kind": "press"}),
    });
    let plan = f.rt.reconcile_history(&crashed);
    assert_eq!(plan.newly_uncertain.len(), 1);
    assert_eq!(f.acquire(1).unwrap_err().code, codes::UNCERTAIN_EFFECT);
    assert!(f
        .call("computer_use.reconcile", json!({"action_id": "ca_lost"}))
        .is_err());
    f.call(
        "computer_use.reconcile",
        json!({"action_id": "ca_lost", "by_human": true}),
    )
    .unwrap();
    assert!(f.acquire(1).is_ok());
    assert!(matches!(
        f.desktop.effects().last(),
        Some(FakeEffect::Perform(1, _, _))
    ));
}

#[path = "computer_use/lease_lifecycle.rs"]
mod lease_lifecycle;

#[path = "computer_use/action_targets.rs"]
mod action_targets;
