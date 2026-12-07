//! **Install** for real on a Windows runner: the built `tammad`, started the way Desktop starts
//! it from the Start menu (a bare environment whose `PATH` holds only the system folders), runs
//! the provider's official install command through `provider.cli.install` (fetched from the
//! provider's own site at that moment), and afterwards finds the tool by itself. Run explicitly
//! by the "Provider install (Windows)" job, one provider per run (`INSTALL_DRIVER`).
#![allow(clippy::disallowed_types)]
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_core::UserSessionAuth;
use tammad::Client;

/// What Explorer hands a program it starts: Windows' own variables and the person's folders.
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

/// Desktop's per-launch capability for this test's daemon.
const SESSION: &str = "installtestsessioncapability0123456789abcdefgh";

fn start_menu_env() -> Vec<(String, String)> {
    let root = std::env::var("SystemRoot").unwrap();
    let path = format!(
        r"{root}\system32;{root};{root}\System32\Wbem;{root}\System32\WindowsPowerShell\v1.0\"
    );
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| START_MENU_VARS.iter().any(|v| v.eq_ignore_ascii_case(k)))
        .collect();
    env.push(("PATH".into(), path));
    env
}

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
                    || l.contains("install")
            }) {
                println!("tammad log: {line}");
            }
        }
    }
}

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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "installs a real provider tool; run by the Windows CI job"]
async fn install_runs_the_official_command_and_the_tool_is_found_afterwards() {
    let driver = std::env::var("INSTALL_DRIVER").expect("INSTALL_DRIVER");
    let (_daemon, mut c) = start(&start_menu_env()).await;

    let before = c
        .call("provider.detect", json!({"driver": driver}))
        .await
        .unwrap();
    assert_eq!(before["installed"], false, "already installed: {before}");

    let plan = c
        .call("provider.cli.install.plan", json!({"driver": driver}))
        .await
        .unwrap();
    println!("plan: {plan}");
    assert!(plan.get("missing").is_none(), "{plan}");
    // The automation tutorial isn't finished here, so the dial asks: the person confirms.
    assert_eq!(plan["governance"]["decision"], "ask", "{plan}");

    let refused = c
        .call("provider.cli.install", json!({"driver": driver}))
        .await;
    assert!(refused.is_err(), "ran without the person's confirmation");

    // GitHub's Windows runners run as an administrator, so the installer would too: Tamma
    // refuses until the person says yes to that as well, then runs it.
    // The token is read directly, so this holds however the runner is locked down.
    assert_eq!(plan["elevated"], true, "{plan}");
    let err = c
        .call(
            "provider.cli.install",
            json!({"driver": driver, "confirmed": true}),
        )
        .await
        .expect_err("ran elevated without asking");
    assert!(format!("{err:?}").contains("elevation"), "{err:?}");

    let started = c
        .call(
            "provider.cli.install",
            json!({"driver": driver, "confirmed": true, "allow_elevation": true}),
        )
        .await
        .unwrap();
    assert_eq!(started["command"], plan["command"]);
    assert_eq!(started["argv"], plan["argv"]);
    let id = started["terminal"]["terminal_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Watch the installer as the person would. A y/n question ("[y/N]" or "[Y/n]") is answered
    // with an explicit "n": Enter would take a "[Y/n]" default, which is yes, and this test must
    // never accept anything for the person.
    let mut cursor: Option<Value> = None;
    let mut output = String::new();
    let mut answered = 0usize;
    let mut fence: Option<u64> = None;
    let mut frame = 0u64;
    let deadline = Instant::now() + Duration::from_secs(600);
    let exit = loop {
        let mut req = json!({"terminal_id": id, "max_bytes": 65536});
        if let Some(cur) = &cursor {
            req["cursor"] = cur.clone();
        }
        let page = c.call("pty.read", req).await.unwrap();
        let bytes = tamma_pty::b64::decode(page["data"].as_str().unwrap_or("")).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        print!("{text}");
        output.push_str(&text);
        cursor = Some(json!({"epoch": page["epoch"], "offset": page["next"]}));
        let lower = output.to_ascii_lowercase();
        if lower.matches("[y/n]").count() > answered {
            answered += 1;
            if fence.is_none() {
                let g = c
                    .call(
                        "pty.lease.acquire",
                        json!({"terminal_id": id, "takeover": true}),
                    )
                    .await
                    .unwrap();
                fence = g["fence"].as_u64();
            }
            frame += 1;
            c.call(
                "pty.write",
                json!({"terminal_id": id, "fence": fence, "frame": frame, "data": "n\r"}),
            )
            .await
            .unwrap();
        }
        let list = c.call("pty.list", json!({})).await.unwrap();
        let term = list["terminals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["terminal_id"] == id.as_str())
            .cloned()
            .unwrap();
        if term["exit"].is_object() && page["more"] != true {
            break term["exit"].clone();
        }
        assert!(
            Instant::now() < deadline,
            "the installer didn't finish in time"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    println!("\ninstaller exit: {exit}");
    assert_eq!(exit["code"], 0, "the installer failed");

    // As Settings does after Install: read the tool PATH again, then detect.
    c.call("provider.tools.refresh", json!({"force": true}))
        .await
        .unwrap();
    let after = c
        .call("provider.detect", json!({"driver": driver}))
        .await
        .unwrap();
    println!("after: {after}");
    assert_eq!(after["installed"], true, "{after}");
    let version = after["version"].as_str().unwrap_or_default();
    assert!(
        version.chars().next().is_some_and(|ch| ch.is_ascii_digit()),
        "version {version:?}: {after}"
    );
}
