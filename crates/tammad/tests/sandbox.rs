//! End-to-end integration tests for OS command sandbox wiring (`#316`) in `tammad` and
//! `tamma-providers`.
//!
//! Uses neutral temporary folders for home, state root, run worktree and scratch; never touches
//! the developer's real home, keychain, or `~/.tamma`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use serde_json::json;
#[cfg(target_os = "macos")]
use serde_json::Value;
use tamma_core::StateRoot;
#[cfg(target_os = "macos")]
use tamma_providers::approvals::ReadPolicy;
#[cfg(target_os = "macos")]
use tamma_providers::driver::{McpServerSpec, ProviderDriver};
#[cfg(target_os = "macos")]
use tamma_providers::drivers::{ClaudeDriver, CodexDriver, InteractiveTurn, ScriptedFactory};
#[cfg(target_os = "macos")]
use tamma_providers::hub::{RegisterSpec, TurnSpec};
#[cfg(target_os = "macos")]
use tamma_providers::sandbox::{CommandSandbox, MCP_BYPASS_TOKEN_ENV};
#[cfg(target_os = "macos")]
use tamma_providers::turns::ActiveTurnRegistry;
#[cfg(target_os = "macos")]
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
use tammad::DaemonConfig;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct SandboxFixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
}

impl SandboxFixture {
    fn new() -> Self {
        // Keep path short for Unix domain sockets (`daemon.sock` <= ~103 bytes).
        #[cfg(unix)]
        let dir = tempfile::Builder::new()
            .prefix("tsb")
            .tempdir_in("/tmp")
            .unwrap();
        #[cfg(not(unix))]
        let dir = tempfile::Builder::new().prefix("tsb").tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let home = root.join("h");
        let state = home.join(".tamma");
        let run = state.join("wt").join("r1");
        let scratch = state.join("wt").join("s1");
        let outside = home.join("other");
        for d in [&home, &state, &run, &scratch, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh").join("id_test"), "not-a-real-key").unwrap();
        std::fs::write(outside.join("notes.txt"), "other-project").unwrap();
        std::fs::write(run.join("hello.txt"), "in-the-run").unwrap();
        std::fs::create_dir_all(run.join(".git").join("hooks")).unwrap();
        Self {
            _dir: dir,
            home,
            state,
            run,
            scratch,
            outside,
        }
    }

    fn daemon_config(&self, probe: Option<PathBuf>) -> DaemonConfig {
        let root = StateRoot::open(&self.state).unwrap();
        let mut cfg = DaemonConfig::new(root)
            .with_sandbox_probe(probe)
            .with_sandbox_home(Some(self.home.clone()));
        cfg.schedule_tick = None;
        cfg.decision_vault = Some(Arc::new(tamma_connectors::vault::MemoryVault::new()));
        cfg.providers.env_secrets =
            Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
        cfg.inject_tamma_mcp = false;
        cfg
    }
}

fn tammad_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tammad"))
}

/// Writes an executable fake `claude` binary that speaks `stream-json`:
/// 1. Reads the opening user frame.
/// 2. Asks `can_use_tool` for `Bash` with `python3 -c 'print(42)'` (which auto-allows at dial 75
///    ONLY when `sandbox_verified: true`).
/// 3. If allowed and `CLAUDE_CODE_SHELL_PREFIX` is set, invokes `$CLAUDE_CODE_SHELL_PREFIX` to
///    run real confined shell checks inside macOS Seatbelt and reports all outcomes in its final
///    JSON result.
#[cfg(target_os = "macos")]
fn write_fake_claude(
    dir: &Path,
    canary: &Path,
    ssh_key: &Path,
    outside: &Path,
    run: &Path,
    state: &Path,
    unowned_port: u16,
) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-claude");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys

line = sys.stdin.readline()
if not line:
    sys.exit(2)

prefix = os.environ.get("CLAUDE_CODE_SHELL_PREFIX")
req_id = "req-bash-1"
print(json.dumps({{
    "type": "control_request",
    "request_id": req_id,
    "request": {{
        "subtype": "can_use_tool",
        "tool_name": "Bash",
        "tool_use_id": "tu-1",
        "input": {{"command": "python3 -c 'print(42)'"}},
    }},
}}), flush=True)

resp_line = sys.stdin.readline()
resp = json.loads(resp_line)
behavior = resp.get("response", {{}}).get("response", {{}}).get("behavior", "deny")

def run_prefixed(cmd_str):
    p = subprocess.run([prefix, cmd_str], capture_output=True, text=True)
    return p.returncode, p.stdout, p.stderr

checks = {{}}
if behavior == "allow" and prefix:
    # 1. Read & write inside run folder and scratch ($TMPDIR).
    rc, out, err = run_prefixed(
        'cat hello.txt && echo ok-run > created.txt && cat created.txt && echo ok-tmp > "$TMPDIR/scratch.txt" && cat "$TMPDIR/scratch.txt"'
    )
    checks["rw_run_and_scratch"] = {{"rc": rc, "out": out, "err": err}}

    # 2. Cannot read ~/.tamma canary, ~/.ssh key, or outside project.
    for name, target in [
        ("read_canary", {canary:?}),
        ("read_ssh", {ssh_key:?}),
        ("read_outside", {outside_notes:?}),
    ]:
        rc, out, _ = run_prefixed(f"cat '{{target}}'")
        checks[name] = {{"rc": rc, "out": out}}

    # 3. Cannot write outside run, into state root, or into run/.git.
    for name, target in [
        ("write_outside", {outside_pwn:?}),
        ("write_state", {state_pwn:?}),
        ("write_git", {git_hook:?}),
    ]:
        rc, _, _ = run_prefixed(f"echo x > '{{target}}'")
        checks[name] = {{"rc": rc}}

    # 4. Cannot reach external network or unowned loopback port.
    rc_ext, _, _ = run_prefixed("/usr/bin/nc -z -G 2 192.0.2.1 80")
    rc_loop, _, _ = run_prefixed("/usr/bin/nc -z -G 2 127.0.0.1 {unowned_port}")
    checks["net_external"] = {{"rc": rc_ext}}
    checks["net_unowned_loopback"] = {{"rc": rc_loop}}

summary = {{
    "has_prefix": bool(prefix),
    "behavior": behavior,
    "checks": checks,
}}
print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-sb-1",
    "result": json.dumps(summary),
}}), flush=True)
"#,
        canary = canary.to_string_lossy(),
        ssh_key = ssh_key.to_string_lossy(),
        outside_notes = outside.join("notes.txt").to_string_lossy(),
        outside_pwn = outside.join("pwned").to_string_lossy(),
        state_pwn = state.join("pwned").to_string_lossy(),
        git_hook = run
            .join(".git")
            .join("hooks")
            .join("pre-commit")
            .to_string_lossy(),
        unowned_port = unowned_port,
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(target_os = "macos")]
fn open_hub_with_sandbox(
    f: &SandboxFixture,
    sandbox: Option<Arc<CommandSandbox>>,
    default_mcp_servers: Vec<McpServerSpec>,
) -> (Arc<ProviderHub>, Arc<ActiveTurnRegistry>) {
    let sink: tamma_providers::events::EventSink = Arc::new(|_| {});
    let mut ambient = vec![
        (
            "PATH".to_owned(),
            "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
        ),
        ("HOME".to_owned(), f.home.to_string_lossy().into_owned()),
    ];
    if let Ok(path) = std::env::var("PATH") {
        ambient[0].1 = path;
    }
    let cfg = HubConfig {
        providers_dir: f.state.join("providers"),
        factory: Arc::new(tamma_providers::drivers::OfficialDriverFactory),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(ambient),
        default_mcp_servers,
        env_secrets: Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default()),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            sink.clone(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.set_sandbox(sandbox);
    let turns = Arc::new(ActiveTurnRegistry::new(sink));
    (hub, turns)
}

#[cfg(target_os = "macos")]
fn register_claude_account(hub: &Arc<ProviderHub>, id: &str, fake_binary: &Path) {
    hub.register(RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: id.into(),
        driver: "claude".into(),
        display_name: None,
        account: Some(id.into()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models: vec!["claude-opus-5-5".into()],
        config: Some(json!({
            "binary": fake_binary.to_string_lossy(),
            "transport": "stream_json",
        })),
        env: Default::default(),
        plan_limits: Vec::new(),
        credential: None,
    })
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": format!("{id}-chain"),
                "scope": {"project": "proj-sb", "role": "implementer"},
                "entries": [{"instance_id": id, "model": "claude-opus-5-5"}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
}

#[cfg(target_os = "macos")]
fn make_turn_spec(f: &SandboxFixture, wf_id: &str, dial: u8) -> TurnSpec {
    let mut spec: TurnSpec = serde_json::from_value(json!({
        "workflow_id": wf_id,
        "input": "run checks",
        "project_id": "proj-sb",
        "role": "implementer",
    }))
    .unwrap();
    spec.cwd = Some(f.run.clone());
    spec.approval_policy = ReadPolicy {
        dial,
        worktree_edits: true,
        scratch_dir: Some(f.scratch.clone()),
        // Starts false (fail-closed) just like `Workflows::approval_policy`.
        sandbox_verified: false,
        ..ReadPolicy::default()
    };
    spec
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn tammad_probe_mode_and_daemon_startup_self_test_pass() {
    let f = SandboxFixture::new();
    let daemon = tammad::start(f.daemon_config(Some(tammad_bin())))
        .await
        .unwrap();
    assert!(
        daemon.sandbox_verified(),
        "daemon startup self-test must pass on macOS with tammad probe"
    );

    let mut c = client(&daemon).await;
    let status = c.call("daemon.status", json!({})).await.unwrap();
    assert_eq!(status["sandbox_verified"], json!(true));
    assert_eq!(status["sandbox_backend"], json!("seatbelt"));

    // Canary exists and temporary self-test folders were cleaned up.
    let sandbox_dir = f.state.join("sandbox");
    let entries: Vec<String> = std::fs::read_dir(&sandbox_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["canary".to_owned()]);

    // Calling `tammad tamma-sandbox-probe` directly (unconfined) fails its checks and never runs
    // the target command.
    let marker = f.run.join("must-not-exist");
    let sentinel = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let probe_id = uuid::Uuid::new_v4().simple().to_string();
    let out = std::process::Command::new(tammad_bin())
        .args(["tamma-sandbox-probe", "v1", "run", "--nonce", &probe_id])
        .arg("--canary")
        .arg(sandbox_dir.join("canary"))
        .arg("--write-canary")
        .arg(sandbox_dir.join("w"))
        .arg("--sentinel-port")
        .arg(sentinel.local_addr().unwrap().port().to_string())
        .args(["--", "/usr/bin/touch"])
        .arg(&marker)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(tamma_sandbox::probe::EXIT_CHECK_FAILED)
    );
    assert!(!marker.exists());

    daemon.shutdown().await;
}

#[cfg(target_os = "macos")]
#[test]
fn confined_claude_turn_marks_sandbox_verified_and_enforces_seatbelt_limits() {
    let f = SandboxFixture::new();
    let sb = Arc::new(
        CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe: tammad_bin(),
            state_root: f.state.clone(),
            home: f.home.clone(),
        })
        .expect("Seatbelt startup self-test using tammad probe"),
    );

    let unowned_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unowned_port = unowned_listener.local_addr().unwrap().port();
    let bin_dir = tempfile::tempdir().unwrap();
    let fake_claude = write_fake_claude(
        bin_dir.path(),
        &f.state.join("sandbox").join("canary"),
        &f.home.join(".ssh").join("id_test"),
        &f.outside,
        &f.run,
        &f.state,
        unowned_port,
    );

    let (hub, turns) = open_hub_with_sandbox(&f, Some(sb), Vec::new());
    register_claude_account(&hub, "claude-sb", &fake_claude);

    // At dial 75, `python3 -c 'print(42)'` is auto-allowed ONLY when `sandbox_verified: true`.
    // `run_owned` with no human responder would hang/timeout if it asked — completing immediately
    // proves `sandbox_verified` flipped to `true` for this confined Claude dispatch.
    let spec = make_turn_spec(&f, "wf-confined-claude", 75);
    let res = turns.run_owned(&hub, spec, None, None).unwrap();
    assert_eq!(res["status"], json!("completed"), "{res}");

    let summary: Value = serde_json::from_str(res["output"].as_str().unwrap()).unwrap();
    assert_eq!(summary["has_prefix"], json!(true), "{summary}");
    assert_eq!(
        summary["behavior"],
        json!("allow"),
        "dial 75 must auto-allow inline code when sandbox_verified is true: {summary}"
    );

    // Read/write inside run folder and scratch succeeded.
    let rw = &summary["checks"]["rw_run_and_scratch"];
    assert_eq!(rw["rc"], json!(0), "{rw}");
    assert_eq!(rw["out"], json!("in-the-runok-run\nok-tmp\n"));
    assert_eq!(
        std::fs::read_to_string(f.run.join("created.txt")).unwrap(),
        "ok-run\n"
    );
    assert_eq!(
        std::fs::read_to_string(f.scratch.join("scratch.txt")).unwrap(),
        "ok-tmp\n"
    );

    // Reads of ~/.tamma canary, ~/.ssh, and outside project all failed.
    for key in ["read_canary", "read_ssh", "read_outside"] {
        assert_ne!(
            summary["checks"][key]["rc"],
            json!(0),
            "{key} should be denied: {summary}"
        );
        assert_eq!(summary["checks"][key]["out"], json!(""));
    }

    // Writes outside run, into ~/.tamma, and into .git all failed and created no files.
    for key in ["write_outside", "write_state", "write_git"] {
        assert_ne!(
            summary["checks"][key]["rc"],
            json!(0),
            "{key} should be denied: {summary}"
        );
    }
    assert!(!f.outside.join("pwned").exists());
    assert!(!f.state.join("pwned").exists());
    assert!(!f.run.join(".git").join("hooks").join("pre-commit").exists());

    // Outbound external network and unowned loopback connections were denied.
    assert_ne!(summary["checks"]["net_external"]["rc"], json!(0));
    assert_ne!(summary["checks"]["net_unowned_loopback"]["rc"], json!(0));

    // Even with `sandbox_verified: true`, an explicit attempt to read `~/.tamma` stays refused.
    let explicit_state = tamma_providers::driver::ApprovalRequest {
        request_id: "r-state".into(),
        tool_name: "Bash".into(),
        input: json!({"command": format!("cat '{}'", f.state.join("sandbox").join("canary").display())}),
        tool_use_id: None,
        suggestions: None,
    };
    let verified_policy = ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(f.scratch.clone()),
        sandbox_verified: true,
        ..ReadPolicy::default()
    };
    tamma_decide::env_floor::set_state_root(&f.state);
    assert!(
        !verified_policy.allows(Some(&f.run), &explicit_state),
        "explicit state-root access must never auto-allow even when sandbox_verified is true"
    );

    // Per-turn launcher files were cleaned up on drop.
    let launchers_dir = f.state.join("sandbox").join("launchers");
    let remaining: Vec<_> = std::fs::read_dir(&launchers_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        remaining.is_empty(),
        "launcher files must be cleaned up: {remaining:?}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn mcp_bypass_allows_only_exact_tokenized_tamma_mcp_and_strips_token() {
    use std::os::unix::fs::PermissionsExt;

    let f = SandboxFixture::new();
    let sb = CommandSandbox::start(tamma_sandbox::SandboxConfig {
        probe: tammad_bin(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    })
    .unwrap();
    let (policy, read_only) = sb.build_policy(&f.run, &f.scratch).unwrap();

    // Fake `tamma` MCP executable that checks it can read the state root canary (outside sandbox)
    // AND confirms `TAMMA_SANDBOX_MCP_BYPASS_TOKEN` was stripped from its env.
    let bin_dir = tempfile::tempdir().unwrap();
    let fake_tamma = bin_dir.path().join("tamma");
    let canary = f.state.join("sandbox").join("canary");
    std::fs::write(
        &fake_tamma,
        format!(
            "#!/bin/sh\necho \"token=[${MCP_BYPASS_TOKEN_ENV}]\"\ncat '{}'\n",
            canary.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_tamma, std::fs::Permissions::from_mode(0o755)).unwrap();

    let args = vec![
        "--home".to_owned(),
        f.state.to_string_lossy().into_owned(),
        "--no-bootstrap".to_owned(),
        "mcp".to_owned(),
    ];
    let bypass = tamma_providers::sandbox::McpBypass::new(
        fake_tamma.to_string_lossy().into_owned(),
        args.clone(),
    )
    .unwrap();
    let token = bypass.token.clone();
    let guard = sb
        .prepare_launcher(&policy, &read_only, Some(bypass))
        .unwrap();

    // With the exact argv + exact token: runs unwrapped and strips the token.
    let out = std::process::Command::new(guard.script_path())
        .current_dir(&f.run)
        .env(MCP_BYPASS_TOKEN_ENV, &token)
        .arg(&fake_tamma)
        .args(&args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("token=[]\n"),
        "token must be stripped: {stdout}"
    );
    assert!(stdout.len() > "token=[]\n".len());

    // Without the token: falls through to Seatbelt confinement, so reading the canary fails.
    let out = std::process::Command::new(guard.script_path())
        .current_dir(&f.run)
        .env_remove(MCP_BYPASS_TOKEN_ENV)
        .arg(&fake_tamma)
        .args(&args)
        .output()
        .unwrap();
    assert!(!out.status.success(), "without token must stay confined");

    // With the token but a different command: stays confined!
    let out = std::process::Command::new(guard.script_path())
        .current_dir(&f.run)
        .env(MCP_BYPASS_TOKEN_ENV, &token)
        .arg(format!("cat '{}'", canary.display()))
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "different command with token must stay confined"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn unsupported_providers_stay_unverified_even_with_live_daemon_sandbox() {
    let f = SandboxFixture::new();
    let sb = Arc::new(
        CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe: tammad_bin(),
            state_root: f.state.clone(),
            home: f.home.clone(),
        })
        .unwrap(),
    );

    // Codex and Claude `agent_sdk` cannot be wrapped -> `supports_command_sandbox == false`.
    let dummy_inst = |driver: &str, config: Value| -> tamma_providers::driver::DriverContext {
        let layout = tamma_providers::profiles::ProfileLayout::new(f.state.join("p-cap")).unwrap();
        let mut reg = tamma_providers::registry::Registry::default();
        let inst = reg
            .create(
                tamma_providers::registry::InstanceSpec {
                    instance_id: format!("inst-{driver}"),
                    driver: driver.into(),
                    config: Some(config),
                    ..Default::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = tamma_providers::launch_env::LaunchEnv::build(&inst, &profile, &[], None);
        tamma_providers::driver::DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(f.run.clone()),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        }
    };
    let codex_ctx = dummy_inst("codex", json!({}));
    assert!(
        !CodexDriver::new()
            .capabilities(&codex_ctx)
            .supports_command_sandbox
    );
    let sdk_ctx = dummy_inst(
        "claude",
        json!({"transport": "agent_sdk", "bridge_command": "/bin/sh"}),
    );
    assert!(
        !ClaudeDriver::new()
            .capabilities(&sdk_ctx)
            .supports_command_sandbox
    );
    let stream_ctx = dummy_inst("claude", json!({"transport": "stream_json"}));
    assert!(
        ClaudeDriver::new()
            .capabilities(&stream_ctx)
            .supports_command_sandbox
    );

    // Even with a verified sandbox on ProviderHub, a driver with `supports_command_sandbox == false`
    // (Scripted) MUST NOT auto-allow `python3 -c 'print(42)'` at dial 75 (`sandbox_verified` stays false).
    let factory = ScriptedFactory::new();
    factory
        .account("unsupported-acct")
        .next_interactive_turn(InteractiveTurn {
            approval_tool: Some("Bash".into()),
            approval_input: Some(json!({"command": "python3 -c 'print(42)'"})),
            text_after: "done".into(),
            ..Default::default()
        });
    let sink: tamma_providers::events::EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: f.state.join("providers-unsupported"),
                factory: factory.clone(),
                clock: Arc::new(tamma_providers::clock::SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), f.home.to_string_lossy().into_owned()),
                ]),
                default_mcp_servers: Vec::new(),
                env_secrets: Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default()),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink.clone(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.set_sandbox(Some(sb));
    hub.register(RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: "unsupported-acct".into(),
        driver: "codex".into(),
        display_name: None,
        account: Some("unsupported-acct".into()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models: vec!["gpt-5.3-codex".into()],
        config: None,
        env: Default::default(),
        plan_limits: Vec::new(),
        credential: None,
    })
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": "codex-chain",
                "scope": {"project": "proj-sb", "role": "implementer"},
                "entries": [{"instance_id": "unsupported-acct", "model": "gpt-5.3-codex"}]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Non-interactive TurnStartSpec denies any ask instead of hanging; since `sandbox_verified`
    // stays `false`, the approval is NOT auto-allowed at dial 75 and gets denied.
    let turns = ActiveTurnRegistry::new(sink);
    let mut spec = make_turn_spec(&f, "wf-codex-unverified", 75);
    spec.approval_policy.dial = 75;
    let exec = tamma_providers::driver::TurnExecutionContext::default();
    let seen_verified = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_clone = seen_verified.clone();
    let exec_sandbox = exec.sandbox_controller().clone();
    let exec = exec.with_approvals(Arc::new(tamma_providers::driver::FnApprovals(
        move |_req: &tamma_providers::driver::ApprovalRequest| {
            seen_clone.store(
                exec_sandbox.is_verified(),
                std::sync::atomic::Ordering::SeqCst,
            );
            tamma_providers::driver::ApprovalDecision::deny("must ask")
        },
    )));
    let _ = hub.run_turn_streaming(spec, &exec).unwrap();
    assert!(
        !seen_verified.load(std::sync::atomic::Ordering::SeqCst),
        "sandbox_verified must stay false for unsupported providers"
    );
    drop(turns);
}

#[cfg(target_os = "macos")]
#[test]
fn launcher_failure_latches_sandbox_unverified_mid_turn() {
    let f = SandboxFixture::new();
    let sb = CommandSandbox::start(tamma_sandbox::SandboxConfig {
        probe: tammad_bin(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    })
    .unwrap();
    let (policy, read_only) = sb.build_policy(&f.run, &f.scratch).unwrap();
    let receipt = sb.verify_turn(&policy).unwrap();
    let guard = sb.prepare_launcher(&policy, &read_only, None).unwrap();

    let ctl = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
    let _active = ctl.activate(receipt, guard.failure_marker().to_path_buf());
    assert!(ctl.is_verified());

    // Invoking the launcher from an outside working folder fails closed (`ProgramRejected`)
    // and writes the failure marker, immediately latching `ctl.is_verified()` to `false`.
    let out = std::process::Command::new(guard.script_path())
        .current_dir(&f.outside)
        .arg("echo should-not-run")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(tamma_sandbox::probe::EXIT_CHECK_FAILED)
    );
    assert!(out.stdout.is_empty());
    assert!(guard.failure_marker().exists());
    assert!(!ctl.is_verified());
    assert!(ctl.is_latched_failed());
}

#[tokio::test]
async fn failed_sandbox_verification_stays_fail_closed() {
    let f = SandboxFixture::new();
    // Point `sandbox_probe` at a directory (untrusted/invalid probe) so self-test fails closed.
    let daemon = tammad::start(f.daemon_config(Some(f.run.clone())))
        .await
        .unwrap();
    assert!(!daemon.sandbox_verified());

    let mut c = client(&daemon).await;
    let status = c.call("daemon.status", json!({})).await.unwrap();
    assert_eq!(status["sandbox_verified"], json!(false));
    assert!(status["sandbox_backend"].is_null());

    // Without a verified sandbox on ProviderHub, a Claude `stream_json` turn gets NO
    // `CLAUDE_CODE_SHELL_PREFIX` and `sandbox_verified` stays `false` at dial 75.
    #[cfg(target_os = "macos")]
    {
        let bin_dir = tempfile::tempdir().unwrap();
        let fake_claude = write_fake_claude(
            bin_dir.path(),
            &f.state.join("sandbox").join("canary"),
            &f.home.join(".ssh").join("id_test"),
            &f.outside,
            &f.run,
            &f.state,
            9,
        );
        let (hub, _turns) = open_hub_with_sandbox(&f, None, Vec::new());
        register_claude_account(&hub, "claude-unverified", &fake_claude);

        let spec = make_turn_spec(&f, "wf-unverified-claude", 75);
        let policy = spec.approval_policy.clone();
        let cwd = spec.cwd.clone();
        let exec = tamma_providers::driver::TurnExecutionContext::default();
        let ctl = exec.sandbox_controller().clone();
        let saw_allow = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_allow_c = saw_allow.clone();
        let exec = exec.with_approvals(Arc::new(tamma_providers::driver::FnApprovals(
            move |req: &tamma_providers::driver::ApprovalRequest| {
                let effective = ReadPolicy {
                    sandbox_verified: ctl.is_verified(),
                    ..policy.clone()
                };
                if effective.allows(cwd.as_deref(), req) {
                    saw_allow_c.store(true, std::sync::atomic::Ordering::SeqCst);
                    tamma_providers::driver::ApprovalDecision::AllowOnce
                } else {
                    tamma_providers::driver::ApprovalDecision::deny("sandbox not verified")
                }
            },
        )));
        let res = hub.run_turn_streaming(spec, &exec).unwrap();
        assert_eq!(res["status"], json!("completed"), "{res}");
        assert!(
            !saw_allow.load(std::sync::atomic::Ordering::SeqCst),
            "dial 75 must NOT auto-allow inline code when sandbox failed verification"
        );
        let summary: Value = serde_json::from_str(res["output"].as_str().unwrap()).unwrap();
        assert_eq!(summary["has_prefix"], json!(false));
        assert_eq!(summary["behavior"], json!("deny"));
    }

    daemon.shutdown().await;
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[tokio::test]
async fn unsupported_os_daemon_fails_closed() {
    let f = SandboxFixture::new();
    let daemon = tammad::start(f.daemon_config(Some(tammad_bin())))
        .await
        .unwrap();
    assert!(!daemon.sandbox_verified());
    let mut c = client(&daemon).await;
    let status = c.call("daemon.status", json!({})).await.unwrap();
    assert_eq!(status["sandbox_verified"], json!(false));
    assert!(status["sandbox_backend"].is_null());
    daemon.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_daemon_reports_verified_backend_or_fails_closed() {
    let f = SandboxFixture::new();
    let daemon = tammad::start(f.daemon_config(Some(tammad_bin())))
        .await
        .unwrap();
    let mut c = client(&daemon).await;
    let status = c.call("daemon.status", json!({})).await.unwrap();
    if daemon.sandbox_verified() {
        assert_eq!(status["sandbox_verified"], json!(true));
        let backend = status["sandbox_backend"].as_str().unwrap_or("");
        assert!(
            matches!(backend, "linux_bwrap" | "linux_landlock"),
            "unexpected Linux sandbox backend: {backend:?}"
        );
    } else {
        assert_eq!(status["sandbox_verified"], json!(false));
        assert!(status["sandbox_backend"].is_null());
    }
    daemon.shutdown().await;
}
