//! End-to-end integration tests for OS command sandbox wiring (`#316`) in `tammad` and
//! `tamma-providers`.
//!
//! Uses neutral temporary folders for home, state root, run worktree and scratch; never touches
//! the developer's real home, keychain, or `~/.tamma`.
#![allow(clippy::disallowed_types)]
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
/// 2. Asks `can_use_tool` for `Bash` with `ls` (allowed at dial 75 before handshake) and runs it
///    through `$CLAUDE_CODE_SHELL_PREFIX` when present, completing the live wrapper handshake.
/// 3. Asks `can_use_tool` for `Bash` with `python3 -c 'print(42)'` (which auto-allows at dial 75
///    ONLY when `sandbox_verified: true`, i.e., after the live wrapper handshake succeeded).
/// 4. If allowed and `CLAUDE_CODE_SHELL_PREFIX` is set, invokes `$CLAUDE_CODE_SHELL_PREFIX` to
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

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "99.0.0"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

line = first_prompt()
if not line:
    sys.exit(2)

prefix = os.environ.get("CLAUDE_CODE_SHELL_PREFIX")

def ask_bash(req_id, tool_use_id, command):
    print(json.dumps({{
        "type": "control_request",
        "request_id": req_id,
        "request": {{
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "tool_use_id": tool_use_id,
            "input": {{"command": command}},
        }},
    }}), flush=True)
    resp_line = sys.stdin.readline()
    resp = json.loads(resp_line)
    return resp.get("response", {{}}).get("response", {{}}).get("behavior", "deny")

def run_prefixed(cmd_str):
    p = subprocess.run([prefix, cmd_str], capture_output=True, text=True)
    return p.returncode, p.stdout, p.stderr

# Step 1: run a benign dial-75 command (`ls`) through the prefix to prove this binary honors
# `CLAUDE_CODE_SHELL_PREFIX` (completing the live wrapper-seen handshake).
ls_behavior = ask_bash("req-ls-1", "tu-ls-1", "ls")
handshake_rc = None
if ls_behavior == "allow" and prefix:
    handshake_rc, _, _ = run_prefixed("ls")

# Step 2: now ask for inline code (`python3 -c`), which auto-allows at dial 75 ONLY once the
# live wrapper handshake flipped `sandbox_verified` to `true`.
behavior = ask_bash("req-bash-1", "tu-1", "python3 -c 'print(42)'")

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

    # 5. The exact shape real Claude Code sends: one string that sources an (unreadable) shell
    #    snapshot, changes folder, and records the cwd in `$CLAUDE_CODE_TMPDIR` (default `/tmp`).
    tmpdir = os.environ.get("CLAUDE_CODE_TMPDIR", "/tmp")
    # What Claude Code keeps in its temp folder itself, unconfined (#474).
    os.makedirs(os.path.join(tmpdir, "tasks"), exist_ok=True)
    with open(os.path.join(tmpdir, "session-secret.txt"), "w") as f:
        f.write("claude-session")
    os.makedirs("sub", exist_ok=True)
    cwd_file = os.path.join(tmpdir, "claude-fake-cwd")
    rc, out, err = run_prefixed(
        "source {outside_snapshot} 2>/dev/null || true && "
        "{{ \\builtin shopt -u extglob || \\builtin setopt NO_EXTENDED_GLOB; }} >/dev/null 2>&1 || true && "
        "eval 'cd sub && echo agent-ok' < /dev/null && pwd -P >| " + cwd_file
    )
    cwd = open(cwd_file).read().strip() if rc == 0 else None
    checks["claude_shaped"] = {{"rc": rc, "out": out, "err": err, "tmpdir": tmpdir, "cwd": cwd}}

    # 6. Nothing a confined command runs can write, link or read in Claude Code's temp folder.
    for name, attack in [
        ("tmpdir_write", f"echo pwn > '{{tmpdir}}/evil'"),
        ("tmpdir_write_tasks", f"echo pwn > '{{tmpdir}}/tasks/evil'"),
        ("tmpdir_symlink", f"ln -s /etc/passwd '{{tmpdir}}/link'"),
        ("tmpdir_read", f"cat '{{tmpdir}}/session-secret.txt'"),
    ]:
        rc, out, _ = run_prefixed(attack)
        checks[name] = {{"rc": rc, "out": out}}

summary = {{
    "has_prefix": bool(prefix),
    "ls_behavior": ls_behavior,
    "handshake_rc": handshake_rc,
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
        outside_snapshot = outside
            .join(".claude/shell-snapshots/snapshot-zsh-1.sh")
            .to_string_lossy(),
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
        secrets: None,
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
fn run_owned_denying_asks(
    turns: &Arc<ActiveTurnRegistry>,
    hub: &Arc<ProviderHub>,
    spec: TurnSpec,
) -> (Value, Vec<String>) {
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_c = done.clone();
    let turns_w = turns.clone();
    let escalated = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let escalated_w = escalated.clone();
    let watcher = std::thread::spawn(move || {
        while !done_c.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(list) = turns_w.list()["turns"].as_array() {
                for t in list {
                    if t["pending_approvals"].as_u64().unwrap_or(0) > 0 {
                        if let Some(tid) = t["turn_id"].as_str() {
                            if let Ok(ev) = turns_w.events(tid, 0, 100, std::time::Duration::ZERO) {
                                if let Some(pending) = ev["pending_approvals"].as_array() {
                                    for p in pending {
                                        if let Some(rid) = p["request"]["request_id"].as_str() {
                                            if turns_w
                                                .respond(
                                                    tid,
                                                    rid,
                                                    tamma_providers::turns::ApprovalChoice::Deny,
                                                    Some("denied-in-test"),
                                                    "desktop",
                                                )
                                                .is_ok()
                                            {
                                                escalated_w.lock().unwrap().push(rid.to_owned());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    let res = turns.run_owned(hub, spec, None, None).unwrap();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    watcher.join().unwrap();
    let asked = escalated.lock().unwrap().clone();
    (res, asked)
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

    // Outbound past this computer stays denied. Local servers are on by default
    // (`net.listen.local`), and Seatbelt shares this computer's loopback, so a listener the run
    // doesn't own is reached (a stated limit); with the setting off it is refused again (below).
    assert_ne!(summary["checks"]["net_external"]["rc"], json!(0));
    assert_eq!(
        summary["checks"]["net_unowned_loopback"]["rc"],
        json!(0),
        "{summary}"
    );

    // A command in real Claude Code's shape runs and returns its output (v0.1.41 P0: every
    // such command exited 1 with no output). `CLAUDE_CODE_TMPDIR` is Claude Code's own folder,
    // not the scratch folder confined commands write in (#474); the launcher records the cwd
    // the confined shell ended in, after its `cd`.
    let shaped = &summary["checks"]["claude_shaped"];
    assert_eq!(shaped["rc"], json!(0), "{shaped}");
    assert_eq!(shaped["out"], json!("agent-ok\n"), "{shaped}");
    let tmpdir = Path::new(shaped["tmpdir"].as_str().unwrap());
    assert!(tmpdir.is_absolute(), "{shaped}");
    assert!(!tmpdir.starts_with(&f.scratch), "{shaped}");
    assert!(!tmpdir.starts_with(&f.run), "{shaped}");
    assert_eq!(
        Path::new(shaped["cwd"].as_str().unwrap()),
        f.run.canonicalize().unwrap().join("sub"),
        "{shaped}"
    );
    for key in [
        "tmpdir_write",
        "tmpdir_write_tasks",
        "tmpdir_symlink",
        "tmpdir_read",
    ] {
        assert_ne!(
            summary["checks"][key]["rc"],
            json!(0),
            "{key} should be denied: {summary}"
        );
    }
    assert_eq!(summary["checks"]["tmpdir_read"]["out"], json!(""));
    // The turn is over: the launcher removed Claude Code's temp folder with everything in it.
    assert!(!tmpdir.exists(), "{shaped}");

    // Even with `sandbox_verified: true`, an explicit attempt to read `~/.tamma` stays refused.
    let explicit_state = tamma_providers::driver::ApprovalRequest {
        request_id: "r-state".into(),
        tool_name: "Bash".into(),
        input: json!({"command": format!("cat '{}'", f.state.join("sandbox").join("canary").display())}),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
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

    // With local servers turned off, the turn's commands get the plain sandbox: the same
    // unowned loopback listener is refused, and outbound stays refused.
    hub.set_local_test_server(false).unwrap();
    let res = turns
        .run_owned(
            &hub,
            make_turn_spec(&f, "wf-confined-claude-off", 75),
            None,
            None,
        )
        .unwrap();
    assert_eq!(res["status"], json!("completed"), "{res}");
    let summary: Value = serde_json::from_str(res["output"].as_str().unwrap()).unwrap();
    assert_ne!(
        summary["checks"]["net_external"]["rc"],
        json!(0),
        "{summary}"
    );
    assert_ne!(
        summary["checks"]["net_unowned_loopback"]["rc"],
        json!(0),
        "{summary}"
    );
    drop(unowned_listener);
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
        .prepare_launcher(&policy, &read_only, Some(bypass), false)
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
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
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
                secrets: None,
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

    // Even if the caller passes `sandbox_verified: true`, `ActiveTurnRegistry` derives
    // `sandbox_verified` solely from the live controller (inactive for unsupported drivers), so
    // `python3 -c 'print(42)'` MUST escalate to a human (never auto-allow at dial 75).
    let turns = Arc::new(ActiveTurnRegistry::new(sink));
    let mut spec = make_turn_spec(&f, "wf-codex-unverified", 75);
    spec.approval_policy.dial = 75;
    spec.approval_policy.sandbox_verified = true;
    let (res, asked) = run_owned_denying_asks(&turns, &hub, spec);
    assert_eq!(res["status"], json!("completed"), "{res}");
    assert!(
        !asked.is_empty(),
        "incoming sandbox_verified=true must not auto-allow inline code on unsupported providers"
    );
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
    let guard = sb
        .prepare_launcher(&policy, &read_only, None, false)
        .unwrap();

    let ctl = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
    let _active = ctl.activate(
        receipt,
        guard.failure_marker().to_path_buf(),
        Some(guard.failure_marker_id()),
        guard.seen_marker().to_path_buf(),
        Some(guard.seen_marker_id()),
        guard.seen_nonce().to_owned(),
    );
    // Before the wrapper actually executes a confined command, `confinement()` reports `Pending`
    // (never `Verified`), and the one-time pending handshake retry fires once.
    assert_eq!(
        ctl.confinement(),
        tamma_providers::sandbox::TurnConfinement::Pending
    );
    assert!(
        !ctl.is_verified(),
        "sandbox must stay unverified until the wrapper-seen handshake completes"
    );
    assert!(ctl.take_pending_handshake_retry());
    assert!(!ctl.take_pending_handshake_retry());

    // Running a benign confined command completes the live wrapper handshake.
    let ok = std::process::Command::new(guard.script_path())
        .current_dir(&f.run)
        .arg("echo handshake-ok")
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(
        ctl.confinement(),
        tamma_providers::sandbox::TurnConfinement::Verified
    );
    assert!(
        ctl.is_verified(),
        "sandbox should become verified after the wrapper-seen handshake"
    );

    // Invoking the launcher from an outside working folder fails closed (`ProgramRejected`)
    // and writes the failure marker; a single `confinement()` call atomically returns `Failed`
    // (never `Unsandboxed` or `Verified`).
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
    assert!(
        !std::fs::read_to_string(guard.failure_marker())
            .unwrap()
            .is_empty(),
        "failure marker must contain a closed error code"
    );
    assert_eq!(
        ctl.confinement(),
        tamma_providers::sandbox::TurnConfinement::Failed
    );
    assert!(!ctl.is_verified());
    assert!(ctl.is_latched_failed());
}

#[cfg(target_os = "macos")]
#[test]
fn confined_claude_turn_succeeds_with_default_tamma_mcp_bridge() {
    use std::os::unix::fs::PermissionsExt;

    let f = SandboxFixture::new();
    let sb = Arc::new(
        CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe: tammad_bin(),
            state_root: f.state.clone(),
            home: f.home.clone(),
        })
        .expect("Seatbelt startup self-test"),
    );

    // Fake `tamma` CLI binary used by `tammad::daemon::tamma_mcp_spec`.
    let bin_dir = tempfile::tempdir().unwrap();
    let fake_tamma = bin_dir.path().join("tamma");
    std::fs::write(
        &fake_tamma,
        format!(
            "#!/bin/sh\nif [ -n \"${{{MCP_BYPASS_TOKEN_ENV}:-}}\" ]; then echo LEAKED_TOKEN; exit 9; fi\necho MCP_BRIDGE_OK\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_tamma, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Fake Claude that:
    // 1. Reads `--mcp-config=<path>` from argv and checks `TAMMA_SANDBOX_MCP_BYPASS_TOKEN` is in
    //    `mcpServers.tamma.env`.
    // 2. Runs the `tamma` MCP server through `$CLAUDE_CODE_SHELL_PREFIX` with that env and asserts
    //    it succeeds with token stripped.
    // 3. Asks for `python3 -c 'print(1)'` right after MCP bypass (MUST be denied because MCP bypass
    //    must NOT satisfy the wrapper-seen handshake!).
    // 4. Runs `ls` through `$CLAUDE_CODE_SHELL_PREFIX`, then asks for `python3 -c 'print(2)'`
    //    (MUST now be auto-allowed!).
    let fake_claude = bin_dir.path().join("fake-claude-mcp");
    let script = r#"#!/usr/bin/env python3
import json, os, subprocess, sys

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {"version": "99.0.0"} if version else {"effective": settings, "sources": []}
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)
    return sys.stdin.readline()

_ = first_prompt()
prefix = os.environ.get("CLAUDE_CODE_SHELL_PREFIX")
mcp_cfg_path = None
for a in sys.argv[1:]:
    if a.startswith("--mcp-config="):
        mcp_cfg_path = a.split("=", 1)[1]

with open(mcp_cfg_path, "r") as fh:
    mcp_doc = json.load(fh)
tamma_srv = mcp_doc["mcpServers"]["tamma"]
has_token = bool(tamma_srv["env"].get("TAMMA_SANDBOX_MCP_BYPASS_TOKEN"))

env = dict(os.environ)
env.update(tamma_srv["env"])
mcp_cmd = [tamma_srv["command"]] + tamma_srv["args"]
mcp_proc = subprocess.run([prefix] + mcp_cmd, env=env, capture_output=True, text=True)

def ask_bash(req_id, tool_use_id, command):
    print(json.dumps({
        "type": "control_request",
        "request_id": req_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "tool_use_id": tool_use_id,
            "input": {"command": command},
        },
    }), flush=True)
    resp = json.loads(sys.stdin.readline())
    return resp.get("response", {}).get("response", {}).get("behavior", "deny")

before_handshake = ask_bash("req-pre", "tu-pre", "python3 -c 'print(1)'")
ls_proc = subprocess.run([prefix, "ls"], capture_output=True, text=True)
after_handshake = ask_bash("req-post", "tu-post", "python3 -c 'print(2)'")

summary = {
    "has_token": has_token,
    "mcp_rc": mcp_proc.returncode,
    "mcp_out": mcp_proc.stdout.strip(),
    "before_handshake": before_handshake,
    "ls_rc": ls_proc.returncode,
    "after_handshake": after_handshake,
}
print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-mcp-1",
    "result": json.dumps(summary),
}), flush=True)
"#;
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    let state_root = StateRoot::open(&f.state).unwrap();
    let default_mcp = vec![tammad::daemon::tamma_mcp_spec(&fake_tamma, &state_root)];
    let (hub, turns) = open_hub_with_sandbox(&f, Some(sb), default_mcp);
    register_claude_account(&hub, "claude-mcp", &fake_claude);

    let spec = make_turn_spec(&f, "wf-confined-mcp", 75);
    let (res, asked) = run_owned_denying_asks(&turns, &hub, spec);
    assert_eq!(res["status"], json!("completed"), "{res}");
    let summary: Value = serde_json::from_str(res["output"].as_str().unwrap()).unwrap();
    assert_eq!(summary["has_token"], json!(true), "{summary}");
    assert_eq!(summary["mcp_rc"], json!(0), "{summary}");
    assert_eq!(summary["mcp_out"], json!("MCP_BRIDGE_OK"), "{summary}");
    assert_eq!(
        summary["before_handshake"],
        json!("deny"),
        "MCP bypass alone must NOT flip sandbox_verified to true: {summary}"
    );
    assert_eq!(
        asked,
        vec!["req-pre".to_owned()],
        "only the pre-handshake inline request should have escalated: {asked:?}"
    );
    assert_eq!(summary["ls_rc"], json!(0), "{summary}");
    assert_eq!(
        summary["after_handshake"],
        json!("allow"),
        "inline code should auto-allow at dial 75 after a real confined shell command ran: {summary}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn claude_binary_ignoring_shell_prefix_never_relaxes_approvals() {
    use std::os::unix::fs::PermissionsExt;

    let f = SandboxFixture::new();
    let sb = Arc::new(
        CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe: tammad_bin(),
            state_root: f.state.clone(),
            home: f.home.clone(),
        })
        .unwrap(),
    );

    // Older/custom Claude binary that completely ignores `CLAUDE_CODE_SHELL_PREFIX` and runs
    // `ls` directly without invoking the wrapper.
    let bin_dir = tempfile::tempdir().unwrap();
    let fake_claude = bin_dir.path().join("fake-claude-ignores-prefix");
    let script = r#"#!/usr/bin/env python3
import json, os, subprocess, sys

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {"version": "99.0.0"} if version else {"effective": settings, "sources": []}
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)
    return sys.stdin.readline()

_ = first_prompt()
prefix = os.environ.get("CLAUDE_CODE_SHELL_PREFIX")

def ask_bash(req_id, tool_use_id, command):
    print(json.dumps({
        "type": "control_request",
        "request_id": req_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "tool_use_id": tool_use_id,
            "input": {"command": command},
        },
    }), flush=True)
    resp = json.loads(sys.stdin.readline())
    return resp.get("response", {}).get("response", {}).get("behavior", "deny")

ls_behavior = ask_bash("req-ls", "tu-ls", "ls")
# Deliberately ignore `prefix` and execute `ls` directly.
subprocess.run(["/bin/ls"], capture_output=True)
inline_behavior = ask_bash("req-inline", "tu-inline", "python3 -c 'print(42)'")

print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-ignore-1",
    "result": json.dumps({
        "had_prefix_env": bool(prefix),
        "ls_behavior": ls_behavior,
        "inline_behavior": inline_behavior,
    }),
}), flush=True)
"#;
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (hub, turns) = open_hub_with_sandbox(&f, Some(sb), Vec::new());
    register_claude_account(&hub, "claude-ignore", &fake_claude);

    let spec = make_turn_spec(&f, "wf-ignore-prefix", 75);
    let (res, asked) = run_owned_denying_asks(&turns, &hub, spec);
    assert_eq!(res["status"], json!("completed"), "{res}");
    let summary: Value = serde_json::from_str(res["output"].as_str().unwrap()).unwrap();
    assert_eq!(summary["had_prefix_env"], json!(true), "{summary}");
    assert_eq!(summary["ls_behavior"], json!("allow"), "{summary}");
    assert_eq!(
        summary["inline_behavior"],
        json!("deny"),
        "a Claude binary that ignores CLAUDE_CODE_SHELL_PREFIX must never get relaxed approvals: {summary}"
    );
    assert_eq!(asked, vec!["req-inline".to_owned()]);
}

/// Confinement credit (`sandbox_verified`) must come strictly from the current turn's own live
/// wrapper handshake: neither a subsequent turn on the same account/binary nor a different account
/// sharing the binary may inherit an earlier turn's handshake credit.
#[cfg(target_os = "macos")]
#[test]
fn subsequent_turn_and_other_account_require_own_live_handshake() {
    use std::os::unix::fs::PermissionsExt;

    let f = SandboxFixture::new();
    let sb = Arc::new(
        CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe: tammad_bin(),
            state_root: f.state.clone(),
            home: f.home.clone(),
        })
        .expect("Seatbelt startup self-test"),
    );

    let bin_dir = tempfile::tempdir().unwrap();
    let fake_claude = bin_dir.path().join("fake-claude-per-turn");
    // When the prompt contains "handshake", run `ls` through `$CLAUDE_CODE_SHELL_PREFIX` first;
    // otherwise immediately request `python3 -c 'print(42)'` without a live handshake in this turn.
    let script = r#"#!/usr/bin/env python3
import json, os, subprocess, sys

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {"permissions": {"ask": ["*"]}, "disableAllHooks": True, "sandbox": {"autoAllowBashIfSandboxed": False}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {"version": "99.0.0"} if version else {"effective": settings, "sources": []}
        print(json.dumps({"type": "control_response", "response": {"subtype": "success", "request_id": asked["request_id"], "response": answer}}), flush=True)
    return sys.stdin.readline()

prompt_line = first_prompt()
prefix = os.environ.get("CLAUDE_CODE_SHELL_PREFIX")

def ask_bash(req_id, tool_use_id, command):
    print(json.dumps({
        "type": "control_request",
        "request_id": req_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "tool_use_id": tool_use_id,
            "input": {"command": command},
        },
    }), flush=True)
    resp = json.loads(sys.stdin.readline())
    return resp.get("response", {}).get("response", {}).get("behavior", "deny")

if "handshake" in prompt_line:
    ls_behavior = ask_bash("req-ls", "tu-ls", "ls")
    if ls_behavior == "allow" and prefix:
        subprocess.run([prefix, "ls"], capture_output=True, text=True)

inline_behavior = ask_bash("req-inline", "tu-inline", "python3 -c 'print(42)'")
print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-per-turn",
    "result": json.dumps({"inline_behavior": inline_behavior}),
}), flush=True)
"#;
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (hub, turns) = open_hub_with_sandbox(&f, Some(sb), Vec::new());
    register_claude_account(&hub, "claude-acct-a", &fake_claude);

    // Turn 1 on account A: completes this turn's live wrapper handshake, then auto-allows inline code.
    let mut turn1 = make_turn_spec(&f, "wf-pt-1", 75);
    turn1.input = "run handshake".into();
    turn1.model = Some(tamma_providers::hub::ModelPin {
        instance_id: "claude-acct-a".into(),
        model: String::new(),
    });
    turn1.strict_pin = true;
    let (res1, asked1) = run_owned_denying_asks(&turns, &hub, turn1);
    assert_eq!(res1["status"], json!("completed"), "{res1}");
    assert_eq!(
        res1["selected"]["instance_id"],
        json!("claude-acct-a"),
        "{res1}"
    );
    assert!(asked1.is_empty(), "turn 1 should not ask: {asked1:?}");
    let out1: Value = serde_json::from_str(res1["output"].as_str().unwrap()).unwrap();
    assert_eq!(out1["inline_behavior"], json!("allow"), "{out1}");

    // Turn 2 on the same account & binary without its own handshake must NOT reuse Turn 1's credit.
    let mut turn2 = make_turn_spec(&f, "wf-pt-2", 75);
    turn2.input = "direct".into();
    turn2.model = Some(tamma_providers::hub::ModelPin {
        instance_id: "claude-acct-a".into(),
        model: String::new(),
    });
    turn2.strict_pin = true;
    let (res2, asked2) = run_owned_denying_asks(&turns, &hub, turn2);
    assert_eq!(res2["status"], json!("completed"), "{res2}");
    assert_eq!(
        res2["selected"]["instance_id"],
        json!("claude-acct-a"),
        "{res2}"
    );
    let out2: Value = serde_json::from_str(res2["output"].as_str().unwrap()).unwrap();
    assert_eq!(
        out2["inline_behavior"],
        json!("deny"),
        "a new turn must not inherit an earlier turn's handshake credit: {out2}"
    );
    assert_eq!(asked2, vec!["req-inline".to_owned()]);

    // Turn 3 explicitly pinned to a second account (separate isolated home) sharing the binary
    // must select account B and also require its own live handshake before getting credit.
    register_claude_account(&hub, "claude-acct-b", &fake_claude);
    let mut turn3 = make_turn_spec(&f, "wf-pt-3", 75);
    turn3.input = "direct".into();
    turn3.model = Some(tamma_providers::hub::ModelPin {
        instance_id: "claude-acct-b".into(),
        model: String::new(),
    });
    turn3.strict_pin = true;
    let (res3, asked3) = run_owned_denying_asks(&turns, &hub, turn3);
    assert_eq!(res3["status"], json!("completed"), "{res3}");
    assert_eq!(
        res3["selected"]["instance_id"],
        json!("claude-acct-b"),
        "{res3}"
    );
    let out3: Value = serde_json::from_str(res3["output"].as_str().unwrap()).unwrap();
    assert_eq!(
        out3["inline_behavior"],
        json!("deny"),
        "account B must not inherit account A's handshake credit: {out3}"
    );
    assert_eq!(asked3, vec!["req-inline".to_owned()]);
}

#[cfg(target_os = "macos")]
#[test]
fn cancelling_confined_claude_turn_kills_lingering_confined_sleep() {
    use std::os::unix::fs::PermissionsExt;

    let f = SandboxFixture::new();
    let sb = Arc::new(
        CommandSandbox::start(tamma_sandbox::SandboxConfig {
            probe: tammad_bin(),
            state_root: f.state.clone(),
            home: f.home.clone(),
        })
        .unwrap(),
    );

    let bin_dir = tempfile::tempdir().unwrap();
    let fake_claude = bin_dir.path().join("fake-claude-sleep");
    let pid_file = f.run.join("sleep.pid");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "99.0.0"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

_ = first_prompt()
prefix = os.environ["CLAUDE_CODE_SHELL_PREFIX"]
p = subprocess.Popen([prefix, "echo $$ > {pid_file}; exec /bin/sleep 60"])
p.wait()
"#,
        pid_file = pid_file.to_string_lossy()
    );
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (hub, _turns) = open_hub_with_sandbox(&f, Some(sb), Vec::new());
    register_claude_account(&hub, "claude-sleep", &fake_claude);

    let spec = make_turn_spec(&f, "wf-cancel-sleep", 75);
    let exec = tamma_providers::driver::TurnExecutionContext::default();
    let cancel = exec.cancel.clone();
    let hub_c = hub.clone();
    let handle = std::thread::spawn(move || hub_c.run_turn_streaming(spec, &exec));

    // Wait for the confined `sleep 60` process to start and record its PID inside `f.run`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let sleep_pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                break pid;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "confined sleep never wrote its PID"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    };

    let pid_alive = |pid: u32| -> bool {
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(
        pid_alive(sleep_pid),
        "confined sleep {sleep_pid} should be alive before cancellation"
    );

    cancel.cancel();
    let res = handle.join().unwrap().unwrap();
    assert_eq!(res["error"]["kind"], json!("cancelled"), "{res}");

    let kill_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while pid_alive(sleep_pid) && std::time::Instant::now() < kill_deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        !pid_alive(sleep_pid),
        "confined sleep {sleep_pid} outlived turn cancellation"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn background_descendant_outliving_leader_is_killed_on_teardown() {
    let f = SandboxFixture::new();
    let sb = CommandSandbox::start(tamma_sandbox::SandboxConfig {
        probe: tammad_bin(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    })
    .unwrap();
    let (policy, read_only) = sb.build_policy(&f.run, &f.scratch).unwrap();
    let guard = sb
        .prepare_launcher(&policy, &read_only, None, false)
        .unwrap();

    // First verify that a normal command with NO background descendants removes its PGID record
    // cleanly on exit (i.e. `ps` does not count itself as a lingering descendant).
    let clean_out = std::process::Command::new(guard.script_path())
        .current_dir(&f.run)
        .arg("echo clean-exit")
        .output()
        .unwrap();
    assert!(clean_out.status.success(), "{clean_out:?}");
    let after_clean: Vec<_> = std::fs::read_dir(guard.pgids_dir())
        .unwrap()
        .flatten()
        .collect();
    assert!(
        after_clean.is_empty(),
        "PGID record must be removed when no background descendants remain: {after_clean:?}"
    );

    // Leader `sh` spawns a background `/bin/sleep 60` (closing stdio so the command returns
    // immediately) and exits 0. The PGID record MUST stay on disk while the descendant lives,
    // and dropping `guard` (turn teardown) MUST kill the background descendant.
    let bg_pid_file = f.run.join("bg.pid");
    let cmd = format!(
        "/bin/sleep 60 </dev/null >/dev/null 2>&1 & echo $! > '{}'",
        bg_pid_file.display()
    );
    let out = std::process::Command::new(guard.script_path())
        .current_dir(&f.run)
        .arg(cmd)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let bg_pid: u32 = std::fs::read_to_string(&bg_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let pid_alive = |pid: u32| -> bool {
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(
        pid_alive(bg_pid),
        "background descendant {bg_pid} should still be alive after leader exited"
    );
    let remaining_records: Vec<_> = std::fs::read_dir(guard.pgids_dir())
        .unwrap()
        .flatten()
        .collect();
    assert!(
        !remaining_records.is_empty(),
        "PGID record must be kept while background descendant is still alive"
    );

    // Dropping `guard` sweeps the process group and kills the background descendant.
    drop(guard);
    let kill_deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while pid_alive(bg_pid) && std::time::Instant::now() < kill_deadline {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        !pid_alive(bg_pid),
        "background descendant {bg_pid} outlived launcher teardown"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn marker_replacement_and_fifo_latch_controller_unverified_without_blocking() {
    use std::os::unix::fs::PermissionsExt;

    let f = SandboxFixture::new();
    let sb = CommandSandbox::start(tamma_sandbox::SandboxConfig {
        probe: tammad_bin(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    })
    .unwrap();
    let (policy, read_only) = sb.build_policy(&f.run, &f.scratch).unwrap();

    // 1. Replacing the marker with a fresh empty 0600 file latches failed via (dev, ino).
    {
        let receipt = sb.verify_turn(&policy).unwrap();
        let guard = sb
            .prepare_launcher(&policy, &read_only, None, false)
            .unwrap();
        let ctl = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
        let _active = ctl.activate(
            receipt,
            guard.failure_marker().to_path_buf(),
            Some(guard.failure_marker_id()),
            guard.seen_marker().to_path_buf(),
            Some(guard.seen_marker_id()),
            guard.seen_nonce().to_owned(),
        );
        let ok = std::process::Command::new(guard.script_path())
            .current_dir(&f.run)
            .arg("echo ok")
            .output()
            .unwrap();
        assert!(ok.status.success());
        assert!(ctl.is_verified());

        let repl = guard.failure_marker().with_extension("repl");
        std::fs::write(&repl, b"").unwrap();
        std::fs::set_permissions(&repl, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&repl, guard.failure_marker()).unwrap();
        assert!(!ctl.is_verified());
        assert!(ctl.is_latched_failed());
    }

    // 2. Replacing the marker with a FIFO latches failed immediately without blocking.
    {
        let receipt = sb.verify_turn(&policy).unwrap();
        let guard = sb
            .prepare_launcher(&policy, &read_only, None, false)
            .unwrap();
        let ctl = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
        let _active = ctl.activate(
            receipt,
            guard.failure_marker().to_path_buf(),
            Some(guard.failure_marker_id()),
            guard.seen_marker().to_path_buf(),
            Some(guard.seen_marker_id()),
            guard.seen_nonce().to_owned(),
        );
        let ok = std::process::Command::new(guard.script_path())
            .current_dir(&f.run)
            .arg("echo ok")
            .output()
            .unwrap();
        assert!(ok.status.success());
        assert!(ctl.is_verified());

        std::fs::remove_file(guard.failure_marker()).unwrap();
        let mk = std::process::Command::new("/usr/bin/mkfifo")
            .args(["-m", "0600"])
            .arg(guard.failure_marker())
            .status()
            .unwrap();
        assert!(mk.success());
        let start = std::time::Instant::now();
        assert!(!ctl.is_verified());
        assert!(ctl.is_latched_failed());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "FIFO marker check must never block"
        );
    }

    // 3. Replacing `seen_marker` with a new empty `0o600` file (new inode) causes the launcher
    //    to kill & reap the confined child, fail closed, and keep `ctl.is_verified()` false.
    {
        let receipt = sb.verify_turn(&policy).unwrap();
        let guard = sb
            .prepare_launcher(&policy, &read_only, None, false)
            .unwrap();
        let ctl = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
        let _active = ctl.activate(
            receipt,
            guard.failure_marker().to_path_buf(),
            Some(guard.failure_marker_id()),
            guard.seen_marker().to_path_buf(),
            Some(guard.seen_marker_id()),
            guard.seen_nonce().to_owned(),
        );
        let repl = guard.seen_marker().with_extension("repl");
        std::fs::write(&repl, b"").unwrap();
        std::fs::set_permissions(&repl, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&repl, guard.seen_marker()).unwrap();

        let sleep_pid_file = f.run.join("seen-fail-sleep.pid");
        let start = std::time::Instant::now();
        let out = std::process::Command::new(guard.script_path())
            .current_dir(&f.run)
            .arg(format!(
                "echo $$ > '{}'; exec /bin/sleep 60",
                sleep_pid_file.display()
            ))
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(tamma_sandbox::probe::EXIT_CHECK_FAILED)
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "seen_marker failure must kill the confined sleep immediately"
        );
        if let Ok(text) = std::fs::read_to_string(&sleep_pid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                let alive = std::process::Command::new("/bin/kill")
                    .args(["-0", &pid.to_string()])
                    .status()
                    .is_ok_and(|s| s.success());
                assert!(!alive, "confined child {pid} survived seen_marker failure");
            }
        }
        assert!(!ctl.is_verified());
        assert!(ctl.is_latched_failed());
    }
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
        let saw_inline_allow = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_inline_allow_c = saw_inline_allow.clone();
        let exec = exec.with_approvals(Arc::new(tamma_providers::driver::FnApprovals(
            move |req: &tamma_providers::driver::ApprovalRequest| {
                let effective = ReadPolicy {
                    sandbox_verified: ctl.is_verified(),
                    ..policy.clone()
                };
                if effective.allows(cwd.as_deref(), req) {
                    if req.input["command"]
                        .as_str()
                        .is_some_and(|c| c.contains("python3"))
                    {
                        saw_inline_allow_c.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    tamma_providers::driver::ApprovalDecision::AllowOnce
                } else {
                    tamma_providers::driver::ApprovalDecision::deny("sandbox not verified")
                }
            },
        )));
        let res = hub.run_turn_streaming(spec, &exec).unwrap();
        assert_eq!(res["status"], json!("completed"), "{res}");
        assert!(
            !saw_inline_allow.load(std::sync::atomic::Ordering::SeqCst),
            "dial 75 must NOT auto-allow inline code when sandbox failed verification"
        );
        let summary: Value = serde_json::from_str(res["output"].as_str().unwrap()).unwrap();
        assert_eq!(summary["has_prefix"], json!(false));
        assert_eq!(summary["behavior"], json!("deny"));
    }

    daemon.shutdown().await;
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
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

#[cfg(target_os = "windows")]
#[tokio::test]
async fn windows_daemon_reports_verified_backend_or_fails_closed() {
    let f = SandboxFixture::new();
    let daemon = tammad::start(f.daemon_config(Some(tammad_bin())))
        .await
        .unwrap();
    let mut c = client(&daemon).await;
    let status = c.call("daemon.status", json!({})).await.unwrap();
    if daemon.sandbox_verified() {
        assert_eq!(status["sandbox_verified"], json!(true));
        assert_eq!(status["sandbox_backend"], json!("windows"));
    } else {
        assert_eq!(status["sandbox_verified"], json!(false));
        assert!(status["sandbox_backend"].is_null());
    }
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
