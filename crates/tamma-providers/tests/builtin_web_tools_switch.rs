//! Tests for disabling built-in web tools on restricted non-web steps and driver capability
//! gating (`Capabilities::disables_builtin_web_tools` / `Capabilities::satisfies_request`).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;

use tamma_core::agent_pids::AgentPidRegistry;
use tamma_providers::driver::{Capabilities, DriverContext, ProviderDriver, SessionInventory};
use tamma_providers::drivers::{
    AcpDriver, ClaudeDriver, CodexDriver, ExtraHarness, ExtraHarnessDriver,
};
use tamma_providers::ids::DriverKind;
use tamma_providers::launch_env::LaunchEnv;
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{AccountHome, InstanceSpec, Registry};
use tamma_providers::tool_allowlist::{allows_web_tools, is_builtin_web_tool_name};

fn ctx_for(driver: &str, config: serde_json::Value) -> (tempfile::TempDir, DriverContext) {
    let dir = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(dir.path().join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                account_home: AccountHome::Isolated,
                instance_id: format!("{driver}-test"),
                driver: driver.into(),
                config: Some(config),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let env = LaunchEnv::build(&inst, &profile, &[], None);
    let ctx = DriverContext {
        instance: inst,
        profile_root: profile.root,
        cwd: Some(dir.path().to_path_buf()),
        env,
        mcp_servers: Vec::new(),
        agent_pids: AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };
    (dir, ctx)
}

#[test]
fn allows_web_tools_and_builtin_web_tool_name_classify_expected_names() {
    assert!(!allows_web_tools(&[
        "read".into(),
        "grep".into(),
        "edit".into()
    ]));
    assert!(allows_web_tools(&["read".into(), "web_search".into()]));
    assert!(allows_web_tools(&["read".into(), "WebFetch".into()]));
    assert!(allows_web_tools(&["codesearch".into()]));

    assert!(is_builtin_web_tool_name("WebSearch"));
    assert!(is_builtin_web_tool_name("WebFetch"));
    assert!(is_builtin_web_tool_name("web_search"));
    assert!(is_builtin_web_tool_name("search_web"));
    assert!(is_builtin_web_tool_name("codesearch"));
    assert!(!is_builtin_web_tool_name("Read"));
    assert!(!is_builtin_web_tool_name("Bash"));
}

#[test]
fn capabilities_satisfies_request_keeps_existing_flows_and_gates_strict_non_web_steps() {
    let non_web = vec!["read".to_owned(), "grep".to_owned(), "glob".to_owned()];
    let with_web = vec!["read".to_owned(), "web_search".to_owned()];

    // Claude, Codex app-server, and OpenCode serve_bridge report disables_builtin_web_tools = true.
    let (_d1, claude_ctx) = ctx_for("claude", json!({}));
    let claude_caps = ClaudeDriver::new().capabilities(&claude_ctx);
    assert!(claude_caps.disables_builtin_web_tools);
    assert!(claude_caps.satisfies_request(Some(&non_web), false));
    assert!(claude_caps.satisfies_request(Some(&non_web), true));

    let (_d2, codex_ctx) = ctx_for("codex", json!({"transport": "app_server"}));
    let codex_caps = CodexDriver::new().capabilities(&codex_ctx);
    assert!(codex_caps.disables_builtin_web_tools);
    assert!(codex_caps.satisfies_request(Some(&non_web), true));

    let (_d3, oc_ctx) = ctx_for(
        "opencode",
        json!({"transport": "serve_bridge", "bridge_command": "/bin/true"}),
    );
    let oc_caps = ExtraHarnessDriver::new(ExtraHarness::OpenCode).capabilities(&oc_ctx);
    assert!(oc_caps.disables_builtin_web_tools);
    assert!(oc_caps.satisfies_request(Some(&non_web), true));

    // ACP driver without a CLI switch keeps disables_builtin_web_tools = false:
    // existing flows (`require_builtin_web_disabled == false`) remain compatible, while strict
    // non-web steps (`require_builtin_web_disabled == true`) skip it unless web tools are allowed.
    let mut acp_caps = Capabilities::none(tamma_providers::driver::Protocol::Acp);
    acp_caps.enforces_tool_allowlist = true;
    acp_caps.asks_before_actions = true;
    assert!(!acp_caps.disables_builtin_web_tools);
    assert!(acp_caps.satisfies_request(Some(&non_web), false));
    assert!(!acp_caps.satisfies_request(Some(&non_web), true));
    assert!(acp_caps.satisfies_request(Some(&with_web), true));

    // Real AcpDriver with a verified `agy` binary path reports enforces_tool_allowlist = true
    // and disables_builtin_web_tools = false with a clear capability note.
    let agy_dir = tempfile::tempdir().unwrap();
    let agy_bin = agy_dir
        .path()
        .join(if cfg!(windows) { "agy.exe" } else { "agy" });
    std::fs::write(&agy_bin, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agy_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (_d4, agy_ctx) = ctx_for("antigravity", json!({"binary": agy_bin.to_string_lossy()}));
    let agy_caps = AcpDriver::new(DriverKind::Antigravity).capabilities(&agy_ctx);
    assert!(agy_caps.enforces_tool_allowlist);
    assert!(!agy_caps.disables_builtin_web_tools);
    assert!(agy_caps
        .notes
        .iter()
        .any(|n| n.contains("built-in web tools cannot be disabled")));
}

#[test]
fn session_inventory_detects_builtin_web_tools_from_start_message() {
    let clean = SessionInventory {
        tools: 3,
        tool_names: vec!["Read".into(), "Edit".into(), "Bash".into()],
        ..SessionInventory::default()
    };
    assert!(clean.builtin_web_tools().is_empty());

    let leaked = SessionInventory {
        tools: 4,
        tool_names: vec![
            "Read".into(),
            "WebSearch".into(),
            "WebFetch".into(),
            "Bash".into(),
        ],
        ..SessionInventory::default()
    };
    assert_eq!(leaked.builtin_web_tools(), vec!["WebSearch", "WebFetch"]);
}
