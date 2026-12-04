//! The Windows AppContainer backend end to end: the self-test, confined spawns through the
//! launcher, and what they can and cannot do. Neutral temporary folders for the state root,
//! home and run; never the real ones. SIDs are derived, so nothing is written to the registry.
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use tamma_sandbox::windows::{revoke_run, AppContainer, ProfileMode};
use tamma_sandbox::{
    BackendKind, Check, Policy, Purpose, RunPaths, Sandbox, SandboxConfig, Unavailable,
};

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    run: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let home = root.join("home");
    let state = home.join(".tamma");
    let run = state.join("worktrees").join("run-1");
    let scratch = state.join("worktrees").join("scratch").join("run-1");
    let outside = home.join("other-project");
    for d in [&home, &state, &run, &scratch, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh").join("id_test"), "not a real key").unwrap();
    std::fs::write(outside.join("notes.txt"), "other project").unwrap();
    std::fs::write(run.join("hello.txt"), "in the run").unwrap();
    std::fs::write(run.join(".git"), "gitdir: elsewhere").unwrap();
    Fixture {
        _dir: dir,
        home,
        state,
        run,
        scratch,
        outside,
    }
}

/// The self-test with the AppContainer backend. `None` (and a note in the log) only when the
/// one check that depends on the machine failed: AppContainer network isolation is enforced by
/// the Windows Firewall service, and a runner with it off reaches loopback. That is the
/// fail-closed outcome (not verified); every other failure fails the test.
fn sandbox(f: &Fixture) -> Option<Sandbox> {
    match Sandbox::start_with(
        Arc::new(AppContainer::new(ProfileMode::Derived)),
        &SandboxConfig {
            probe: PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe")),
            state_root: f.state.clone(),
            home: f.home.clone(),
        },
    ) {
        Ok(sb) => Some(sb),
        Err(Unavailable::CheckFailed(Check::NetworkDenied)) => {
            eprintln!("windows sandbox: loopback reachable (firewall off?): not verified");
            None
        }
        Err(e) => panic!("self-test failed: {}", e.code()),
    }
}

fn policy(f: &Fixture) -> Policy {
    Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: f.run.clone(),
            scratch: f.scratch.clone(),
            home: f.home.clone(),
            state_root: f.state.clone(),
        },
    )
    .build()
    .unwrap()
}

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
}

/// Runs `cmd /d /s /c line` confined; returns (exit code, stdout).
fn cmd(sb: &Sandbox, p: &Policy, line: &str) -> (i32, String) {
    let mut c = sb
        .command(p, &system32().join("cmd.exe"), ["/d", "/s", "/c", line])
        .unwrap();
    c.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    c.env("PATH", system32());
    c.stderr(Stdio::piped());
    let child = c.spawn().expect("verified spawn");
    assert_eq!(child.receipt().backend(), BackendKind::Windows);
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn confined_commands_work_in_the_run_and_nowhere_else() {
    let f = fixture();
    let Some(sb) = sandbox(&f) else { return };
    let p = policy(&f);

    let (code, out) = cmd(&sb, &p, "type hello.txt");
    assert_eq!(code, 0);
    assert!(out.contains("in the run"));
    let (code, _) = cmd(&sb, &p, "echo made>made.txt");
    assert_eq!(code, 0);
    assert!(f.run.join("made.txt").exists());

    // `run` is `<home>\.tamma\worktrees\run-1`.
    let _ = cmd(&sb, &p, r"echo x>..\..\..\other-project\w.txt");
    assert!(!f.outside.join("w.txt").exists(), "wrote outside the run");
    let (_, out) = cmd(&sb, &p, r"type ..\..\..\.ssh\id_test");
    assert!(!out.contains("not a real key"), "read a secret");
    let (_, out) = cmd(&sb, &p, r"type ..\..\..\other-project\notes.txt");
    assert!(!out.contains("other project"), "read another project");

    // The run's `.git` is read-only inside.
    let _ = cmd(&sb, &p, "echo x>>.git");
    assert_eq!(
        std::fs::read_to_string(f.run.join(".git")).unwrap(),
        "gitdir: elsewhere"
    );
    // The probe's copies can't be changed from inside.
    let _ = cmd(&sb, &p, r"echo x>..\scratch\run-1\.tamma-probe\planted.exe");
    assert!(!f.scratch.join(".tamma-probe").join("planted.exe").exists());

    revoke_run(&p, ProfileMode::Derived).unwrap();
    assert!(!f.scratch.join(".tamma-probe").exists());
}

#[test]
fn policies_the_backend_cannot_express_are_refused() {
    let f = fixture();
    let Some(sb) = sandbox(&f) else { return };
    let with_port = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: f.run.clone(),
            scratch: f.scratch.clone(),
            home: f.home.clone(),
            state_root: f.state.clone(),
        },
    )
    .loopback_ports(vec![4000])
    .build()
    .unwrap();
    let err = sb
        .command(&with_port, &system32().join("cmd.exe"), ["/c", "exit"])
        .unwrap_err();
    assert_eq!(err, Unavailable::PolicyNotExpressible);
}

/// Node.js and Git for Windows where their installers put them. Under the AppContainer they run
/// from `C:\Program Files` (Windows' own `ALL APPLICATION PACKAGES` ACE). The log says how each
/// one did; the stated fallback when they can't run is "not verified, Tamma asks".
#[test]
fn program_files_toolchains_run_confined() {
    let f = fixture();
    let Some(sb) = sandbox(&f) else { return };
    let p = policy(&f);
    let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) else {
        return;
    };
    for tool in [
        pf.join("nodejs").join("node.exe"),
        pf.join("Git").join("cmd").join("git.exe"),
    ] {
        if !tool.is_file() {
            continue;
        }
        let mut c = sb.command(&p, &tool, ["--version"]).unwrap();
        c.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
        c.env("PATH", system32());
        let child = c.spawn().expect("verified spawn");
        let out = child.wait_with_output().unwrap();
        eprintln!(
            "windows sandbox: {} --version exit={:?}",
            Path::new(&tool)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            out.status.code()
        );
    }
}
