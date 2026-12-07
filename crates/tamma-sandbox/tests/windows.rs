//! The Windows AppContainer backend end to end: the self-test, confined spawns through the
//! launcher, and what they can and cannot do. Neutral temporary folders for the state root,
//! home and run; never the real ones.
//!
//! Windows starts no process in an AppContainer whose profile was never registered, and
//! registering one (`ProfileMode::Registered`, the product's mode) writes to the current user's
//! registry hive. So these tests run only with `TAMMA_SANDBOX_TEST_PROFILES=1`, which CI sets on
//! its throwaway runners; elsewhere they skip. Every profile they make is deleted: the
//! self-test's by the backend, each run's by `revoke_run` (a guard calls it on a panic too).
#![allow(clippy::disallowed_types)]
#![cfg(windows)]
#![allow(clippy::unwrap_used)]

use std::io::{Read, Seek, SeekFrom};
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
/// fail-closed outcome (not verified); every other failure fails the test. With
/// `TAMMA_SANDBOX_REQUIRE_VERIFIED=1` (set in CI) that is a failure too, so a runner with the
/// firewall off can't pass by skipping.
fn sandbox(f: &Fixture) -> Option<Sandbox> {
    if std::env::var("TAMMA_SANDBOX_TEST_PROFILES").as_deref() != Ok("1") {
        assert_ne!(
            std::env::var("TAMMA_SANDBOX_REQUIRE_VERIFIED").as_deref(),
            Ok("1"),
            "verified sandbox tests require TAMMA_SANDBOX_TEST_PROFILES=1"
        );
        eprintln!("windows sandbox: TAMMA_SANDBOX_TEST_PROFILES unset, skipped");
        return None;
    }
    match Sandbox::start_with(
        Arc::new(AppContainer::new(ProfileMode::Registered)),
        &SandboxConfig {
            probe: PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe")),
            state_root: f.state.clone(),
            home: f.home.clone(),
        },
    ) {
        Ok(sb) => Some(sb),
        Err(Unavailable::CheckFailed(Check::NetworkDenied)) => {
            if std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_some_and(|v| v == "1") {
                panic!("self-test: loopback reachable from the AppContainer");
            }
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

/// Calls `revoke_run` when dropped, so a failing test leaves no profile or grant behind.
struct Revoke<'a>(&'a Policy);

impl Drop for Revoke<'_> {
    fn drop(&mut self) {
        let _ = revoke_run(self.0, ProfileMode::Registered);
    }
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
    // A failed spawn may exit before handing back the child. Keep its launcher diagnostic.
    let mut diagnostic = tempfile::tempfile().unwrap();
    c.stderr(Stdio::from(diagnostic.try_clone().unwrap()));
    let child = c.spawn().unwrap_or_else(|err| {
        diagnostic.seek(SeekFrom::Start(0)).unwrap();
        let mut stderr = Vec::new();
        diagnostic.take(4096).read_to_end(&mut stderr).unwrap();
        panic!(
            "verified spawn for {line:?}: {err:?}; stderr: {}",
            String::from_utf8_lossy(&stderr)
        );
    });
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
    let _revoke = Revoke(&p);

    let (code, out) = cmd(&sb, &p, "type hello.txt");
    assert_eq!(code, 0);
    assert!(out.contains("in the run"));

    let mut env = sb
        .command(&p, &system32().join("cmd.exe"), ["/d", "/c", "set"])
        .unwrap();
    env.env("LOCALAPPDATA", &f.outside);
    env.env("TAMMA_SANDBOX_ENV_TEST", "some value=ok");
    let output = env
        .spawn()
        .expect("verified environment check")
        .wait_with_output()
        .unwrap();
    assert!(output.status.success());
    let variables = String::from_utf8_lossy(&output.stdout);
    assert!(variables
        .lines()
        .any(|line| line == "TAMMA_SANDBOX_ENV_TEST=some value=ok"));
    assert!(!variables.contains("TAMMA_SANDBOX_CHILD_"));
    for name in ["LOCALAPPDATA", "TEMP", "TMP"] {
        let expected = format!("{name}={}", p.scratch().display());
        assert!(
            variables
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&expected)),
            "missing {name} redirect"
        );
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let host_profile = format!("USERPROFILE={profile}");
        assert!(!variables
            .lines()
            .any(|line| line.eq_ignore_ascii_case(&host_profile)));
    }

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

    revoke_run(&p, ProfileMode::Registered).unwrap();
    assert!(!f.scratch.join(".tamma-probe").exists());
}

#[test]
fn a_git_folder_stays_read_only_and_concurrent_spawns_share_one_setup() {
    let f = fixture();
    std::fs::remove_file(f.run.join(".git")).unwrap();
    std::fs::create_dir_all(f.run.join(".git").join("refs")).unwrap();
    std::fs::write(f.run.join(".git").join("HEAD"), "ref: refs/heads/main").unwrap();
    let Some(sb) = sandbox(&f) else { return };
    let p = policy(&f);
    let _revoke = Revoke(&p);

    let (code, out) = cmd(&sb, &p, r"type .git\HEAD");
    assert_eq!(code, 0);
    assert!(out.contains("refs/heads/main"));
    let _ = cmd(&sb, &p, r"echo x>.git\HEAD");
    let _ = cmd(&sb, &p, r"echo x>.git\refs\planted");
    assert_eq!(
        std::fs::read_to_string(f.run.join(".git").join("HEAD")).unwrap(),
        "ref: refs/heads/main"
    );
    assert!(!f.run.join(".git").join("refs").join("planted").exists());

    // Spawns of one run at once: each sets up under the run's mutex, none tears down another's
    // profile, grants or probe copy, and every one is verified.
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..6)
            .map(|i| {
                let (sb, p) = (&sb, &p);
                s.spawn(move || cmd(sb, p, &format!("echo {i}>par-{i}.txt")).0)
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), 0);
        }
    });
    for i in 0..6 {
        assert!(f.run.join(format!("par-{i}.txt")).exists());
    }
    // One copy of the probe per build, not one per spawn.
    let copies = std::fs::read_dir(f.scratch.join(".tamma-probe"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".exe")
        })
        .count();
    assert_eq!(copies, 1);
    revoke_run(&p, ProfileMode::Registered).unwrap();
}

#[test]
fn policies_the_backend_cannot_express_are_refused() {
    let f = fixture();
    let Some(sb) = sandbox(&f) else { return };
    let paths = || RunPaths {
        run_root: f.run.clone(),
        scratch: f.scratch.clone(),
        home: f.home.clone(),
        state_root: f.state.clone(),
    };
    let refused = [
        Policy::builder(Purpose::AgentCommand, paths())
            .loopback_ports(vec![4000])
            .build()
            .unwrap(),
        Policy::builder(Purpose::AgentCommand, paths())
            .proxy(4001, vec!["registry.npmjs.org".to_owned()])
            .build()
            .unwrap(),
        Policy::builder(Purpose::AgentCommand, paths())
            .write_file(f.outside.join("notes.txt"))
            .build()
            .unwrap(),
    ];
    for policy in &refused {
        let err = sb
            .command(policy, &system32().join("cmd.exe"), ["/c", "exit"])
            .unwrap_err();
        assert_eq!(err, Unavailable::PolicyNotExpressible);
    }
}

/// Node.js and Git for Windows where their installers put them. Under the AppContainer they run
/// from `C:\Program Files` (Windows' own `ALL APPLICATION PACKAGES` ACE). The log says how each
/// one did; the stated fallback when they can't run is "not verified, Tamma asks".
#[test]
fn program_files_toolchains_run_confined() {
    let f = fixture();
    let Some(sb) = sandbox(&f) else { return };
    let p = policy(&f);
    let _revoke = Revoke(&p);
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

#[test]
fn scratch_working_directory_and_caller_environment_reach_the_windows_command() {
    let f = fixture();
    let Some(sb) = sandbox(&f) else { return };
    let p = policy(&f);
    let _revoke = Revoke(&p);
    let mut cmd = sb
        .command(
            &p,
            &system32().join("cmd.exe"),
            ["/d", "/c", "echo %AUDIT_VALUE%>result"],
        )
        .unwrap();
    cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
        .env("AUDIT_VALUE", "from caller")
        .current_dir(&f.scratch);
    assert!(cmd
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        std::fs::read_to_string(f.scratch.join("result"))
            .unwrap()
            .trim(),
        "from caller"
    );
}
