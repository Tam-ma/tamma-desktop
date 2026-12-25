//! The Orchestrator's advisory turns name no folder (`cwd: None`, a default approval policy):
//! the approval judge and the visual check's flow planner. With `TAMMA_SANDBOX_WRITE_ROOTS`
//! set, Claude Code refuses a turn the hub prepared no sandbox for, and the hub prepared none
//! for a turn without a folder, so in a benchmark run every judge turn failed and its ask was
//! denied (even a plain `git ls-files`), and the flow check never ran. Each such turn now gets
//! an empty folder of its own for the attempt, confined (with the write roots where the backend
//! can hold them: macOS's Seatbelt; Linux's backends refuse such a policy, so there the turn is
//! refused, as every turn with write roots is) and removed after. Such a turn never resumes a
//! native session (each attempt's folder is new), gets no local servers, and does not start
//! when its folder cannot be made.
//!
//! The test executable also serves as the sandbox's probe and exec entry points, and sets this
//! process's environment, so it holds its cases in one `main` (no libtest harness).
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

const TESTS: [&str; 9] = [
    "a_judge_turn_with_no_folder_is_confined_to_the_write_roots",
    "a_flow_planner_turn_with_no_folder_is_confined_to_the_write_roots",
    "without_a_sandbox_a_judge_turn_with_write_roots_still_refuses_to_start",
    "a_folderless_turn_never_resumes_a_native_session",
    "a_folderless_turn_whose_folder_cannot_be_made_does_not_start",
    "a_turn_naming_only_a_temp_folder_is_confined_there",
    "claude_code_gets_a_launcher_for_a_folderless_turn",
    "on_any_driver_a_folderless_turn_runs_in_its_own_folder",
    "through_the_turn_registry_judge_and_planner_turns_start_confined",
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
    if wanted(TESTS[3]) {
        a_folderless_turn_never_resumes_a_native_session();
        println!("{}: ok", TESTS[3]);
    }
    if wanted(TESTS[4]) {
        a_folderless_turn_whose_folder_cannot_be_made_does_not_start();
        println!("{}: ok", TESTS[4]);
    }
    if wanted(TESTS[5]) {
        a_turn_naming_only_a_temp_folder_is_confined_there();
        println!("{}: ok", TESTS[5]);
    }
    if wanted(TESTS[6]) {
        claude_code_gets_a_launcher_for_a_folderless_turn();
        println!("{}: ok", TESTS[6]);
    }
    if wanted(TESTS[7]) {
        on_any_driver_a_folderless_turn_runs_in_its_own_folder();
        println!("{}: ok", TESTS[7]);
    }
    if wanted(TESTS[8]) {
        through_the_turn_registry_judge_and_planner_turns_start_confined();
        println!("{}: ok", TESTS[8]);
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

/// How a turn reaches the hub: with an execution context made here, or the way the app sends
/// the judge's and the flow planner's turns (`tamma-workflows` `HubChat`): through the turn
/// registry, which makes the turn's execution context itself.
#[derive(Clone, Copy, PartialEq)]
enum Via {
    Hub,
    Registry,
}

/// One dispatch of `turn` with `roots` set (or not), on a fresh hub: what it was handed.
fn dispatch(f: &Folders, sb: &Arc<CommandSandbox>, turn: TurnSpec, roots: bool) -> Seen {
    dispatch_via(f, sb, turn, roots, Via::Hub)
}

fn dispatch_via(
    f: &Folders,
    sb: &Arc<CommandSandbox>,
    turn: TurnSpec,
    roots: bool,
    via: Via,
) -> Seen {
    // A hub of its own for each dispatch (one test may send several).
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = f.home.join(format!(
        "{}-{}-{n}",
        if via == Via::Hub { "hub" } else { "registry" },
        if roots { "roots" } else { "plain" }
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let factory = ScriptedFactory::new();
    let hub = hub(&dir, factory.clone(), scripted_instance());
    let account = factory.account("first");
    account.set_command_sandbox(true);
    hub.set_sandbox(Some(sb.clone()));
    if roots {
        std::env::set_var(ENV, std::env::join_paths([f.out.as_path()]).unwrap());
    }
    let result = match via {
        Via::Hub => {
            let exec = TurnExecutionContext::new(Arc::new(NullSink));
            hub.run_turn_streaming(turn, &exec)
        }
        Via::Registry => tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(|_| {}))
            .run_owned(&hub, turn, None, None),
    };
    std::env::remove_var(ENV);
    let v = result.unwrap();
    assert_eq!(v["status"], "completed", "status {}", v["status"]);
    let seen = account.sandbox_seen();
    assert_eq!(seen.len(), 1, "one sandbox");
    let cwd = account.cwd_seen();
    assert_eq!(cwd.len(), 1, "one folder");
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
    assert!(
        cwd.starts_with(f.state.join("turn-scratch")),
        "its own folder"
    );
    assert!(
        !cwd.exists(),
        "the turn's folder is removed when the turn ends"
    );
    assert!(own_folders(&f.state).is_empty());
    cwd
}

/// The turn starts in a folder with only its own empty temp folder. On Linux the other thing there is the sandbox's own: bwrap
/// keeps a run folder's `.git` read-only, and where there is none it mounts an empty read-only
/// one, which leaves an empty `.git` folder as its mount point (`tamma-sandbox` `linux`
/// `bwrap_args`); the turn's own sandbox check has run by then. Anything else fails.
fn starts_empty(confined: &tamma_providers::drivers::SeenSandbox) {
    let entries = confined
        .cwd_entries
        .clone()
        .expect("the turn's folder is there when it starts");
    let temp = ("tmp".to_owned(), true);
    let sandbox_own = [(".git".to_owned(), true), temp.clone()];
    if cfg!(target_os = "linux") {
        assert!(
            entries == [temp] || entries == sandbox_own,
            "the turn starts with only its temp folder: {entries:?}"
        );
    } else {
        assert_eq!(
            entries,
            [temp],
            "the turn starts with only its temp folder: {entries:?}"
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
    assert_eq!(
        confined.scratch,
        cwd.join("tmp"),
        "its temp folder is inside"
    );
    assert_eq!(confined.write_roots, None);
    assert!(!confined.local_server, "an advisory turn runs no servers");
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
        assert_eq!(
            confined.scratch,
            cwd.join("tmp"),
            "its temp folder is inside"
        );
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

/// No sandbox backend: the turn still gets a private folder (never the profile folder), and
/// Claude Code's own check refuses it before anything starts, naming the setting (fail closed).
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
            assert_ne!(v["status"], "completed", "status {}", v["status"]);
            v.to_string()
        }
        Err(e) => e.message,
    };
    assert!(text.contains(ENV), "the refusal names the variable");
    assert!(
        text.contains("could not be confined"),
        "the refusal says the turn could not be confined"
    );
    assert!(own_folders(&f.state).is_empty());
}

/// A hub whose one account is a scripted driver that wraps its commands (as Claude Code's
/// stream-json transport does), with Tamma's folder at `f.state` and no sandbox.
fn scripted_hub(f: &Folders) -> (Arc<ScriptedAccountHandle>, Arc<ProviderHub>) {
    let factory = ScriptedFactory::new();
    let hub = hub(&f.state, factory.clone(), scripted_instance());
    let account = factory.account("first");
    account.set_command_sandbox(true);
    hub.set_sandbox(None);
    (account, hub)
}

type ScriptedAccountHandle = tamma_providers::drivers::ScriptedAccount;

/// `{wf}:fix-size` and `{wf}:settle` reuse their key across rounds. Each attempt runs in a new
/// folder, and Claude Code finds a session by its folder, so the second turn on the key is never
/// handed the first one's session to resume.
fn a_folderless_turn_never_resumes_a_native_session() {
    let f = folders();
    let (account, hub) = scripted_hub(&f);
    let turn = || {
        let mut t = judge_turn();
        t.workflow_id = "wf-1:fix-size".into();
        t
    };
    for _ in 0..2 {
        let exec = TurnExecutionContext::new(Arc::new(NullSink));
        let v = hub.run_turn_streaming(turn(), &exec).unwrap();
        assert_eq!(v["status"], "completed", "status {}", v["status"]);
    }
    let requests = account.requests();
    assert_eq!(requests.len(), 2);
    for r in &requests {
        assert_eq!(r.native_thread_id, None, "an advisory turn never resumes");
        assert!(!r.fork_session);
    }
    let cwd = account.cwd_seen();
    assert_eq!(cwd.len(), 2);
    let (a, b) = (cwd[0].clone().unwrap(), cwd[1].clone().unwrap());
    assert_ne!(a, b, "each attempt gets a new folder");
    for d in [&a, &b] {
        assert!(
            d.starts_with(f.state.join("turn-scratch")),
            "its own folder"
        );
        assert!(!d.exists());
    }
}

/// `turn-scratch` planted as a link out of Tamma's folder: no folder is made there (or
/// anywhere), and the turn does not start, with write roots set or not.
fn a_folderless_turn_whose_folder_cannot_be_made_does_not_start() {
    if cfg!(not(unix)) {
        return;
    }
    let f = folders();
    let elsewhere = f.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&elsewhere, f.state.join("turn-scratch")).unwrap();
    let (account, hub) = scripted_hub(&f);
    for roots in [true, false] {
        if roots {
            std::env::set_var(ENV, std::env::join_paths([f.out.as_path()]).unwrap());
        }
        let exec = TurnExecutionContext::new(Arc::new(NullSink));
        let result = hub.run_turn_streaming(judge_turn(), &exec);
        std::env::remove_var(ENV);
        let err = result.expect_err("a turn whose folder cannot be made does not start");
        assert!(
            err.message.contains("did not start"),
            "the refusal says it did not start"
        );
    }
    assert_eq!(account.counters().turns, 0, "no driver ran");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(std::fs::symlink_metadata(f.state.join("turn-scratch"))
        .unwrap()
        .file_type()
        .is_symlink());
}

/// A driver that does not wrap its commands in Tamma's sandbox (Codex, ACP, the Agent SDK
/// transport, the HTTP harness) still never runs a folderless turn in the account's profile
/// folder: it gets an empty folder of its own, removed after, and never resumes a session the
/// last attempt on its key made. It is not confined (no such driver takes a launcher).
fn on_any_driver_a_folderless_turn_runs_in_its_own_folder() {
    use std::sync::Mutex;
    let f = folders();
    let factory = ScriptedFactory::new();
    let hub = hub(&f.state, factory.clone(), scripted_instance());
    let account = factory.account("first");
    account.set_command_sandbox(false);
    hub.set_sandbox(None);
    let during: Arc<Mutex<Vec<Vec<PathBuf>>>> = Arc::default();
    for _ in 0..2 {
        let (state, during) = (f.state.clone(), during.clone());
        account.next_turn_from(move |_| {
            let folders = own_folders(&state);
            let mut entries: Vec<PathBuf> = folders
                .iter()
                .flat_map(|d| std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()))
                .collect();
            entries.extend(folders.iter().cloned());
            during.lock().unwrap().push(entries);
            serde_json::from_value(json!({"output": "done", "native_thread_id": "s-1"})).unwrap()
        });
        let mut turn = judge_turn();
        turn.workflow_id = "wf-1:settle".into();
        let exec = TurnExecutionContext::new(Arc::new(NullSink));
        let v = hub.run_turn_streaming(turn, &exec).unwrap();
        assert_eq!(v["status"], "completed", "status {}", v["status"]);
    }
    let cwd = account.cwd_seen();
    assert_eq!(cwd.len(), 2);
    let during = during.lock().unwrap().clone();
    for (seen, entries) in cwd.iter().zip(&during) {
        let dir = seen
            .clone()
            .expect("the turn is handed a folder of its own");
        assert!(
            dir.starts_with(f.state.join("turn-scratch")),
            "its own folder"
        );
        assert_eq!(
            entries,
            &vec![dir.join("tmp"), dir.clone()],
            "while it runs, its folder is the only one there, with only its temp folder"
        );
        assert!(!dir.exists(), "its folder is removed when the turn ends");
    }
    assert_ne!(cwd[0], cwd[1], "each attempt gets a new folder");
    for r in account.requests() {
        assert_eq!(r.native_thread_id, None, "an advisory turn never resumes");
    }
    assert!(
        account.sandbox_seen().iter().all(Option::is_none),
        "a driver that wraps no commands gets no sandbox"
    );
    assert!(own_folders(&f.state).is_empty());
}

/// The benchmark finding (0.1.70, `TAMMA_SANDBOX_WRITE_ROOTS` set): every approval-judge and
/// visual flow-planner turn was refused for want of a launcher. They reach the hub through the
/// turn registry (`HubChat` calls `run_owned`), which gives each one an execution context, so
/// what they lacked was a folder and a scratch folder (`cwd: None`, a default policy). Sent the
/// same way, both now start in a folder of their own and are confined: to the write roots where
/// the backend holds them (macOS); where it cannot (Linux) nothing is prepared, and Claude Code
/// refuses the turn, as it refuses every turn with write roots there (TAM-144).
fn through_the_turn_registry_judge_and_planner_turns_start_confined() {
    let f = folders();
    let Some(sb) = sandbox(&f) else { return };
    let holds_roots = expresses_write_roots(&f, &sb);
    for turn in [judge_turn as fn() -> TurnSpec, flow_planner_turn] {
        let plain = dispatch_via(&f, &sb, turn(), false, Via::Registry);
        let cwd = ran_in_its_own_folder(&f, &plain);
        let confined = plain
            .sandbox
            .expect("a turn sent through the registry gets a prepared sandbox");
        assert_eq!(
            (&confined.run_root, &confined.scratch),
            (&cwd, &cwd.join("tmp")),
            "its temp folder is inside"
        );

        let with_roots = dispatch_via(&f, &sb, turn(), true, Via::Registry);
        let cwd = ran_in_its_own_folder(&f, &with_roots);
        if holds_roots {
            let confined = with_roots
                .sandbox
                .expect("with write roots set, the turn starts confined to them");
            assert_eq!(confined.write_roots, Some(vec![f.out.clone()]));
            assert_eq!(
                (&confined.run_root, &confined.scratch),
                (&cwd, &cwd.join("tmp")),
                "its temp folder is inside"
            );
            starts_empty(&confined);
        } else {
            assert!(with_roots.sandbox.is_none());
        }
    }
}

/// The Orchestrator's chat for a project that is not in Git names only its private temp folder
/// (`orc.rs`): the turn runs there, confined to it, not in the account's profile folder.
fn a_turn_naming_only_a_temp_folder_is_confined_there() {
    let f = folders();
    let Some(sb) = sandbox(&f) else { return };
    let temp = f.state.join("workflows").join("temp").join("orc-1");
    std::fs::create_dir_all(&temp).unwrap();
    let mut turn = judge_turn();
    turn.approval_policy.scratch_dir = Some(temp.clone());
    let seen = dispatch(&f, &sb, turn, false);
    assert_eq!(seen.cwd, Some(temp.clone()));
    let confined = seen
        .sandbox
        .expect("a turn naming only a temp folder is confined");
    assert_eq!(confined.run_root, temp);
    assert_eq!(confined.scratch, temp);
    assert!(!confined.local_server, "an advisory turn runs no servers");
    assert!(own_folders(&f.state).is_empty(), "no other folder is made");
}

/// The real Claude Code driver, not a scripted one: for a folderless turn it starts Claude Code
/// in the turn's own folder with the sandbox launcher as its shell prefix, a fresh session that
/// is not kept, and none of the person's settings.
fn claude_code_gets_a_launcher_for_a_folderless_turn() {
    if cfg!(not(unix)) {
        return;
    }
    let f = folders();
    let Some(sb) = sandbox(&f) else { return };
    let bin = f.home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = f.home.join("launches");
    let binary = bin.join("claude");
    // One `printf` per start, so a background version read and the turn never interleave.
    std::fs::write(
        &binary,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"${prefix}\" \"$(pwd -P)\" \"$*\" >> '{log}'\nexit 1\n",
            prefix = tamma_providers::sandbox::CLAUDE_SHELL_PREFIX_ENV,
            log = log.display(),
        ),
    )
    .unwrap();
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
    hub.set_sandbox(Some(sb));
    let exec = TurnExecutionContext::new(Arc::new(NullSink));
    let v = hub.run_turn_streaming(judge_turn(), &exec);
    assert!(
        v.as_ref().map_or(true, |v| v["status"] != "completed"),
        "the stand-in never answers"
    );
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let turn = text
        .lines()
        .find(|l| {
            l.split('|')
                .nth(2)
                .is_some_and(|args| args.split(' ').any(|a| a == "-p"))
        })
        .expect("Claude Code was started for the turn");
    let parts: Vec<&str> = turn.splitn(3, '|').collect();
    let (prefix, cwd, args) = (parts[0], Path::new(parts[1]), parts[2]);
    assert!(
        Path::new(prefix).starts_with(&f.state),
        "the sandbox launcher is the shell prefix"
    );
    assert!(
        cwd.starts_with(f.state.join("turn-scratch")),
        "it runs in its own folder"
    );
    let args: Vec<&str> = args.split(' ').collect();
    assert!(
        args.contains(&"--no-session-persistence"),
        "no session is kept"
    );
    assert!(
        !args.iter().any(|a| a.starts_with("--resume")),
        "no session is resumed"
    );
    assert!(args.contains(&"--setting-sources="), "no setting sources");
    assert!(
        own_folders(&f.state).is_empty(),
        "removed after the attempt"
    );
}
