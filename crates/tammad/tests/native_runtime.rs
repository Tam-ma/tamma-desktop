//! Epic D11 + D2-6 release demo over JSON-RPC, against a real daemon with deterministic fake
//! platform backends:
//!
//! 1. Browser profiles: persistent continuity, ephemeral cleanup and Reading Room isolation.
//! 2. A pinned device session: stale-frame drop, rotation invalidation and handoff pause.
//! 3. OS computer-use: lease → `ax-ref` action (DCB admission before outcome) → password
//!    manager refusal → mouse auto-pause → kill switch flushing queues; read-only replay that
//!    never injects; crash reconciliation across a restart.
//! 4. Xcode typed build + diagnostics and signing escalation that never runs.
//! 5. Telemetry, WAL self-healing and an RPC perf gate.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_computer_use::browser::{BackendKind, FakeBrowserBackend};
use tamma_computer_use::computer::{
    AxElement, FakeDesktop, HumanSignal, ProcessInstance, Rect, WindowInfo, WindowRole,
};
use tamma_computer_use::device::{FakeDeviceBackend, FrameMeta, Orientation, Platform};
use tamma_computer_use::exec::ScriptedRunner;
use tamma_computer_use::{codes, Backends, ManualClock};
use tamma_core::CommandId;
use tammad::{Client, DaemonConfig, RunningDaemon};

fn config(home: &Home) -> DaemonConfig {
    let mut config = home.config();
    config.schedule_tick = None;
    config.health.watchdog_interval = None;
    config.native.clock = Arc::new(ManualClock::new(1_000));
    // This test binary plays the Desktop consent surface.
    config.native_consent_executable = Some(std::env::current_exe().unwrap());
    config
}

/// The daemon refuses a consent surface whose process started with any `LD_*` loader variable
/// (Linux). `cargo test` itself injects `LD_LIBRARY_PATH`, so on Linux a scenario that plays
/// the consent surface re-runs itself in a child process started without loader variables;
/// the security check stays strict. Returns `true` in the parent after the child passed.
fn rerun_without_loader_env(test_name: &str) -> bool {
    const MARKER: &str = "TAMMA_NATIVE_TEST_CLEAN_ENV";
    let has_loader_env = std::env::vars_os().any(|(k, _)| k.to_string_lossy().starts_with("LD_"));
    if !cfg!(target_os = "linux") || !has_loader_env || std::env::var_os(MARKER).is_some() {
        return false;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .envs(std::env::vars_os().filter(|(k, _)| !k.to_string_lossy().starts_with("LD_")))
        .env(MARKER, "1")
        .status()
        .unwrap();
    assert!(
        status.success(),
        "{test_name} failed in the clean-environment child"
    );
    true
}

fn attestation(cfg: &DaemonConfig) -> String {
    std::fs::read_to_string(cfg.native.state_root.join(tammad::ipc::ATTESTATION_FILE)).unwrap()
}

async fn start(config: DaemonConfig) -> RunningDaemon {
    tammad::start(config).await.unwrap()
}

async fn try_call(c: &mut Client, method: &str, params: Value) -> Result<Value, String> {
    c.call(method, params).await.map_err(|e| {
        e.rpc()
            .and_then(|r| r.data.clone())
            .and_then(|d| d["code"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "UNKNOWN".to_owned())
    })
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    match try_call(c, method, params).await {
        Ok(v) => v,
        Err(code) => panic!("{method} failed: {code}"),
    }
}

async fn code(c: &mut Client, method: &str, params: Value) -> String {
    match try_call(c, method, params).await {
        Ok(_) => "ok".to_owned(),
        Err(code) => code,
    }
}

/// Every committed event type, in seq order.
async fn store_types(c: &mut Client) -> Vec<String> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        for e in page["events"].as_array().unwrap() {
            out.push(e["type"].as_str().unwrap().to_owned());
        }
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
}

fn pos(types: &[String], ty: &str) -> usize {
    types
        .iter()
        .position(|t| t == ty)
        .unwrap_or_else(|| panic!("missing {ty}"))
}

fn features(c: &Client) -> Vec<String> {
    let ack = serde_json::to_value(c.ack.as_ref().unwrap()).unwrap();
    ack["capabilities"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn scenario_1_profiles_ephemeral_cleanup_and_reading_room() {
    if rerun_without_loader_env("scenario_1_profiles_ephemeral_cleanup_and_reading_room") {
        return;
    }
    let home = Home::new();
    let mut cfg = config(&home);
    let mut b = Backends::platform_default();
    b.browser = vec![
        Arc::new(FakeBrowserBackend::new(BackendKind::WryChild)),
        Arc::new(FakeBrowserBackend::new(BackendKind::CdpChromium)),
    ];
    cfg.native.backends = b.clone();
    let profiles_root = cfg.native.state_root.join("browser-profiles");
    let daemon = start(cfg.clone()).await;
    let mut c = client(&daemon).await;
    let f = features(&c);
    assert!(f.contains(&"computer_use".to_owned()) && f.contains(&"telemetry".to_owned()));

    let open = |profile: &'static str| json!({"thread_id": "t1", "profile": profile, "url": "https://app.test/login"});
    let d = call(&mut c, "browser.session.open", open("default")).await["session_id"].clone();
    let w = call(&mut c, "browser.session.open", open("work")).await["session_id"].clone();
    let snap = call(
        &mut c,
        "browser.snapshot",
        json!({"thread_id": "t1", "session_id": d}),
    )
    .await;
    let profiles = call(&mut c, "browser.profile.list", json!({})).await;
    for profile in ["work", "default"] {
        let row = profiles["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["profile_id"] == profile)
            .unwrap();
        assert_eq!(row["open_count"], 1);
    }
    let details = call(
        &mut c,
        "browser.session.get",
        json!({"thread_id":"t1", "session_id": w}),
    )
    .await;
    assert_eq!(details["profile_id"], "work");
    let plan = snap["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == "combobox")
        .unwrap();
    let selected = call(
        &mut c,
        "browser.select",
        json!({"thread_id":"t1", "session_id":d,
        "ref":plan["ref"], "value":"standard"}),
    )
    .await;
    assert_eq!(selected["selected"], true);
    let grant = call(
        &mut c,
        "browser.external.grant",
        json!({
            "thread_id":"t1", "backend":"cdp_chromium", "endpoint":"http://127.0.0.1:9222",
            "tab_id":"T1", "origin":"https://app.test", "approved_by_human":true,
            "consent_attestation":attestation(&cfg)
        }),
    )
    .await;
    for expected in [true, false] {
        let revoke = call(
            &mut c,
            "browser.external.revoke",
            json!({"grant_id":grant["grant_id"]}),
        )
        .await;
        assert_eq!(revoke["revoked"], expected);
    }
    let sign_in = snap["nodes"][0]["ref"].clone();
    assert!(sign_in.as_str().unwrap().starts_with("aria-ref="));
    call(
        &mut c,
        "browser.click",
        json!({"thread_id": "t1", "session_id": d, "ref": sign_in}),
    )
    .await;
    let cookies = |sid: &Value| json!({"thread_id": "t1", "session_id": sid});
    assert_eq!(
        call(&mut c, "browser.cookies", cookies(&d)).await["cookies"],
        1
    );
    assert_eq!(
        call(&mut c, "browser.cookies", cookies(&w)).await["cookies"],
        0
    );

    let e = call(&mut c, "browser.session.open", open("ephemeral")).await["session_id"].clone();
    assert_eq!(
        call(&mut c, "browser.cookies", cookies(&e)).await["cookies"],
        0
    );
    let eph = profiles_root.join(".ephemeral");
    assert_eq!(std::fs::read_dir(&eph).unwrap().count(), 1);
    let closed = call(&mut c, "browser.session.close", cookies(&e)).await;
    assert_eq!(closed["ephemeral_cleaned"], true);
    assert_eq!(std::fs::read_dir(&eph).unwrap().count(), 0);
    assert_eq!(
        code(
            &mut c,
            "browser.profile.delete",
            json!({"profile_id": "default"})
        )
        .await,
        "CONSENT_REQUIRED",
        "deleting a person's profile is the person's decision"
    );
    assert_eq!(
        code(
            &mut c,
            "browser.profile.delete",
            json!({"profile_id": "default", "consent_attestation": attestation(&cfg)})
        )
        .await,
        codes::PROFILE_IN_USE
    );

    let reader = call(
        &mut c,
        "browser.reading_room.open",
        json!({"artifact_id": "art-1"}),
    )
    .await;
    assert_eq!(reader["origin"], "null");
    let rid = reader["reader_id"].clone();
    assert_eq!(
        call(
            &mut c,
            "browser.reading_room.cookies",
            json!({"reader_id": rid})
        )
        .await["cookies"],
        0
    );
    for op in ["read_cookies", "open_profile", "privileged_ipc"] {
        assert_eq!(
            code(
                &mut c,
                "browser.reading_room.attempt",
                json!({"reader_id": rid, "op": op})
            )
            .await,
            codes::READING_ROOM_ISOLATED
        );
    }
    assert_eq!(
        code(&mut c, "browser.session.open", open("reading-room")).await,
        codes::READING_ROOM_ISOLATED
    );

    let closed = call(
        &mut c,
        "browser.reading_room.close",
        json!({"reader_id": rid}),
    )
    .await;
    assert_eq!(closed["closed"], true);
    let again = call(
        &mut c,
        "browser.reading_room.close",
        json!({"reader_id": rid}),
    )
    .await;
    assert_eq!(again["closed"], false);
    let session = json!({"thread_id":"t1", "session_id":d});
    let field = snap["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == "textbox")
        .unwrap();
    call(
        &mut c,
        "browser.type",
        json!({"thread_id":"t1", "session_id":d,"ref":field["ref"],"text":"invoice"}),
    )
    .await;
    let next = "https://app.test/export";
    call(
        &mut c,
        "browser.navigate",
        json!({"thread_id":"t1","session_id":d,"url":next}),
    )
    .await;
    assert_eq!(
        call(&mut c, "browser.session.get", session.clone()).await["url"],
        next
    );
    let popup = call(
        &mut c,
        "browser.external.open",
        json!({"url":next,"browser":"chrome"}),
    )
    .await;
    assert_eq!(popup["transfers"], "url_only");
    let caps = call(&mut c, "browser.capabilities", json!({})).await;
    assert!(!caps["backends"].as_array().unwrap().is_empty());
    for method in ["browser.network", "browser.console"] {
        assert!(
            call(&mut c, method, session.clone()).await["entries"].is_array(),
            "{method}"
        );
    }
    call(
        &mut c,
        "browser.viewport",
        json!({"thread_id":"t1","session_id":d,
        "viewport":{"width":640,"height":480,"scale_factor":1,"mobile":false}}),
    )
    .await;
    let shot = call(&mut c, "browser.screenshot", session.clone()).await;
    assert_eq!(shot["screenshot"]["width"], 640);
    call(
        &mut c,
        "browser.appearance",
        json!({"thread_id":"t1","session_id":d,"appearance":"dark"}),
    )
    .await;
    let dark = call(&mut c, "browser.screenshot", session.clone()).await;
    assert_ne!(dark["screenshot"]["digest"], shot["screenshot"]["digest"]);
    call(
        &mut c,
        "browser.recording",
        json!({"thread_id":"t1","session_id":d,"on":true,
        "consent":true,"visible_indicator":true,"consent_attestation":attestation(&cfg)}),
    )
    .await;
    assert_eq!(
        call(&mut c, "browser.session.get", session).await["recording"],
        true
    );
    // Mutations are audited in the DCB store, admission first.
    let types = store_types(&mut c).await;
    assert!(pos(&types, "BROWSER.ACTION.ADMITTED") < pos(&types, "BROWSER.ACTION.COMPLETED"));
    assert!(pos(&types, "BROWSER.PROFILE.OPENED") < pos(&types, "BROWSER.SESSION.OPENED"));
    drop(c);
    daemon.shutdown().await;

    // Restart: the persistent profile kept its session; work stayed clean.
    let daemon = start(cfg).await;
    let mut c = client(&daemon).await;
    let d2 = call(&mut c, "browser.session.open", open("default")).await["session_id"].clone();
    let w2 = call(&mut c, "browser.session.open", open("work")).await["session_id"].clone();
    assert_eq!(
        call(&mut c, "browser.cookies", cookies(&d2)).await["cookies"],
        1
    );
    assert_eq!(
        call(&mut c, "browser.cookies", cookies(&w2)).await["cookies"],
        0
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn scenario_2_pinned_device_stale_frames_rotation_and_handoff() {
    if rerun_without_loader_env("scenario_2_pinned_device_stale_frames_rotation_and_handoff") {
        return;
    }
    let home = Home::new();
    let mut cfg = config(&home);
    let clock = ManualClock::new(1_000);
    cfg.native.clock = Arc::new(clock.clone());
    let android = FakeDeviceBackend::new("android_fake", "local", Platform::Android);
    android.add_device("emulator-5554", "Pixel 8", 1080, 2400);
    let mut b = Backends::platform_default();
    b.devices = vec![Arc::new(android.clone())];
    cfg.native.backends = b;
    let daemon = start(cfg.clone()).await;
    let mut c = client(&daemon).await;
    let dev = "emulator-5554";
    let att = attestation(&cfg);

    // `device.list` stays Saqr's; native sessions live under `device.session.*`.
    let listed = call(&mut c, "device.session.list", json!({})).await;
    assert_eq!(listed["devices"][0]["device_id"], dev);
    let s = call(
        &mut c,
        "device.session.open",
        json!({"thread_id": "t", "backend": "android_fake", "device_id": dev}),
    )
    .await;
    let sid = s["session_id"].clone();
    assert_eq!(s["pin"]["device_generation"], 1);
    assert_eq!(
        code(
            &mut c,
            "device.session.open",
            json!({"thread_id": "u", "backend": "android_fake", "device_id": dev})
        )
        .await,
        codes::NOT_CONTROLLER
    );
    let sess = json!({"thread_id": "t", "session_id": sid});

    for i in 0..4u64 {
        android.push_frame(dev, i, 1_000 + i * 16);
    }
    android.push_raw_frame(
        dev,
        FrameMeta {
            generation: 0,
            seq: 50,
            orientation: Orientation::Portrait,
            width: 1080,
            height: 2400,
            timestamp_ms: 1_100,
        },
    );
    clock.set(1_100);
    let f = call(&mut c, "device.session.frame", sess.clone()).await;
    assert_eq!(f["frame"]["seq"], 3, "only the latest frame is presented");
    let r = call(&mut c, "device.session.report", sess.clone()).await;
    assert_eq!(r["dropped_stale"], 1);

    let snap = call(&mut c, "device.session.snapshot", sess.clone()).await;
    let login = snap["elements"][0]["ref"].clone();
    assert!(login.as_str().unwrap().starts_with("dev-ref="));
    let link = call(
        &mut c,
        "device.session.deep_link",
        json!({
            "thread_id":"t","session_id":sid,"url":"https://app.test/invoice"
        }),
    )
    .await;
    assert_eq!(link["opened"], true);
    let screenshot = call(&mut c, "device.session.screenshot", sess.clone()).await;
    assert_eq!(screenshot["delivery"], "media_stream");
    assert_eq!(screenshot["geometry"]["width"], 1080);
    let record = json!({"thread_id":"t", "session_id":sid, "on":true});
    assert_eq!(
        code(&mut c, "device.session.recording", record).await,
        codes::RECORDING_CONSENT
    );
    let inputs_before = android.inputs().len();
    call(
        &mut c,
        "device.session.swipe",
        json!({
            "thread_id":"t", "session_id":sid, "from":{"ref":login}, "to":{"ref":login}
        }),
    )
    .await;
    assert_eq!(android.inputs().len(), inputs_before + 1);
    let tap = json!({"thread_id": "t", "session_id": sid, "target": {"ref": login}});
    call(&mut c, "device.session.tap", tap.clone()).await;
    android.rotate(dev, Orientation::LandscapeLeft);
    assert_eq!(
        code(&mut c, "device.session.tap", tap).await,
        codes::STALE_GEOMETRY
    );

    let h = call(&mut c, "device.session.handoff", sess.clone()).await;
    assert_eq!(h["agent_paused_before_transfer"], true);
    let before = android.inputs().len();
    assert_eq!(
        code(
            &mut c,
            "device.session.type",
            json!({"thread_id": "t", "session_id": sid, "text": "hi"})
        )
        .await,
        codes::PAUSED
    );
    assert_eq!(
        android.inputs().len(),
        before,
        "paused input never reaches the device"
    );
    // Returning control to the agent is the person's decision.
    assert_eq!(
        code(&mut c, "device.session.resume", sess.clone()).await,
        "CONSENT_REQUIRED"
    );
    let mut resume = sess.clone();
    resume["consent_attestation"] = json!(att);
    assert_eq!(
        call(&mut c, "device.session.resume", resume).await["controller"],
        "agent"
    );
    call(&mut c, "device.session.close", sess).await;

    let types = store_types(&mut c).await;
    assert!(
        pos(&types, "DEVICE_SESSION.ACTION.ADMITTED")
            < pos(&types, "DEVICE_SESSION.ACTION.COMPLETED")
    );
    assert!(types.iter().any(|t| t == "DEVICE_SESSION.HANDOFF.PAUSED"));
    daemon.shutdown().await;
}

fn window(id: u64, app_id: &str, name: &str) -> WindowInfo {
    WindowInfo {
        window_id: id,
        process: ProcessInstance {
            pid: 200 + u32::try_from(id).unwrap(),
            start_id: format!("boot-{id}"),
        },
        app_id: app_id.into(),
        app_name: name.into(),
        title: name.into(),
        role: WindowRole::Standard,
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

fn el(id: &str, role: &str, label: &str, y: i32) -> AxElement {
    AxElement {
        element_id: id.into(),
        role: role.into(),
        label: label.into(),
        value: None,
        secure: false,
        enabled: true,
        bounds: Rect {
            x: 10,
            y,
            width: 200,
            height: 30,
        },
    }
}

#[tokio::test]
async fn scenario_3_lease_action_exclusion_auto_pause_kill_switch_replay_and_reconcile() {
    if rerun_without_loader_env(
        "scenario_3_lease_action_exclusion_auto_pause_kill_switch_replay_and_reconcile",
    ) {
        return;
    }
    let home = Home::new();
    let mut cfg = config(&home);
    let desktop = FakeDesktop::new();
    desktop.add_window(
        window(1, "com.apple.dt.Xcode", "Xcode"),
        vec![
            el("run", "button", "Run", 10),
            el("filter", "text_field", "Filter", 50),
        ],
    );
    desktop.add_window(window(2, "com.1password.1password", "1Password"), vec![]);
    let mut b = Backends::platform_default();
    b.desktop = Arc::new(desktop.clone());
    cfg.native.backends = b;
    let daemon = start(cfg.clone()).await;
    let mut c = client(&daemon).await;
    let attest_path = cfg.native.state_root.join(tammad::ipc::ATTESTATION_FILE);
    let att = std::fs::read_to_string(&attest_path).unwrap();
    let acquire = |w: u64, att: &str| json!({"thread_id": "t", "window_id": w, "allowed_actions": ["inspect", "press", "set_value"], "approved_by_human": true, "consent_attestation": att});

    let caps = call(&mut c, "computer_use.capabilities", json!({})).await;
    assert_eq!(caps["control_withheld"], false);
    let signal = json!({"signal":"mouse_moved", "x":3, "y":3});
    assert_eq!(
        code(&mut c, "computer_use.human_input", signal).await,
        "CONSENT_REQUIRED"
    );

    // An ordinary local peer is an agent: asserting approval without the attestation fails.
    let mut unattested = acquire(1, "");
    unattested
        .as_object_mut()
        .unwrap()
        .remove("consent_attestation");
    assert_eq!(
        code(&mut c, "computer_use.lease.acquire", unattested).await,
        "CONSENT_REQUIRED"
    );
    assert_eq!(
        code(&mut c, "computer_use.lease.acquire", acquire(1, "forged")).await,
        "CONSENT_REQUIRED"
    );

    let lid =
        call(&mut c, "computer_use.lease.acquire", acquire(1, &att)).await["lease_id"].clone();
    let snap = call(
        &mut c,
        "computer_use.snapshot",
        json!({"thread_id": "t", "lease_id": lid}),
    )
    .await;
    let run = snap["elements"][0]["ref"].clone();
    let filter = snap["elements"][1]["ref"].clone();
    assert!(run.as_str().unwrap().starts_with("ax-ref="));
    let press = json!({"thread_id": "t", "lease_id": lid, "kind": "press", "target": {"ref": run}});
    assert_eq!(
        call(&mut c, "computer_use.act", press.clone()).await["status"],
        "completed"
    );
    assert_eq!(desktop.effects().len(), 1);

    // Password managers are a hard exclusion, approval or not.
    assert_eq!(
        code(&mut c, "computer_use.lease.acquire", acquire(2, &att)).await,
        codes::EXCLUDED_TARGET
    );

    // Human mouse movement pauses before queued work drains.
    call(&mut c, "computer_use.enqueue", press.clone()).await;
    call(&mut c, "computer_use.enqueue", json!({"thread_id": "t", "lease_id": lid, "kind": "set_value", "target": {"ref": filter}, "value": "Tests"})).await;
    desktop.human(HumanSignal::MouseMoved { x: 3, y: 3 });
    let drained = call(&mut c, "computer_use.drain", json!({})).await;
    assert!(drained["outcomes"].as_array().unwrap().is_empty());
    assert_eq!(
        desktop.effects().len(),
        1,
        "paused work is held, not dispatched"
    );
    assert_eq!(
        code(&mut c, "computer_use.act", press.clone()).await,
        codes::PAUSED
    );

    // ⌘⇧Esc: revoke everything, flush queues, release synthetic keys, then audit.
    desktop.simulate_pressed(&["cmd", "shift"]);
    let kill = call(
        &mut c,
        "computer_use.kill_switch",
        json!({"source": "cmd_shift_esc"}),
    )
    .await;
    assert_eq!(kill["leases_revoked"], 1);
    // Two queued actions plus the `act` held by the pause.
    assert_eq!(kill["queued_flushed"], 3);
    assert!(desktop.pressed().is_empty());
    assert_eq!(
        code(&mut c, "computer_use.act", press).await,
        codes::LEASE_REVOKED
    );

    let types = store_types(&mut c).await;
    let admitted = pos(&types, "COMPUTER_USE.ACTION.ADMITTED");
    assert!(
        admitted < pos(&types, "COMPUTER_USE.ACTION.COMPLETED"),
        "admission is durable before the effect"
    );
    assert!(pos(&types, "COMPUTER_USE.LEASE.GRANTED") < admitted);
    assert!(types.iter().any(|t| t == "COMPUTER_USE.LEASE.PAUSED"));
    assert!(types
        .iter()
        .any(|t| t == "COMPUTER_USE.KILL_SWITCH.ACTIVATED"));

    // Replay folds history read-only and never injects input.
    let effects = desktop.effects().len();
    let replay = call(&mut c, "computer_use.replay", json!({})).await;
    assert_eq!(replay["mode"], "replay_read_only");
    assert_eq!(replay["report"]["injected"], 0);
    assert!(replay["report"]["actions_admitted"].as_u64().unwrap() >= 1);
    assert_eq!(desktop.effects().len(), effects);

    // Crash: an admission without an outcome is committed, then the daemon restarts.
    let orphan = json!([{
        "type": "COMPUTER_USE.ACTION.ADMITTED",
        "payload": {"action_id": "ca_lost", "lease_id": "cl_lost", "window_id": 1, "kind": "press"},
        "tags": [{"key": "leaseId", "value": "cl_lost"}],
    }]);
    call(
        &mut c,
        "command.submit",
        submit_params(CommandId::generate(), orphan),
    )
    .await;
    drop(c);
    daemon.shutdown().await;

    let daemon = start(cfg).await;
    let mut c = client(&daemon).await;
    let fresh = std::fs::read_to_string(&attest_path).unwrap();
    assert!(fresh != att, "the attestation is re-minted on every start");
    let att = fresh;
    let uncertain = call(&mut c, "computer_use.uncertain", json!({})).await;
    assert_eq!(uncertain["uncertain"][0]["action_id"], "ca_lost");
    assert_eq!(
        code(&mut c, "computer_use.lease.acquire", acquire(1, &att)).await,
        codes::UNCERTAIN_EFFECT
    );
    assert!(store_types(&mut c)
        .await
        .iter()
        .any(|t| t == "COMPUTER_USE.EFFECT.UNCERTAIN"));
    assert_ne!(
        code(
            &mut c,
            "computer_use.reconcile",
            json!({"action_id": "ca_lost"})
        )
        .await,
        "ok"
    );
    call(
        &mut c,
        "computer_use.reconcile",
        json!({"action_id": "ca_lost", "by_human": true, "consent_attestation": att}),
    )
    .await;
    let acquired = call(&mut c, "computer_use.lease.acquire", acquire(1, &att)).await;
    let lease = json!({"thread_id":"t", "lease_id":acquired["lease_id"]});
    let released = call(&mut c, "computer_use.lease.release", lease.clone()).await;
    assert_eq!(released["released"], true);
    let after = call(&mut c, "computer_use.lease.get", lease).await;
    assert_eq!(after["state"]["reason"], "released");
    assert_eq!(
        desktop.effects().len(),
        effects,
        "restart and reconciliation inject nothing"
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn scenario_4_xcode_build_diagnostics_and_signing_escalation() {
    let home = Home::new();
    let mut cfg = config(&home);
    let runner = ScriptedRunner::new(&["xcodebuild", "xcrun"]);
    runner.on(
        &["xcodebuild"],
        65,
        "/w/App/ContentView.swift:7:9: error: cannot find 'Foo' in scope\n** BUILD FAILED **\n",
    );
    let mut b = Backends::platform_default();
    b.runner = Arc::new(runner.clone());
    b.devices = Vec::new();
    cfg.native.backends = b;
    let daemon = start(cfg).await;
    let mut c = client(&daemon).await;
    let target = json!({"project": "App/App.xcodeproj", "scheme": "App", "destination": {"kind": "simulator", "name": "iPhone 16"}, "build_log": "app-build"});

    let plan = call(
        &mut c,
        "xcode.plan",
        json!({"command": "build", "target": target}),
    )
    .await;
    assert_eq!(plan["invocation"]["program"], "xcodebuild");
    let res = call(
        &mut c,
        "xcode.run",
        json!({"thread_id": "t", "target": target, "command": "build"}),
    )
    .await;
    assert_eq!(res["report"]["status"], "failed");
    assert_eq!(res["report"]["diagnostics"][0]["line"], 7);
    let log_path = res["build_log_path"].as_str().unwrap().to_owned();
    assert!(log_path.contains("xcode-logs"));
    assert!(std::fs::read_to_string(&log_path)
        .unwrap()
        .contains("BUILD FAILED"));
    let diagnostics = call(
        &mut c,
        "xcode.diagnostics",
        json!({
            "output": std::fs::read_to_string(&log_path).unwrap()
        }),
    )
    .await;
    assert_eq!(diagnostics["diagnostics"], res["report"]["diagnostics"]);
    let calls = runner.calls().len();

    let e = code(&mut c, "xcode.run", json!({"thread_id": "t", "target": target, "command": "build", "settings": {"CODE_SIGN_IDENTITY": "Apple Development"}})).await;
    assert_eq!(e, codes::HUMAN_ESCALATION);
    assert_eq!(runner.calls().len(), calls, "signing changes never execute");
    let caps = call(&mut c, "xcode.capabilities", json!({})).await;
    assert_eq!(caps["signing_changes"], "always_escalated_to_human");

    let types = store_types(&mut c).await;
    assert!(pos(&types, "XCODE.COMMAND.ADMITTED") < pos(&types, "XCODE.COMMAND.FAILED"));
    assert!(types.iter().any(|t| t == "XCODE.SIGNING.ESCALATED"));
    daemon.shutdown().await;
}

#[tokio::test]
async fn scenario_5_telemetry_wal_self_healing_and_perf_gate() {
    let home = Home::new();
    let mut cfg = config(&home);
    cfg.health.wal_passive_bytes = 1;
    cfg.health.wal_truncate_bytes = 64 * 1024;
    let daemon = start(cfg).await;
    let mut c = client(&daemon).await;

    // Perf gate: sustained command.submit throughput and telemetry latency over IPC.
    const SUBMITS: usize = 100;
    const PER: usize = 20;
    let started = Instant::now();
    for s in 0..SUBMITS {
        let events: Vec<Value> = (0..PER)
            .map(|i| task_event(&format!("task-{s}-{i}"), &format!("wf-{}", s % 8)))
            .collect();
        call(
            &mut c,
            "command.submit",
            submit_params(CommandId::generate(), Value::Array(events)),
        )
        .await;
    }
    let elapsed = started.elapsed();
    let eps = (SUBMITS * PER) as f64 / elapsed.as_secs_f64();
    println!(
        "perf: {} events over IPC in {elapsed:?} ({eps:.0} ev/s)",
        SUBMITS * PER
    );
    assert!(
        eps >= 200.0,
        "IPC submit throughput regressed: {eps:.0} ev/s"
    );

    let mut lat = Vec::new();
    let mut tel = Value::Null;
    for _ in 0..20 {
        let t = Instant::now();
        tel = call(&mut c, "daemon.telemetry", json!({})).await;
        lat.push(t.elapsed());
    }
    lat.sort_unstable();
    let p95 = lat[18];
    println!("perf: daemon.telemetry p95 {p95:?}");
    assert!(
        p95 < Duration::from_millis(500),
        "telemetry p95 regressed: {p95:?}"
    );

    assert!(tel["store"]["event_count"].as_u64().unwrap() >= (SUBMITS * PER) as u64);
    assert!(tel["store"]["db_bytes"].as_u64().unwrap() > 0);
    assert!(tel["store"]["wal_bytes"].as_u64().unwrap() > 0);
    assert!(tel["store"]["appends"]["events_total"].as_u64().unwrap() >= (SUBMITS * PER) as u64);
    assert_eq!(tel["ipc"]["clients"], 1);
    assert_eq!(tel["pty"]["running"], 0);
    assert_eq!(tel["leases"]["computer_leases_active"], 0);
    assert_eq!(tel["outbox"]["backlog"], 0);
    assert!(tel["uptime_ms"].is_u64());
    assert!(
        tel["memory"]["rss_bytes"].as_u64().unwrap_or(0) > 0 || tel["memory"]["reason"].is_string()
    );

    // Health check sees the WAL over threshold; heal truncates it and stays consistent.
    let check = call(&mut c, "daemon.health.check", json!({"deep": true})).await;
    assert_eq!(check["healthy"], false);
    assert!(check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["code"].as_str().unwrap().starts_with("WAL_OVER")));
    let heal = call(
        &mut c,
        "daemon.heal",
        json!({"checkpoint": "truncate", "force_outbox": true}),
    )
    .await;
    assert!(heal["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a.as_str().unwrap().starts_with("wal_checkpoint")));
    let cp = &heal["checkpoint"];
    assert_eq!(cp["mode"], "truncate");
    assert_eq!(cp["busy"], false);
    assert_eq!(cp["wal_bytes_after"], 0);
    assert_eq!(heal["sweep"]["computer_leases_expired"], 0);

    let after = call(&mut c, "daemon.telemetry", json!({})).await;
    assert_eq!(after["store"]["last_checkpoint"]["mode"], "truncate");
    assert_eq!(after["health"]["heals"], 1);
    let types = store_types(&mut c).await;
    assert!(pos(&types, "DAEMON.HEALTH.DEGRADED") < pos(&types, "DAEMON.HEALTH.HEALED"));
    assert_eq!(
        types
            .iter()
            .filter(|t| *t == "TASK.CREATE.COMPLETED")
            .count(),
        SUBMITS * PER
    );
    assert_eq!(
        call(&mut c, "daemon.health.check", json!({"deep": true})).await["findings"]
            .as_array()
            .unwrap()
            .iter()
            // Low free space depends on the disk the test runs on, not on this daemon.
            .filter(|f| f["healable"] == false && f["code"] != "DISK_SPACE_LOW")
            .count(),
        0
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn consent_needs_the_configured_surface_executable_not_just_the_file() {
    let home = Home::new();
    let mut cfg = config(&home);
    // Another binary is the consent surface: this peer can read the file but is not it.
    cfg.native_consent_executable = Some(std::path::PathBuf::from("/bin/sh"));
    let desktop = FakeDesktop::new();
    desktop.add_window(
        window(1, "com.apple.dt.Xcode", "Xcode"),
        vec![el("run", "button", "Run", 10)],
    );
    let mut b = Backends::platform_default();
    b.desktop = Arc::new(desktop);
    cfg.native.backends = b;
    let daemon = start(cfg.clone()).await;
    let mut c = client(&daemon).await;
    let att = attestation(&cfg);
    let req = json!({"thread_id": "t", "window_id": 1, "allowed_actions": ["press"], "approved_by_human": true, "consent_attestation": att});
    assert_eq!(
        code(&mut c, "computer_use.lease.acquire", req).await,
        "CONSENT_REQUIRED"
    );
    daemon.shutdown().await;

    // No consent surface configured: no attestation is minted at all.
    let home = Home::new();
    let mut cfg = config(&home);
    cfg.native_consent_executable = None;
    let daemon = start(cfg.clone()).await;
    assert!(!cfg
        .native
        .state_root
        .join(tammad::ipc::ATTESTATION_FILE)
        .exists());
    daemon.shutdown().await;
}

#[path = "native_runtime/consent.rs"]
mod consent;
