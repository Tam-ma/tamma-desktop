//! D11-2 broker behavior: pinning, latest-frame queue, geometry-bound refs, single
//! controller with handoff, remote SSH pinning and loss.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_computer_use::device::{
    DeviceSignal, FakeDeviceBackend, FakeInput, FakeSshLink, FrameMeta, Orientation, Platform,
    RemoteMacBackend,
};
use tamma_computer_use::{
    codes, memory_sink, Backends, CallContext, CuError, ManualClock, NativeRuntime, RuntimeConfig,
};

fn rt_with(
    devices: Vec<Arc<dyn tamma_computer_use::device::DeviceBackend>>,
    clock: &ManualClock,
) -> (NativeRuntime, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = RuntimeConfig::new(dir.path().to_owned());
    let mut b = Backends::platform_default();
    b.devices = devices;
    cfg.backends = b;
    cfg.clock = Arc::new(clock.clone());
    (NativeRuntime::open(cfg, memory_sink().0).unwrap(), dir)
}

fn call(rt: &NativeRuntime, m: &str, p: Value) -> Result<Value, CuError> {
    rt.dispatch(m, &p, &CallContext::human(""))
}

#[test]
fn pinned_session_frames_rotation_and_handoff() {
    let clock = ManualClock::new(1_000);
    let android = FakeDeviceBackend::new("android_fake", "local", Platform::Android);
    android.add_device("emulator-5554", "Pixel 8", 1080, 2400);
    let (rt, _dir) = rt_with(vec![Arc::new(android.clone())], &clock);
    let t = "orc";
    let listed = call(&rt, "device.session.list", json!({})).unwrap();
    assert_eq!(listed["devices"][0]["device_id"], "emulator-5554");

    let e = call(&rt, "device.session.open", json!({"thread_id": t, "backend": "android_fake", "device_id": "emulator-5554", "device_generation": 9})).unwrap_err();
    assert_eq!(e.code, codes::DEVICE_NOT_PINNED);
    let s = call(
        &rt,
        "device.session.open",
        json!({"thread_id": t, "backend": "android_fake", "device_id": "emulator-5554"}),
    )
    .unwrap();
    let sid = s["session_id"].as_str().unwrap().to_owned();
    assert_eq!(s["pin"]["device_generation"], 1);
    // One controller per device.
    let e = call(
        &rt,
        "device.session.open",
        json!({"thread_id": "other", "backend": "android_fake", "device_id": "emulator-5554"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::NOT_CONTROLLER);

    // Bounded latest-frame queue: 6 frames at 60 fps, 1 stale generation frame.
    for i in 0..6u64 {
        android.push_frame("emulator-5554", i, 1_000 + i * 16);
    }
    android.push_raw_frame(
        "emulator-5554",
        FrameMeta {
            generation: 0,
            seq: 99,
            orientation: Orientation::Portrait,
            width: 1080,
            height: 2400,
            timestamp_ms: 1_200,
        },
    );
    clock.set(1_100);
    let f = call(
        &rt,
        "device.session.frame",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    assert_eq!(f["frame"]["seq"], 5);
    assert_eq!(f["frame"]["orientation"], "portrait");
    let r = call(
        &rt,
        "device.session.report",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    assert_eq!(r["presented"], 1);
    assert_eq!(r["dropped_stale"], 1);
    assert!(r["dropped_superseded"].as_u64().unwrap() >= 5);
    assert_eq!(r["glass_to_glass_p50_ms"], 20);

    // Snapshot ref → tap; rotation invalidates it.
    let snap = call(
        &rt,
        "device.session.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    let login = snap["elements"][0]["ref"].as_str().unwrap().to_owned();
    let g = snap["geometry"]["generation"].as_u64().unwrap();
    call(
        &rt,
        "device.session.tap",
        json!({"thread_id": t, "session_id": sid, "target": {"ref": login}}),
    )
    .unwrap();
    // Pane-point translation against current geometry (pane 540x1200 = scale 0.5).
    call(&rt, "device.session.tap", json!({"thread_id": t, "session_id": sid, "target": {"x": 270.0, "y": 600.0, "pane_width": 540, "pane_height": 1200, "geometry_generation": g}})).unwrap();
    assert_eq!(
        android.inputs()[1],
        FakeInput::Tap("emulator-5554".into(), 540, 1200)
    );
    android.rotate("emulator-5554", Orientation::LandscapeLeft);
    let e = call(
        &rt,
        "device.session.tap",
        json!({"thread_id": t, "session_id": sid, "target": {"ref": login}}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::STALE_GEOMETRY);
    let e = call(&rt, "device.session.tap", json!({"thread_id": t, "session_id": sid, "target": {"x": 1.0, "y": 1.0, "pane_width": 10, "pane_height": 10, "geometry_generation": g}})).unwrap_err();
    assert_eq!(e.code, codes::STALE_GEOMETRY);
    // Frames from the old orientation are stale now.
    android.push_raw_frame(
        "emulator-5554",
        FrameMeta {
            generation: 1,
            seq: 100,
            orientation: Orientation::Portrait,
            width: 1080,
            height: 2400,
            timestamp_ms: 1_300,
        },
    );
    let r = call(
        &rt,
        "device.session.report",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    assert_eq!(r["dropped_stale"], 2);

    // Human handoff pauses agent input before control transfers.
    let h = call(
        &rt,
        "device.session.handoff",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    assert_eq!(h["agent_paused_before_transfer"], true);
    let before = android.inputs().len();
    let e = call(
        &rt,
        "device.session.type",
        json!({"thread_id": t, "session_id": sid, "text": "hi"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::PAUSED);
    assert_eq!(android.inputs().len(), before);
    let resumed = call(
        &rt,
        "device.session.resume",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    assert_eq!(resumed["controller"], "agent");
    call(
        &rt,
        "device.session.deep_link",
        json!({"thread_id": t, "session_id": sid, "url": "myapp://item/1"}),
    )
    .unwrap();
    assert!(call(
        &rt,
        "device.session.deep_link",
        json!({"thread_id": t, "session_id": sid, "url": "javascript:alert(1)"})
    )
    .is_err());

    // Capture denial invalidates refs and refuses pointer input.
    android.signal(
        "emulator-5554",
        DeviceSignal::CaptureDenied {
            reason: "screen recording permission".into(),
        },
    );
    let snap = call(
        &rt,
        "device.session.snapshot",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
    let r = snap["elements"][0]["ref"].as_str().unwrap().to_owned();
    let e = call(
        &rt,
        "device.session.tap",
        json!({"thread_id": t, "session_id": sid, "target": {"ref": r}}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::CAPTURE_DENIED);
    android.signal("emulator-5554", DeviceSignal::CaptureRestored);

    // Replacement ends control.
    android.signal("emulator-5554", DeviceSignal::Replaced { generation: 2 });
    let e = call(
        &rt,
        "device.session.type",
        json!({"thread_id": t, "session_id": sid, "text": "x"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::DEVICE_NOT_PINNED);
    call(
        &rt,
        "device.session.close",
        json!({"thread_id": t, "session_id": sid}),
    )
    .unwrap();
}

#[test]
fn remote_mac_pins_host_identity_and_ssh_loss_ends_control() {
    let clock = ManualClock::new(0);
    let link = FakeSshLink::new("SHA256:pinned");
    *link.simctl_json.lock().unwrap() = r#"{"devices":{"ios":[{"udid":"AB-12","name":"iPhone 16","state":"Booted","isAvailable":true}]}}"#.to_owned();
    let remote = RemoteMacBackend::new("mac-mini", "SHA256:pinned", Arc::new(link.clone()));
    let (rt, _dir) = rt_with(vec![Arc::new(remote)], &clock);
    let t = "orc";
    let s = call(&rt, "device.session.open", json!({"thread_id": t, "backend": "ios_remote_ssh", "host_id": "mac-mini", "device_id": "AB-12"})).unwrap();
    let sid = s["session_id"].as_str().unwrap().to_owned();
    call(
        &rt,
        "device.session.deep_link",
        json!({"thread_id": t, "session_id": sid, "url": "myapp://x"}),
    )
    .unwrap();
    assert!(link
        .calls()
        .iter()
        .any(|c| c.contains(&"openurl".to_owned())));
    assert_eq!(
        call(
            &rt,
            "device.session.report",
            json!({"thread_id": t, "session_id": sid})
        )
        .unwrap()["link_latency_ms"],
        18
    );

    // Link drop: control ends and refs are invalidated.
    link.set_alive(false);
    let e = call(
        &rt,
        "device.session.deep_link",
        json!({"thread_id": t, "session_id": sid, "url": "myapp://y"}),
    )
    .unwrap_err();
    assert_eq!(e.code, codes::LINK_LOST);

    // Identity mismatch refuses a new session.
    link.set_alive(true);
    link.set_identity("SHA256:attacker");
    let e = call(&rt, "device.session.open", json!({"thread_id": t, "backend": "ios_remote_ssh", "host_id": "mac-mini", "device_id": "AB-12"})).unwrap_err();
    assert_eq!(e.code, codes::PLATFORM_UNAVAILABLE);
    let caps = call(&rt, "device.session.list", json!({})).unwrap();
    assert_eq!(caps["backends"][0]["capabilities"]["available"], false);
}

#[test]
fn platform_defaults_report_honestly() {
    let clock = ManualClock::new(0);
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = RuntimeConfig::new(dir.path().to_owned());
    cfg.clock = Arc::new(clock);
    let rt = NativeRuntime::open(cfg, memory_sink().0).unwrap();
    let list = call(&rt, "device.session.list", json!({})).unwrap();
    for b in list["backends"].as_array().unwrap() {
        let caps = &b["capabilities"];
        assert_eq!(
            caps["frames"], false,
            "frames come from the Desktop media broker"
        );
        assert!(caps["reason"].is_string());
    }
}

#[path = "devices/device_commands.rs"]
mod device_commands;
