//! Starting the built `tammad` the way Desktop starts it from the Start menu, for the Windows
//! tests that check real installed programs: a cleared environment holding only what Explorer
//! hands a program (Windows' own variables and the person's folders) and a `PATH` of the
//! system folders only. Nothing from the CI job (its `PATH`, setup-node's `node`, its npm
//! prefix) reaches the daemon; the daemon reads the registry's `PATH` itself, as it does for a
//! person, and adds the install folders it knows.
//!
//! Each test that uses it is `#![cfg(windows)]` and includes it with `mod start_menu;`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tamma_core::UserSessionAuth;
use tammad::Client;

/// What Explorer hands a program it starts, without the person's tool folders.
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

/// A long secret only the test and its daemon know (Desktop's per-launch capability).
const SESSION: &str = "startmenutestsessioncapability0123456789abcdef";

/// A folder as Windows compares it: separators as `\`, no quotes, spaces or trailing
/// separators, case-insensitive.
pub fn folder_key(p: &str) -> String {
    p.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// `a` (a `PATH` entry) names the folder `b`.
pub fn same_folder(a: &str, b: &Path) -> bool {
    folder_key(a) == folder_key(&b.to_string_lossy())
}

/// `path` is inside the folder `dir`, compared as [`folder_key`] does.
pub fn is_under(path: &Path, dir: &Path) -> bool {
    let dir = folder_key(&dir.to_string_lossy());
    folder_key(&path.to_string_lossy())
        .strip_prefix(&dir)
        .is_some_and(|rest| rest.starts_with('\\'))
}

/// The environment of an app started from the Start menu before the program's folder was on
/// `PATH`: only the system folders.
pub fn start_menu_env(install_dir: &Path) -> Vec<(String, String)> {
    let root = std::env::var("SystemRoot").unwrap();
    let path = format!(
        r"{root}\system32;{root};{root}\System32\Wbem;{root}\System32\WindowsPowerShell\v1.0\"
    );
    assert!(
        !path.split(';').any(|e| same_folder(e, install_dir)),
        "the PATH must not name the install folder"
    );
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| START_MENU_VARS.iter().any(|v| v.eq_ignore_ascii_case(k)))
        .collect();
    env.push(("PATH".into(), path));
    env
}

/// The built `tammad`, stopped when the test ends, which then prints its tool lookups.
pub struct Daemon {
    child: Child,
    home: tempfile::TempDir,
}

impl Daemon {
    /// The daemon's log entries so far whose message is `message`.
    pub fn log_entries(&self, message: &str) -> Vec<Value> {
        let log = self.home.path().join("logs").join("tammad.jsonl");
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|l| l["fields"]["message"] == message)
            .collect()
    }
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
pub async fn start(env: &[(String, String)]) -> (Daemon, Client) {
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
