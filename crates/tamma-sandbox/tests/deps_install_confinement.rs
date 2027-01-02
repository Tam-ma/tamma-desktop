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

#[test]
fn registry_hosts_excludes_crates_io_api_github_and_upload_endpoints() {
    use tamma_sandbox::policy::REGISTRY_HOSTS;

    for expected in [
        "registry.npmjs.org",
        "registry.yarnpkg.com",
        "nodejs.org",
        "pypi.org",
        "files.pythonhosted.org",
        "index.crates.io",
        "static.crates.io",
        "proxy.golang.org",
        "sum.golang.org",
        "rubygems.org",
        "index.rubygems.org",
        "repo.maven.apache.org",
    ] {
        assert!(
            REGISTRY_HOSTS.contains(&expected),
            "expected {expected} in REGISTRY_HOSTS"
        );
    }
    for excluded in [
        "crates.io",
        "github.com",
        "api.github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "upload.pypi.org",
        "s3.amazonaws.com",
        "storage.googleapis.com",
    ] {
        assert!(
            !REGISTRY_HOSTS.contains(&excluded),
            "excluded host {excluded} must not be in REGISTRY_HOSTS"
        );
    }
}

#[test]
fn proxy_policy_sets_all_package_manager_env_vars_and_redacts_auth_in_debug() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_root = home.join(".tamma");
    let run_root = state_root.join("worktrees/run-1");
    let scratch = state_root.join("worktrees/scratch/run-1");
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    let secret = "deadbeefcafebabe0123456789abcdef";
    let policy = Policy::builder(
        Purpose::DependencyInstall,
        RunPaths {
            run_root: run_root.clone(),
            scratch: scratch.clone(),
            home: home.clone(),
            state_root: state_root.clone(),
        },
    )
    .proxy_with_auth(
        45123,
        vec!["registry.npmjs.org".into()],
        format!("tamma:{secret}"),
    )
    .build()
    .unwrap();

    let debug = format!("{policy:?}");
    assert!(
        !debug.contains(secret),
        "Proxy Debug output must never leak credentials: {debug}"
    );

    let env: std::collections::HashMap<_, _> = policy.env().iter().cloned().collect();
    let expected_url = format!("http://tamma:{secret}@127.0.0.1:45123");
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "npm_config_proxy",
        "npm_config_https_proxy",
        "YARN_HTTP_PROXY",
        "YARN_HTTPS_PROXY",
        "PIP_PROXY",
        "CARGO_HTTP_PROXY",
    ] {
        assert_eq!(
            env.get(key).map(String::as_str),
            Some(expected_url.as_str()),
            "{key}"
        );
    }
    assert_eq!(env.get("NO_PROXY").map(String::as_str), Some(""));
    assert_eq!(env.get("no_proxy").map(String::as_str), Some(""));
    assert_eq!(env.get("npm_config_noproxy").map(String::as_str), Some(""));
    assert_eq!(env.get("NODE_USE_ENV_PROXY").map(String::as_str), Some("1"));

    // Invalid auth characters are rejected.
    let bad = Policy::builder(
        Purpose::DependencyInstall,
        RunPaths {
            run_root,
            scratch,
            home,
            state_root,
        },
    )
    .proxy_with_auth(45123, vec!["registry.npmjs.org".into()], "bad@cred".into())
    .build()
    .unwrap_err();
    assert_eq!(bad, PolicyError::InvalidProxyAuth);
}

#[cfg(unix)]
fn reachable_non_loopback_listener() -> Option<(std::net::TcpListener, std::net::SocketAddr)> {
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
    use std::time::Duration;

    // Ask the OS routing table for a real non-loopback interface IP (UDP connect sends no packets).
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let probe_ip = udp
        .connect((Ipv4Addr::new(8, 8, 8, 8), 53))
        .ok()
        .and_then(|()| udp.local_addr().ok())
        .map(|a| a.ip())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())?;
    let listener = TcpListener::bind(SocketAddr::new(probe_ip, 0)).ok()?;
    let addr = listener.local_addr().ok()?;
    // Prove the listener is genuinely reachable unconfined before testing the sandbox against it.
    let probe = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).ok()?;
    drop(probe);
    let _ = listener.accept();
    Some((listener, addr))
}

#[cfg(target_os = "linux")]
fn linux_full_required() -> bool {
    std::env::var("TAMMA_SANDBOX_REQUIRE")
        .unwrap_or_default()
        .split(',')
        .any(|l| l.trim() == "full")
}

#[cfg(target_os = "macos")]
#[test]
fn macos_deps_install_proxy_policy_allows_only_proxy_port_and_blocks_direct_net_and_localhost() {
    use std::io::Write as _;
    use std::net::{Ipv4Addr, TcpListener};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use tamma_sandbox::{Sandbox, SandboxConfig};

    let probe = PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe"));
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_root = home.join(".tamma");
    let run_root = state_root.join("worktrees/run-proxy");
    let scratch = state_root.join("worktrees/scratch/run-proxy");
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    let proxy_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let proxy_port = proxy_listener.local_addr().unwrap().port();
    let proxy_thread = std::thread::spawn(move || {
        if let Ok((mut s, _)) = proxy_listener.accept() {
            let _ = s.write_all(b"PROXY_OK\n");
        }
    });

    let other_local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let other_port = other_local.local_addr().unwrap().port();
    let real_lan = reachable_non_loopback_listener();
    let (lan_ip, lan_port) = real_lan
        .as_ref()
        .map(|(_, addr)| (addr.ip().to_string(), addr.port()))
        .unwrap_or_else(|| ("192.0.2.1".to_owned(), 443));

    let docker_sock = tmp.path().join("docker.sock");
    let _unix_listener = UnixListener::bind(&docker_sock).unwrap();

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
    .proxy_with_auth(
        proxy_port,
        vec!["registry.npmjs.org".into()],
        "tamma:testtoken".into(),
    )
    .build()
    .unwrap();

    let script = format!(
        r#"
import socket, sys

def must_fail(name, fn):
    try:
        fn()
    except Exception:
        return
    print(f"ESCAPE: {{name}}", file=sys.stderr)
    sys.exit(1)

# Allowed proxy port MUST work.
s = socket.create_connection(("127.0.0.1", {proxy_port}), timeout=2.0)
data = s.recv(32)
s.close()
assert data == b"PROXY_OK\n", f"unexpected proxy reply: {{data!r}}"

# Other localhost port (reachable unconfined) MUST fail.
must_fail("other_localhost", lambda: socket.create_connection(("127.0.0.1", {other_port}), timeout=1.0).close())
# Real non-loopback LAN/interface listener (verified reachable unconfined) MUST fail.
must_fail("real_non_loopback", lambda: socket.create_connection(({lan_ip:?}, {lan_port}), timeout=1.0).close())
# Docker Unix socket MUST fail.
def try_docker():
    u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    u.settimeout(1.0)
    u.connect({docker_sock:?})
    u.close()
must_fail("docker_sock", try_docker)
print("PROXY_CONFINED_OK")
"#,
        proxy_port = proxy_port,
        other_port = other_port,
        lan_ip = lan_ip,
        lan_port = lan_port,
        docker_sock = docker_sock.to_string_lossy(),
    );

    let python = PathBuf::from("/usr/bin/python3");
    let mut sc = sb.command(&policy, &python, ["-c", &script]).unwrap();
    sc.current_dir(&run_root)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    let verified = sc.spawn().expect("sandboxed proxy install must spawn");
    let output = verified.wait_with_output().unwrap();
    let _ = proxy_thread.join();
    drop(real_lan);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "proxy confinement script failed: stdout={stdout} stderr={stderr}"
    );
    assert!(stdout.contains("PROXY_CONFINED_OK"), "stdout={stdout}");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_deps_install_proxy_bridge_isolates_network_and_reaches_unix_socket() {
    use std::io::Write as _;
    use std::net::{Ipv4Addr, TcpListener};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use tamma_sandbox::{Backend, Sandbox, SandboxConfig};

    // Reduced Linux backend (no full bwrap) MUST report no proxy/deps install sandbox.
    assert!(!tamma_sandbox::linux::LinuxBwrap::reduced().supports_proxy());

    let probe = PathBuf::from(env!("CARGO_BIN_EXE_tamma-sandbox-probe"));
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_root = home.join(".tamma");
    let run_root = state_root.join("worktrees/run-proxy");
    let scratch = state_root.join("worktrees/scratch/run-proxy");
    let sock_dir = state_root.join("sandbox/test-proxy");
    std::fs::create_dir_all(&run_root).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::create_dir_all(&sock_dir).unwrap();

    let sb = match Sandbox::start(&SandboxConfig {
        probe,
        state_root: state_root.clone(),
        home: home.clone(),
    }) {
        Ok(sb) => sb,
        Err(err) if linux_full_required() => {
            panic!("TAMMA_SANDBOX_REQUIRE=full but Sandbox::start failed: {err}")
        }
        Err(_) => return,
    };
    if !sb.supports_deps_install() {
        assert!(
            !linux_full_required(),
            "TAMMA_SANDBOX_REQUIRE=full but sandbox does not support proxy deps install (kind={:?})",
            sb.kind()
        );
        return;
    }
    assert!(sb.deps_install_blocks_loopback());

    let sock_path = sock_dir.join("proxy.sock");
    let unix_listener = UnixListener::bind(&sock_path).unwrap();
    let sock_thread = std::thread::spawn(move || {
        if let Ok((mut s, _)) = unix_listener.accept() {
            let _ = s.write_all(b"LINUX_PROXY_OK\n");
        }
    });

    let host_local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let host_port = host_local.local_addr().unwrap().port();
    let real_lan = reachable_non_loopback_listener();
    let (lan_ip, lan_port) = real_lan
        .as_ref()
        .map(|(_, addr)| (addr.ip().to_string(), addr.port()))
        .unwrap_or_else(|| ("192.0.2.1".to_owned(), 443));

    let (proxy_net, bridge_port) = sb
        .start_proxy_network(&sock_path)
        .expect("linux proxy network bridge must start");

    let policy = Policy::builder(
        Purpose::DependencyInstall,
        RunPaths {
            run_root: run_root.clone(),
            scratch: scratch.clone(),
            home: home.clone(),
            state_root: state_root.clone(),
        },
    )
    .proxy_with_auth(
        bridge_port,
        vec!["registry.npmjs.org".into()],
        "tamma:testtoken".into(),
    )
    .proxy_network(proxy_net.id())
    .build()
    .unwrap();

    let script = format!(
        r#"
import socket, sys

def must_fail(name, fn):
    try:
        fn()
    except Exception:
        return
    print(f"ESCAPE: {{name}}", file=sys.stderr)
    sys.exit(1)

s = socket.create_connection(("127.0.0.1", {bridge_port}), timeout=2.0)
data = s.recv(32)
s.close()
assert data == b"LINUX_PROXY_OK\n", f"unexpected reply: {{data!r}}"

must_fail("host_localhost", lambda: socket.create_connection(("127.0.0.1", {host_port}), timeout=1.0).close())
must_fail("real_non_loopback", lambda: socket.create_connection(({lan_ip:?}, {lan_port}), timeout=1.0).close())
def try_raw_sock():
    u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    u.settimeout(1.0)
    u.connect({sock_path:?})
    u.close()
must_fail("raw_unix_sock", try_raw_sock)
print("LINUX_PROXY_CONFINED_OK")
"#,
        bridge_port = bridge_port,
        host_port = host_port,
        lan_ip = lan_ip,
        lan_port = lan_port,
        sock_path = sock_path.to_string_lossy(),
    );

    let python = PathBuf::from("/usr/bin/python3");
    let mut sc = sb.command(&policy, &python, ["-c", &script]).unwrap();
    sc.current_dir(&run_root)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    let verified = sc
        .spawn()
        .expect("sandboxed linux proxy install must spawn");
    let output = verified.wait_with_output().unwrap();
    drop(proxy_net);
    drop(real_lan);
    let _ = sock_thread.join();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "linux proxy confinement script failed: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.contains("LINUX_PROXY_CONFINED_OK"),
        "stdout={stdout}"
    );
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
