//! The real Claude Code, installed the official way on a Windows runner, found by the built
//! `tammad` started the way Desktop starts it from the Start menu: a bare environment whose
//! `PATH` holds only the system folders, never the folder Claude Code is in. Run explicitly by
//! the "Provider detection (Windows)" job after it installs Claude Code (`CLAUDE_INSTALL_DIR`
//! names the folder the installer used).
//!
//! It checks what the person sees: Settings' check by tool and by account finds `claude` and
//! reads its version (each runs `claude --version` through [`launch_target`], as every
//! program Tamma starts does), and the Claude driver's own start (resolve, then run with an
//! empty environment plus the account's) runs `claude --version`.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_core::UserSessionAuth;
use tamma_providers::detect::launch_target;
use tammad::Client;

/// What Explorer hands a program it starts, without the person's tool folders: Windows' own
/// variables and the person's folders. Nothing else from the runner (its `PATH`, its npm
/// prefix) reaches the daemon.
const START_MENU_VARS: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMPUTERNAME",
    "ComSpec",
    "CommonProgramFiles",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "PUBLIC",
    "SystemDrive",
    "SystemRoot",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "windir",
];

/// A long secret only this test and its daemon know (Desktop's per-launch capability).
const SESSION: &str = "startmenutestsessioncapability0123456789abcdef";

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var("CLAUDE_INSTALL_DIR").expect("CLAUDE_INSTALL_DIR"))
}

fn lower(p: &Path) -> String {
    p.display().to_string().to_ascii_lowercase()
}

/// The environment of an app started from the Start menu before Claude Code's folder was on
/// `PATH`: only the system folders.
fn start_menu_env() -> Vec<(String, String)> {
    let root = std::env::var("SystemRoot").unwrap();
    let path = format!(
        r"{root}\system32;{root};{root}\System32\Wbem;{root}\System32\WindowsPowerShell\v1.0\"
    );
    assert!(
        !path.to_ascii_lowercase().contains(&lower(&install_dir())),
        "the PATH must not name the install folder"
    );
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| START_MENU_VARS.iter().any(|v| v.eq_ignore_ascii_case(k)))
        .collect();
    env.push(("PATH".into(), path));
    env
}

/// Stops the daemon and prints its log (tool lookups and detection) when the test ends.
struct Daemon {
    child: Child,
    home: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let log = self.home.path().join("logs").join("tammad.jsonl");
        if let Ok(text) = std::fs::read_to_string(&log) {
            for line in text.lines().filter(|l| {
                l.contains("tool found")
                    || l.contains("tool not found")
                    || l.contains("tool PATH")
                    || l.contains("provider lookup")
            }) {
                println!("tammad log: {line}");
            }
        }
    }
}

/// Starts the built `tammad` with only `env`, as Desktop does (`--user-session-stdin`), and
/// connects as Desktop.
async fn start(env: &[(String, String)]) -> (Daemon, Client) {
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tammad"))
        .args(["run", "--user-session-stdin", "--home"])
        .arg(home.path())
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(SESSION.as_bytes())
        .unwrap();
    let daemon = Daemon { child, home };
    let root = tamma_core::StateRoot::open(daemon.home.path()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(info) = tammad::lock::read_pid_info(&root) {
            let auth = UserSessionAuth::Capability {
                secret: SESSION.into(),
            };
            if let Ok(Ok(client)) = tokio::time::timeout(
                Duration::from_secs(2),
                Client::connect_with_user_session(&info.endpoint, "tamma-desktop", auth),
            )
            .await
            {
                return (daemon, client);
            }
        }
        assert!(Instant::now() < deadline, "tammad never answered");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `detection` found `claude` in the install folder and read its version.
fn assert_found(what: &str, detection: &Value) {
    println!("{what}: {detection}");
    assert_eq!(detection["installed"], true, "{what}: {detection}");
    let path = detection["binary_path"].as_str().expect("a path");
    assert!(
        lower(Path::new(path)).starts_with(&lower(&install_dir())),
        "{what}: found {path}, not in {}",
        install_dir().display()
    );
    let version = detection["version"].as_str().expect("a version");
    assert!(
        version.chars().next().is_some_and(|c| c.is_ascii_digit()),
        "{what}: version {version}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Claude Code installed by the Windows CI job"]
async fn claude_is_found_and_runs_from_a_start_menu_environment() {
    let env = start_menu_env();
    let (_daemon, mut c) = start(&env).await;

    // Settings checks the tool before any account exists...
    let by_tool = c
        .call("provider.detect", json!({"driver": "claudeAgent"}))
        .await
        .unwrap();
    assert_found("by tool", &by_tool);

    // ...and each account (its own restricted environment).
    c.call(
        "provider.account.register",
        json!({"instance_id": "win", "driver": "claudeAgent"}),
    )
    .await
    .unwrap();
    let by_account = c
        .call("provider.detect", json!({"instance_id": "win"}))
        .await
        .unwrap();
    assert_found("by account", &by_account);

    // The Claude driver's start: the program resolved, an npm `.cmd` replaced by what it runs,
    // then started from an empty environment plus the account's. The daemon's `PATH` is the
    // registry's; the folder Claude Code is in comes from the registry or the install folders.
    let mut launch_env = env.clone();
    let registry_path =
        tamma_core::tool_path::registry_path(&tamma_core::tool_path::SystemRegistry, &|k| {
            env.iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.clone())
        });
    if let Some(p) = registry_path {
        launch_env.retain(|(k, _)| !k.eq_ignore_ascii_case("PATH"));
        launch_env.push(("PATH".into(), p));
    }
    let (program, args) =
        launch_target("claude", &["--version".to_owned()], &launch_env, true).unwrap();
    println!("driver start: {} {:?}", program.display(), args);
    let out = Command::new(&program)
        .args(&args)
        .env_clear()
        .envs(launch_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    println!("driver start: {} {stdout}", out.status);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(by_tool["version"].as_str().unwrap()),
        "{stdout}"
    );
}
