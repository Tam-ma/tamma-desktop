//! The Orchestrator's advisory turns name no folder (`cwd: None`, a default approval policy):
//! the approval judge and the visual check's flow planner. With `TAMMA_SANDBOX_WRITE_ROOTS`
//! set, Claude Code refuses a turn the hub prepared no sandbox for, and the hub prepared none
//! for a turn without a folder, so in a benchmark run every judge turn failed and its ask was
//! denied (even a plain `git ls-files`), and the flow check never ran. Each such turn now gets
//! an empty folder of its own for the attempt, confined (with the write roots where the backend
//! can hold them: macOS's Seatbelt; Linux's backends refuse such a policy, so there the turn is
//! refused, as every turn with write roots is) and removed after.
//!
//! The test executable also serves as the sandbox's probe and exec entry points, and sets this
//! process's environment, so it holds its cases in one `main` (no libtest harness).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::sandbox_write_roots::ENV;
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{DriverFactory, NullSink, TurnExecutionContext};
use tamma_providers::drivers::{OfficialDriverFactory, ScriptedFactory};
use tamma_providers::hub::TurnSpec;
use tamma_providers::sandbox::CommandSandbox;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};
use tamma_sandbox::{probe, SandboxConfig};

const TESTS: [&str; 3] = [
    "a_judge_turn_with_no_folder_is_confined_to_the_write_roots",
    "a_flow_planner_turn_with_no_folder_is_confined_to_the_write_roots",
    "without_a_sandbox_a_judge_turn_with_write_roots_still_refuses_to_start",
];

fn main() {
    use tamma_providers::sandbox::{exec_main, EXEC_MARKER};
    let mode = std::env::args_os().nth(1);
    if mode.as_deref() == Some(std::ffi::OsStr::new(EXEC_MARKER)) {
        std::process::exit(exec_main());
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new(probe::MARKER)) {
        std::process::exit(probe::main());
    }
    if answered_a_list_request() {
        return;
    }
    let wanted = |name: &str| {
        let filters: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .collect();
        filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str()))
    };
    if wanted(TESTS[0]) {
        a_judge_turn_with_no_folder_is_confined_to_the_write_roots();
        println!("{}: ok", TESTS[0]);
    }
    if wanted(TESTS[1]) {
        a_flow_planner_turn_with_no_folder_is_confined_to_the_write_roots();
        println!("{}: ok", TESTS[1]);
    }
    if wanted(TESTS[2]) {
        without_a_sandbox_a_judge_turn_with_write_roots_still_refuses_to_start();
        println!("{}: ok", TESTS[2]);
    }
}

/// cargo-nextest asks a test binary for its tests with `--list` before running them, then runs
/// each by name: answer the way libtest would.
fn answered_a_list_request() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--list") {
        return false;
    }
    if !args.iter().any(|a| a == "--ignored") {
        for name in TESTS {
            println!("{name}: test");
        }
    }
    true
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// A home, a state root inside it, and a write root, made at run time.
struct Folders {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    out: PathBuf,
}

fn folders() -> Folders {
    let dir = tempfile::tempdir().unwrap();
    let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let state = home.join("state");
    let out = home.join("out");
    for d in [&state, &out] {
        std::fs::create_dir_all(d).unwrap();
    }
    Folders {
        _dir: dir,
        home,
        state,
        out,
    }
}

fn hub(dir: &Path, factory: Arc<dyn DriverFactory>, instance: Value) -> Arc<ProviderHub> {
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.join("providers"),
                factory,
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(instance)).unwrap();
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "m"}]
    }})))
    .unwrap();
    hub
}

fn scripted_instance() -> Value {
    json!({
        "instance_id": "first", "driver": "claude", "account": "first", "account_home": "isolated",
        "display_name": "Tool", "models": ["m"],
        "credential": {"source": "inline", "value": "test-token"},
    })
}

/// The turn `ChatJudge` (`tamma-workflows` `ports.rs`) sends the hub for an unclear ask, as the
/// benchmark run recorded it: its own `orc-judge-<uuid>` key, no folder, the default approval
/// policy, and no tools.
fn judge_turn() -> TurnSpec {
    spec(json!({
        "workflow_id": tamma_providers::orchestrator_judge::judge_key(),
        "input": "Map this call to its actions.",
        "project_id": "p",
        "role": "orchestrator",
        "task_type": "chat",
        "phase": "chat",
        "task": "orchestrator chat",
        "max_output_tokens": 4096,
        "allowed_tools": [],
    }))
}

/// The visual check's flow planner turn (`tamma-workflows` `visual_verify.rs`) as the
/// benchmark run recorded it: `<run>:visual_verify:flow:<turn>:<call>`, no folder, the default
/// approval policy, and every tool (`allowed_tools` unset).
fn flow_planner_turn() -> TurnSpec {
    spec(json!({
        "workflow_id": "wf-1:visual_verify:flow:1:1",
        "input": "Plan the next browser actions.",
        "project_id": "p",
        "run_id": "wf-1",
        "role": "orchestrator",
        "task_type": "chat",
        "phase": "chat",
        "task": "orchestrator chat",
        "max_output_tokens": 4096,
    }))
}

/// The sandbox on this host, or `None` where no backend passed its self-test (then the turn
/// cannot be confined at all; CI requires one with `TAMMA_SANDBOX_REQUIRE_VERIFIED=1`).
fn sandbox(f: &Folders) -> Option<Arc<CommandSandbox>> {
    let config = SandboxConfig {
        probe: std::env::current_exe().unwrap().canonicalize().unwrap(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    };
    match CommandSandbox::start(config) {
        Ok(sb) if cfg!(unix) => Some(Arc::new(sb)),
        Ok(_) => {
            // Windows: the backend starts, but a turn's commands are never confined.
            println!("advisory_turn_confinement: no confined turns on this OS");
            None
        }
        Err(reason) => {
            assert!(
                std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_none_or(|v| v != "1"),
                "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but no sandbox backend: {reason}"
            );
            println!("advisory_turn_confinement: no sandbox backend ({reason})");
            None
        }
    }
}

fn own_folders(state: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(state.join("turn-scratch"))
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

/// Whether this host's backend can confine commands to write roots. Only macOS's Seatbelt can
/// (#895); Linux's backends refuse such a policy (`PolicyNotExpressible`) rather than drop the
/// roots, so there a turn with write roots set is never confined and the driver refuses it.
fn expresses_write_roots(f: &Folders, sb: &CommandSandbox) -> bool {
    let run = f.state.join("roots-probe-run");
    let scratch = f.state.join("roots-probe-scratch");
    for d in [&run, &scratch] {
        std::fs::create_dir_all(d).unwrap();
    }
    let (policy, _) = sb
        .build_turn_policy(&run, &scratch, Some(std::slice::from_ref(&f.out)))
        .unwrap();
    let verified = sb.verify_turn(&policy);
    for d in [&run, &scratch] {
        std::fs::remove_dir_all(d).unwrap();
    }
    if cfg!(target_os = "macos") {
        // Seatbelt takes them: a refusal here would let the macOS case below pass vacuously.
        verified.unwrap();
        return true;
    }
    match verified {
        Ok(_) => true,
        Err(reason) => {
            assert_eq!(reason, tamma_sandbox::Unavailable::PolicyNotExpressible);
            println!("advisory_turn_confinement: this backend cannot express write roots");
            false
        }
    }
}

/// One dispatch of `turn` with `roots` set (or not), on a fresh hub: what it was handed.
fn dispatch(f: &Folders, sb: &Arc<CommandSandbox>, turn: TurnSpec, roots: bool) -> Seen {
    let dir = f.home.join(if roots { "roots" } else { "plain" });
    std::fs::create_dir_all(&dir).unwrap();
    let factory = ScriptedFactory::new();
    let hub = hub(&dir, factory.clone(), scripted_instance());
    let account = factory.account("first");
    account.set_command_sandbox(true);
    hub.set_sandbox(Some(sb.clone()));
    if roots {
        std::env::set_var(ENV, std::env::join_paths([f.out.as_path()]).unwrap());
    }
    let exec = TurnExecutionContext::new(Arc::new(NullSink));
    let result = hub.run_turn_streaming(turn, &exec);
    std::env::remove_var(ENV);
    let v = result.unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    let seen = account.sandbox_seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let cwd = account.cwd_seen();
    assert_eq!(cwd.len(), 1, "{cwd:?}");
    Seen {
        sandbox: seen[0].clone(),
        cwd: cwd[0].clone(),
    }
}

struct Seen {
    sandbox: Option<tamma_providers::drivers::SeenSandbox>,
    cwd: Option<PathBuf>,
}

/// The turn ran in an empty folder of its own under `turn-scratch`, removed afterwards.
fn ran_in_its_own_folder(f: &Folders, seen: &Seen) -> PathBuf {
    let cwd = seen
        .cwd
        .clone()
        .expect("the turn is handed a folder of its own");
    assert!(cwd.starts_with(f.state.join("turn-scratch")), "{cwd:?}");
    assert!(
        !cwd.exists(),
        "the turn's folder is removed when the turn ends"
    );
    assert!(own_folders(&f.state).is_empty());
    cwd
}

/// The turn starts in an empty folder. On Linux the one thing there is the sandbox's own: bwrap
/// keeps a run folder's `.git` read-only, and where there is none it mounts an empty read-only
/// one, which leaves an empty `.git` folder as its mount point (`tamma-sandbox` `linux`
/// `bwrap_args`); the turn's own sandbox check has run by then. Anything else fails.
fn starts_empty(confined: &tamma_providers::drivers::SeenSandbox) {
    let entries = confined
        .cwd_entries
        .clone()
        .expect("the turn's folder is there when it starts");
    let sandbox_own: &[(String, bool)] = &[(".git".to_owned(), true)];
    if cfg!(target_os = "linux") {
        assert!(
            entries.is_empty() || entries == sandbox_own,
            "the turn starts in an empty folder: {entries:?}"
        );
    } else {
        assert!(
            entries.is_empty(),
            "the turn starts in an empty folder: {entries:?}"
        );
    }
}

fn confined_with_and_without_write_roots(turn: fn() -> TurnSpec) {
    let f = folders();
    let Some(sb) = sandbox(&f) else { return };

    // No write roots: confined on every backend, in its own folder.
    let plain = dispatch(&f, &sb, turn(), false);
    let cwd = ran_in_its_own_folder(&f, &plain);
    let confined = plain
        .sandbox
        .expect("a turn with no folder still gets a prepared sandbox");
    assert_eq!(confined.run_root, cwd);
    assert_eq!(confined.scratch, cwd, "one folder for both");
    assert_eq!(confined.write_roots, None);
    starts_empty(&confined);

    // Write roots set: confined to them where the backend can say so; elsewhere nothing is
    // prepared, so the driver refuses the turn (the case below shows the refusal).
    let with_roots = dispatch(&f, &sb, turn(), true);
    let cwd = ran_in_its_own_folder(&f, &with_roots);
    if expresses_write_roots(&f, &sb) {
        let confined = with_roots
            .sandbox
            .expect("a turn with no folder still gets a prepared sandbox");
        assert_eq!(confined.write_roots, Some(vec![f.out.clone()]));
        assert_eq!(confined.run_root, cwd);
        assert_eq!(confined.scratch, cwd, "one folder for both");
        starts_empty(&confined);
    } else {
        assert!(
            with_roots.sandbox.is_none(),
            "a backend that cannot hold the roots never gets a policy with them"
        );
    }
}

fn a_judge_turn_with_no_folder_is_confined_to_the_write_roots() {
    confined_with_and_without_write_roots(judge_turn);
}

fn a_flow_planner_turn_with_no_folder_is_confined_to_the_write_roots() {
    confined_with_and_without_write_roots(flow_planner_turn);
}

/// No sandbox backend: no folder is made, and Claude Code's own check still refuses the turn
/// before anything starts, naming the setting (fail closed).
fn without_a_sandbox_a_judge_turn_with_write_roots_still_refuses_to_start() {
    if cfg!(not(unix)) {
        // The stand-in Claude Code below is a shell script.
        return;
    }
    let f = folders();
    // A stand-in Claude Code that exists (so the account can be routed to) and does nothing.
    // The hub may read its version in the background, so it is not asked whether it ran: the
    // refusal names the setting, which only the driver's pre-launch check says.
    // Installed where a person's tools live, outside Tamma's folder (the state root, which holds
    // the hub's `providers`): the hub never runs a program from its own folder.
    let bin = f.home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let binary = bin.join("claude");
    std::fs::write(&binary, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hub = hub(
        &f.state,
        Arc::new(OfficialDriverFactory),
        json!({
            "instance_id": "first", "driver": "claude", "account": "first",
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
            "credential": {"source": "inline", "value": "test-token"},
            "config": {"binary": binary.to_string_lossy()},
        }),
    );
    hub.set_sandbox(None);

    std::env::set_var(ENV, std::env::join_paths([f.out.as_path()]).unwrap());
    let exec = TurnExecutionContext::new(Arc::new(NullSink));
    let result = hub.run_turn_streaming(judge_turn(), &exec);
    std::env::remove_var(ENV);
    let text = match result {
        Ok(v) => {
            assert_ne!(v["status"], "completed", "{v}");
            v.to_string()
        }
        Err(e) => e.message,
    };
    assert!(text.contains(ENV), "{text}");
    assert!(text.contains("could not be confined"), "{text}");
    assert!(own_folders(&f.state).is_empty());
}
