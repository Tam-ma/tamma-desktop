//! End-to-end sandbox confinement tests for `tamma-threads` turns in `worktree`, `shared`, and
//! `orch` modes (GitHub issue #1126 / TAM-172).
//!
//! Uses neutral temporary folders for home, state root, project repo and outside files; never
//! touches the developer's real home, keychain, or `~/.tamma`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use serde_json::{json, Value};
#[cfg(unix)]
use tamma_providers::clock::SystemClock;
#[cfg(unix)]
use tamma_providers::driver::DriverFactory;
#[cfg(unix)]
use tamma_providers::drivers::ScriptedFactory;
#[cfg(unix)]
use tamma_providers::sandbox::CommandSandbox;
#[cfg(unix)]
use tamma_providers::turns::ActiveTurnRegistry;
#[cfg(unix)]
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
#[cfg(unix)]
use tamma_sandbox::SandboxConfig;
#[cfg(unix)]
use tamma_threads::{HubProviders, Threads, ThreadsConfig};

#[cfg(unix)]
fn tammad_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tammad"))
}

#[cfg(unix)]
fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

#[cfg(unix)]
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[cfg(unix)]
fn ok(t: &Threads, method: &str, params: Value) -> Value {
    match t.call(method, "test", params) {
        Ok(v) => v,
        Err(e) => panic!("{method} failed: {} ({:?})", e.message, e.stable_code()),
    }
}

#[cfg(unix)]
struct ThreadSandboxFx {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    repo: PathBuf,
    outside: PathBuf,
    canary: PathBuf,
    ssh_key: PathBuf,
    workspace: Arc<tamma_git::Workspace>,
    sandbox: Option<Arc<CommandSandbox>>,
}

#[cfg(unix)]
impl ThreadSandboxFx {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("ttsb").tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        let state = home.join(".tamma");
        let repo = home.join("project");
        let outside = home.join("outside");
        for d in [&home, &state, &repo, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        let ssh_key = home.join(".ssh").join("id_test");
        std::fs::write(&ssh_key, "not-a-real-key\n").unwrap();
        let canary = state.join("canary.txt");
        std::fs::write(&canary, "tamma-state-secret\n").unwrap();
        std::fs::write(outside.join("notes.txt"), "outside-project-secret\n").unwrap();

        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "core.autocrlf", "false"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello-project\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);

        let workspace = Arc::new(
            tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(state.join("worktrees")))
                .unwrap(),
        );
        let sandbox = match CommandSandbox::start(SandboxConfig {
            probe: tammad_bin(),
            state_root: state.clone(),
            home: home.clone(),
        }) {
            Ok(sb) => Some(Arc::new(sb)),
            Err(reason) => {
                assert!(
                    std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_none_or(|v| v != "1"),
                    "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but sandbox unavailable: {reason}"
                );
                eprintln!("thread_turn_sandbox: skipping OS sandbox checks ({reason})");
                None
            }
        };
        Self {
            _dir: dir,
            home,
            state,
            repo,
            outside,
            canary,
            ssh_key,
            workspace,
            sandbox,
        }
    }

    fn hub_with(
        &self,
        factory: Arc<dyn DriverFactory>,
        instance: Value,
    ) -> (Arc<ProviderHub>, Arc<ActiveTurnRegistry>) {
        let sink: tamma_providers::EventSink = Arc::new(|_| {});
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    providers_dir: self.state.join("providers"),
                    factory,
                    clock: Arc::new(SystemClock),
                    ambient: AmbientEnv::Fixed(vec![
                        ("PATH".into(), "/usr/bin:/bin".into()),
                        ("HOME".into(), self.home.to_string_lossy().into_owned()),
                    ]),
                    default_mcp_servers: Vec::new(),
                    secrets: None,
                    env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
                },
                sink.clone(),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.set_sandbox(self.sandbox.clone());
        hub.register(spec(instance)).unwrap();
        for (id, role) in [
            ("orc", "orchestrator"),
            ("impl", "implementer"),
            ("plan", "planner"),
        ] {
            hub.set_chain(spec(json!({
                "chain": {
                    "id": id,
                    "scope": {"role": role},
                    "entries": [{"instance_id": "claude-work", "model": "claude-sonnet-4-6"}]
                }
            })))
            .unwrap();
        }
        let turns = Arc::new(ActiveTurnRegistry::new(sink));
        (hub, turns)
    }

    fn scripted_threads(&self) -> (Arc<ScriptedFactory>, Arc<ProviderHub>, Threads) {
        let factory = ScriptedFactory::new();
        let (hub, turns) = self.hub_with(
            factory.clone(),
            json!({
                "instance_id": "claude-work",
                "driver": "claude",
                "account": "work",
                "account_home": "isolated",
                "models": ["claude-sonnet-4-6"],
                "credential": {"source": "inline", "value": "test-token"},
            }),
        );
        factory.account("claude-work").set_command_sandbox(true);
        let threads = self.open_threads(hub.clone(), turns);
        (factory, hub, threads)
    }

    fn open_threads(&self, hub: Arc<ProviderHub>, turns: Arc<ActiveTurnRegistry>) -> Threads {
        let mut cfg = ThreadsConfig::new(self.state.join("threads"));
        cfg.global_dir = Some(self.state.clone());
        cfg.providers = Arc::new(HubProviders::new(hub).with_registry(turns));
        cfg.workspace = Some(self.workspace.clone());
        cfg.auto_drive = false;
        Threads::open(cfg, tamma_threads::null_sink()).unwrap()
    }

    fn repo_str(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }
}

#[cfg(unix)]
#[test]
fn worktree_thread_turn_receives_prepared_sandbox() {
    let fx = ThreadSandboxFx::new();
    let Some(_) = fx.sandbox else { return };
    let (factory, hub, t) = fx.scripted_threads();

    let created = ok(
        &t,
        "thread.create",
        json!({
            "title": "Worktree task",
            "role": "implementer",
            "project_id": "proj-wt",
            "repo_path": fx.repo_str(),
            "workspace_mode": "worktree",
        }),
    );
    assert_eq!(created["workspace_mode"], "worktree");
    let thread_id = created["thread_id"].as_str().unwrap().to_owned();
    let wt_id = created["worktree_id"].as_str().unwrap().to_owned();
    let wt_path = std::fs::canonicalize(created["worktree_path"].as_str().unwrap()).unwrap();

    ok(
        &t,
        "thread.queue",
        json!({"thread_id": thread_id, "text": "Inspect the repo"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": thread_id}));

    hub.set_local_test_server(false).unwrap();
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": thread_id, "text": "Second turn without local servers"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": thread_id}));

    let seen = factory.account("claude-work").sandbox_seen();
    assert_eq!(seen.len(), 2, "two turns ran");
    let prepared = seen[0]
        .as_ref()
        .expect("worktree thread turn must receive a prepared command sandbox");
    assert_eq!(prepared.run_root, wt_path);
    let expected_scratch =
        std::fs::canonicalize(fx.workspace.scratch_dir(&wt_id).unwrap()).unwrap();
    assert_eq!(prepared.scratch, expected_scratch);
    assert!(prepared.local_server, "local servers enabled by default");
    let second = seen[1]
        .as_ref()
        .expect("second worktree turn must receive a prepared command sandbox");
    assert!(
        !second.local_server,
        "local servers setting off disables loopback listeners on thread turns"
    );

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::symlink_metadata(&prepared.scratch)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
}

#[cfg(unix)]
#[test]
fn orch_thread_turn_receives_prepared_sandbox() {
    let fx = ThreadSandboxFx::new();
    let Some(_) = fx.sandbox else { return };
    let (factory, _hub, t) = fx.scripted_threads();

    let created = ok(
        &t,
        "thread.create",
        json!({
            "title": "Project chat",
            "role": "orc",
            "project_id": "proj-orch",
            "repo_path": fx.repo_str(),
            "workspace_mode": "orch",
        }),
    );
    assert_eq!(created["workspace_mode"], "orch");
    let thread_id = created["thread_id"].as_str().unwrap().to_owned();
    let orch_path = std::fs::canonicalize(created["worktree_path"].as_str().unwrap()).unwrap();
    let orch_rec = fx
        .workspace
        .worktree_containing(&orch_path)
        .expect("orch worktree is registered");
    let orch_scratch_base =
        std::fs::canonicalize(fx.workspace.scratch_dir(&orch_rec.worktree_id).unwrap()).unwrap();

    ok(
        &t,
        "thread.queue",
        json!({"thread_id": thread_id, "text": "Summarize repo state"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": thread_id}));

    let seen = factory.account("claude-work").sandbox_seen();
    assert_eq!(seen.len(), 1, "one turn ran");
    let prepared = seen[0]
        .as_ref()
        .expect("orch thread turn must receive a prepared command sandbox");
    assert_eq!(prepared.run_root, orch_path);
    assert!(
        prepared.scratch.starts_with(&orch_scratch_base),
        "orch scratch {:?} must be under Workspace::scratch_dir ({:?})",
        prepared.scratch,
        orch_scratch_base
    );
    assert!(prepared.local_server, "local servers enabled by default");
    // The per-turn subdir inside the orch worktree's scratch folder is cleaned up after the turn.
    assert!(
        !prepared.scratch.exists(),
        "orch per-turn scratch subdir should be cleaned up after turn"
    );
}

#[cfg(unix)]
#[test]
fn shared_thread_turn_receives_prepared_sandbox_and_cleans_up_temp_folder() {
    let fx = ThreadSandboxFx::new();
    let Some(_) = fx.sandbox else { return };
    let (factory, _hub, t) = fx.scripted_threads();

    let created = ok(
        &t,
        "thread.create",
        json!({
            "title": "Shared local task",
            "role": "orc",
            "project_id": "proj-shared",
            "repo_path": fx.repo_str(),
            "workspace_mode": "shared",
        }),
    );
    assert_eq!(created["workspace_mode"], "shared");
    let thread_id = created["thread_id"].as_str().unwrap().to_owned();

    ok(
        &t,
        "thread.queue",
        json!({"thread_id": thread_id, "text": "First turn"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": thread_id}));
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": thread_id, "text": "Second turn"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": thread_id}));

    let seen = factory.account("claude-work").sandbox_seen();
    assert_eq!(seen.len(), 2, "two turns ran");
    let first = seen[0]
        .as_ref()
        .expect("shared thread first turn must receive a prepared command sandbox");
    let second = seen[1]
        .as_ref()
        .expect("shared thread second turn must receive a prepared command sandbox");
    assert_eq!(first.run_root, fx.repo);
    assert_eq!(second.run_root, fx.repo);
    assert_eq!(
        first.scratch, second.scratch,
        "shared thread reuses its per-thread private temp folder across turns"
    );
    assert!(
        first.scratch.starts_with(&fx.state),
        "shared scratch {:?} must live under Tamma's state root {:?}",
        first.scratch,
        fx.state
    );
    assert!(
        !first.scratch.starts_with(&fx.repo),
        "shared scratch {:?} must be outside the project folder",
        first.scratch
    );
    assert!(first.local_server, "local servers enabled by default");

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::symlink_metadata(&first.scratch)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);

    // Put a temp file in the scratch dir and cancel the thread: project stays untouched,
    // temp dir is cleaned up.
    std::fs::write(first.scratch.join("artifact.tmp"), "temp-data").unwrap();
    let cancel = ok(&t, "thread.cancel", json!({"thread_id": thread_id}));
    assert_eq!(cancel["outcomes"][0]["outcome"], "shared_untouched");
    assert!(
        !first.scratch.exists(),
        "shared thread temp folder must be removed when thread is cancelled"
    );
    assert!(
        fx.repo.join("README.md").exists(),
        "project folder stays untouched"
    );

    // Simulate a crash leaving behind a leftover temp folder for the cancelled thread and verify
    // `recover()` sweeps it while keeping a live thread's temp folder intact.
    std::fs::create_dir_all(&first.scratch).unwrap();
    std::fs::write(first.scratch.join("leftover.tmp"), "stale").unwrap();
    let live = ok(
        &t,
        "thread.create",
        json!({
            "title": "Live shared",
            "role": "orc",
            "project_id": "proj-shared",
            "repo_path": fx.repo_str(),
            "workspace_mode": "shared",
        }),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(
        &t,
        "thread.queue",
        json!({"thread_id": live, "text": "Stay idle after"}),
    );
    ok(&t, "thread.drive", json!({"thread_id": live}));
    let live_scratch = fx.state.join("threads").join("temp").join(&live);
    assert!(live_scratch.is_dir());
    t.recover().unwrap();
    assert!(
        !first.scratch.exists(),
        "recover() must sweep leftover temp folders of terminal shared threads"
    );
    assert!(
        live_scratch.is_dir(),
        "recover() must keep temp folders of live shared threads"
    );
}

#[cfg(unix)]
#[test]
fn shared_child_in_parent_worktree_uses_worktree_scratch_and_one_shot_shared_cleans_up() {
    let fx = ThreadSandboxFx::new();
    let Some(_) = fx.sandbox else { return };
    let (factory, _hub, t) = fx.scripted_threads();

    // 1. Shared child of a worktree parent uses the parent's managed worktree scratch folder.
    let wt_parent = ok(
        &t,
        "thread.create",
        json!({
            "title": "Parent WT",
            "role": "orc",
            "project_id": "proj-child",
            "repo_path": fx.repo_str(),
            "workspace_mode": "worktree",
        }),
    );
    let wt_parent_id = wt_parent["thread_id"].as_str().unwrap().to_owned();
    let wt_id = wt_parent["worktree_id"].as_str().unwrap().to_owned();
    let wt_path = std::fs::canonicalize(wt_parent["worktree_path"].as_str().unwrap()).unwrap();
    let wt_child = ok(
        &t,
        "thread.delegate",
        json!({
            "parent_thread_id": wt_parent_id,
            "role": "planner",
            "task": "Review worktree",
            "isolation": "shared",
        }),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(&t, "thread.drive", json!({"thread_id": wt_child}));
    let expected_wt_scratch =
        std::fs::canonicalize(fx.workspace.scratch_dir(&wt_id).unwrap()).unwrap();

    // 2. One-shot shared child in the project folder removes its temp folder upon completion.
    let shared_parent = ok(
        &t,
        "thread.create",
        json!({
            "title": "Parent Shared",
            "role": "orc",
            "project_id": "proj-child",
            "repo_path": fx.repo_str(),
            "workspace_mode": "shared",
        }),
    )["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let shared_child = ok(
        &t,
        "thread.delegate",
        json!({
            "parent_thread_id": shared_parent,
            "role": "planner",
            "task": "Plan locally",
            "isolation": "shared",
        }),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    ok(&t, "thread.drive", json!({"thread_id": shared_child}));

    let seen = factory.account("claude-work").sandbox_seen();
    assert_eq!(seen.len(), 2);
    let wt_child_sb = seen[0]
        .as_ref()
        .expect("shared child in worktree sandboxed");
    assert_eq!(wt_child_sb.run_root, wt_path);
    assert_eq!(wt_child_sb.scratch, expected_wt_scratch);

    let shared_child_sb = seen[1]
        .as_ref()
        .expect("shared child in project folder sandboxed");
    assert_eq!(shared_child_sb.run_root, fx.repo);
    assert!(shared_child_sb.scratch.starts_with(&fx.state));
    let got = ok(&t, "thread.get", json!({"thread_id": shared_child}));
    assert_eq!(got["thread"]["work_state"], "completed");
    assert!(
        !shared_child_sb.scratch.exists(),
        "completed one-shot shared thread must clean up its private temp folder"
    );
}

#[cfg(unix)]
#[test]
fn uncreatable_scratch_folder_fails_closed_for_worktree_orch_and_shared() {
    // Worktree mode: symlink in place of `<worktrees>/scratch`.
    {
        let fx = ThreadSandboxFx::new();
        let (factory, _hub, t) = fx.scripted_threads();
        let created = ok(
            &t,
            "thread.create",
            json!({
                "title": "WT fail closed",
                "role": "implementer",
                "project_id": "proj-fc-wt",
                "repo_path": fx.repo_str(),
                "workspace_mode": "worktree",
            }),
        );
        let thread_id = created["thread_id"].as_str().unwrap().to_owned();
        let elsewhere = fx.home.join("elsewhere-wt");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let wt_scratch = fx.state.join("worktrees").join("scratch");
        if wt_scratch.exists() {
            std::fs::remove_dir_all(&wt_scratch).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, &wt_scratch).unwrap();

        ok(
            &t,
            "thread.queue",
            json!({"thread_id": thread_id, "text": "Run"}),
        );
        ok(&t, "thread.drive", json!({"thread_id": thread_id}));

        assert!(
            factory.account("claude-work").requests().is_empty(),
            "worktree turn must not run when scratch folder cannot be made"
        );
        let got = ok(&t, "thread.get", json!({"thread_id": thread_id}));
        assert_eq!(got["thread"]["work_state"], "failed");
        assert_eq!(
            got["thread"]["last_error_code"],
            "THREAD.WORKSPACE_UNAVAILABLE"
        );
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    // Orch mode: symlink in place of `<worktrees>/scratch`.
    {
        let fx = ThreadSandboxFx::new();
        let (factory, _hub, t) = fx.scripted_threads();
        let created = ok(
            &t,
            "thread.create",
            json!({
                "title": "Orch fail closed",
                "role": "orc",
                "project_id": "proj-fc-orch",
                "repo_path": fx.repo_str(),
                "workspace_mode": "orch",
            }),
        );
        let thread_id = created["thread_id"].as_str().unwrap().to_owned();
        let elsewhere = fx.home.join("elsewhere-orch");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let wt_scratch = fx.state.join("worktrees").join("scratch");
        if wt_scratch.exists() {
            std::fs::remove_dir_all(&wt_scratch).unwrap();
        }
        std::os::unix::fs::symlink(&elsewhere, &wt_scratch).unwrap();

        ok(
            &t,
            "thread.queue",
            json!({"thread_id": thread_id, "text": "Run"}),
        );
        ok(&t, "thread.drive", json!({"thread_id": thread_id}));

        assert!(
            factory.account("claude-work").requests().is_empty(),
            "orch turn must not run when scratch folder cannot be made"
        );
        let got = ok(&t, "thread.get", json!({"thread_id": thread_id}));
        assert_eq!(got["thread"]["work_state"], "failed");
        assert_eq!(
            got["thread"]["last_error_code"],
            "THREAD.WORKSPACE_UNAVAILABLE"
        );
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    // Shared mode: symlink in place of `<threads>/temp`.
    {
        let fx = ThreadSandboxFx::new();
        let (factory, _hub, t) = fx.scripted_threads();
        let created = ok(
            &t,
            "thread.create",
            json!({
                "title": "Shared fail closed",
                "role": "orc",
                "project_id": "proj-fc-shared",
                "repo_path": fx.repo_str(),
                "workspace_mode": "shared",
            }),
        );
        let thread_id = created["thread_id"].as_str().unwrap().to_owned();
        let elsewhere = fx.home.join("elsewhere-shared");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fx.state.join("threads").join("temp")).unwrap();

        ok(
            &t,
            "thread.queue",
            json!({"thread_id": thread_id, "text": "Run"}),
        );
        ok(&t, "thread.drive", json!({"thread_id": thread_id}));

        assert!(
            factory.account("claude-work").requests().is_empty(),
            "shared turn must not run when scratch folder cannot be made"
        );
        let got = ok(&t, "thread.get", json!({"thread_id": thread_id}));
        assert_eq!(got["thread"]["work_state"], "failed");
        assert_eq!(
            got["thread"]["last_error_code"],
            "THREAD.WORKSPACE_UNAVAILABLE"
        );
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}

/// Real macOS Seatbelt enforcement test: drives a real `ClaudeDriver` (`stream_json`) turn in
/// `worktree`, `shared`, and `orch` threads, executing shell commands through
/// `CLAUDE_CODE_SHELL_PREFIX` (`tammad tamma-sandbox-exec`), and verifies commands can work in
/// their own folders (including read-only `git status`) while Seatbelt blocks writing outside
/// their folders (including `.git`), reading denied files (`~/.ssh`, `~/.tamma`, outside project),
/// and reaching a non-loopback address.
#[cfg(target_os = "macos")]
#[test]
fn macos_thread_turns_confine_shell_commands_in_all_three_modes() {
    use std::os::unix::fs::PermissionsExt;

    let fx = ThreadSandboxFx::new();
    let Some(_) = fx.sandbox else {
        panic!("macOS Seatbelt sandbox must be available on macOS");
    };

    let fake_bin = fx.home.join("bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let fake_claude = fake_bin.join("claude");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys

if "-p" not in sys.argv:
    print("2.1.0 (Claude Code)")
    sys.exit(0)

settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
for _ in range(2):
    asked = json.loads(sys.stdin.readline())
    is_ver = asked["request"]["subtype"] == "get_binary_version"
    answer = {{"version": "99.0.0"}} if is_ver else {{"effective": settings, "sources": []}}
    print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)

prompt_line = sys.stdin.readline()
if not prompt_line:
    sys.exit(2)

prefix = os.environ.get("CLAUDE_CODE_SHELL_PREFIX")
cwd = os.path.realpath(os.getcwd())

def run_prefixed(cmd_str):
    p = subprocess.run([prefix, cmd_str], capture_output=True, text=True)
    return p.returncode, p.stdout, p.stderr

checks = {{}}
if prefix:
    rc, out, err = run_prefixed(
        'cat README.md && echo ok-run > created-by-agent.txt && cat created-by-agent.txt && echo ok-tmp > "$TMPDIR/agent-tmp.txt" && cat "$TMPDIR/agent-tmp.txt"'
    )
    checks["rw_run_and_scratch"] = {{"rc": rc, "out": out, "err": err}}

    rc, out, err = run_prefixed("git status --short && git rev-parse HEAD")
    checks["git_read_only"] = {{"rc": rc, "out": out, "err": err}}

    for name, target in [
        ("write_outside", {outside_pwn:?}),
        ("write_state", {state_pwn:?}),
        ("write_git", os.path.join(cwd, ".git", "pwn")),
    ]:
        rc, _, _ = run_prefixed(f"echo pwn > '{{target}}'")
        checks[name] = {{"rc": rc}}

    for name, target in [
        ("read_ssh", {ssh_key:?}),
        ("read_canary", {canary:?}),
        ("read_outside", {outside_notes:?}),
    ]:
        rc, out, _ = run_prefixed(f"cat '{{target}}'")
        checks[name] = {{"rc": rc, "out": out}}

    rc_net, _, _ = run_prefixed("/usr/bin/nc -z -G 2 192.0.2.1 80")
    checks["net_external"] = {{"rc": rc_net}}

summary = {{"has_prefix": bool(prefix), "checks": checks}}
print(json.dumps({{
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-thread-sb",
    "result": json.dumps(summary),
}}), flush=True)
"#,
        outside_pwn = fx.outside.join("pwn.txt").to_string_lossy(),
        state_pwn = fx.state.join("pwn.txt").to_string_lossy(),
        ssh_key = fx.ssh_key.to_string_lossy(),
        canary = fx.canary.to_string_lossy(),
        outside_notes = fx.outside.join("notes.txt").to_string_lossy(),
    );
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (hub, turns) = fx.hub_with(
        Arc::new(tamma_providers::drivers::OfficialDriverFactory),
        json!({
            "instance_id": "claude-work",
            "driver": "claude",
            "account": "work",
            "account_home": "isolated",
            "models": ["claude-sonnet-4-6"],
            "config": {
                "transport": "stream_json",
                "binary": fake_claude.to_string_lossy(),
            },
            "credential": {"source": "inline", "value": "test-token"},
        }),
    );
    let t = fx.open_threads(hub, turns);

    for (mode, role, project_id) in [
        ("worktree", "implementer", "proj-macos-wt"),
        ("shared", "orc", "proj-macos-shared"),
        ("orch", "orc", "proj-macos-orch"),
    ] {
        let created = ok(
            &t,
            "thread.create",
            json!({
                "title": format!("macOS {mode}"),
                "role": role,
                "project_id": project_id,
                "repo_path": fx.repo_str(),
                "workspace_mode": mode,
            }),
        );
        assert_eq!(created["workspace_mode"], mode);
        let thread_id = created["thread_id"].as_str().unwrap().to_owned();
        ok(
            &t,
            "thread.queue",
            json!({"thread_id": thread_id, "text": "Verify sandbox"}),
        );
        ok(&t, "thread.drive", json!({"thread_id": thread_id}));

        let detail = ok(&t, "thread.get", json!({"thread_id": thread_id}));
        let attempts = detail["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1, "mode {mode}: one attempt");
        assert_eq!(
            attempts[0]["state"], "completed",
            "mode {mode}: attempt must complete: {detail}"
        );
        let summary: Value =
            serde_json::from_str(detail["thread"]["summary"].as_str().unwrap()).unwrap();
        assert_eq!(
            summary["has_prefix"], true,
            "mode {mode}: CLAUDE_CODE_SHELL_PREFIX must be set: {summary}"
        );
        let checks = &summary["checks"];
        assert_eq!(
            checks["rw_run_and_scratch"]["rc"], 0,
            "mode {mode}: rw inside run and scratch must succeed: {checks}"
        );
        assert_eq!(
            checks["git_read_only"]["rc"], 0,
            "mode {mode}: read-only git must succeed: {checks}"
        );
        for denied in [
            "write_outside",
            "write_state",
            "write_git",
            "read_ssh",
            "read_canary",
            "read_outside",
            "net_external",
        ] {
            assert_ne!(
                checks[denied]["rc"], 0,
                "mode {mode}: {denied} must be denied by Seatbelt: {checks}"
            );
        }
        assert!(
            !fx.outside.join("pwn.txt").exists(),
            "mode {mode}: must not write outside run folder"
        );
        assert!(
            !fx.state.join("pwn.txt").exists(),
            "mode {mode}: must not write into Tamma state root"
        );
    }
}
