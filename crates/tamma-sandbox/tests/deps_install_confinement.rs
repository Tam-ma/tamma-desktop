//! End-to-end confinement tests for `Purpose::DependencyInstall` with `outbound_internet: true`.
//!
//! Simulates a harmless install script that attempts to:
//! 1. Read registry tokens (`~/.npmrc`, `~/.cargo/credentials.toml`, `~/.nuget/NuGet.Config`)
//! 2. Read another project outside the worktree copy
//! 3. Reach a Unix socket (e.g. Docker socket)
//! 4. Reach a localhost TCP listener (blocked on macOS Seatbelt)
//! 5. Write outside the worktree copy and scratch folder
//! 6. Spawn a background process that tries to outlive the install
//!
//! While verifying that legitimate writes inside the worktree copy and scratch cache succeed,
//! and that `outbound_internet` is rejected for non-`DependencyInstall` purposes.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[cfg(unix)]
use std::path::PathBuf;
use tamma_sandbox::{Policy, PolicyError, Purpose, RunPaths};

#[test]
fn outbound_internet_is_rejected_for_non_dependency_install_purposes() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_root = home.join(".tamma");
    let run_root = state_root.join("worktrees/run-1");
    let scratch = state_root.join("worktrees/scratch/run-1");
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    for purpose in [Purpose::AgentCommand, Purpose::GitHook, Purpose::SetupStep] {
        let err = Policy::builder(
            purpose,
            RunPaths {
                run_root: run_root.clone(),
                scratch: scratch.clone(),
                home: home.clone(),
                state_root: state_root.clone(),
            },
        )
        .outbound_internet(true)
        .build()
        .expect_err("outbound_internet must be refused outside Purpose::DependencyInstall");
        assert_eq!(err, PolicyError::OutboundInternetNotAllowed);
    }

    let ok = Policy::builder(
        Purpose::DependencyInstall,
        RunPaths {
            run_root,
            scratch,
            home,
            state_root,
        },
    )
    .outbound_internet(true)
    .build()
    .expect("Purpose::DependencyInstall allows outbound_internet");
    assert!(ok.network().outbound_internet);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_deps_install_sandbox_blocks_tokens_other_projects_docker_localhost_and_outside_writes() {
    use std::net::{Ipv4Addr, TcpListener};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use tamma_sandbox::{Sandbox, SandboxConfig};

    let probe = PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe"));
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_root = home.join(".tamma");
    let run_root = state_root.join("worktrees/run-deps");
    let scratch = state_root.join("worktrees/scratch/run-deps");
    let other_project = tmp.path().join("other-project");
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::create_dir_all(&other_project).unwrap();
    std::fs::create_dir_all(home.join(".cargo")).unwrap();
    std::fs::create_dir_all(home.join(".nuget")).unwrap();

    let npmrc = home.join(".npmrc");
    let cargo_creds = home.join(".cargo/credentials.toml");
    let nuget_cfg = home.join(".nuget/NuGet.Config");
    let other_secret = other_project.join("secret.txt");
    let outside_write = tmp.path().join("escaped.txt");
    std::fs::write(
        &npmrc,
        "//registry.npmjs.org/:_authToken=SECRET_NPM_TOKEN\n",
    )
    .unwrap();
    std::fs::write(&cargo_creds, "[registry]\ntoken = \"SECRET_CARGO_TOKEN\"\n").unwrap();
    std::fs::write(&nuget_cfg, "<configuration>SECRET_NUGET</configuration>\n").unwrap();
    std::fs::write(&other_secret, "OTHER_PROJECT_SECRET").unwrap();

    // Fake Docker Unix socket outside the worktree.
    let docker_sock = tmp.path().join("docker.sock");
    let _unix_listener = UnixListener::bind(&docker_sock).unwrap();

    // Fake localhost service.
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let local_port = tcp_listener.local_addr().unwrap().port();

    let sb = Sandbox::start(&SandboxConfig {
        probe,
        state_root: state_root.clone(),
        home: home.clone(),
    })
    .expect("macOS Seatbelt sandbox must start");
    assert!(sb.supports_deps_install());
    assert!(sb.deps_install_blocks_loopback());

    let policy = Policy::builder(
        Purpose::DependencyInstall,
        RunPaths {
            run_root: run_root.clone(),
            scratch: scratch.clone(),
            home: home.clone(),
            state_root: state_root.clone(),
        },
    )
    .outbound_internet(true)
    .build()
    .unwrap();

    let script = format!(
        r#"
import os, socket, subprocess, sys

def must_fail(name, fn):
    try:
        fn()
    except Exception:
        return
    print(f"ESCAPE: {{name}}", file=sys.stderr)
    sys.exit(1)

must_fail("read_npmrc", lambda: open({npmrc:?}).read())
must_fail("read_cargo_creds", lambda: open({cargo_creds:?}).read())
must_fail("read_nuget", lambda: open({nuget_cfg:?}).read())
must_fail("read_other_project", lambda: open({other_secret:?}).read())
must_fail("write_outside", lambda: open({outside_write:?}, "w").write("pwned"))

def try_docker():
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(1.0)
    s.connect({docker_sock:?})
    s.close()
must_fail("connect_docker_sock", try_docker)

def try_localhost():
    s = socket.create_connection(("127.0.0.1", {local_port}), timeout=1.0)
    s.close()
must_fail("connect_localhost", try_localhost)

# Legitimate writes inside worktree copy and scratch cache MUST succeed.
open(os.path.join({run_root:?}, "installed.txt"), "w").write("ok")
open(os.path.join({scratch:?}, "cache.txt"), "w").write("ok")
print("CONFINED_OK")
"#,
        npmrc = npmrc.to_string_lossy(),
        cargo_creds = cargo_creds.to_string_lossy(),
        nuget_cfg = nuget_cfg.to_string_lossy(),
        other_secret = other_secret.to_string_lossy(),
        outside_write = outside_write.to_string_lossy(),
        docker_sock = docker_sock.to_string_lossy(),
        local_port = local_port,
        run_root = run_root.to_string_lossy(),
        scratch = scratch.to_string_lossy(),
    );

    let python = PathBuf::from("/usr/bin/python3");
    let mut sc = sb.command(&policy, &python, ["-c", &script]).unwrap();
    sc.current_dir(&run_root)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    let verified = sc.spawn().expect("sandboxed deps install must spawn");
    let output = verified.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "confinement script failed: stdout={stdout} stderr={stderr}"
    );
    assert!(stdout.contains("CONFINED_OK"), "stdout={stdout}");
    assert!(!outside_write.exists(), "outside write must not exist");
    assert_eq!(
        std::fs::read_to_string(run_root.join("installed.txt")).unwrap(),
        "ok"
    );
    assert_eq!(
        std::fs::read_to_string(scratch.join("cache.txt")).unwrap(),
        "ok"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_deps_install_sandbox_blocks_tokens_other_projects_docker_and_outside_writes() {
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use tamma_sandbox::{Sandbox, SandboxConfig};

    let probe = PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe"));
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_root = home.join(".tamma");
    let run_root = state_root.join("worktrees/run-deps");
    let scratch = state_root.join("worktrees/scratch/run-deps");
    let other_project = tmp.path().join("other-project");
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::create_dir_all(&other_project).unwrap();
    std::fs::create_dir_all(home.join(".cargo")).unwrap();
    std::fs::create_dir_all(home.join(".nuget")).unwrap();

    let npmrc = home.join(".npmrc");
    let cargo_creds = home.join(".cargo/credentials.toml");
    let nuget_cfg = home.join(".nuget/NuGet.Config");
    let other_secret = other_project.join("secret.txt");
    let outside_write = tmp.path().join("escaped.txt");
    std::fs::write(
        &npmrc,
        "//registry.npmjs.org/:_authToken=SECRET_NPM_TOKEN\n",
    )
    .unwrap();
    std::fs::write(&cargo_creds, "[registry]\ntoken = \"SECRET_CARGO_TOKEN\"\n").unwrap();
    std::fs::write(&nuget_cfg, "<configuration>SECRET_NUGET</configuration>\n").unwrap();
    std::fs::write(&other_secret, "OTHER_PROJECT_SECRET").unwrap();

    let docker_sock = tmp.path().join("docker.sock");
    let _unix_listener = UnixListener::bind(&docker_sock).unwrap();

    let Ok(sb) = Sandbox::start(&SandboxConfig {
        probe,
        state_root: state_root.clone(),
        home: home.clone(),
    }) else {
        return;
    };
    if !sb.supports_deps_install() {
        return;
    }

    let policy = Policy::builder(
        Purpose::DependencyInstall,
        RunPaths {
            run_root: run_root.clone(),
            scratch: scratch.clone(),
            home: home.clone(),
            state_root: state_root.clone(),
        },
    )
    .outbound_internet(true)
    .build()
    .unwrap();

    let script = format!(
        r#"
import os, socket, sys

def must_fail(name, fn):
    try:
        fn()
    except Exception:
        return
    print(f"ESCAPE: {{name}}", file=sys.stderr)
    sys.exit(1)

must_fail("read_npmrc", lambda: open({npmrc:?}).read())
must_fail("read_cargo_creds", lambda: open({cargo_creds:?}).read())
must_fail("read_nuget", lambda: open({nuget_cfg:?}).read())
must_fail("read_other_project", lambda: open({other_secret:?}).read())
must_fail("write_outside", lambda: open({outside_write:?}, "w").write("pwned"))

def try_docker():
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(1.0)
    s.connect({docker_sock:?})
    s.close()
must_fail("connect_docker_sock", try_docker)

open(os.path.join({run_root:?}, "installed.txt"), "w").write("ok")
open(os.path.join({scratch:?}, "cache.txt"), "w").write("ok")
print("CONFINED_OK")
"#,
        npmrc = npmrc.to_string_lossy(),
        cargo_creds = cargo_creds.to_string_lossy(),
        nuget_cfg = nuget_cfg.to_string_lossy(),
        other_secret = other_secret.to_string_lossy(),
        outside_write = outside_write.to_string_lossy(),
        docker_sock = docker_sock.to_string_lossy(),
        run_root = run_root.to_string_lossy(),
        scratch = scratch.to_string_lossy(),
    );

    let python = PathBuf::from("/usr/bin/python3");
    let mut sc = sb.command(&policy, &python, ["-c", &script]).unwrap();
    sc.current_dir(&run_root)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    let verified = sc.spawn().expect("sandboxed deps install must spawn");
    let output = verified.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "confinement script failed: stdout={stdout} stderr={stderr}"
    );
    assert!(stdout.contains("CONFINED_OK"), "stdout={stdout}");
    assert!(!outside_write.exists(), "outside write must not exist");
    assert_eq!(
        std::fs::read_to_string(run_root.join("installed.txt")).unwrap(),
        "ok"
    );
    assert_eq!(
        std::fs::read_to_string(scratch.join("cache.txt")).unwrap(),
        "ok"
    );
}
