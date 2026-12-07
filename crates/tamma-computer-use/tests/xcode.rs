//! D11-4 service behavior: typed build with diagnostics + build log binding, signing
//! escalation that never runs, and governed MCP discovery.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::json;
use tamma_computer_use::exec::ScriptedRunner;
use tamma_computer_use::xcode::{McpTool, StaticMcpProbe};
use tamma_computer_use::{
    codes, AuditEvent, AuditSink, Backends, CallContext, ManualClock, NativeRuntime, RuntimeConfig,
};

#[test]
fn typed_build_diagnostics_and_signing_escalation() {
    let dir = tempfile::tempdir().unwrap();
    let runner = ScriptedRunner::new(&["xcodebuild", "xcrun", "swift"]);
    runner.on(
        &["xcodebuild"],
        65,
        "/w/App/ContentView.swift:7:9: error: cannot find 'Foo' in scope\n/w/App/App.swift:2:1: warning: deprecated\n** BUILD FAILED **\n",
    );
    runner.on(
        &["swift", "test"],
        0,
        "✔ Test ok() passed after 0.01 seconds.\nBuild complete!\n",
    );
    let log = Arc::new(Mutex::new(Vec::<AuditEvent>::new()));
    let l = log.clone();
    let sink: AuditSink = Arc::new(move |e: &AuditEvent| {
        l.lock().unwrap().push(e.clone());
        Ok(())
    });
    let mut cfg = RuntimeConfig::new(dir.path().to_owned());
    let mut b = Backends::platform_default();
    b.runner = Arc::new(runner.clone());
    b.mcp = Arc::new(StaticMcpProbe(vec![McpTool {
        name: "build_project".into(),
        mutating: true,
    }]));
    cfg.backends = b;
    cfg.clock = Arc::new(ManualClock::new(0));
    let rt = NativeRuntime::open(cfg, sink).unwrap();
    let ctx = CallContext::human("");
    let target = json!({"project": "App/App.xcodeproj", "scheme": "App", "destination": {"kind": "simulator", "name": "iPhone 16"}, "build_log": "app-build"});

    let res = rt
        .dispatch(
            "xcode.run",
            &json!({"thread_id": "t", "target": target, "command": "build"}),
            &ctx,
        )
        .unwrap();
    assert_eq!(res["report"]["status"], "failed");
    assert_eq!(res["report"]["errors"], 1);
    assert_eq!(res["report"]["diagnostics"][0]["line"], 7);
    assert_eq!(res["binding"]["scheme"], "App");
    let log_path = std::path::PathBuf::from(res["build_log_path"].as_str().unwrap());
    assert!(
        log_path.starts_with(dir.path().join("xcode-logs")),
        "logs stay in the daemon-owned directory"
    );
    let escape = json!({"project": "App/App.xcodeproj", "scheme": "App", "destination": {"kind": "simulator", "name": "iPhone 16"}, "build_log": "/etc/evil"});
    let e = rt
        .dispatch(
            "xcode.run",
            &json!({"thread_id": "t", "target": escape, "command": "build"}),
            &ctx,
        )
        .unwrap_err();
    assert_eq!(e.code, codes::PATH_ESCAPE);
    // Human approval asserted in params is refused without the consent surface.
    let agent = CallContext::agent("agent-1");
    let e = rt.dispatch("computer_use.lease.acquire", &json!({"thread_id": "t", "window_id": 1, "allowed_actions": ["press"], "approved_by_human": true}), &agent).unwrap_err();
    assert_eq!(e.code, codes::CONSENT_REQUIRED);
    let e = rt
        .dispatch(
            "computer_use.mode.set",
            &json!({"mode": "scoped_leases"}),
            &agent,
        )
        .unwrap_err();
    assert_eq!(e.code, codes::CONSENT_REQUIRED);
    assert!(std::fs::read_to_string(&log_path)
        .unwrap()
        .contains("BUILD FAILED"));
    let calls_before = runner.calls().len();

    // Signing changes escalate and never run.
    let e = rt
        .dispatch("xcode.run", &json!({"thread_id": "t", "target": target, "command": "build", "settings": {"DEVELOPMENT_TEAM": "TEAM123"}}), &ctx)
        .unwrap_err();
    assert_eq!(e.code, codes::HUMAN_ESCALATION);
    assert_eq!(
        runner.calls().len(),
        calls_before,
        "escalated commands are never executed"
    );
    let types: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.event_type.clone())
        .collect();
    assert!(types.contains(&"XCODE.SIGNING.ESCALATED".to_owned()));
    assert!(types.contains(&"XCODE.COMMAND.ADMITTED".to_owned()));

    let res = rt
        .dispatch(
            "xcode.run",
            &json!({"thread_id": "t", "command": "swift_test", "package_path": "Pkg"}),
            &ctx,
        )
        .unwrap();
    assert_eq!(res["report"]["status"], "succeeded");
    assert_eq!(res["report"]["tests_passed"], 1);

    let caps = rt.dispatch("xcode.capabilities", &json!({}), &ctx).unwrap();
    assert_eq!(
        caps["mcp"]["tools"][0]["allowed"], false,
        "mutating MCP tools need workspace approval"
    );
    assert_eq!(caps["signing_changes"], "always_escalated_to_human");

    let plan = rt
        .dispatch(
            "xcode.plan",
            &json!({"command": "sim_open_url", "udid": "booted", "url": "myapp://x"}),
            &ctx,
        )
        .unwrap();
    assert_eq!(
        plan["invocation"]["args"],
        json!(["simctl", "openurl", "booted", "myapp://x"])
    );
}

#[test]
fn xcode_bridge_discovery_reports_the_reason_tool_listing_is_unavailable() {
    use tamma_computer_use::xcode::{discover_mcp, McpPolicy, XcrunMcpProbe};
    let runner = Arc::new(ScriptedRunner::new(&["xcrun"]));
    let probe = XcrunMcpProbe {
        runner: runner.clone(),
    };
    let policy = McpPolicy::default();
    #[cfg(target_os = "macos")]
    {
        runner.on(&["xcrun", "--find", "mcpbridge"], 1, "");
        runner.on(&["xcrun", "--find", "mcpbridge"], 0, "fixture/mcpbridge");
        let absent = discover_mcp(&probe, &policy);
        assert_eq!(absent["available"], false);
        assert_eq!(absent["code"], codes::PLATFORM_UNAVAILABLE);
        let found = discover_mcp(&probe, &policy);
        assert_eq!(found["available"], false);
        assert_eq!(found["code"], codes::UNSUPPORTED);
        assert!(found["reason"]
            .as_str()
            .unwrap()
            .contains("governed MCP client"));
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            discover_mcp(&probe, &policy)["code"],
            codes::PLATFORM_UNAVAILABLE
        );
        assert!(runner.calls().is_empty());
    }
}

#[test]
fn planning_simulator_commands_validates_the_target_before_execution() {
    use tamma_computer_use::xcode::{parse_diagnostics, plan, XcodeCommand};
    assert!(plan(None, &XcodeCommand::Clean, &[], &[])
        .unwrap_err()
        .message
        .contains("target"));
    let launch = |udid: &str, id: &str| {
        plan(
            None,
            &XcodeCommand::SimLaunch {
                udid: udid.into(),
                bundle_id: id.into(),
            },
            &[],
            &[],
        )
    };
    assert!(launch("beef-1234", "org.example.app").is_ok());
    for (id, bundle) in [("zz", "org.example.app"), ("beef-1234", "two words")] {
        assert_eq!(
            launch(id, bundle).unwrap_err().kind,
            tamma_computer_use::ErrorKind::Invalid
        );
    }
    let report = parse_diagnostics("folder:source.swift:7: warning: deprecated");
    assert_eq!(
        report.diagnostics[0].file.as_deref(),
        Some("folder:source.swift")
    );
    assert_eq!(report.diagnostics[0].line, Some(7));
}
