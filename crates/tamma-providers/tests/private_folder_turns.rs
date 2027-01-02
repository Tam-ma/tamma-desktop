//! Turns that name no folder and only answer their prompt (the visual check's planner and fix
//! sizing) set `TurnSpec::private_folder`: the hub gives each attempt an empty folder of its own
//! with a temp folder in it, for the driver and the sandbox only, and removes it when the
//! attempt ends. The approval rules still see a turn with no folder, so every ask stays as it
//! was. Every other turn is unchanged.
//!
//! The test executable also serves as the sandbox's probe and exec entry points, and sets this
//! process's environment, so it holds its cases in one `main` (no libtest harness).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_core::sandbox_write_roots::ENV;
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::DriverFactory;
use tamma_providers::drivers::{InteractiveTurn, OfficialDriverFactory, ScriptedFactory};
use tamma_providers::hub::TurnSpec;
use tamma_providers::sandbox::CommandSandbox;
use tamma_providers::turns::{ActiveTurnRegistry, ApprovalChoice};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};
use tamma_sandbox::{probe, SandboxConfig};

const TESTS: [(&str, fn()); 9] = [
    (
        "claude_code_gets_the_folder_the_flags_and_the_launcher",
        claude_code_gets_the_folder_the_flags_and_the_launcher,
    ),
    (
        "every_ask_still_goes_to_the_person_at_every_dial",
        every_ask_still_goes_to_the_person_at_every_dial,
    ),
    (
        "the_folder_is_gone_after_success_failure_and_cancel",
        the_folder_is_gone_after_success_failure_and_cancel,
    ),
    (
        "a_planted_link_in_place_of_the_folder_stops_the_turn",
        a_planted_link_in_place_of_the_folder_stops_the_turn,
    ),
    (
        "with_write_roots_the_turn_is_confined_or_refused",
        with_write_roots_the_turn_is_confined_or_refused,
    ),
    (
        "no_session_is_resumed_or_kept_between_attempts",
        no_session_is_resumed_or_kept_between_attempts,
    ),
    (
        "the_folder_never_replaces_one_the_turn_names",
        the_folder_never_replaces_one_the_turn_names,
    ),
    ("other_turns_are_unchanged", other_turns_are_unchanged),
    (
        "a_caller_cannot_set_the_flag_over_the_wire",
        a_caller_cannot_set_the_flag_over_the_wire,
    ),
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
    // cargo-nextest asks for the tests with `--list`, then runs each by name.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--list") {
        if !args.iter().any(|a| a == "--ignored") {
            for (name, _) in TESTS {
                println!("{name}: test");
            }
        }
        return;
    }
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    for (name, test) in TESTS {
        if filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())) {
            test();
            println!("{name}: ok");
        }
    }
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// A home, Tamma's folder inside it, and a write root, made at run time.
struct Folders {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    out: PathBuf,
}

impl Folders {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = tamma_core::paths::canonicalize(dir.path()).unwrap();
        let (state, out) = (home.join("state"), home.join("out"));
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

    fn turn_folders(&self) -> PathBuf {
        self.state.join("turn-scratch")
    }

    fn left_over(&self) -> usize {
        std::fs::read_dir(self.turn_folders()).map_or(0, Iterator::count)
    }
}

fn hub(f: &Folders, factory: Arc<dyn DriverFactory>, instance: Value) -> Arc<ProviderHub> {
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: f.state.join("providers"),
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

fn account(home: Value, config: Value) -> Value {
    json!({
        "instance_id": "first", "driver": "claude", "account": "first", "account_home": home,
        "display_name": "Tool", "models": ["m"], "config": config,
        "credential": {"source": "inline", "value": "test-token"},
    })
}

/// A scripted account that wraps its commands, as Claude Code's stream-json transport does.
fn scripted(
    f: &Folders,
) -> (
    Arc<tamma_providers::drivers::ScriptedAccount>,
    Arc<ProviderHub>,
) {
    let factory = ScriptedFactory::new();
    let hub = hub(f, factory.clone(), account(json!("isolated"), json!({})));
    let scripted = factory.account("first");
    scripted.set_command_sandbox(true);
    (scripted, hub)
}

/// The visual check's planner turn, as `HubChat` sends it. Fix sizing differs only in its key.
fn planner(input: &str) -> TurnSpec {
    let mut turn = folderless(input);
    turn.private_folder = true;
    turn
}

/// The same turn without the flag.
fn folderless(input: &str) -> TurnSpec {
    spec(json!({
        "workflow_id": "wf-1:visual_verify:flow:1:1", "input": input, "project_id": "p",
        "run_id": "wf-1", "role": "orchestrator", "task_type": "chat", "phase": "chat",
        "task": "orchestrator chat",
    }))
}

fn registry() -> Arc<ActiveTurnRegistry> {
    Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})))
}

fn run(hub: &ProviderHub, turn: TurnSpec) -> Value {
    registry()
        .run_owned(hub, turn, None, None)
        .unwrap_or_else(|e| json!({"status": "refused", "message": e.message}))
}

/// The sandbox on this host, or `None` where turns are never confined (CI requires one with
/// `TAMMA_SANDBOX_REQUIRE_VERIFIED=1`; Windows confines no turn).
fn sandbox(f: &Folders) -> Option<Arc<CommandSandbox>> {
    let started = CommandSandbox::start(SandboxConfig {
        probe: std::env::current_exe().unwrap().canonicalize().unwrap(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    });
    match started {
        Ok(sb) if cfg!(unix) => Some(Arc::new(sb)),
        Ok(_) => None,
        Err(reason) => {
            assert!(
                std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_none_or(|v| v != "1"),
                "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but no sandbox backend: {reason}"
            );
            println!("private_folder_turns: no sandbox backend ({reason})");
            None
        }
    }
}

/// A stand-in Claude Code. It writes down how it was started, then does what its prompt says:
/// `ask`: runs a command through the launcher when it has one, asks for a shell command and a
/// read, and writes down the answers; `fail`: exits with an error; `wait`: says it is ready and
/// waits to be stopped. Then it answers.
#[cfg(unix)]
fn stand_in(f: &Folders) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = f.home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let binary = bin.join("claude");
    let script = r#"#!/bin/sh
case " $* " in *" -p "*) ;; *) echo "2.1.0 (Claude Code)"; exit 0;; esac
{
  printf 'prefix=%s\n' "$CLAUDE_CODE_SHELL_PREFIX"
  printf 'cwd=%s\n' "$(pwd -P)"
  printf 'tmp=%s\n' "$TMPDIR"
  printf 'entries=%s\n' "$(ls -A | tr '\n' ' ')"
  for a in "$@"; do printf 'arg=%s\n' "$a"; done
} > '@LOG@'
IFS= read -r version; IFS= read -r settings
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"tamma-version","response":{"version":"99.0.0"}}}'
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"tamma-settings","response":{"effective":{"permissions":{"ask":["*"]},"disableAllHooks":true,"sandbox":{"autoAllowBashIfSandboxed":false}},"sources":[]}}}'
IFS= read -r prompt
ask() {
  printf '{"type":"control_request","request_id":"%s","request":{"subtype":"can_use_tool","tool_name":"%s","input":%s,"tool_use_id":"tu-%s"}}\n' "$1" "$2" "$3" "$1"
  IFS= read -r answer
  printf '%s\n' "$answer" >> '@LOG@.answers'
}
case "$prompt" in
  *do:ask*)
    [ -n "$CLAUDE_CODE_SHELL_PREFIX" ] && "$CLAUDE_CODE_SHELL_PREFIX" 'echo sample' > '@LOG@.sandbox' 2>&1
    ask r1 Bash '{"command":"ls"}'
    ask r2 Read '{"file_path":"@NOTE@"}' ;;
  *do:fail*) exit 1 ;;
  *do:wait*) : > '@LOG@.ready'; IFS= read -r stop; exit 1 ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"s-1","uuid":"u-1","usage":{"input_tokens":1,"output_tokens":1}}\n'
"#
    .replace("@LOG@", &f.home.join("log").to_string_lossy())
    .replace("@NOTE@", &f.home.join("note.txt").to_string_lossy());
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(f.home.join("note.txt"), "a note").unwrap();
    binary
}

/// How the stand-in was started for its last turn.
#[cfg(unix)]
struct Started {
    prefix: String,
    cwd: PathBuf,
    tmp: String,
    entries: Vec<String>,
    args: Vec<String>,
}

#[cfg(unix)]
fn started(f: &Folders) -> Started {
    let text = std::fs::read_to_string(f.home.join("log")).expect("Claude Code was started");
    let all = |key: &str| -> Vec<String> {
        text.lines()
            .filter_map(|l| l.strip_prefix(key).map(str::to_owned))
            .collect()
    };
    let one = |key: &str| all(key).pop().unwrap();
    Started {
        prefix: one("prefix="),
        cwd: one("cwd=").into(),
        tmp: one("tmp="),
        entries: one("entries=")
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        args: all("arg="),
    }
}

/// Both kinds of account: a folder Tamma keeps for it, and a folder shared with the person.
#[cfg(unix)]
fn accounts(f: &Folders, config: &Value) -> [(&'static str, Value); 2] {
    let shared = f.home.join("shared-account");
    std::fs::create_dir_all(&shared).unwrap();
    [
        ("isolated", account(json!("isolated"), config.clone())),
        (
            "shared",
            account(json!({"custom": shared.to_string_lossy()}), config.clone()),
        ),
    ]
}

#[cfg(not(unix))]
fn claude_code_gets_the_folder_the_flags_and_the_launcher() {
    // The stand-in Claude Code is a shell script; `claude_tests` checks the flags on Windows.
}

#[cfg(unix)]
fn claude_code_gets_the_folder_the_flags_and_the_launcher() {
    for kind in 0..2 {
        let f = Folders::new();
        let binary = stand_in(&f);
        let (name, instance) = accounts(&f, &json!({"binary": binary.to_string_lossy()}))
            .into_iter()
            .nth(kind)
            .unwrap();
        let sb = sandbox(&f);
        let hub = hub(&f, Arc::new(OfficialDriverFactory), instance);
        hub.set_sandbox(sb.clone());
        let v = run(&hub, planner("do:answer"));
        assert_eq!(v["status"], "completed", "{name}: {v}");
        assert_eq!(v["output"], "done");
        let s = started(&f);
        assert_eq!(
            s.cwd.parent(),
            Some(f.turn_folders().as_path()),
            "{name}: it starts in a folder of its own"
        );
        assert_eq!(
            Path::new(&s.tmp),
            s.cwd.join("tmp"),
            "{name}: TMPDIR is inside it"
        );
        // Linux's sandbox check leaves an empty `.git` mount point (`tamma-sandbox`
        // `bwrap_args`).
        let extra: Vec<_> = s
            .entries
            .iter()
            .filter(|e| *e != "tmp" && !(cfg!(target_os = "linux") && *e == ".git"))
            .collect();
        assert!(extra.is_empty(), "{name}: it starts empty: {extra:?}");
        for flag in [
            "--setting-sources=",
            "--strict-mcp-config",
            "--permission-mode=default",
            "--no-session-persistence",
        ] {
            assert_eq!(
                s.args.iter().filter(|a| *a == flag).count(),
                1,
                "{name}: {flag} once"
            );
        }
        for never in ["--allowedTools", "--tools", "--resume"] {
            assert!(
                !s.args.iter().any(|a| a.starts_with(never)),
                "{name}: no {never}"
            );
        }
        if sb.is_some() {
            assert!(
                Path::new(&s.prefix).starts_with(&f.state),
                "{name}: its commands go through the launcher"
            );
        }
        assert!(!s.cwd.exists(), "{name}: the folder is removed");
        assert_eq!(f.left_over(), 0);
    }
}

#[cfg(not(unix))]
fn every_ask_still_goes_to_the_person_at_every_dial() {}

/// The stand-in asks for `ls` and for a read, at each dial, with and without a sandbox that
/// was seen to apply. Each one waits for the person, exactly as for the same turn without the
/// flag; nothing is allowed by the dial.
#[cfg(unix)]
fn every_ask_still_goes_to_the_person_at_every_dial() {
    let f = Folders::new();
    let binary = stand_in(&f);
    let sb = sandbox(&f);
    let hub = hub(
        &f,
        Arc::new(OfficialDriverFactory),
        account(
            json!("isolated"),
            json!({"binary": binary.to_string_lossy()}),
        ),
    );
    for confined in [false, true] {
        if confined && sb.is_none() {
            continue;
        }
        hub.set_sandbox(sb.clone().filter(|_| confined));
        for dial in [0, 75, 100] {
            let asked = |private: bool| -> Vec<Value> {
                let _ = std::fs::remove_file(f.home.join("log.answers"));
                let _ = std::fs::remove_file(f.home.join("log.sandbox"));
                let mut turn = planner("do:ask");
                turn.private_folder = private;
                turn.approval_policy.dial = dial;
                let (v, asked) = run_denying(&hub, turn);
                assert_eq!(v["status"], "completed", "{v}");
                let answers = std::fs::read_to_string(f.home.join("log.answers")).unwrap();
                assert_eq!(answers.lines().count(), 2);
                assert!(
                    answers
                        .lines()
                        .all(|a| a.contains("\"deny\"") && a.contains("not this one")),
                    "dial {dial}: the person's answer is the one it gets: {answers}"
                );
                if confined && private {
                    assert_eq!(
                        std::fs::read_to_string(f.home.join("log.sandbox")).unwrap(),
                        "sample\n",
                        "a command ran through the launcher before the asks"
                    );
                }
                asked
            };
            let with = asked(true);
            assert_eq!(with.len(), 2, "dial {dial}, confined {confined}: {with:?}");
            assert_eq!(
                with,
                asked(false),
                "dial {dial}: asks are as without the flag"
            );
        }
    }
    assert_eq!(f.left_over(), 0);
}

/// Runs `turn`, denying each ask as the person, and says what was asked and why.
#[cfg(unix)]
fn run_denying(hub: &ProviderHub, turn: TurnSpec) -> (Value, Vec<Value>) {
    let turns = registry();
    let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (ring, rung) = std::sync::mpsc::channel::<()>();
    let ring = Mutex::new(ring);
    turns.set_approvals_listener(Arc::new(move |_| {
        let _ = ring.lock().unwrap().send(());
    }));
    let person = std::thread::spawn({
        let (turns, asked) = (Arc::downgrade(&turns), asked.clone());
        move || {
            // Ends when the registry, which holds the sender, is dropped.
            while rung.recv().is_ok() {
                let Some(turns) = turns.upgrade() else { return };
                let id = turns.list()["turns"][0]["turn_id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                let events = turns.events(&id, 0, 1, Duration::ZERO).unwrap();
                for p in events["pending_approvals"].as_array().unwrap() {
                    asked.lock().unwrap().push(json!({
                        "tool": p["request"]["tool_name"], "hint": p["hint"],
                        "reason": p["reason_code"],
                    }));
                    let request = p["request"]["request_id"].as_str().unwrap();
                    turns
                        .respond(
                            &id,
                            request,
                            ApprovalChoice::Deny,
                            Some("not this one"),
                            "desktop",
                        )
                        .unwrap();
                }
            }
        }
    });
    let v = turns.run_owned(hub, turn, None, None).unwrap();
    drop(turns);
    person.join().unwrap();
    let asked = asked.lock().unwrap().clone();
    (v, asked)
}

fn the_folder_is_gone_after_success_failure_and_cancel() {
    // Every driver, whatever its transport.
    let f = Folders::new();
    let (account, hub) = scripted(&f);
    let folder = f.turn_folders();
    let present: Arc<Mutex<Vec<usize>>> = Arc::default();
    for ok in [true, false] {
        let (folder, present) = (folder.clone(), present.clone());
        account.during_next_turn(move || {
            present
                .lock()
                .unwrap()
                .push(std::fs::read_dir(folder).unwrap().count());
        });
        if !ok {
            account.fail_next_turn(tamma_providers::driver::ProviderError::unsupported("no"));
        }
        let v = run(&hub, planner("go"));
        assert_eq!(v["status"] == "completed", ok, "{v}");
        assert_eq!(f.left_over(), 0, "ok {ok}: removed");
    }
    assert_eq!(*present.lock().unwrap(), [1, 1], "one while it runs");

    // Stopped mid-turn: the driver waits for a message that never comes.
    account.next_interactive_turn(InteractiveTurn {
        text_before: "working".into(),
        wait_for_steer: true,
        ..Default::default()
    });
    let turns = registry();
    let started = account.sandbox_seen().len();
    let stopper = std::thread::spawn({
        let (turns, account) = (turns.clone(), account.clone());
        move || cancel_once(&turns, || account.sandbox_seen().len() > started)
    });
    let v = turns.run_owned(&hub, planner("go"), None, None).unwrap();
    stopper.join().unwrap();
    assert_eq!(v["error"]["kind"], "cancelled", "{v}");
    assert_eq!(f.left_over(), 0, "cancelled: removed");
    let cwd = account.cwd_seen();
    assert!(cwd.iter().all(|c| c
        .as_deref()
        .is_some_and(|c| c.starts_with(&folder) && !c.exists())));

    #[cfg(unix)]
    claude_code_leaves_no_folder();
}

/// Stops the registry's one turn once `running` says its driver runs.
fn cancel_once(turns: &ActiveTurnRegistry, running: impl Fn() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(120);
    while !running() {
        assert!(std::time::Instant::now() < until, "the turn never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    let id = turns.list()["turns"][0]["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();
    turns.cancel(&id).unwrap();
}

/// The same with Claude Code's own driver: an error exit, and a stop while it runs.
#[cfg(unix)]
fn claude_code_leaves_no_folder() {
    let f = Folders::new();
    let binary = stand_in(&f);
    let hub = hub(
        &f,
        Arc::new(OfficialDriverFactory),
        account(
            json!("isolated"),
            json!({"binary": binary.to_string_lossy()}),
        ),
    );
    hub.set_sandbox(sandbox(&f));
    let v = run(&hub, planner("do:fail"));
    assert_ne!(v["status"], "completed", "{v}");
    assert!(started(&f).cwd.starts_with(f.turn_folders()));
    assert_eq!(f.left_over(), 0, "failed: removed");

    let turns = registry();
    let stopper = std::thread::spawn({
        let (turns, ready) = (turns.clone(), f.home.join("log.ready"));
        move || cancel_once(&turns, || ready.exists())
    });
    let v = turns
        .run_owned(&hub, planner("do:wait"), None, None)
        .unwrap();
    stopper.join().unwrap();
    assert_eq!(v["error"]["kind"], "cancelled", "{v}");
    assert_eq!(f.left_over(), 0, "cancelled: removed");
}

#[cfg(not(unix))]
fn a_planted_link_in_place_of_the_folder_stops_the_turn() {}

/// `turn-scratch` is a link out of Tamma's folder: nothing is made behind it, and no driver
/// runs.
#[cfg(unix)]
fn a_planted_link_in_place_of_the_folder_stops_the_turn() {
    let f = Folders::new();
    let elsewhere = f.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, f.turn_folders()).unwrap();
    let (account, hub) = scripted(&f);
    let v = run(&hub, planner("go"));
    assert_eq!(v["status"], "refused");
    assert!(
        v["message"].as_str().unwrap().contains("did not start"),
        "{v}"
    );
    assert_eq!(account.counters().turns, 0, "no driver ran");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    // A turn without the flag does not need the folder.
    assert_eq!(run(&hub, folderless("go"))["status"], "completed");
}

/// With `TAMMA_SANDBOX_WRITE_ROOTS` set, the turn runs confined to them where the backend can
/// hold them (macOS Seatbelt and Linux bwrap). Where it cannot (Windows, or a host with no
/// sandbox), nothing is prepared and Claude Code refuses the turn, as it refuses every turn it
/// cannot confine.
fn with_write_roots_the_turn_is_confined_or_refused() {
    let f = Folders::new();
    let sb = sandbox(&f);
    let (account, scripted_hub) = scripted(&f);
    scripted_hub.set_sandbox(sb.clone());
    std::env::set_var(ENV, std::env::join_paths([f.out.as_path()]).unwrap());
    let v = run(&scripted_hub, planner("go"));
    let seen = account.sandbox_seen().pop().unwrap();
    let cwd = account.cwd_seen().pop().unwrap().unwrap();
    assert_eq!(v["status"], "completed", "{v}");
    if sb.as_ref().is_some_and(|s| {
        matches!(
            s.kind(),
            tamma_sandbox::BackendKind::Seatbelt | tamma_sandbox::BackendKind::LinuxBwrap
        )
    }) {
        let seen = seen.expect("confined to the write roots");
        assert_eq!(seen.write_roots, Some(vec![f.out.clone()]));
        assert_eq!(seen.run_root, cwd);
        assert_eq!(seen.scratch, cwd.join("tmp"));
        assert!(!seen.local_server, "it runs no servers");
        assert_eq!(seen.cwd_entries, Some(vec![("tmp".to_owned(), true)]));
    } else {
        assert!(seen.is_none(), "no policy without the roots");
    }
    #[cfg(unix)]
    {
        let binary = stand_in(&f);
        let real = Folders::new();
        let hub = hub(
            &real,
            Arc::new(OfficialDriverFactory),
            self::account(
                json!("isolated"),
                json!({"binary": binary.to_string_lossy()}),
            ),
        );
        let v = run(&hub, planner("do:answer"));
        assert_ne!(v["status"], "completed", "no sandbox: refused");
        assert!(v.to_string().contains(ENV), "{v}");
        assert!(!f.home.join("log").exists(), "Claude Code was not started");
        assert_eq!(real.left_over(), 0);
    }
    std::env::remove_var(ENV);
}

/// Fix sizing reuses its key across rounds: each attempt's folder is new, so no session of an
/// earlier one is handed over, returned or kept.
fn no_session_is_resumed_or_kept_between_attempts() {
    let f = Folders::new();
    let (account, hub) = scripted(&f);
    for _ in 0..2 {
        account.next_turn_from(|_| spec(json!({"output": "done", "native_thread_id": "s-1"})));
        let mut turn = planner("go");
        turn.workflow_id = "wf-1:fix-size".into();
        let v = run(&hub, turn);
        assert_eq!(v["status"], "completed", "{v}");
        assert!(v["native_thread_id"].is_null(), "{v}");
    }
    for r in account.requests() {
        assert!(r.private_folder);
        assert_eq!(r.native_thread_id, None);
        assert!(!r.fork_session);
    }
    let cwd = account.cwd_seen();
    assert_ne!(cwd[0], cwd[1], "each attempt gets a new folder");
}

fn the_folder_never_replaces_one_the_turn_names() {
    let f = Folders::new();
    let (account, hub) = scripted(&f);
    let project = f.home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut turn = planner("go");
    turn.cwd = Some(project.clone());
    assert_eq!(run(&hub, turn)["status"], "completed");
    assert_eq!(account.cwd_seen(), [Some(project)]);
    assert!(!account.requests()[0].private_folder);
    assert!(!f.turn_folders().exists());
}

/// Without the flag (the judge, a chat with no folder): no folder is made, the driver is told
/// of none, no sandbox is prepared and a session is resumed, as before.
fn other_turns_are_unchanged() {
    let f = Folders::new();
    let sb = sandbox(&f);
    let (account, hub) = scripted(&f);
    hub.set_sandbox(sb);
    let mut judge = folderless("go");
    judge.workflow_id = tamma_providers::orchestrator_judge::judge_key();
    judge.allowed_tools = Some(Vec::new());
    for turn in [folderless("go"), folderless("again"), judge] {
        account.next_turn_from(|_| spec(json!({"output": "done", "native_thread_id": "s-1"})));
        assert_eq!(run(&hub, turn)["status"], "completed");
    }
    assert_eq!(account.cwd_seen(), [None, None, None]);
    assert!(account.sandbox_seen().iter().all(Option::is_none));
    let requests = account.requests();
    assert!(requests.iter().all(|r| !r.private_folder));
    assert_eq!(requests[1].native_thread_id.as_deref(), Some("s-1"));
    assert!(!f.turn_folders().exists());

    // Claude Code itself: none of the flags, in the account's own folder.
    #[cfg(unix)]
    {
        let f = Folders::new();
        let binary = stand_in(&f);
        let hub = self::hub(
            &f,
            Arc::new(OfficialDriverFactory),
            self::account(
                json!("isolated"),
                json!({"binary": binary.to_string_lossy()}),
            ),
        );
        hub.set_sandbox(sandbox(&f));
        assert_eq!(run(&hub, folderless("do:answer"))["status"], "completed");
        let s = started(&f);
        assert!(s.cwd.starts_with(f.state.join("providers")));
        assert_eq!(s.prefix, "");
        for flag in [
            "--setting-sources",
            "--strict-mcp-config",
            "--no-session-persistence",
        ] {
            assert!(!s.args.iter().any(|a| a.starts_with(flag)), "no {flag}");
        }
    }
}

fn a_caller_cannot_set_the_flag_over_the_wire() {
    let sent: Result<TurnSpec, _> = serde_json::from_value(json!({
        "workflow_id": "w", "input": "go", "private_folder": true,
    }));
    assert!(sent.is_err(), "an unknown field is refused");
}
