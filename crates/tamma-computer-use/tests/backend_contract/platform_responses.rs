use super::*;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tamma_computer_use::{
    device::{AdbBackend, DeviceBackend, SshLink, SystemSshLink},
    exec::ScriptedRunner,
};

#[test]
fn adb_consumes_device_state_and_propagates_input_and_capture_results() {
    let runner = Arc::new(ScriptedRunner::new(&["adb"]));
    let backend = AdbBackend::new(runner.clone());
    let list = ["adb", "devices", "-l"];
    let devices = "List of devices attached\nphone device model:Phone transport_id:3\n";
    for reply in [
        devices,
        devices,
        "List of devices attached\nother device transport_id:2\n",
        "List of devices attached\nphone unauthorized transport_id:3\n",
    ] {
        runner.on(&list, 0, reply);
    }
    let listed = backend.list().unwrap();
    assert_eq!(listed[0].host_id, backend.host_id());
    runner.on(
        &["adb", "-s", "phone", "shell", "wm", "size"],
        0,
        "Physical size: 320x480",
    );
    let opened = backend.open("phone").unwrap();
    assert_eq!(
        (opened.generation, opened.width, opened.height),
        (3, 320, 480)
    );
    assert_eq!(backend.open("phone").unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(
        backend.open("phone").unwrap_err().kind,
        ErrorKind::Unavailable
    );
    let png = "fixture image bytes";
    runner.on(
        &["adb", "-s", "phone", "exec-out", "screencap", "-p"],
        0,
        png,
    );
    let shot = backend.screenshot("phone").unwrap();
    assert_eq!(
        (shot.bytes, shot.digest),
        (png.len(), hex::encode(Sha256::digest(png)))
    );
    for op in ["tap", "swipe", "text"] {
        runner.on(&["adb", "-s", "phone", "shell", "input", op], 1, "");
    }
    for (op, result) in [
        ("tap", backend.tap("phone", 2, 3)),
        ("swipe", backend.swipe("phone", (2, 3), (5, 6), 70)),
        ("text", backend.type_text("phone", "two words")),
    ] {
        assert!(result.unwrap_err().message.contains(op));
    }
}

#[test]
fn ssh_probe_reports_identity_and_latency_only_after_success() {
    let runner = Arc::new(ScriptedRunner::new(&["ssh"]));
    let link = SystemSshLink::new(
        runner.clone(),
        "fixture.invalid",
        "known_hosts".into(),
        "fixture",
    )
    .unwrap();
    for status in [0, 1, 0, 1] {
        runner.on(&["ssh"], status, "");
    }
    assert_eq!(link.host_identity().unwrap(), "fixture");
    assert_eq!(link.host_identity().unwrap_err().kind, ErrorKind::Forbidden);
    assert!(link.latency_ms().is_some());
    assert_eq!(link.latency_ms(), None);
}

#[cfg(target_os = "macos")]
#[test]
fn simulator_listing_filters_unavailable_devices_before_opening() {
    use tamma_computer_use::device::SimctlBackend;
    let runner = Arc::new(ScriptedRunner::new(&["xcrun"]));
    let sim = SimctlBackend::new(runner.clone());
    let id = "01234567-89ab-cdef-0123-456789abcdef";
    let other = "01234567-89ab-cdef-0123-456789abcdee";
    let payload = json!({"devices":{"runtime":[{"udid":id,"name":"One","state":"Booted"},{"udid":other,"name":"Old","isAvailable":false}]}});
    let list = ["xcrun", "simctl", "list", "devices", "available", "-j"];
    for _ in 0..3 {
        runner.on(&list, 0, &payload.to_string());
    }
    runner.on(&list, 0, "{");
    let visible = sim.list().unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(
        (&visible[0].device_id, &visible[0].host_id),
        (&id.to_owned(), &sim.host_id())
    );
    assert_eq!(sim.open(id).unwrap().generation, 1);
    assert_eq!(sim.open(other).unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(sim.list().unwrap_err().kind, ErrorKind::Invalid);
    runner.on(&["xcrun", "simctl", "openurl"], 1, "");
    assert!(sim
        .deep_link(id, "fixture://page")
        .unwrap_err()
        .message
        .contains("openurl"));
    runner.on(&["xcrun", "simctl", "io"], 2, "");
    assert!(sim
        .screenshot(id)
        .unwrap_err()
        .message
        .contains("screenshot"));
}

#[cfg(windows)]
#[test]
fn windows_program_lookup_accepts_the_executable_stem() {
    let with_ext = tamma_computer_use::exec::which("cmd.exe").unwrap();
    assert_eq!(tamma_computer_use::exec::which("cmd"), Some(with_ext));
}
