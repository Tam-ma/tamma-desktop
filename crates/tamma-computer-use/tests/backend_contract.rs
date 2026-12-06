#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_computer_use::{
    browser::{
        backend::TabTarget, parse_page_audit, BackendKind, BrowserBackend, PreviewOp,
        UnattachedBackend,
    },
    ErrorKind,
};

#[test]
fn unattached_capabilities_match_session_admission_for_every_backend() {
    for kind in BackendKind::ALL {
        let (external, headless) = match kind {
            BackendKind::WryChild => (false, false),
            BackendKind::HeadlessChromium => (false, true),
            BackendKind::CdpChromium | BackendKind::ExtensionTab | BackendKind::SafariWebdriver => {
                (true, false)
            }
        };
        let backend = UnattachedBackend::new(kind);
        let caps = backend.capabilities();
        assert_eq!(kind.is_external(), external);
        assert_eq!(kind.is_headless(), headless);
        assert_eq!(caps.headless, headless);
        assert!(!caps.available);
        assert_eq!(caps.unsupported(), PreviewOp::ALL);
        for op in PreviewOp::ALL {
            assert!(!caps.supports(op));
        }
        let error = backend
            .open_tab(TabTarget::External { tab_id: "tab" })
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert_eq!(caps.reason.as_deref(), Some(error.message.as_str()));
    }
}

#[test]
fn every_preview_operation_has_the_expected_effect_class_and_wire_name() {
    use PreviewOp::*;
    for op in PreviewOp::ALL {
        let mutating = match op {
            Navigate | Click | Type | Select => true,
            Snapshot | Screenshot | Console | Network | Viewport | Appearance | Recording => false,
        };
        assert_eq!(op.is_mutating(), mutating);
        assert_eq!(json!(op), op.as_str());
    }
}

#[test]
fn visual_audit_decodes_findings_and_rejects_malformed_status() {
    let data = json!({"title":"Preview","broken_links":[{"selector":"#next","href":"missing","reason":"http","status":404}]});
    let report = parse_page_audit(data.clone()).unwrap();
    assert_eq!(report.title, "Preview");
    assert_eq!(report.broken_links[0].status, Some(404));
    assert!(report.contrast_issues.is_empty());
    let mut invalid = data;
    invalid["broken_links"][0]["status"] = json!("404");
    assert_eq!(
        parse_page_audit(invalid).unwrap_err().kind,
        ErrorKind::Internal
    );
}

#[test]
fn detection_agrees_with_capabilities_without_starting_a_browser() {
    use tamma_computer_use::browser::{
        active_cdp_ports, find_chromium_binary, HeadlessChromiumBackend,
    };
    let headless = HeadlessChromiumBackend::auto();
    let path = find_chromium_binary();
    assert_eq!(headless.binary(), path.as_deref());
    assert_eq!(headless.capabilities().available, path.is_some());
    assert!(active_cdp_ports().is_empty());
}

#[test]
fn ssh_runner_preserves_arguments_and_the_pinned_host_policy() {
    use std::sync::Arc;
    use tamma_computer_use::{
        device::{SshLink, SystemSshLink},
        exec::ScriptedRunner,
    };
    let runner = Arc::new(ScriptedRunner::new(&["ssh"]));
    let known_hosts = std::path::PathBuf::from("fixture_hosts");
    assert!(SystemSshLink::new(runner.clone(), "", known_hosts.clone(), "fixture").is_err());
    let ssh =
        SystemSshLink::new(runner.clone(), "fixture.invalid", known_hosts, "fixture").unwrap();
    runner.on(&["ssh"], 0, "frame");
    let out = ssh.exec(&["helper", "two words"]).unwrap();
    assert_eq!(out.stdout_text(), "frame");
    assert!(out.success());
    let calls = runner.calls();
    assert_eq!(
        &calls[0].args[calls[0].args.len() - 2..],
        ["'helper'", "'two words'"]
    );
    assert!(calls[0]
        .args
        .iter()
        .any(|a| a == "UserKnownHostsFile=fixture_hosts"));
    assert!(calls[0]
        .args
        .iter()
        .any(|a| a == "StrictHostKeyChecking=yes"));
    assert!(ssh.exec(&["bad\narg"]).is_err());
    assert_eq!(runner.calls().len(), 1);
}

#[test]
fn queue_metrics_follow_frame_consumption() {
    use tamma_computer_use::device::{Frame, FrameMeta, LatestFrameQueue, Orientation};
    let mut q = LatestFrameQueue::new(1, 2, Orientation::Portrait);
    assert!(q.is_empty());
    let meta = FrameMeta {
        generation: 2,
        seq: 3,
        width: 10,
        height: 20,
        timestamp_ms: 100,
        orientation: Orientation::Portrait,
    };
    assert!(q.push(Frame { meta, bytes: 10 }));
    assert_eq!(q.len(), q.report(101, None).queued);
    assert_eq!(q.take_latest(103), Some(meta));
    assert!(q.is_empty());
    assert_eq!(q.report(103, None).glass_to_glass_p50_ms, Some(3));
}

#[test]
fn static_diagnostics_reach_the_ipc_caller_without_running_xcode() {
    use tamma_computer_use::{handles, memory_sink, CallContext, NativeRuntime, RuntimeConfig};
    let dir = tempfile::tempdir().unwrap();
    let rt = NativeRuntime::open(RuntimeConfig::new(dir.path().into()), memory_sink().0).unwrap();
    let method = "xcode.diagnostics";
    assert!(handles(method));
    let report = rt
        .dispatch(
            method,
            &json!({"output":"File.swift:5:2: error: missing value\n** BUILD FAILED **"}),
            &CallContext::human(""),
        )
        .unwrap();
    assert_eq!(report["status"], "failed");
    assert_eq!(report["diagnostics"][0]["message"], "missing value");
    assert_eq!(report["diagnostics"][0]["line"], 5);
    assert!(!handles("diagnostics"));
}

#[cfg(unix)]
#[test]
fn invocation_cwd_is_seen_by_the_child_process() {
    use tamma_computer_use::exec::{CommandRunner, Invocation, SystemRunner};
    let dir = tempfile::tempdir().unwrap();
    let missing = Invocation::new("pwd", ["-P"]).in_dir(&dir.path().join("absent"));
    assert_eq!(
        SystemRunner.run(&missing).unwrap_err().code,
        tamma_computer_use::codes::COMMAND_FAILED
    );
    let inv = Invocation::new("pwd", ["-P"]).in_dir(dir.path());
    let output = SystemRunner.run(&inv).unwrap();
    assert!(output.success());
    assert_eq!(
        std::path::Path::new(output.combined_text().trim()),
        dir.path().canonicalize().unwrap()
    );
}

#[test]
fn auditor_uses_the_supplied_timeline_and_wall_time_uses_unix_milliseconds() {
    use std::{
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };
    use tamma_computer_use::{audit::Auditor, clock::wall_ms, memory_sink, ManualClock};
    let clock = ManualClock::new(40);
    let auditor = Auditor::new(memory_sink().0, Arc::new(clock.clone()));
    clock.advance(2);
    assert_eq!(auditor.clock().now_ms(), 42);
    let epoch_ms = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    };
    let before = epoch_ms();
    let observed = u128::from(wall_ms());
    assert!((before..=epoch_ms()).contains(&observed));
}

#[path = "backend_contract/platform_responses.rs"]
mod platform_responses;
#[path = "backend_contract/unattached.rs"]
mod unattached;

#[test]
fn broker_diagnostics_describe_available_adapters_without_session_details() {
    use tamma_computer_use::{
        clock::{Clock, MonotonicClock},
        memory_sink, CuError, NativeRuntime, RuntimeConfig,
    };
    let root = tempfile::tempdir().unwrap();
    let rt =
        NativeRuntime::open(RuntimeConfig::new(root.path().to_owned()), memory_sink().0).unwrap();
    assert!(format!("{:?}", rt.browser).contains("backends:"));
    assert!(format!("{:?}", rt.devices).contains("backends:"));
    assert!(format!("{:?}", rt.computer).contains("adapter:"));
    assert_eq!(format!("{:?}", rt.xcode), "XcodeService { .. }");
    let err = CuError::from(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "private detail",
    ));
    assert_eq!(err.kind, ErrorKind::Internal);
    assert_eq!(
        err.to_string(),
        format!(
            "{}: i/o failure: {}",
            err.code,
            std::io::ErrorKind::NotFound
        )
    );
    let clock = MonotonicClock::default();
    let start = clock.now_ms();
    assert!(clock.now_ms() >= start);
}

#[test]
fn closed_fake_tabs_cannot_accept_input_or_export_logs() {
    use tamma_computer_use::browser::FakeBrowserBackend;
    let backend = FakeBrowserBackend::new(BackendKind::ExtensionTab);
    assert!(!backend.capabilities().supports(PreviewOp::Recording));
    assert!(!backend.capabilities().supports(PreviewOp::Viewport));
    for error in [
        backend.document("old").unwrap_err(),
        backend.navigate("old", "about:blank").unwrap_err(),
        backend.click("old", "node").unwrap_err(),
        backend.console("old").unwrap_err(),
    ] {
        assert_eq!(error.kind, ErrorKind::NotFound);
    }
}

#[test]
fn rpc_defaults_are_returned_and_bad_input_is_rejected() {
    use tamma_computer_use::{memory_sink, CallContext, NativeRuntime, RuntimeConfig};
    let dir = tempfile::tempdir().unwrap();
    let rt =
        NativeRuntime::open(RuntimeConfig::new(dir.path().to_owned()), memory_sink().0).unwrap();
    let call = |method: &str, params| rt.dispatch(method, &params, &CallContext::human(""));
    let open = call(
        "browser.external.open",
        json!({"url":"https://fixture.test"}),
    )
    .unwrap();
    assert_eq!(open["browser"], "system_default");
    assert_eq!(
        call("computer_use.kill_switch", json!({})).unwrap()["source"],
        "hotkey"
    );
    assert_eq!(
        call("browser.external.open", json!({"url":5}))
            .unwrap_err()
            .kind,
        ErrorKind::Invalid
    );
}
