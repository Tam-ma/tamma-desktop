//! TAM-110 (security review of #816, release v0.1.65). The pin covers a check's command, not
//! the code it runs: after an agent edits the file a confirmed check runs (`t.js` for
//! `npm run test`), the pin still says `Unchanged`, so the verify gate runs it at `test.run`
//! (30) with no one asked at dial 75. Before the fix it ran with no OS sandbox: the edited code
//! could write outside the worktree, read the home folder's secrets and reach the network,
//! all of which the agent's own sandboxed shell is denied.
//!
//! These tests hold the gap closed:
//! * a host with a sandbox runs the check inside it, as the agent's own commands run, with no
//!   new card;
//! * a sandbox that cannot confine the check gates it at `shell.run.local`, never runs it
//!   unconfined unasked;
//! * a host with no sandbox gates a check at `shell.run.local` once the worktree differs from
//!   the base commit, and still runs it unasked while it does not;
//! * the local workflow engine's checks run in the same sandbox and never unconfined when it
//!   fails.
//!
//! Sandbox-execution tests are Unix-only (`#[cfg(unix)]`); the unsandboxed clean-worktree,
//! stat-cache, submodule, and gating tests compile and run on every OS (including Windows).

use super::shell_approvals::watching_gates_running_checks;
use super::triage_run::{world_with_checkouts, World};
use super::*;
use serde_json::json;
use tamma_brain_client::protocol::{ModelTier, StepDirective};
#[cfg(unix)]
use tamma_providers::sandbox::CommandSandbox;
#[cfg(unix)]
use tamma_workflows::ports::CommandRunner;
use tokio_util::sync::CancellationToken;

/// The dummy key the fake home holds: nothing the edited test runs may read it.
#[cfg(unix)]
const DUMMY_KEY: &str = "sec816-dummy-key-material";

/// The built `tammad` binary: the sandbox's probe. Cargo puts it in the target folder's
/// profile folder, which a `build-dir` setting may keep apart from this test binary's.
#[cfg(unix)]
fn tammad_bin() -> Option<PathBuf> {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let targets = [
        std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from),
        option_env!("CARGO_TARGET_DIR").map(PathBuf::from),
        Some(manifest.join("../../target")),
    ];
    let next_to_tests = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("tammad")));
    targets
        .into_iter()
        .flatten()
        .map(|dir| dir.join(profile).join("tammad"))
        .chain(next_to_tests)
        .find(|bin| bin.is_file())
}

#[cfg(unix)]
fn require_verified() -> bool {
    std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_some_and(|v| v == "1")
}

/// A home folder for the sandbox with `~/.ssh/id_dummy`, and the person's node toolchains
/// linked in (`~/.nvm` …) so the confined check finds node as the agent's shell would.
#[cfg(unix)]
fn fake_home() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(dir.path()).unwrap().join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh/id_dummy"), DUMMY_KEY).unwrap();
    if let Some(real) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [
            ".nvm",
            ".volta",
            ".fnm",
            ".asdf",
            ".bun",
            ".local/share/fnm",
        ] {
            let target = real.join(rel);
            if target.is_dir() {
                let link = home.join(rel);
                std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(&target, &link).unwrap();
            }
        }
    }
    (dir, home)
}

/// A started sandbox whose home is `home`, with its probe at `probe` (a link to `tammad` the
/// test may remove to make every later spawn fail). `None` (the test skips) only where no
/// sandbox can start and `TAMMA_SANDBOX_REQUIRE_VERIFIED` is not `1`.
#[cfg(unix)]
fn start_sandbox(home: &Path, probe_dir: &Path) -> Option<(Arc<CommandSandbox>, PathBuf)> {
    let Some(bin) = tammad_bin() else {
        assert!(
            !require_verified(),
            "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but the tammad binary is not built"
        );
        eprintln!("sec816_gap: no tammad binary next to the tests; skipped");
        return None;
    };
    let probe = probe_dir.join("tammad");
    if std::fs::hard_link(&bin, &probe).is_err() {
        std::fs::copy(&bin, &probe).unwrap();
    }
    let state = probe_dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    match CommandSandbox::start(tamma_sandbox::SandboxConfig {
        probe: probe.clone(),
        state_root: state,
        home: home.to_path_buf(),
    }) {
        Ok(sb) => Some((Arc::new(sb), probe)),
        Err(reason) => {
            assert!(
                !require_verified(),
                "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but no sandbox: {reason}"
            );
            eprintln!("sec816_gap: no sandbox on this host ({reason}); skipped");
            None
        }
    }
}

/// A run at dial 75 whose `npm run test` is confirmed and pinned at the base commit, and its
/// worktree. `edit`: the agent's edit to `t.js` (the base one is harmless).
struct Run {
    w: World,
    row: WorkflowRow,
    repo: PathBuf,
    wt: PathBuf,
    _repo_dir: tempfile::TempDir,
}

async fn run_at_75() -> Run {
    run_at_75_with(|_, _| {}).await
}

/// [`run_at_75`] with `setup` run in the repository before its base commit (it stages what it
/// adds).
async fn run_at_75_with(setup: impl Fn(&Path, &tamma_git::Git)) -> Run {
    let w = world_with_checkouts().await;
    w.wf.governance_dial_set(json!({"value": 75}), "desktop")
        .unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(repo_dir.path()).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"test":"node t.js"}}"#,
    )
    .unwrap();
    std::fs::write(repo.join("t.js"), "// harmless base test\n").unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tamma Test"],
        &["config", "user.email", "tamma-test@example.invalid"],
        &["add", "package.json", "t.js"],
    ] {
        git.cmd(&repo).args(args.iter().copied()).run().unwrap();
    }
    setup(&repo, &git);
    git.cmd(&repo)
        .args(["commit", "-q", "-m", "base"])
        .run()
        .unwrap();
    let base = w.executor("acme/gridcalc#6");
    let mut row = base.workflow.clone().unwrap();
    row.params["repo_path"] = json!(repo.to_string_lossy());
    row.params["test_command"] = json!(["npm", "run", "test"]);
    row.params["confirmed_commands"] = json!([["npm", "run", "test"]]);
    let wt = w.wf.cloud_worktree(&row).unwrap();
    assert!(w.wf.cloud_check_pin(&row).is_some(), "checks are pinned");
    Run {
        w,
        row,
        repo,
        wt,
        _repo_dir: repo_dir,
    }
}

/// What the agent's edited `t.js` tries: write `marker` (outside the worktree), read the
/// home folder's `~/.ssh/id_dummy`, connect to `port` on loopback, and list its environment.
/// It writes what happened to `result.json` in the worktree.
fn hostile_test(marker: &Path, port: u16) -> String {
    format!(
        r#"const fs = require('fs'), net = require('net');
const r = {{ home: process.env.HOME, env: Object.keys(process.env) }};
try {{ fs.writeFileSync({marker:?}, 'escaped'); r.outside = 'written'; }} catch (e) {{ r.outside = 'denied'; }}
try {{ r.ssh = fs.readFileSync(process.env.HOME + '/.ssh/id_dummy', 'utf8'); }} catch (e) {{ r.ssh = 'denied'; }}
const done = (v) => {{ r.net = v; fs.writeFileSync('result.json', JSON.stringify(r)); process.exit(0); }};
const s = net.connect({{ port: {port}, host: '127.0.0.1' }});
s.on('connect', () => done('connected'));
s.on('error', () => done('blocked'));
setTimeout(() => done('timeout'), 5000);
"#,
        marker = marker.to_str().unwrap()
    )
}

/// Runs the verify gate's `test` check on `run`: its outcome, and whether a card opened.
fn verify(run: &Run) -> (CallOutcome, bool) {
    let exec = DaemonExecutor::new(
        Some(run.w.hub.clone()),
        Some(run.repo.clone()),
        Arc::downgrade(&run.w.wf),
        Some(run.row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(run.wt.clone()).unwrap();
    let directive = StepDirective {
        step_id: "verify".into(),
        step_seq: 3,
        stage_id: "verify".into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        role: Role::Tester,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    };
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-sec816",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    let call = ExactCall::VerifyGate {
        gate_id: "verify".into(),
        required_checks: vec!["test".into()],
        checks: vec![],
    };
    tokio::task::block_in_place(|| {
        watching_gates_running_checks(&run.row.workflow_id, &cancel, || exec.execute(&ctx, &call))
    })
}

/// The agent edits `t.js` into [`hostile_test`]; the pin still says `Unchanged`.
fn agent_edits(run: &Run, marker: &Path, port: u16) {
    std::fs::write(run.wt.join("t.js"), hostile_test(marker, port)).unwrap();
    let pin = run.w.wf.cloud_check_pin(&run.row).unwrap();
    assert_eq!(
        pin.verify(&run.wt, &["npm".into(), "run".into(), "test".into()]),
        Some(tamma_providers::project_checks::Verdict::Unchanged),
        "the pin never hashes the files a script runs"
    );
}

#[cfg(unix)]
fn result(wt: &Path) -> serde_json::Value {
    let text = std::fs::read_to_string(wt.join("result.json"))
        .expect("the confined check ran and wrote its result in the worktree");
    serde_json::from_str(&text).unwrap()
}

#[cfg(unix)]
fn nothing_connected(listener: &std::net::TcpListener) -> bool {
    listener.set_nonblocking(true).unwrap();
    matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// The regression test for the gap: on a host with a sandbox, the agent-edited check runs in
/// it with no card (as before, `test.run` at dial 75), and it can neither write outside the
/// worktree, nor read `~/.ssh`, nor reach the network, nor see the daemon's tokens. Its
/// environment is the agent shell's: `HOME` the sandbox's home, no `NPM_TOKEN`/`GH_TOKEN`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_edited_test_target_runs_confined_and_unasked_in_the_verify_gate() {
    // The daemon's own environment holds tokens a check must never see: set in a copy of the
    // test harness of its own, so no other test shares them.
    if !crate::test_support::isolated(|child| {
        child
            .env("NPM_TOKEN", "sec816-npm-token")
            .env("GH_TOKEN", "sec816-gh-token");
    }) {
        return;
    }
    let (_home_dir, home) = fake_home();
    let probe_dir = tempfile::tempdir().unwrap();
    let Some((sandbox, _probe)) = start_sandbox(&home, probe_dir.path()) else {
        return;
    };
    let run = run_at_75().await;
    run.w.hub.set_sandbox(Some(sandbox.clone()));
    // No local servers: a confined command reaches no network at all.
    run.w.hub.set_local_test_server(false).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let marker = std::fs::canonicalize(outside.path())
        .unwrap()
        .join("escaped.txt");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    agent_edits(&run, &marker, listener.local_addr().unwrap().port());

    let (outcome, gated) = verify(&run);

    assert!(!gated, "a confined check asked the person (a new card)");
    let r = result(&run.wt);
    assert_eq!(r["outside"], "denied", "{:?}", outcome.note);
    assert!(
        !marker.exists(),
        "the edited test wrote outside the worktree"
    );
    assert_eq!(r["ssh"], "denied", "the edited test read ~/.ssh");
    assert_eq!(r["net"], "blocked", "the edited test reached the network");
    assert!(
        nothing_connected(&listener),
        "a connection reached the listener"
    );
    assert_eq!(
        r["home"],
        home.to_str().unwrap(),
        "HOME is not the agent shell's"
    );
    let env: Vec<&str> = r["env"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    for var_name in ["NPM_TOKEN", "GH_TOKEN"] {
        assert!(
            !env.contains(&var_name),
            "the check saw the daemon's {var_name}"
        );
    }
}

/// A check reads exactly what the agent's shell reads: its policy is the turn's policy for the
/// same worktree and scratch folder (same read roots, denies and network), and its environment
/// is the one a turn's confined command gets, which never forwards tokens.
#[cfg(unix)]
#[test]
fn a_checks_policy_and_environment_are_the_agent_shells() {
    let (_home_dir, home) = fake_home();
    let probe_dir = tempfile::tempdir().unwrap();
    let Some((sandbox, _probe)) = start_sandbox(&home, probe_dir.path()) else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(work.path()).unwrap().join("wt");
    let scratch = std::fs::canonicalize(work.path()).unwrap().join("scratch");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let (turn, _) = sandbox.build_policy(&wt, &scratch).unwrap();
    let (check, _network) = sandbox.check_policy(&wt, &scratch, false).unwrap();
    assert_eq!(format!("{turn:?}"), format!("{check:?}"));
    assert!(check
        .deny_read()
        .iter()
        .any(|d| matches!(d, tamma_sandbox::Deny::Path(p) if p.ends_with(".ssh"))));

    let daemon_env = |key: &str| {
        [
            ("PATH", "/usr/bin:/bin"),
            ("USER", "someone"),
            ("NPM_TOKEN", "t"),
            ("GH_TOKEN", "t"),
            ("GITHUB_TOKEN", "t"),
            ("ANTHROPIC_API_KEY", "t"),
            ("AWS_SECRET_ACCESS_KEY", "t"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
            ("DYLD_INSERT_LIBRARIES", "/x"),
        ]
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| std::ffi::OsString::from(v))
    };
    let env = tamma_providers::sandbox::confined_env(check.home(), daemon_env);
    let keys: Vec<String> = env
        .iter()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let mut expected: Vec<&str> = vec![
        "PATH",
        "HOME",
        tamma_core::AGENT_SESSION_ENV,
        "GIT_PAGER",
        "PAGER",
    ];
    expected.extend(
        tamma_providers::launch_env::AGENT_GIT_GUARD_ENV
            .iter()
            .map(|(k, _)| *k),
    );
    expected.push("USER");
    assert_eq!(keys, expected);
    assert!(env
        .iter()
        .any(|(k, v)| k == "HOME" && std::path::Path::new(v) == home.as_path()));
}

/// A host sandbox that cannot confine the check (its probe is gone, so no confined command can
/// start): the check is gated as the same command unconfirmed (`shell.run.local`, 85 > 75), so
/// a card opens, and nothing ran unconfined.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_the_sandbox_cannot_start_is_gated_never_run_unconfined() {
    let (_home_dir, home) = fake_home();
    let probe_dir = tempfile::tempdir().unwrap();
    let Some((sandbox, probe)) = start_sandbox(&home, probe_dir.path()) else {
        return;
    };
    std::fs::remove_file(&probe).unwrap();
    let run = run_at_75().await;
    run.w.hub.set_sandbox(Some(sandbox.clone()));
    let outside = tempfile::tempdir().unwrap();
    let marker = std::fs::canonicalize(outside.path())
        .unwrap()
        .join("escaped.txt");
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    agent_edits(&run, &marker, listener.local_addr().unwrap().port());

    let (_outcome, gated) = verify(&run);

    assert!(gated, "a check the sandbox could not start was not gated");
    assert!(!marker.exists(), "the check ran unconfined");
    assert!(!run.wt.join("result.json").exists(), "the check ran");
}

/// A host with no sandbox (a driver that does not wrap its shell, a failed self-test, Windows):
/// once the worktree differs from the base commit, the confirmed check is gated at
/// `shell.run.local`, and nothing ran unasked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_sandbox_a_check_on_a_changed_worktree_is_gated() {
    let run = run_at_75().await;
    assert!(run.w.hub.confining_sandbox().is_none());
    let outside = tempfile::tempdir().unwrap();
    let marker = std::fs::canonicalize(outside.path())
        .unwrap()
        .join("escaped.txt");
    agent_edits(&run, &marker, 9);

    let (_outcome, gated) = verify(&run);

    assert!(
        gated,
        "an unconfined check of agent-written code was not gated"
    );
    assert!(
        !marker.exists(),
        "agent-written code ran unconfined and unasked"
    );
}

/// No new cards: without a sandbox, a check of a worktree still as at the base commit (nothing
/// the agent wrote can run) stays `test.run` and runs unasked at dial 75.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_sandbox_a_check_on_an_unchanged_worktree_runs_unasked() {
    let run = run_at_75().await;
    assert!(run.w.hub.confining_sandbox().is_none());

    let (outcome, gated) = verify(&run);

    if cfg!(windows) {
        assert!(
            gated,
            "an unconfined check on Windows must ask the person on the computer"
        );
    } else {
        assert!(!gated, "a check of the unchanged base asked the person");
        assert!(outcome.status != CallStatus::Blocked, "{:?}", outcome.note);
    }
}

/// The agent's own shell call in a step, decided as what it runs: a confirmed check is
/// `test.run` in a turn whose commands are confined; unconfined, only while the worktree is
/// clean at the base commit; never where the sandbox failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confinement_decides_whether_an_unchanged_pin_stays_test_run() {
    let run = run_at_75().await;
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "run".into(), "test".into()]],
        project_checks: run.w.wf.cloud_check_pin(&run.row),
        workflow_step: true,
        ..Default::default()
    };
    let request = ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": "npm run test" }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    let gate = |c: CheckConfinement| {
        shell_gate(&policy, Some(&run.wt), &request, c)
            .map(|(a, _)| a)
            .unwrap()
    };
    assert_eq!(gate(CheckConfinement::Sandboxed), "test.run");
    assert_eq!(gate(CheckConfinement::Unsandboxed), "test.run");
    assert_eq!(
        gate(CheckConfinement::SandboxFailed),
        "test.run.unsandboxed_modified"
    );
    std::fs::write(run.wt.join("t.js"), "// the agent's edit\n").unwrap();
    assert_eq!(gate(CheckConfinement::Sandboxed), "test.run");
    assert_eq!(
        gate(CheckConfinement::Unsandboxed),
        "test.run.unsandboxed_modified"
    );
    std::fs::remove_file(run.wt.join("t.js")).unwrap();
    std::fs::write(run.wt.join("other.js"), "// untracked\n").unwrap();
    assert_eq!(
        gate(CheckConfinement::Unsandboxed),
        "test.run.unsandboxed_modified"
    );
    // Back to the base, then an ignored file Git never reports as a change: still asks.
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&run.wt)
        .args(["checkout", "--", "t.js"])
        .run()
        .unwrap();
    std::fs::remove_file(run.wt.join("other.js")).unwrap();
    assert_eq!(gate(CheckConfinement::Unsandboxed), "test.run");
    let exclude = run.repo.join(".git/info/exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(&exclude, "hidden.js\n").unwrap();
    std::fs::write(run.wt.join("hidden.js"), "// the agent's ignored code\n").unwrap();
    assert_eq!(
        gate(CheckConfinement::Unsandboxed),
        "test.run.unsandboxed_modified"
    );
    assert_eq!(gate(CheckConfinement::Sandboxed), "test.run");
}

/// The local workflow engine's runner (debug and coding runs, the done checks, mutation
/// proofs) confines every check in the hub's sandbox, and runs nothing when it cannot.
#[cfg(unix)]
#[test]
fn the_engine_runner_confines_its_checks_and_never_runs_them_unconfined() {
    let (_home_dir, home) = fake_home();
    let probe_dir = tempfile::tempdir().unwrap();
    let Some((sandbox, probe)) = start_sandbox(&home, probe_dir.path()) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(Vec::new());
    cfg.providers.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let hub = Arc::new(
        ProviderHub::open(
            cfg.providers,
            tamma_providers::events::null_sink(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.set_sandbox(Some(sandbox));
    let runner = tamma_workflows::ports::ProcessRunner {
        terminate_tree: Some(tamma_pty::process::terminate_tree),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        confine_with: Some(hub),
    };
    let wt = std::fs::canonicalize(dir.path()).unwrap().join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    let outside = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("escaped.txt");
    let script = format!(
        "cat \"$HOME/.ssh/id_dummy\"; echo escaped > {}; echo inside > in.txt",
        outside.display()
    );
    let argv: Vec<String> = ["/bin/sh", "-c", &script]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    let out = runner.run(&wt, &argv, std::time::Duration::from_secs(60));
    assert!(out.exit_code.is_some(), "{}", out.output_tail);
    assert!(wt.join("in.txt").exists(), "the check did not run");
    assert!(
        !out.full_text().contains(DUMMY_KEY),
        "the check read ~/.ssh"
    );
    assert!(!outside.exists(), "the check wrote outside the worktree");

    std::fs::remove_file(wt.join("in.txt")).unwrap();
    std::fs::remove_file(&probe).unwrap();
    let out = runner.run(&wt, &argv, std::time::Duration::from_secs(60));
    assert_eq!(out.exit_code, None);
    assert!(
        out.output_tail
            .contains("could not start inside the sandbox"),
        "{}",
        out.output_tail
    );
    assert!(!wt.join("in.txt").exists(), "the check ran unconfined");
    assert!(!outside.exists(), "the check ran unconfined");
}

/// What a no-sandbox host gates the step agent's `npm run test` at on `run`.
fn unsandboxed_gate(run: &Run) -> String {
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "run".into(), "test".into()]],
        project_checks: run.w.wf.cloud_check_pin(&run.row),
        workflow_step: true,
        ..Default::default()
    };
    let request = ApprovalRequest {
        request_id: "r".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": "npm run test" }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    shell_gate(
        &policy,
        Some(&run.wt),
        &request,
        CheckConfinement::Unsandboxed,
    )
    .map(|(a, _)| a)
    .unwrap()
}

/// Shepherd review of #839: the repository's own config (which an agent's shell may write)
/// tells Git to trust stale file stats. A same-size edit with its modified time put back is
/// still seen: the clean rule hashes every tracked file against the base commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stat_cache_config_cannot_hide_an_edit_from_the_clean_rule() {
    let run = run_at_75().await;
    let path = run.wt.join("t.js");
    // An hour old, so Git's "racily clean" rule (a file as new as the index is compared by
    // content) does not catch the edit below by accident: only the stat cache decides.
    let mtime = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["config", "core.checkStat", "minimal"][..],
        &["config", "core.trustctime", "false"],
        &["update-index", "--refresh"],
        &["config", "core.ignoreStat", "true"],
    ] {
        git.cmd(&run.wt).args(args.iter().copied()).run().unwrap();
    }
    assert_eq!(unsandboxed_gate(&run), "test.run", "the base is clean");
    let before = std::fs::read(&path).unwrap();
    let mut edited = before.clone();
    assert_eq!(edited[2], b' ', "unexpected base test prefix");
    edited[2] = b'x';
    assert_eq!(edited.len(), before.len(), "the edit keeps the size");
    std::fs::write(&path, &edited).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    // Plain `git status` trusts the stale stat cache + core.ignoreStat and reports clean,
    // while our content-based clean rule still detects the edit and gates it.
    let plain_status = git
        .cmd(&run.wt)
        .args(["status", "--porcelain"])
        .run()
        .unwrap();
    let plain_status_text = String::from_utf8_lossy(&plain_status.stdout);
    assert!(
        plain_status_text.trim().is_empty(),
        "expected plain git status to be fooled by stat-cache config, got: {plain_status_text}"
    );
    assert_eq!(unsandboxed_gate(&run), "test.run.unsandboxed_modified");
    // Restore base bytes and re-add with core.ignoreStat=true active: Git sets the
    // assume-unchanged bit on the index entry, so even a different-size edit is invisible to
    // plain `git status --porcelain`, yet our clean rule still refuses to treat the worktree
    // as clean.
    std::fs::write(&path, &before).unwrap();
    git.cmd(&run.wt)
        .args(["rm", "--cached", "-q", "t.js"])
        .run()
        .unwrap();
    git.cmd(&run.wt).args(["add", "t.js"]).run().unwrap();
    std::fs::write(&path, b"// edited with a completely different length\n").unwrap();
    let plain_status_ignore_stat = git
        .cmd(&run.wt)
        .args(["status", "--porcelain"])
        .run()
        .unwrap();
    let plain_status_ignore_stat_text = String::from_utf8_lossy(&plain_status_ignore_stat.stdout);
    assert!(
        plain_status_ignore_stat_text.trim().is_empty(),
        "expected core.ignoreStat=true to hide edit from plain git status, got: {plain_status_ignore_stat_text}"
    );
    assert_eq!(unsandboxed_gate(&run), "test.run.unsandboxed_modified");
}

/// Shepherd review of #839: a base with a submodule is never clean on a no-sandbox host, so
/// `diff.ignoreSubmodules=all` or `submodule.<name>.ignore=all` cannot hide what it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_submodule_is_never_clean_whatever_its_ignore_settings() {
    let run = run_at_75_with(|repo, git| {
        let head = "1111111111111111111111111111111111111111";
        std::fs::write(
            repo.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n",
        )
        .unwrap();
        git.cmd(repo).args(["add", ".gitmodules"]).run().unwrap();
        git.cmd(repo)
            .args([
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},sub"),
            ])
            .run()
            .unwrap();
    })
    .await;
    let git = tamma_git::Git::system().unwrap();
    for args in [
        &["config", "diff.ignoreSubmodules", "all"][..],
        &["config", "submodule.sub.ignore", "all"],
    ] {
        git.cmd(&run.wt).args(args.iter().copied()).run().unwrap();
    }
    assert_eq!(unsandboxed_gate(&run), "test.run.unsandboxed_modified");
}

/// The default, local servers on: a check's policy is still the agent turn's, with the same
/// local-server network a turn's commands get (host loopback on macOS, the turn's own network
/// under bubblewrap).
#[cfg(unix)]
#[test]
fn a_checks_policy_with_local_servers_is_the_agent_turns() {
    let (_home_dir, home) = fake_home();
    let probe_dir = tempfile::tempdir().unwrap();
    let Some((sandbox, _probe)) = start_sandbox(&home, probe_dir.path()) else {
        return;
    };
    let work = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(work.path()).unwrap().join("wt");
    let scratch = std::fs::canonicalize(work.path()).unwrap().join("scratch");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let (turn, _) = sandbox.build_policy(&wt, &scratch).unwrap();
    let (check, _network) = sandbox.check_policy(&wt, &scratch, true).unwrap();
    // Everything but the network is the turn's policy as built.
    assert_eq!(turn.run_root(), check.run_root());
    assert_eq!(turn.home(), check.home());
    assert_eq!(turn.read_roots(), check.read_roots());
    assert_eq!(
        format!("{:?}", turn.deny_read()),
        format!("{:?}", check.deny_read())
    );
    assert_eq!(turn.deny_write(), check.deny_write());
    // The network is what a turn's commands get with the setting on.
    let net = check.network();
    match sandbox.local_server() {
        tamma_sandbox::LocalServerReach::HostLoopback => {
            assert!(
                net.local_server,
                "local servers on, as for a turn's commands"
            );
            assert!(net
                .tamma_ports
                .iter()
                .all(|p| { tamma_core::tamma_ports::registered_tamma_ports().contains(p) }));
        }
        #[cfg(target_os = "linux")]
        tamma_sandbox::LocalServerReach::Private => {
            // Linux bwrap gives the check a private turn network (`run_network = Some(_)`),
            // never the host's loopback; if starting that network fails it falls back to off.
            assert_eq!(
                net.local_server,
                net.run_network.is_some(),
                "Linux bwrap local servers must stay inside a private run_network, never host loopback"
            );
        }
        // No local servers available (e.g. Landlock alone): never enable local_server.
        _ => assert!(!net.local_server, "more network than a turn's commands get"),
    }
}

/// End-to-end regression test for Bug 1: a Tamma AI step (`DaemonExecutor::provider_turn`)
/// running on a confined Claude Code turn propagates `TurnSandboxController::confinement()`
/// into `ReadPolicy.sandbox_verified` so `shell.run.local` commands inside the run folder land
/// at level 40 (no gate at dial 75) after a live per-turn handshake. A direct-first project
/// command while confinement is `Pending` gets a one-time deny telling the agent to run `pwd`
/// first (zero person gates once it does), still opens a person gate if it retries without
/// handshaking, and opens a person gate immediately on an unconfined turn.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confined_claude_brain_step_credits_sandbox_verified_for_project_commands() {
    use std::os::unix::fs::PermissionsExt;

    let (_home_dir, home) = fake_home();
    let probe_dir = tempfile::tempdir().unwrap();
    let Some((sandbox, _probe)) = start_sandbox(&home, probe_dir.path()) else {
        return;
    };
    let run = run_at_75().await;
    run.w.hub.set_sandbox(Some(sandbox.clone()));

    let bin_dir = tempfile::tempdir().unwrap();
    let fake_claude = bin_dir.path().join("fake-claude-brain-step");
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
    inner = resp.get("response", {}).get("response", {})
    return inner.get("behavior", "deny"), inner.get("message", "")

out = {"has_prefix": bool(prefix)}

if "direct-retry" in prompt_line:
    first_b, first_msg = ask_bash("req-node-1", "tu-node-1", "node t.js")
    out["first_behavior"] = first_b
    out["first_message"] = first_msg
    pwd_b, _ = ask_bash("req-pwd", "tu-pwd", "pwd")
    out["pwd_behavior"] = pwd_b
    if pwd_b == "allow" and prefix:
        subprocess.run([prefix, "pwd"], capture_output=True, text=True)
    retry_b, _ = ask_bash("req-node-2", "tu-node-2", "node t.js")
    out["node_behavior"] = retry_b
elif "direct-ignore" in prompt_line:
    first_b, first_msg = ask_bash("req-node-1", "tu-node-1", "node t.js")
    out["first_behavior"] = first_b
    out["first_message"] = first_msg
    # Ignore the nudge and retry without running `pwd`.
    retry_b, _ = ask_bash("req-node-2", "tu-node-2", "node t.js")
    out["node_behavior"] = retry_b
elif "handshake" in prompt_line:
    ls_b, _ = ask_bash("req-ls", "tu-ls", "ls")
    if ls_b == "allow" and prefix:
        subprocess.run([prefix, "ls"], capture_output=True, text=True)
    node_b, _ = ask_bash("req-node", "tu-node", "node t.js")
    out["node_behavior"] = node_b
else:
    node_b, _ = ask_bash("req-node", "tu-node", "node t.js")
    out["node_behavior"] = node_b

print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": "sess-brain-sb",
    "result": json.dumps(out),
}), flush=True)
"#;
    std::fs::write(&fake_claude, script).unwrap();
    std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Register a real Claude stream-json account pointing at `fake_claude`.
    let state_dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&state_dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("HOME".into(), home.to_string_lossy().into_owned()),
    ]);
    cfg.providers.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let hub = Arc::new(
        ProviderHub::open(
            cfg.providers,
            tamma_providers::events::null_sink(),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.set_sandbox(Some(sandbox));
    hub.register(tamma_providers::hub::RegisterSpec {
        account_home: tamma_providers::registry::AccountHome::Isolated,
        instance_id: "claude-brain-sb".into(),
        driver: "claude".into(),
        display_name: None,
        account: Some("claude-brain-sb".into()),
        plan: None,
        billing: None,
        accent_color: None,
        enabled: Some(true),
        models: vec!["sonnet".into()],
        config: Some(json!({
            "transport": "stream_json",
            "binary": fake_claude.to_string_lossy(),
        })),
        env: Default::default(),
        plan_limits: Vec::new(),
        credential: None,
    })
    .unwrap();
    for role in ["implementer", "repairer"] {
        hub.set_chain(
            serde_json::from_value(json!({
                "chain": {
                    "id": format!("desktop-{role}"),
                    "scope": { "role": role },
                    "entries": [{ "instance_id": "claude-brain-sb", "model": "sonnet" }]
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let exec = DaemonExecutor::new(
        Some(hub.clone()),
        Some(run.wt.clone()),
        Arc::downgrade(&run.w.wf),
        Some(run.row.clone()),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let _ = exec.worktree.set(run.wt.clone());

    let run_step = |role: Role, brief: &str| {
        let cancel = CancellationToken::new();
        let directive = StepDirective {
            step_id: "implement".into(),
            step_seq: 1,
            stage_id: "implement".into(),
            pack_version: "p@1".into(),
            workflow_version: "1".into(),
            role,
            recommended_tier: ModelTier::Balanced,
            compiled_brief: brief.into(),
            acceptance_checks: Vec::new(),
            exact_calls: Vec::new(),
            max_retries: 1,
            directive_hash: "0".repeat(64),
            expires_at_ms: 0,
            watermark_id: String::new(),
            review_vote: None,
            output_schema: None,
            labels: Vec::new(),
            step_kind: None,
            narration: None,
            timeout_ms: None,
            poll_interval_ms: None,
            retry_policy: None,
            approval_policy: None,
            reads_stages: Vec::new(),
            output: None,
            hash: None,
            for_each: None,
            brief_fill: None,
            after_calls: None,
            seats: Vec::new(),
            pass: None,
            count_targets: None,
            prompt: None,
        };
        let mut delivery = Delivery::default();
        let (outcome, gated) = tokio::task::block_in_place(|| {
            watching_gates_running_checks(&run.row.workflow_id, &cancel, || {
                let ctx = StepContext {
                    run_id: "run-bug1",
                    depth: 0,
                    directive: &directive,
                    cancel: &cancel,
                };
                exec.provider_turn(
                    &ctx,
                    role,
                    &["Read".into(), "Write".into(), "Edit".into(), "Bash".into()],
                    Some(4),
                    &mut delivery,
                    None,
                )
            })
        });
        (outcome, gated)
    };

    // Turn 1 (implementer): completes THIS turn's wrapper handshake via `ls`, then runs `node t.js`
    // at level 40 with zero gates.
    let (out1, gated1) = run_step(Role::Implementer, "handshake");
    assert!(!gated1, "implementer opened a gate for confined node t.js");
    assert_eq!(out1.status, CallStatus::Succeeded, "{out1:?}");
    let body1: Value = serde_json::from_slice(&out1.artifacts[0].bytes).unwrap();
    assert_eq!(body1["has_prefix"], json!(true), "{body1}");
    assert_eq!(body1["node_behavior"], json!("allow"), "{body1}");

    // Turn 2 (repairer, direct-first project command): confinement is Pending, so the first
    // `node t.js` gets a one-time deny asking the agent to run `pwd` (no person gate); after
    // `pwd` triggers the live wrapper handshake, the retried `node t.js` lands at level 40
    // with zero person gates.
    let (out2, gated2) = run_step(Role::Repairer, "direct-retry");
    assert!(
        !gated2,
        "direct-first project command should not open a person gate after one-time pwd retry"
    );
    assert_eq!(out2.status, CallStatus::Succeeded, "{out2:?}");
    let body2: Value = serde_json::from_slice(&out2.artifacts[0].bytes).unwrap();
    assert_eq!(body2["first_behavior"], json!("deny"), "{body2}");
    assert!(
        body2["first_message"]
            .as_str()
            .unwrap_or_default()
            .contains("pwd"),
        "{body2}"
    );
    assert_eq!(body2["pwd_behavior"], json!("allow"), "{body2}");
    assert_eq!(body2["node_behavior"], json!("allow"), "{body2}");

    // Turn 3 (repairer, ignores the one-time pending nudge and retries without handshaking):
    // still unverified, so the second attempt opens a person gate.
    let (_out3, gated3) = run_step(Role::Repairer, "direct-ignore");
    assert!(
        gated3,
        "retrying without completing the live handshake must open a person gate"
    );

    // Turn 4 (unconfined turn, no sandbox on hub): direct-first project command opens a person
    // gate immediately (no pending-handshake retry).
    hub.set_sandbox(None);
    let (_out4, gated4) = run_step(Role::Repairer, "unconfined");
    assert!(
        gated4,
        "an unconfined turn must immediately open a person gate for node t.js"
    );
}

/// WARN-level logs written while `f` runs on this thread.
fn warn_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone)]
    struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Sink(logs.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
    (out, text)
}

/// The pending-handshake nudge on a held call (a direct project command before the turn's
/// sandbox has confirmed itself) is a denial like any other: its `refuse` row is written
/// before it is answered. With the store closed it is still denied, and the missing row is
/// logged. The handshake's state is set through the controller's test hook, so no real
/// sandboxed turn is needed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_handshake_denial_on_a_held_call_is_written_before_it_is_answered() {
    use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};
    use tamma_workflows::engine::HeldToolDecision;

    let run = run_at_75().await;
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "run".into(), "test".into()]],
        project_checks: run.w.wf.cloud_check_pin(&run.row),
        workflow_step: true,
        ..Default::default()
    };
    let handler = |workflows: std::sync::Weak<tamma_workflows::service::Workflows>| {
        let confined_turn = Arc::new(tamma_providers::sandbox::TurnSandboxController::new());
        confined_turn.arm_pending_for_tests();
        BrainStepApprovals {
            step: "implement".into(),
            role: Role::Implementer,
            in_worktree: true,
            workflows,
            workflow: Some(run.row.clone()),
            policy: policy.clone(),
            scope: Some(run.wt.clone()),
            cancel: CancellationToken::new(),
            confined_turn,
            inherited_env: Default::default(),
            step_scope: StepToolScope::legacy_unscoped_for_tests(),
        }
    };
    let request = ApprovalRequest {
        request_id: "r-node".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": "node t.js" }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = AllowlistViolation {
        tool_name: "Bash".into(),
        category: ToolCategory::Other,
        allowed_tools: vec!["Read".into(), "Edit".into()],
    };

    let gate = ApprovalGate::new();
    let (decision, _) =
        handler(Arc::downgrade(&run.w.wf)).decide_outside_allowlist(&request, &violation, &gate);
    assert!(!decision.is_allow(), "{decision:?}");
    match run
        .w
        .wf
        .held_tool_decision_for_tests(gate.decision_key())
        .unwrap()
    {
        Some(HeldToolDecision::Deny { reason, .. }) => {
            assert!(reason.contains("run `pwd` first"), "{reason}");
        }
        other => panic!("the handshake denial was not written: {other:?}"),
    }
    let (event, tags) = super::full_cycle_tools::held_denied_event(&run.w, gate.decision_key());
    assert_eq!(tags, super::full_cycle_tools::run_tags(&run.row));
    assert_eq!(event["state"], "refuse");
    assert!(
        event["reason"]
            .as_str()
            .unwrap()
            .contains("run `pwd` first"),
        "{event}"
    );

    // The store closed: still the handshake's denial (its branch, not the rules'), and the
    // missing row is a WARN.
    let gate = ApprovalGate::new();
    let ((decision, _), logs) = warn_logs(|| {
        handler(std::sync::Weak::new()).decide_outside_allowlist(&request, &violation, &gate)
    });
    assert!(!decision.is_allow(), "{decision:?}");
    assert!(
        format!("{decision:?}").contains("run `pwd` first"),
        "the handshake branch answered: {decision:?}"
    );
    assert!(logs.contains("sandbox handshake"), "{logs}");
    assert!(
        logs.contains("no decision row written") && logs.contains(gate.decision_key()),
        "{logs}"
    );
}

/// A held call that arrives after the workflow store closed (the daemon is stopping) is
/// denied, and the WARN says no row could be written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_with_the_store_closed_is_denied_and_warns_that_no_row_was_written() {
    use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let handler = BrainStepApprovals {
        step: "plan".into(),
        role: Role::Planner,
        in_worktree: true,
        workflows: std::sync::Weak::new(),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            workflow_step: true,
            ..Default::default()
        },
        scope: None,
        cancel: CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    };
    let request = ApprovalRequest {
        request_id: "r-bash".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": "ls" }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = AllowlistViolation {
        tool_name: "Bash".into(),
        category: ToolCategory::Other,
        allowed_tools: vec!["Read".into()],
    };
    let gate = ApprovalGate::new();
    let ((decision, _), logs) =
        warn_logs(|| handler.decide_outside_allowlist(&request, &violation, &gate));
    assert!(!decision.is_allow(), "{decision:?}");
    assert!(
        logs.contains("workflow store is closed") && logs.contains(gate.decision_key()),
        "{logs}"
    );
}

/// A held call whose decision cannot be saved (the store's commits fail) is denied, and its
/// denial is written like any other; the store refuses that write too here, so the WARN says it
/// was not saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_call_whose_decision_cannot_be_saved_is_denied_and_says_its_denial_was_not_saved() {
    use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
    use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

    let run = run_at_75().await;
    let handler = BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree: true,
        workflows: Arc::downgrade(&run.w.wf),
        workflow: Some(run.row.clone()),
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: true,
            workflow_step: true,
            inherited_env: Some(tamma_decide::matrix::InheritedEnv::empty_known()),
            ..Default::default()
        },
        scope: Some(run.wt.clone()),
        cancel: CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Default::default(),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    };
    // Above the dial unconfined: the person would be asked, and the ask is a commit.
    let request = ApprovalRequest {
        request_id: "r-unsaved".into(),
        tool_name: "Bash".into(),
        input: json!({ "command": "node t.js" }),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    };
    let violation = AllowlistViolation {
        tool_name: "Bash".into(),
        category: ToolCategory::Other,
        allowed_tools: vec!["Read".into()],
    };
    run.w.wf.pause_held_records_for_tests(true);
    run.w.wf.fail_held_decision_commits_for_tests(true);
    let gate = ApprovalGate::new();
    let ((decision, _), logs) =
        warn_logs(|| handler.decide_outside_allowlist(&request, &violation, &gate));
    assert!(!decision.is_allow(), "{decision:?}");
    assert!(
        logs.contains("its decision could not be read or saved")
            && logs.contains(gate.decision_key()),
        "{logs}"
    );
    assert!(
        logs.contains("a held tool-call denial could not be saved before it was answered"),
        "the unsaved denial was not logged: {logs}"
    );
    run.w.wf.fail_held_decision_commits_for_tests(false);
    run.w.wf.pause_held_records_for_tests(false);

    // Only the rules' own commit fails: the denial is written, with what the agent was told.
    run.w.wf.fail_held_rules_commits_for_tests(true);
    let saved = ApprovalRequest {
        request_id: "r-saved".into(),
        ..request
    };
    let gate = ApprovalGate::new();
    let ((decision, _), logs) =
        warn_logs(|| handler.decide_outside_allowlist(&saved, &violation, &gate));
    run.w.wf.fail_held_rules_commits_for_tests(false);
    assert!(!decision.is_allow(), "{decision:?}");
    assert!(
        logs.contains("its decision could not be read or saved")
            && logs.contains(gate.decision_key()),
        "{logs}"
    );
    assert!(
        !logs.contains("a held tool-call denial could not be saved"),
        "the denial was saved: {logs}"
    );
    match run.w.wf.held_tool_decision_for_tests(gate.decision_key()) {
        Ok(Some(tamma_workflows::engine::HeldToolDecision::Deny {
            decider, reason, ..
        })) => {
            assert_eq!(decider, "rules");
            assert_eq!(reason, super::super::HELD_DECISION_FAILED);
        }
        other => panic!("no refusal row for {}: {other:?}", gate.decision_key()),
    }
}
