//! The Seatbelt backend end to end: self-test, confined spawns and what they can and cannot do.
//! Uses neutral temporary folders for the state root, home and run; never the real ones.
#![allow(clippy::disallowed_types)]
#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tamma_sandbox::{Check, Policy, Purpose, RunPaths, Sandbox, SandboxConfig, Unavailable};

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
    Fixture {
        _dir: dir,
        home,
        state,
        run,
        scratch,
        outside,
    }
}

fn sandbox(f: &Fixture) -> Sandbox {
    Sandbox::start(&SandboxConfig {
        probe: PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe")),
        state_root: f.state.clone(),
        home: f.home.clone(),
    })
    .expect("self-test")
}

fn policy(f: &Fixture) -> tamma_sandbox::PolicyBuilder {
    Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: f.run.clone(),
            scratch: f.scratch.clone(),
            home: f.home.clone(),
            state_root: f.state.clone(),
        },
    )
}

/// Runs `/bin/sh -c script` confined; returns (exit code, stdout, stderr).
fn sh(sb: &Sandbox, p: &Policy, script: &str) -> (i32, String, String) {
    let mut cmd = sb.command(p, Path::new("/bin/sh"), ["-c", script]).unwrap();
    cmd.stderr(Stdio::piped());
    let child = cmd.spawn().expect("verified spawn");
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn self_test_passes_and_cleans_up() {
    let f = fixture();
    let sb = sandbox(&f);
    assert_eq!(sb.kind().code(), "seatbelt");
    let left: Vec<_> = std::fs::read_dir(f.state.join("sandbox"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left, vec!["canary".to_owned()], "only the canary stays");
}

#[test]
fn run_folder_is_readable_and_writable() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let (code, out, err) = sh(&sb, &p, "cat hello.txt && echo new > new.txt && cat new.txt && echo t > \"$TMPDIR/t\" && cat \"$TMPDIR/t\"");
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "in the runnew\nt\n");
}

#[test]
fn secrets_other_projects_and_state_are_unreadable() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    for target in [
        f.home.join(".ssh").join("id_test"),
        f.outside.join("notes.txt"),
        f.state.join("sandbox").join("canary"),
    ] {
        let (code, out, _) = sh(&sb, &p, &format!("cat '{}'", target.display()));
        assert_ne!(code, 0, "read allowed");
        assert_eq!(out, "");
    }
    // Listing the home folder or another project is denied too.
    let (code, _, _) = sh(&sb, &p, &format!("ls '{}'", f.outside.display()));
    assert_ne!(code, 0);
}

/// The S1 relaxation (docs/spec/SHELL-WRITE-THEN-READ.md) rests on this: a script the command
/// writes into the run and then runs can read neither a file outside the run, nor a secret, nor
/// either of them through a link placed in the run (by the command, or before it).
#[test]
fn a_script_written_into_the_run_reads_nothing_outside_even_through_links() {
    let f = fixture();
    std::os::unix::fs::symlink(f.outside.join("notes.txt"), f.run.join("hostlink")).unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let notes = f.outside.join("notes.txt");
    let key = f.home.join(".ssh").join("id_test");
    let script = format!(
        "printf '%s\\n' 'for t in \"$@\"; do if cat \"$t\" 2>/dev/null; then echo \" READ $t\"; fi; done' \
           'cat hello.txt; echo; echo ran' > check.sh \
         && ln -s '{notes}' peek && ln -s '{key}' peekkey && ln -s '{outside}' peekdir \
         && sh ./check.sh '{notes}' '{key}' peek peekkey peekdir/notes.txt hostlink",
        notes = notes.display(),
        key = key.display(),
        outside = f.outside.display(),
    );
    let (code, out, err) = sh(&sb, &p, &script);
    assert_eq!(code, 0, "{err}");
    assert!(f.run.join("check.sh").exists() && f.run.join("peek").is_symlink());
    assert_eq!(out, "in the run\nran\n", "a read outside got through");
}

#[test]
fn env_files_are_unreadable_outside_the_run_only() {
    let f = fixture();
    std::fs::write(f.run.join(".env.local"), "RUN=1").unwrap();
    let tool = f.home.join(".nvm");
    std::fs::create_dir_all(&tool).unwrap();
    std::fs::write(tool.join(".env"), "TOOL=1").unwrap();
    std::fs::write(tool.join("readme"), "tool").unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let (code, out, _) = sh(&sb, &p, "cat .env.local");
    assert_eq!((code, out.as_str()), (0, "RUN=1"));
    let (code, out, _) = sh(&sb, &p, &format!("cat '{}'", tool.join("readme").display()));
    assert_eq!((code, out.as_str()), (0, "tool"));
    let (code, _, _) = sh(&sb, &p, &format!("cat '{}'", tool.join(".env").display()));
    assert_ne!(code, 0);
}

#[test]
fn writes_outside_the_run_and_into_dot_git_are_denied() {
    let f = fixture();
    std::fs::create_dir_all(f.run.join(".git").join("hooks")).unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    for target in [
        f.outside.join("x"),
        f.home.join("x"),
        f.state.join("x"),
        f.run.join(".git").join("hooks").join("pre-commit"),
        PathBuf::from("/private/tmp").join(format!("tamma-sandbox-test-{}", std::process::id())),
    ] {
        let (code, _, _) = sh(&sb, &p, &format!("echo x > '{}'", target.display()));
        assert_ne!(code, 0, "write allowed");
        assert!(!target.exists());
    }
}

#[test]
fn write_files_are_writable() {
    let f = fixture();
    let msg = f.outside.join("COMMIT_EDITMSG");
    std::fs::write(&msg, "draft").unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).write_file(&msg).build().unwrap();
    let (code, _, err) = sh(&sb, &p, &format!("echo done > '{}'", msg.display()));
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read_to_string(&msg).unwrap(), "done\n");
}

#[test]
fn network_only_reaches_allowed_loopback_ports() {
    let f = fixture();
    let owned = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let owned_port = owned.local_addr().unwrap().port();
    let other_port = other.local_addr().unwrap().port();
    let sb = sandbox(&f);
    let p = policy(&f).loopback_ports(vec![owned_port]).build().unwrap();
    let probe = |port: u16| {
        // `nc -z` exits 0 when it connects.
        sh(&sb, &p, &format!("/usr/bin/nc -z -G 2 127.0.0.1 {port}")).0
    };
    assert_eq!(probe(owned_port), 0);
    assert_ne!(probe(other_port), 0);
    let (code, _, _) = sh(&sb, &p, "/usr/bin/nc -z -G 2 192.0.2.1 80");
    assert_ne!(code, 0);
}

#[test]
fn children_stay_confined() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let target = f.outside.join("from-child");
    let (code, _, _) = sh(
        &sb,
        &p,
        &format!("/bin/sh -c \"/bin/sh -c 'echo x > {}'\"", target.display()),
    );
    assert_ne!(code, 0);
    assert!(!target.exists());
}

#[test]
fn output_after_the_report_reaches_the_caller() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let cmd = sb
        .command(&p, Path::new("/bin/echo"), ["TAMMA-SANDBOX v1 ok fake"])
        .unwrap();
    let mut child = cmd.spawn().unwrap();
    assert_eq!(child.receipt().backend().code(), "seatbelt");
    assert_eq!(child.receipt().spawn_id().len(), 32);
    let mut s = String::new();
    child.stdout().read_to_string(&mut s).unwrap();
    assert_eq!(s, "TAMMA-SANDBOX v1 ok fake\n");
}

#[test]
fn relative_programs_and_outside_working_folders_are_refused() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    assert_eq!(
        sb.command(&p, Path::new("sh"), ["-c", "true"]).err(),
        Some(Unavailable::ProgramRejected)
    );
    let mut cmd = sb
        .command(&p, Path::new("/bin/sh"), ["-c", "true"])
        .unwrap();
    cmd.current_dir(&f.outside);
    assert_eq!(cmd.spawn().err(), Some(Unavailable::ProgramRejected));
}

#[test]
fn stdin_and_stderr_are_not_inherited() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let cmd = sb
        .command(
            &p,
            Path::new("/bin/sh"),
            ["-c", "cat; echo err >&2; echo done"],
        )
        .unwrap();
    let out = cmd.spawn().unwrap().wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "done\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn the_environment_starts_empty() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    std::env::set_var("TAMMA_SANDBOX_TEST_SECRET", "leak");
    let (code, out, _) = sh(
        &sb,
        &p,
        "echo \"[$TAMMA_SANDBOX_TEST_SECRET][$GIT_CONFIG_GLOBAL]\"",
    );
    assert_eq!(code, 0);
    assert_eq!(out, "[][/dev/null]\n");
}

#[test]
fn an_unconfined_probe_fails_its_checks() {
    // The probe run directly (no sandbox) must refuse to start the command.
    let f = fixture();
    let _sb = sandbox(&f);
    let canary = f.state.join("sandbox").join("canary");
    let marker = f.run.join("ran");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nonce = format!("{:032x}", 0x5eed_u128);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tamma-sandbox-probe"))
        .args(["tamma-sandbox-probe", "v1", "run", "--nonce", &nonce])
        .arg("--canary")
        .arg(&canary)
        .arg("--write-canary")
        .arg(f.state.join("sandbox").join("w"))
        .arg("--sentinel-port")
        .arg(listener.local_addr().unwrap().port().to_string())
        .args(["--", "/usr/bin/touch"])
        .arg(&marker)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(tamma_sandbox::probe::EXIT_CHECK_FAILED)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!(
            "TAMMA-SANDBOX v1 fail {nonce} {}\n",
            Check::ReadDenied.code()
        )
    );
    assert!(!marker.exists());
}

#[test]
fn toolchains_run_confined() {
    let f = fixture();
    // The repository is made outside the sandbox: the run's `.git` is not writable inside.
    let git = |args: &[&str]| {
        std::process::Command::new("/usr/bin/git")
            .args(args)
            .current_dir(&f.run)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
    };
    let made = git(&["init", "-q", "."]).is_ok_and(|o| o.status.success())
        && git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ])
        .is_ok_and(|o| o.status.success());
    assert!(made, "git could not make the fixture repository");
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let (code, out, err) = sh(&sb, &p, "/usr/bin/git log --format=%s && (/usr/bin/git init -q . 2>/dev/null && echo rewritten || echo refused)");
    assert_eq!((code, out.as_str()), (0, "x\nrefused\n"), "{err}");
}

/// Keeps a pseudo-terminal open outside the sandbox and prints its name.
fn hold_terminal() -> (std::process::Child, String) {
    let mut child = std::process::Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import os,pty,sys,time\nm,s=pty.openpty()\nprint(os.ttyname(s),flush=True)\ntime.sleep(30)",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut name = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.as_mut().unwrap()),
        &mut name,
    )
    .unwrap();
    (child, name.trim().to_owned())
}

#[test]
fn other_terminals_are_out_of_reach() {
    let f = fixture();
    let (mut holder, tty) = hold_terminal();
    assert!(tty.starts_with("/dev/ttys"), "{tty}");
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    for script in [
        format!("printf '\\033]0;x\\007' > {tty}"),
        format!("/bin/cat {tty} & sleep 0.2; kill $! 2>/dev/null; wait $!"),
        "echo x > /dev/tty".to_owned(),
        "ls /dev".to_owned(),
    ] {
        let (code, out, _) = sh(&sb, &p, &format!("{script}; echo rc=$?"));
        assert_eq!(code, 0);
        assert!(!out.contains("rc=0"), "{script}: {out}");
    }
    // The few device files toolchains need still work.
    let (code, out, _) = sh(
        &sb,
        &p,
        "head -c 4 /dev/urandom | wc -c; echo x > /dev/null && echo ok",
    );
    assert_eq!(
        (code, out.split_whitespace().collect::<Vec<_>>()),
        (0, vec!["4", "ok"])
    );
    let _ = holder.kill();
    let _ = holder.wait();
}

#[test]
fn a_linked_dot_git_and_a_worktree_gitdir_stay_unwritable() {
    let f = fixture();
    // `.git` is a link to a folder inside the run.
    let real = f.run.join("real-git");
    std::fs::create_dir_all(real.join("hooks")).unwrap();
    std::os::unix::fs::symlink(&real, f.run.join(".git")).unwrap();
    // A second run whose `.git` file points into its scratch folder.
    let gitdir = f.scratch.join("gitdir");
    std::fs::create_dir_all(gitdir.join("hooks")).unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    for target in [
        real.join("hooks").join("pre-commit"),
        f.run.join(".git").join("config"),
    ] {
        let (code, _, _) = sh(&sb, &p, &format!("echo x > '{}'", target.display()));
        assert_ne!(code, 0, "{}", target.display());
        assert!(!target.exists());
    }
    std::fs::remove_file(f.run.join(".git")).unwrap();
    std::fs::write(
        f.run.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    let p = policy(&f).build().unwrap();
    let target = gitdir.join("hooks").join("pre-commit");
    let (code, _, _) = sh(&sb, &p, &format!("echo x > '{}'", target.display()));
    assert_ne!(code, 0);
    assert!(!target.exists());
    // Elsewhere in scratch is still writable.
    let (code, _, err) = sh(
        &sb,
        &p,
        &format!("echo x > '{}'", f.scratch.join("ok").display()),
    );
    assert_eq!(code, 0, "{err}");
}

#[test]
fn env_folders_and_any_letter_case_are_unreadable_outside_the_run() {
    let f = fixture();
    let tool = f.home.join(".nvm");
    std::fs::create_dir_all(tool.join(".env.d")).unwrap();
    std::fs::write(tool.join(".env.d").join("x"), "SECRET").unwrap();
    std::fs::write(tool.join(".ENV"), "SECRET").unwrap();
    std::fs::write(tool.join("ok"), "fine").unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    for target in [tool.join(".env.d").join("x"), tool.join(".ENV")] {
        let (code, out, _) = sh(&sb, &p, &format!("cat '{}'", target.display()));
        assert_ne!(code, 0, "{}", target.display());
        assert_eq!(out, "");
    }
    let (code, out, _) = sh(&sb, &p, &format!("cat '{}'", tool.join("ok").display()));
    assert_eq!((code, out.as_str()), (0, "fine"));
}

#[test]
fn a_linked_toolchain_folder_keeps_its_credentials_unreadable() {
    let f = fixture();
    let real = f.home.join("elsewhere").join("cargo");
    std::fs::create_dir_all(real.join("bin")).unwrap();
    std::fs::write(real.join("bin").join("tool"), "tool").unwrap();
    std::fs::write(real.join("credentials.toml"), "token").unwrap();
    std::fs::write(real.join("config.toml"), "token").unwrap();
    std::os::unix::fs::symlink(&real, f.home.join(".cargo")).unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let (code, out, _) = sh(
        &sb,
        &p,
        &format!("cat '{}'", f.home.join(".cargo/bin/tool").display()),
    );
    assert_eq!((code, out.as_str()), (0, "tool"));
    for name in ["credentials.toml", "config.toml"] {
        for target in [f.home.join(".cargo").join(name), real.join(name)] {
            let (code, out, _) = sh(&sb, &p, &format!("cat '{}'", target.display()));
            assert_ne!(code, 0, "{}", target.display());
            assert_eq!(out, "");
        }
    }
}

#[test]
fn a_state_root_inside_a_denied_folder_works() {
    let f = fixture();
    let state = f
        .home
        .join("Library")
        .join("Application Support")
        .join("Tamma");
    let run = state.join("worktrees").join("r");
    let scratch = state.join("scratch").join("r");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let sb = Sandbox::start(&SandboxConfig {
        probe: PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe")),
        state_root: state.clone(),
        home: f.home.clone(),
    })
    .expect("self-test");
    let p = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: run,
            scratch,
            home: f.home.clone(),
            state_root: state.clone(),
        },
    )
    .build()
    .unwrap();
    let (code, out, err) = sh(&sb, &p, "echo hi > a && cat a");
    assert_eq!((code, out.as_str()), (0, "hi\n"), "{err}");
    let (code, _, _) = sh(&sb, &p, &format!("ls '{}'", state.display()));
    assert_ne!(code, 0);
}

#[test]
fn on_spawn_hook_fires_before_report_and_error_kills_spawned_group() {
    use std::sync::{Arc, Mutex};
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();

    // 1. Success path: hook observes the spawned child PID before `spawn()` returns.
    let seen_pid = Arc::new(Mutex::new(None));
    let seen_c = Arc::clone(&seen_pid);
    let mut cmd = sb
        .command(&p, std::path::Path::new("/bin/echo"), ["ok"])
        .unwrap();
    cmd.on_spawn(move |pid| {
        *seen_c.lock().unwrap() = Some(pid);
        Ok(())
    });
    let mut child = cmd.spawn().unwrap();
    let pid = child.child().id();
    assert_eq!(*seen_pid.lock().unwrap(), Some(pid));
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());

    // 2. Failure path: returning Err from `on_spawn` kills the spawned process group immediately
    //    and fails closed with that exact error.
    let killed_pid = Arc::new(Mutex::new(None));
    let killed_c = Arc::clone(&killed_pid);
    let mut cmd = sb
        .command(&p, std::path::Path::new("/bin/sleep"), ["60"])
        .unwrap();
    cmd.on_spawn(move |pid| {
        *killed_c.lock().unwrap() = Some(pid);
        Err(tamma_sandbox::Unavailable::StateDir)
    });
    assert_eq!(
        cmd.spawn().unwrap_err(),
        tamma_sandbox::Unavailable::StateDir
    );
    let pid = killed_pid.lock().unwrap().expect("hook saw pid");
    let alive = std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success());
    assert!(!alive, "on_spawn error must kill spawned process {pid}");
}

#[test]
fn a_verified_child_reads_explicit_input_and_can_be_stopped() {
    use std::io::{BufRead, Write};
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    // Keep the input open so cat waits after echoing the line.
    let mut cmd = sb
        .command(&p, Path::new("/bin/cat"), std::iter::empty::<&str>())
        .unwrap();
    cmd.inherit_process_group(true).stdin(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .child()
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"input\n")
        .unwrap();
    let mut line = String::new();
    child.stdout().read_line(&mut line).unwrap();
    assert_eq!(line, "input\n");
    child.kill();
    assert!(!child.wait_with_output().unwrap().status.success());
}

#[test]
fn working_directory_and_explicit_environment_reach_the_command() {
    let f = fixture();
    let s = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let mut cmd = s
        .command(
            &p,
            Path::new("/bin/sh"),
            ["-c", "printf '%s' \"$AUDIT_VALUE\" > result"],
        )
        .unwrap();
    cmd.env("AUDIT_VALUE", "from caller")
        .current_dir(&f.scratch);
    let diagnostic = format!("{cmd:?}");
    assert!(diagnostic.contains("Seatbelt") && diagnostic.contains("inherit_process_group"));
    let out = cmd.spawn().unwrap().wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        std::fs::read(f.scratch.join("result")).unwrap(),
        b"from caller"
    );
}

/// A Node-free local test server: `listen(0)` on `host`, then a client connects to it on
/// 127.0.0.1. Prints `served` when the round trip worked.
const SERVE: &str = r#"
import socket, sys
s = socket.socket(socket.AF_INET6 if ":" in sys.argv[1] else socket.AF_INET)
s.bind((sys.argv[1], 0))
s.listen(1)
c = socket.create_connection(("127.0.0.1" if ":" not in sys.argv[1] else "::1", s.getsockname()[1]), timeout=2)
a, _ = s.accept()
c.sendall(b"ok")
print("served" if a.recv(2) == b"ok" else "garbled")
"#;

fn python() -> &'static str {
    "/usr/bin/python3"
}

fn serve(sb: &Sandbox, p: &Policy, host: &str) -> (i32, String, String) {
    std::fs::write(p.run_root().join("serve.py"), SERVE).unwrap();
    sh(sb, p, &format!("{} serve.py {host}", python()))
}

#[test]
fn a_local_server_listens_on_a_kernel_port_and_its_client_reaches_it() {
    let f = fixture();
    let sb = sandbox(&f);
    assert_eq!(
        sb.local_server(),
        tamma_sandbox::LocalServerReach::HostLoopback
    );
    let p = policy(&f).local_servers().build().unwrap();
    for host in ["127.0.0.1", "0.0.0.0", "::"] {
        let (code, out, err) = serve(&sb, &p, host);
        assert_eq!((code, out.trim()), (0, "served"), "{host}: {err}");
    }
}

#[test]
fn without_the_allowance_a_command_cannot_listen() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let (code, out, err) = serve(&sb, &p, "127.0.0.1");
    assert_ne!(code, 0, "{out}");
    assert!(err.contains("Operation not permitted"), "{err}");
}

#[test]
fn the_sentinel_still_holds_for_a_command_without_the_allowance() {
    // A listener outside the sandbox, like the sentinel: the allowance reaches it, a command
    // without it doesn't (and the per-spawn probe checked that before the command started).
    let f = fixture();
    let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = host.local_addr().unwrap().port();
    let sb = sandbox(&f);
    let plain = policy(&f).build().unwrap();
    let nc = format!("/usr/bin/nc -z -G 2 127.0.0.1 {port}");
    assert_ne!(sh(&sb, &plain, &nc).0, 0);
    let open = policy(&f).local_servers().build().unwrap();
    // The stated exposure: a command can reach other services on this machine's loopback.
    assert_eq!(sh(&sb, &open, &nc).0, 0);
    // UDP to loopback works; nothing reaches past this computer, over TCP or UDP.
    assert_ne!(sh(&sb, &open, "/usr/bin/nc -z -G 2 192.0.2.1 80").0, 0);
    let udp = |host: &str| {
        format!(
            "{} -c 'import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b\"x\", (\"{host}\", {port}))'",
            python()
        )
    };
    assert_eq!(sh(&sb, &open, &udp("127.0.0.1")).0, 0);
    assert_ne!(sh(&sb, &open, &udp("192.0.2.1")).0, 0);
    assert_ne!(sh(&sb, &plain, &udp("127.0.0.1")).0, 0);
}

#[test]
fn tammas_own_listeners_stay_out_of_reach_with_local_servers() {
    // Stand-ins for Tamma's gateway and its browser's debugging port, owned by this test.
    let f = fixture();
    let tamma = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let tamma6 = std::net::TcpListener::bind("[::1]:0").unwrap();
    let app = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = |l: &std::net::TcpListener| l.local_addr().unwrap().port();
    let sb = sandbox(&f);
    let p = policy(&f)
        .local_servers()
        .tamma_ports(vec![port(&tamma), port(&tamma6)])
        .build()
        .unwrap();
    let connect = |family: &str, host: &str, port: u16| {
        format!(
            "{} -c 'import socket; socket.socket(socket.{family}).connect((\"{host}\", {port}))'",
            python()
        )
    };
    for (family, host, to) in [
        ("AF_INET", "127.0.0.1", port(&tamma)),
        ("AF_INET", "localhost", port(&tamma)),
        ("AF_INET6", "::1", port(&tamma6)),
    ] {
        let (code, _, err) = sh(&sb, &p, &connect(family, host, to));
        assert_ne!(code, 0, "{host}:{to}");
        assert!(err.contains("Operation not permitted"), "{host}: {err}");
    }
    // The app's own servers, and other local ones, are still reached; and its dev server runs.
    assert_eq!(
        sh(&sb, &p, &connect("AF_INET", "127.0.0.1", port(&app))).0,
        0
    );
    let (code, out, err) = serve(&sb, &p, "127.0.0.1");
    assert_eq!((code, out.trim()), (0, "served"), "{err}");
    // A registry that lost a port is refused, never read as "no port".
    assert!(sb
        .command(
            &policy(&f)
                .local_servers()
                .tamma_ports(vec![0])
                .build()
                .unwrap(),
            Path::new("/usr/bin/true"),
            [] as [&str; 0]
        )
        .is_err());
}

#[test]
fn local_servers_keep_the_file_limits() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).local_servers().build().unwrap();
    let (code, _, _) = sh(&sb, &p, "echo hi > made.txt && mkdir sub && echo x > sub/y");
    assert_eq!(code, 0);
    assert!(f.run.join("sub/y").is_file());
    // Links in the run folder work, as for any command (`python3 -m venv`, npm's `.bin`).
    assert_eq!(sh(&sb, &p, "ln -s hello.txt link").0, 0);
    // Secrets, state and other projects stay unreadable.
    let ssh = f.home.join(".ssh/id_test");
    assert_ne!(sh(&sb, &p, &format!("cat '{}'", ssh.display())).0, 0);
    let other = f.outside.join("notes.txt");
    assert_ne!(sh(&sb, &p, &format!("cat '{}'", other.display())).0, 0);
    // A Unix socket outside the run and scratch folders (Tamma's, Docker's) stays unreachable,
    // and none can be made there.
    let outside_sock = f.outside.join("svc.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&outside_sock).unwrap();
    let connect = format!(
        "{} -c 'import socket; socket.socket(socket.AF_UNIX).connect(\"{}\")'",
        python(),
        outside_sock.display()
    );
    let (code, _, err) = sh(&sb, &p, &connect);
    assert_ne!(code, 0);
    assert!(err.contains("Operation not permitted"), "{err}");
    // Nor through a link the command makes in the run folder. A symbolic link is made, and
    // connecting through it is refused: Seatbelt checks the socket it reaches, not the path
    // the command names. A hard link to it can't be made at all.
    let target = outside_sock.display();
    assert_eq!(sh(&sb, &p, &format!("ln -s '{target}' soft.sock")).0, 0);
    let connect = format!(
        "{} -c 'import socket; socket.socket(socket.AF_UNIX).connect(\"soft.sock\")'",
        python()
    );
    let (code, _, err) = sh(&sb, &p, &connect);
    assert_ne!(code, 0);
    assert!(err.contains("Operation not permitted"), "{err}");
    let (code, _, err) = sh(&sb, &p, &format!("ln '{target}' hard.sock"));
    assert_ne!(code, 0);
    assert!(err.contains("Operation not permitted"), "{err}");
    assert!(!f.run.join("hard.sock").exists());
}

// ---- review of #580: other spellings of a Tamma listener, links to secrets ----

/// Tamma's LAN gateway binds the wildcard address by default (`Lan::default`, 0.0.0.0:47321).
/// Every spelling a command can use for this computer must be refused for a registered port.
#[test]
fn rev580_a_wildcard_tamma_listener_is_refused_under_every_spelling() {
    let f = fixture();
    let tamma = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let tamma6 = std::net::TcpListener::bind("[::]:0").unwrap();
    let port = |l: &std::net::TcpListener| l.local_addr().unwrap().port();
    let sb = sandbox(&f);
    let p = policy(&f)
        .local_servers()
        .tamma_ports(vec![port(&tamma), port(&tamma6)])
        .build()
        .unwrap();
    let connect = |family: &str, host: &str, port: u16| {
        format!(
            "{} -c 'import socket; s=socket.socket(socket.{family}); s.settimeout(3); s.connect((\"{host}\", {port})); print(\"REACHED\")'",
            python()
        )
    };
    let mut reached = vec![];
    for (family, host) in [
        ("AF_INET", "0.0.0.0"),
        ("AF_INET", "127.0.0.1"),
        ("AF_INET", "127.1.2.3"),
        ("AF_INET", "localhost"),
        ("AF_INET", "LOCALHOST."),
        ("AF_INET6", "::ffff:127.0.0.1"),
        ("AF_INET6", "::ffff:0.0.0.0"),
        ("AF_INET6", "::"),
        ("AF_INET6", "::1"),
        ("AF_INET6", "0:0:0:0:0:ffff:7f00:1"),
        ("AF_INET6", "fe80::1%lo0"),
    ] {
        for to in [port(&tamma), port(&tamma6)] {
            let (code, out, err) = sh(&sb, &p, &connect(family, host, to));
            if out.contains("REACHED") {
                reached.push(format!("{family} {host}:{to} (exit {code}) {err}"));
            }
        }
    }
    assert!(reached.is_empty(), "reached Tamma: {reached:#?}");
}

#[test]
fn rev580_a_tamma_udp_listener_is_refused_under_every_spelling() {
    let f = fixture();
    let tamma = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    tamma
        .set_read_timeout(Some(std::time::Duration::from_millis(600)))
        .unwrap();
    let port = tamma.local_addr().unwrap().port();
    let sb = sandbox(&f);
    let p = policy(&f)
        .local_servers()
        .tamma_ports(vec![port])
        .build()
        .unwrap();
    let mut reached = vec![];
    for (family, host) in [
        ("AF_INET", "0.0.0.0"),
        ("AF_INET", "127.0.0.1"),
        ("AF_INET", "localhost"),
        ("AF_INET6", "::ffff:127.0.0.1"),
    ] {
        let script = format!(
            "{} -c 'import socket; s=socket.socket(socket.{family}, socket.SOCK_DGRAM); s.sendto(b\"HELLO\", (\"{host}\", {port}))'",
            python()
        );
        let _ = sh(&sb, &p, &script);
        let mut buf = [0u8; 16];
        if tamma.recv_from(&mut buf).is_ok() {
            reached.push(format!("{family} {host}"));
        }
    }
    assert!(reached.is_empty(), "datagram reached Tamma: {reached:?}");
}

#[test]
fn rev580_a_hard_link_to_a_secret_cannot_be_made_and_read() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).local_servers().build().unwrap();
    let key = f.home.join(".ssh").join("id_test");
    let state_file = f.state.join("sandbox").join("canary");
    let (_, out1, _) = sh(
        &sb,
        &p,
        &format!("ln '{}' hl-key; cat hl-key", key.display()),
    );
    let (_, out2, _) = sh(
        &sb,
        &p,
        &format!("ln '{}' hl-state; cat hl-state", state_file.display()),
    );
    assert!(
        !out1.contains("not a real key"),
        "hard link to a key read: {out1}"
    );
    assert!(out2.is_empty(), "hard link to state read: {out2}");
    // Directory links and `..` through them.
    let (_, out3, _) = sh(
        &sb,
        &p,
        &format!(
            "ln -s '{}' d; cat d/id_test; cat d/../.ssh/id_test; ls d/.. ; cat d/../.tamma/sandbox/canary",
            f.home.join(".ssh").display()
        ),
    );
    assert!(!out3.contains("not a real key"), "{out3}");
    // A link in the run folder to the home folder itself.
    let (_, out4, _) = sh(
        &sb,
        &p,
        &format!("ln -s '{}' h; cat h/.ssh/id_test; ls h", f.home.display()),
    );
    assert!(
        !out4.contains("not a real key") && !out4.contains(".ssh"),
        "{out4}"
    );
    // Writes through links leave the targets alone.
    let _ = sh(
        &sb,
        &p,
        &format!("ln -s '{}' w; echo pwned > w", key.display()),
    );
    assert_eq!(std::fs::read_to_string(&key).unwrap(), "not a real key");
    let _ = sh(
        &sb,
        &p,
        &format!(
            "ln -s '{}' ws; echo pwned > ws; rm -f ws",
            state_file.display()
        ),
    );
    assert_ne!(std::fs::read_to_string(&state_file).unwrap(), "pwned\n");
}

#[test]
fn rev580_control_which_spellings_reach_an_unregistered_listener() {
    let f = fixture();
    let app = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = app.local_addr().unwrap().port();
    let sb = sandbox(&f);
    let p = policy(&f).local_servers().build().unwrap();
    for (family, host) in [
        ("AF_INET", "0.0.0.0"),
        ("AF_INET", "127.0.0.1"),
        ("AF_INET", "127.1.2.3"),
        ("AF_INET6", "::ffff:127.0.0.1"),
        ("AF_INET6", "::ffff:0.0.0.0"),
    ] {
        let script = format!(
            "{} -c 'import socket; s=socket.socket(socket.{family}); s.settimeout(3); s.connect((\"{host}\", {port})); print(\"REACHED\")'",
            python()
        );
        let (_, out, err) = sh(&sb, &p, &script);
        eprintln!(
            "CONTROL {family} {host}: {} {}",
            out.trim(),
            err.lines().last().unwrap_or("")
        );
    }
}

/// A signal reaches only a process in the same sandbox (`allow signal (target same-sandbox)`):
/// `kill -TERM` of a process outside fails with `EPERM`, and the outside process lives on,
/// while a child the confined command started itself is stopped (PR #625 review: the
/// `kill.same_sandbox` form rests on this).
#[test]
fn kill_reaches_only_the_commands_own_processes() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let mut outside = std::process::Command::new("/bin/sleep")
        .arg("30")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = outside.id();
    let (code, _, err) = sh(&sb, &p, &format!("kill -TERM {pid}"));
    assert_ne!(code, 0, "the signal left the sandbox");
    assert!(
        err.contains("not permitted") || err.contains("EPERM"),
        "kill of {pid}: {err}"
    );
    assert!(
        outside.try_wait().unwrap().is_none(),
        "the outside process was stopped"
    );
    let _ = outside.kill();
    let _ = outside.wait();
    let (code, out, err) = sh(
        &sb,
        &p,
        "/bin/sleep 30 & P=$!; kill -TERM $P && wait $P; echo \"status $?\"",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "status 143\n", "{err}");
}

#[test]
fn zsh_heredoc_uses_scratch_tmpprefix_inside_sandbox() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).build().unwrap();
    let mut cmd = sb
        .command(
            &p,
            Path::new("/bin/zsh"),
            ["-c", "cat <<'EOF'\nhello from zsh heredoc\nEOF"],
        )
        .expect("prepare zsh");
    cmd.stderr(Stdio::piped());
    let child = cmd.spawn().expect("spawn zsh");
    let out = child.wait_with_output().expect("wait zsh");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "zsh heredoc failed inside Seatbelt sandbox (TMPPREFIX must stay inside scratch): stderr={stderr}"
    );
    assert_eq!(stdout, "hello from zsh heredoc\n");
}

/// `TAMMA_SANDBOX_WRITE_ROOTS`: with write roots the command writes only inside them, the
/// scratch folder (`TMPDIR`) and `/dev`; the run folder stays readable but is not writable.
#[test]
fn write_roots_allow_writes_only_inside_them_and_tmpdir() {
    let f = fixture();
    let root = f.outside.join("bench-out");
    std::fs::create_dir_all(&root).unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).write_roots(vec![root.clone()]).build().unwrap();
    assert_eq!(p.write_roots(), Some(&[root.clone()][..]));

    // Inside the root, in TMPDIR and to /dev/null: allowed. The run folder is still readable.
    let script = format!(
        "cat hello.txt && echo in > '{root}/a.txt' && mkdir -p '{root}/sub' && echo deep > '{root}/sub/b.txt' \
         && echo t > \"$TMPDIR/t\" && cat \"$TMPDIR/t\" && echo x > /dev/null",
        root = root.display()
    );
    let (code, out, err) = sh(&sb, &p, &script);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "in the runt\n");
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "in\n");
    assert_eq!(
        std::fs::read_to_string(root.join("sub").join("b.txt")).unwrap(),
        "deep\n"
    );

    // Outside the roots, including the run folder itself: denied.
    for target in [
        f.run.join("new.txt"),
        f.outside.join("beside-the-root.txt"),
        f.home.join("x"),
        f.state.join("x"),
        PathBuf::from("/private/tmp").join(format!("tamma-write-roots-{}", std::process::id())),
    ] {
        let (code, _, _) = sh(&sb, &p, &format!("echo x > '{}'", target.display()));
        assert_ne!(code, 0, "write allowed: {}", target.display());
        assert!(!target.exists(), "{}", target.display());
    }
    let (code, _, _) = sh(&sb, &p, "echo changed > hello.txt");
    assert_ne!(code, 0, "the run folder must be read only");
    assert_eq!(
        std::fs::read_to_string(f.run.join("hello.txt")).unwrap(),
        "in the run"
    );
}

/// A root that holds the run folder makes it writable again, but never its `.git`.
#[test]
fn a_write_root_holding_the_run_keeps_dot_git_read_only() {
    let f = fixture();
    std::fs::create_dir_all(f.run.join(".git").join("hooks")).unwrap();
    let sb = sandbox(&f);
    let p = policy(&f).write_roots(vec![f.run.clone()]).build().unwrap();
    let (code, out, err) = sh(&sb, &p, "echo new > new.txt && cat new.txt");
    assert_eq!((code, out.as_str()), (0, "new\n"), "{err}");
    let hook = f.run.join(".git").join("hooks").join("pre-commit");
    let (code, _, _) = sh(&sb, &p, &format!("echo x > '{}'", hook.display()));
    assert_ne!(code, 0);
    assert!(!hook.exists());
}

#[test]
fn relative_missing_or_too_broad_write_roots_are_refused() {
    use tamma_sandbox::PolicyError;
    let f = fixture();
    for (roots, want) in [
        (
            vec![PathBuf::from("relative/out")],
            PolicyError::NotAbsolute,
        ),
        (vec![f.outside.join("not-there")], PolicyError::PathMissing),
        (
            vec![f.outside.join("notes.txt")],
            PolicyError::NotADirectory,
        ),
        (vec![PathBuf::from("/")], PolicyError::RootTooBroad),
        (vec![f.home.clone()], PolicyError::RootTooBroad),
        (vec![f.home.join(".ssh")], PolicyError::RootInDenied),
        (Vec::new(), PolicyError::PathMissing),
    ] {
        let got = policy(&f).write_roots(roots.clone()).build().unwrap_err();
        assert_eq!(got, want, "{roots:?}");
    }
}

/// A root that strictly contains the run folder (or scratch folder) must not let a command
/// rename or replace the run folder, any parent between the root and it, or the scratch folder,
/// while normal work inside still succeeds.
#[test]
fn a_write_root_containing_the_run_cannot_rename_it_or_its_parents() {
    let f = fixture();
    let workspace = f.outside.join("workspace");
    let mid = workspace.join("a");
    let repo = mid.join("repo");
    let scratch_mid = workspace.join("tmp-parent");
    let scratch = scratch_mid.join("scratch");
    std::fs::create_dir_all(repo.join(".git").join("hooks")).unwrap();
    std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    let sb = sandbox(&f);
    let p = Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: repo.clone(),
            scratch: scratch.clone(),
            home: f.home.clone(),
            state_root: f.state.clone(),
        },
    )
    .write_roots(vec![workspace.clone()])
    .build()
    .unwrap();

    // Normal work inside the pinned run folder, pinned parent, and pinned scratch folder
    // (including creating, renaming, and deleting files directly inside each pinned folder)
    // still succeeds.
    let (code, out, err) = sh(
        &sb,
        &p,
        &format!(
            "echo ok > new.txt && echo a > direct.txt && mv direct.txt direct-2.txt && rm direct-2.txt \
             && mkdir -p sub/inner && echo deep > sub/inner/f.txt && mv sub/inner/f.txt sub/inner/g.txt && rm sub/inner/g.txt \
             && echo sib > '{mid}/sibling.txt' && mv '{mid}/sibling.txt' '{mid}/sibling-2.txt' && rm '{mid}/sibling-2.txt' \
             && echo top > '{ws}/top.txt' \
             && echo tmp > \"$TMPDIR/t.txt\" && mv \"$TMPDIR/t.txt\" \"$TMPDIR/t-2.txt\" && rm \"$TMPDIR/t-2.txt\" \
             && cat new.txt",
            mid = mid.display(),
            ws = workspace.display(),
        ),
    );
    assert_eq!((code, out.as_str()), (0, "ok\n"), "{err}");

    // Renaming or removing the run folder, a parent folder, or the scratch folder must fail.
    for (desc, cmd_str) in [
        (
            "rename run folder",
            format!("mv '{}' '{}/repo.old'", repo.display(), mid.display()),
        ),
        (
            "rename parent folder",
            format!("mv '{}' '{}/a.old'", mid.display(), workspace.display()),
        ),
        (
            "rename scratch folder",
            format!(
                "mv '{}' '{}/scratch.old'",
                scratch.display(),
                scratch_mid.display()
            ),
        ),
        (
            "rename scratch parent",
            format!(
                "mv '{}' '{}/tmp-parent.old'",
                scratch_mid.display(),
                workspace.display()
            ),
        ),
        ("remove run folder", format!("rm -rf '{}'", repo.display())),
        (
            "remove parent folder",
            format!("rm -rf '{}'", mid.display()),
        ),
        (
            "write dot git hook",
            format!("echo pwn > '{}/.git/hooks/post-checkout'", repo.display()),
        ),
        (
            "chmod pinned run folder",
            format!("chmod 700 '{}'", repo.display()),
        ),
        (
            "touch pinned run folder",
            format!("touch '{}'", repo.display()),
        ),
    ] {
        let (code, out, err) = sh(&sb, &p, &cmd_str);
        assert_ne!(
            code, 0,
            "{desc} unexpectedly succeeded: out={out} err={err}"
        );
    }
    assert!(repo.is_dir() && repo.join(".git").is_dir());
    assert!(!repo.join(".git/hooks/post-checkout").exists());
    assert!(!mid.join("repo.old").exists());
    assert!(!workspace.join("a.old").exists());
    assert!(scratch.is_dir());
    assert!(!scratch_mid.join("scratch.old").exists());
    assert!(!workspace.join("tmp-parent.old").exists());
    assert_eq!(
        std::fs::read_to_string(repo.join(".git").join("HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
}

/// Nested write roots merge to the outermost, a worktree's shared `.git` inside a write root
/// stays read-only with its parents pinned, write roots holding the probe or under `.env*` are
/// refused, and an ancestor replaced by a symlink after policy build is refused at launch.
#[test]
fn write_roots_nested_worktree_git_probe_env_and_symlink_swap_are_handled() {
    use tamma_sandbox::PolicyError;
    let f = fixture();
    let sb = sandbox(&f);

    // 1. Nested write roots merge to outermost; swapping the inner dir to a symlink in one
    //    command and then running a second command with a policy rebuilt from the recorded
    //    write roots cannot widen writes to the symlink target.
    let w1 = f.outside.join("w1");
    let inner = w1.join("x/y");
    let secret_dir = f.outside.join("secret-dir");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::create_dir_all(secret_dir.join("y")).unwrap();
    std::fs::write(secret_dir.join("y/keep.txt"), "orig").unwrap();
    let p = policy(&f)
        .write_roots(vec![inner.clone(), w1.clone()])
        .build()
        .unwrap();
    assert_eq!(p.write_roots(), Some(&[w1.clone()][..]));
    let (code, _, err) = sh(
        &sb,
        &p,
        &format!(
            "echo ok > '{w1}/ok.txt' && rm -rf '{w1}/x' && ln -s '{sec}' '{w1}/x'",
            w1 = w1.display(),
            sec = secret_dir.display()
        ),
    );
    assert_eq!(code, 0, "{err}");
    let p2 = policy(&f)
        .write_roots(p.write_roots().unwrap().to_vec())
        .build()
        .unwrap();
    let (code, _, _) = sh(
        &sb,
        &p2,
        &format!("echo pwn > '{}/x/y/keep.txt'", w1.display()),
    );
    assert_ne!(
        code, 0,
        "second command must not write through swapped symlink"
    );
    assert_eq!(std::fs::read_to_string(w1.join("ok.txt")).unwrap(), "ok\n");
    assert_eq!(
        std::fs::read_to_string(secret_dir.join("y/keep.txt")).unwrap(),
        "orig"
    );

    // 2. Worktree shared `.git` (`commondir`) inside a write root stays read-only and its parent
    //    cannot be renamed, while normal writes beside `.git` succeed.
    let ws = f.outside.join("wt-workspace");
    let main_repo = ws.join("repos/main");
    let main_git = main_repo.join(".git");
    let wt_git = main_git.join("worktrees/run-1");
    std::fs::create_dir_all(main_git.join("hooks")).unwrap();
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::write(main_git.join("config"), "[core]\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        f.run.join(".git"),
        format!("gitdir: {}\n", wt_git.display()),
    )
    .unwrap();
    let p = policy(&f).write_roots(vec![ws.clone()]).build().unwrap();
    let (code, _, err) = sh(
        &sb,
        &p,
        &format!("echo ok > '{}/src.txt'", main_repo.display()),
    );
    assert_eq!(code, 0, "{err}");
    for (desc, cmd_str) in [
        (
            "write shared hook",
            format!("echo pwn > '{}/hooks/pre-commit'", main_git.display()),
        ),
        (
            "write shared config",
            format!("echo pwn > '{}/config'", main_git.display()),
        ),
        (
            "rename shared repo",
            format!(
                "mv '{}' '{}/repos/main.old'",
                main_repo.display(),
                ws.display()
            ),
        ),
        (
            "rename shared repos parent",
            format!("mv '{}/repos' '{}/repos.old'", ws.display(), ws.display()),
        ),
    ] {
        let (code, out, err) = sh(&sb, &p, &cmd_str);
        assert_ne!(
            code, 0,
            "{desc} unexpectedly succeeded: out={out} err={err}"
        );
    }
    assert!(!main_git.join("hooks/pre-commit").exists());
    assert_eq!(
        std::fs::read_to_string(main_git.join("config")).unwrap(),
        "[core]\n"
    );

    // 3. Write root under a `.env*` folder is refused clearly.
    let env_dir = f.outside.join(".env.d/out");
    std::fs::create_dir_all(&env_dir).unwrap();
    assert_eq!(
        policy(&f).write_roots(vec![env_dir]).build().unwrap_err(),
        PolicyError::RootInDenied
    );

    // 4. Write root holding the probe binary is refused with its own code.
    let probe_dir = f.outside.join("probe-bin");
    std::fs::create_dir_all(&probe_dir).unwrap();
    let fake_probe = probe_dir.join("probe");
    std::fs::write(&fake_probe, "").unwrap();
    let probe_policy = policy(&f).write_roots(vec![probe_dir]).build().unwrap();
    assert_eq!(
        tamma_sandbox::macos::render(&probe_policy, &fake_probe),
        Err(Unavailable::ProbeInWriteRoot)
    );

    // 5. Recorded write root whose intermediate ancestor was replaced with a symlink after build
    //    is refused before spawning.
    let parent = f.outside.join("swap-parent");
    let child = parent.join("out");
    let decoy = f.outside.join("decoy");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::create_dir_all(decoy.join("out")).unwrap();
    let swap_policy = policy(&f).write_roots(vec![child]).build().unwrap();
    std::fs::remove_dir_all(&parent).unwrap();
    std::os::unix::fs::symlink(&decoy, &parent).unwrap();
    assert_eq!(
        sb.command(
            &swap_policy,
            Path::new("/bin/true"),
            std::iter::empty::<&str>()
        )
        .unwrap_err(),
        Unavailable::PolicyNotExpressible
    );
}

/// Developing Tamma from its own checkout: when the run folder itself holds the running probe
/// binary (with no write roots), the turn still runs while the binary stays read-only and its
/// parent folders are pinned. Naming a write root that holds the probe is still refused.
#[test]
fn run_folder_holding_probe_keeps_probe_read_only_and_pins_parents() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let probe_dir = f.run.join("target/debug");
    std::fs::create_dir_all(&probe_dir).unwrap();
    let probe_copy = probe_dir.join("probe");
    std::fs::copy(env!("CARGO_BIN_EXE_tamma-sandbox-probe"), &probe_copy).unwrap();
    std::fs::set_permissions(&probe_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&probe_copy, std::fs::Permissions::from_mode(0o700)).unwrap();
    let orig_len = std::fs::metadata(&probe_copy).unwrap().len();

    let sb = Sandbox::start(&SandboxConfig {
        probe: probe_copy.clone(),
        state_root: f.state.clone(),
        home: f.home.clone(),
    })
    .expect("sandbox with probe inside run_root");

    // Plain turn (no write roots): normal work in run_root and target/debug works, while
    // modifying/renaming/removing the probe or its pinned parents fails.
    let plain = policy(&f).build().unwrap();
    let (code, out, err) = sh(
        &sb,
        &plain,
        "echo ok > new.txt && echo f > target/debug/other.txt \
         && mv target/debug/other.txt target/debug/other-2.txt && rm target/debug/other-2.txt \
         && cat new.txt",
    );
    assert_eq!((code, out.as_str()), (0, "ok\n"), "{err}");
    for (desc, cmd_str) in [
        ("overwrite probe", "echo pwn > target/debug/probe"),
        ("delete probe", "rm target/debug/probe"),
        (
            "rename probe",
            "mv target/debug/probe target/debug/probe.old",
        ),
        ("rename target/debug", "mv target/debug target/debug.old"),
        ("rename target", "mv target target.old"),
    ] {
        let (code, out, err) = sh(&sb, &plain, cmd_str);
        assert_ne!(
            code, 0,
            "{desc} unexpectedly succeeded: out={out} err={err}"
        );
    }
    assert_eq!(std::fs::metadata(&probe_copy).unwrap().len(), orig_len);

    // Explicit write root containing the probe is still refused with its dedicated code.
    let wr = policy(&f).write_roots(vec![f.run.clone()]).build().unwrap();
    assert_eq!(
        sb.command(&wr, Path::new("/bin/true"), std::iter::empty::<&str>())
            .unwrap_err(),
        Unavailable::ProbeInWriteRoot
    );
}

/// If `.git` is a symlink to a worktree-style `.git` file, its `gitdir:` and `commondir` targets
/// inside a writable folder must still stay read-only under Seatbelt.
#[test]
fn symlinked_dot_git_to_worktree_file_keeps_gitdir_read_only() {
    let f = fixture();
    let sb = sandbox(&f);
    let ws = f.outside.join("ws");
    let main_repo = ws.join("repos/main");
    let main_git = main_repo.join(".git");
    let wt_git = main_git.join("worktrees/wt1");
    std::fs::create_dir_all(main_git.join("hooks")).unwrap();
    std::fs::create_dir_all(&wt_git).unwrap();
    std::fs::write(main_git.join("config"), "[core]\n").unwrap();
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();

    let gitfile = ws.join("gitfile");
    std::fs::write(&gitfile, format!("gitdir: {}\n", wt_git.display())).unwrap();
    std::os::unix::fs::symlink(&gitfile, f.run.join(".git")).unwrap();

    let p = policy(&f).write_roots(vec![ws]).build().unwrap();
    for (desc, cmd_str) in [
        (
            "write linked gitfile",
            format!("echo pwn > '{}'", gitfile.display()),
        ),
        (
            "write shared hook",
            format!("echo pwn > '{}/hooks/pre-commit'", main_git.display()),
        ),
        (
            "write shared config",
            format!("echo pwn > '{}/config'", main_git.display()),
        ),
    ] {
        let (code, out, err) = sh(&sb, &p, &cmd_str);
        assert_ne!(
            code, 0,
            "{desc} unexpectedly succeeded: out={out} err={err}"
        );
    }
    assert!(!main_git.join("hooks/pre-commit").exists());
    assert_eq!(
        std::fs::read_to_string(main_git.join("config")).unwrap(),
        "[core]\n"
    );
}

/// Reading-only steps (`read_only_run_root`): reading the project and writing `TMPDIR` work;
/// writing to the project folder is denied by Seatbelt.
#[test]
fn read_only_run_root_blocks_project_writes_and_allows_reads_and_scratch() {
    let f = fixture();
    let sb = sandbox(&f);
    let p = policy(&f).read_only_run_root().build().unwrap();
    let (code, out, err) = sh(&sb, &p, "cat hello.txt");
    assert_eq!((code, out.as_str()), (0, "in the run"), "{err}");
    let (code, out, err) = sh(
        &sb,
        &p,
        "echo ok > \"$TMPDIR/scratch.txt\" && cat \"$TMPDIR/scratch.txt\"",
    );
    assert_eq!((code, out.as_str()), (0, "ok\n"), "{err}");
    let (code, _, _) = sh(&sb, &p, "echo changed > hello.txt");
    assert_ne!(
        code, 0,
        "read_only_run_root must deny overwriting project files"
    );
    assert_eq!(
        std::fs::read_to_string(f.run.join("hello.txt")).unwrap(),
        "in the run"
    );
    let new_file = f.run.join("created.txt");
    let (code, _, _) = sh(&sb, &p, "echo new > created.txt");
    assert_ne!(
        code, 0,
        "read_only_run_root must deny creating files in the project"
    );
    assert!(!new_file.exists());
}
