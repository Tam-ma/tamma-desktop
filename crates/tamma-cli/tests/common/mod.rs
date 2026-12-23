#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};
use tamma_core::{CommandId, StateRoot};
use tammad::{Client, DaemonConfig, RunningDaemon};

/// A temporary state root. Unix socket paths are limited to ~104 bytes, so keep it short.
#[derive(Debug)]
pub struct Home {
    pub dir: tempfile::TempDir,
    pub root: StateRoot,
}

impl Drop for Home {
    /// The fake programs' folder beside this one (`Home::tools`) goes too.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.tools_path());
    }
}

impl Home {
    fn tools_path(&self) -> std::path::PathBuf {
        let mut name = self
            .dir
            .path()
            .file_name()
            .unwrap_or_default()
            .to_os_string();
        name.push("-tools");
        self.dir.path().with_file_name(name)
    }

    /// A folder for fake programs beside this Tamma folder, never inside it (Tamma doesn't run
    /// programs from its own folder). Removed with this `Home`.
    pub fn tools(&self) -> std::path::PathBuf {
        let tools = self.tools_path();
        std::fs::create_dir_all(&tools).unwrap();
        tools
    }

    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("tc").tempdir().unwrap();
        let root = StateRoot::open(dir.path()).unwrap();
        // Most tests are about what runs: start with the automation tutorial finished.
        tamma_workflows::tutorial::testing::seed_finished(&root.path().join("workflows")).unwrap();
        // With no downloaded prompt store, the roles need prompts to run stages.
        tamma_workflows::role_prompts::testing::seed_system_prompts(root.path()).unwrap();
        Home { dir, root }
    }

    pub fn path(&self) -> &Path {
        self.root.path()
    }

    /// Starts an in-process daemon on this root.
    pub async fn start(&self) -> RunningDaemon {
        tammad::start(DaemonConfig::new(self.root.clone()))
            .await
            .unwrap()
    }
}

/// Builds a `tamma` invocation pinned to `home`, with auto-bootstrap disabled by default.
pub fn tamma_cmd(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tamma"));
    cmd.arg("--home")
        .arg(home)
        .args(args)
        .env_remove("TAMMA_HOME")
        .env_remove("TAMMA_DAEMON_BIN")
        .env_remove(tamma_core::AGENT_SESSION_ENV)
        .env("TAMMA_NO_BOOTSTRAP", "1")
        // A test that bootstraps starts a debug-build daemon, often beside many other tests:
        // it may take longer than the 10 s a person's cold start gets.
        .env(tamma_cli::session::BOOTSTRAP_TIMEOUT_ENV, "60")
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1");
    cmd
}

/// Runs `tamma` to completion (blocking).
pub fn tamma(home: &Path, args: &[&str]) -> Output {
    tamma_cmd(home, args).output().unwrap()
}

/// Runs `tamma` off the async runtime so an in-process daemon keeps serving.
pub async fn tamma_async(home: &Path, args: &[&str]) -> Output {
    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        tamma(&home, &refs)
    })
    .await
    .unwrap()
}

pub fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

pub fn stdout_json(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON object ({e}):\n{text}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

pub async fn client(daemon: &RunningDaemon) -> Client {
    Client::connect_with_user_session(
        daemon.endpoint(),
        "test",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap()
}

/// Runs `tamma` attached to a real PTY (controlling terminal), sends `input` after the prompt
/// appears (or immediately if `wait_for` is empty), and returns `(exit_code, combined_output)`.
pub async fn tamma_pty_async(
    home: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    wait_for: &str,
    input: &str,
) -> (u32, String) {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::io::{Read, Write};

    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let extra_env: Vec<(String, String)> = extra_env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let wait_for = wait_for.to_owned();
    let input = input.to_owned();

    tokio::task::spawn_blocking(move || {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 24,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_tamma"));
        cmd.env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1");
        cmd.arg("--home");
        cmd.arg(&home);
        for a in &args {
            cmd.arg(a);
        }
        cmd.env_remove("TAMMA_HOME");
        cmd.env_remove("TAMMA_DAEMON_BIN");
        cmd.env_remove(tamma_core::AGENT_SESSION_ENV);
        cmd.env("TAMMA_NO_BOOTSTRAP", "1");
        for (k, v) in &extra_env {
            cmd.env(k, v);
        }
        let mut child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut writer = pair.master.take_writer().unwrap();

        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let read_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut full = Vec::new();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        full.extend_from_slice(&buf[..n]);
                        let _ = tx.send(buf[..n].to_vec());
                    }
                }
            }
            full
        });

        let mut acc = String::new();
        let mut sent = false;
        if wait_for.is_empty() && !input.is_empty() {
            let _ = writer.write_all(input.as_bytes());
            let _ = writer.flush();
            sent = true;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !sent && std::time::Instant::now() < deadline {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(chunk) => {
                    acc.push_str(&String::from_utf8_lossy(&chunk));
                    if acc.contains(&wait_for) {
                        if !input.is_empty() {
                            let _ = writer.write_all(input.as_bytes());
                            let _ = writer.flush();
                        }
                        sent = true;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(writer);
        let status = child.wait().unwrap();
        drop(pair.master);
        let raw = read_thread.join().unwrap_or_default();
        (
            status.exit_code(),
            String::from_utf8_lossy(&raw).into_owned(),
        )
    })
    .await
    .unwrap()
}

/// Extracts the JSON object emitted on stdout by a `--json` command run inside a PTY.
pub fn pty_json(output: &str) -> Value {
    for line in output.lines().rev() {
        let trimmed = line.trim();
        if let Some(idx) = trimmed.find('{') {
            if trimmed.ends_with('}') {
                if let Ok(v) = serde_json::from_str::<Value>(&trimmed[idx..]) {
                    return v;
                }
            }
        }
    }
    panic!("no JSON object found in PTY output:\n{output}");
}

/// Commits one event through `command.submit`.
pub async fn submit(c: &mut Client, ty: &str, payload: Value, tags: Value) -> Value {
    c.call(
        "command.submit",
        json!({
            "command_id": CommandId::generate().to_string(),
            "events": [{"type": ty, "payload": payload, "tags": tags}],
        }),
    )
    .await
    .unwrap()
}

fn wf_tag(wf: &str) -> Value {
    json!([{"key": "workflowId", "value": wf}])
}

/// A small realistic world: a project, two workflows, one resolved and one pending decision,
/// a provider account with a usage window, and a stream of workflow log events.
pub async fn seed(c: &mut Client) {
    submit(
        c,
        "PROJECT.REGISTER.COMPLETED",
        json!({"project_id": "p1", "name": "tamma-desktop"}),
        json!([]),
    )
    .await;
    submit(
        c,
        "WORKFLOW.START.COMPLETED",
        json!({"workflow_id": "wf-1", "status": "running", "title": "Fix retry loop"}),
        wf_tag("wf-1"),
    )
    .await;
    submit(
        c,
        "WORKFLOW.START.COMPLETED",
        json!({"workflow_id": "wf-2", "status": "waiting", "title": "Docs"}),
        wf_tag("wf-2"),
    )
    .await;
    submit(
        c,
        "APPROVAL.REQUEST.PENDING",
        json!({"approval_id": "ap-0", "workflow_id": "wf-2", "title": "Old plan"}),
        wf_tag("wf-2"),
    )
    .await;
    submit(
        c,
        "APPROVAL.RESPOND.COMPLETED",
        json!({"approval_id": "ap-0", "status": "approved"}),
        wf_tag("wf-2"),
    )
    .await;
    submit(
        c,
        "APPROVAL.REQUEST.PENDING",
        json!({"approval_id": "ap-1", "workflow_id": "wf-1", "title": "Merge PR #12"}),
        wf_tag("wf-1"),
    )
    .await;
    submit(
        c,
        "PROVIDER.REGISTER.COMPLETED",
        json!({
            "provider_instance_id": "claude_work",
            "provider": "claude",
            "label": "Work",
            "status": "healthy",
            "access_token": "super-secret-value-123",
        }),
        json!([{"key": "providerInstanceId", "value": "claude_work"}]),
    )
    .await;
    submit(
        c,
        "USAGE.WINDOW.UPDATED",
        json!({"window_id": "claude_work:weekly", "provider_instance_id": "claude_work",
               "window": "weekly", "used_pct": 42}),
        json!([]),
    )
    .await;
    for i in 0..3 {
        submit(
            c,
            "WORKFLOW.STEP.COMPLETED",
            json!({"workflow_id": "wf-1", "status": "running", "message": format!("step {i}")}),
            wf_tag("wf-1"),
        )
        .await;
    }
}

/// Writes `input` to a command's stdin, then closes it. A command that refuses before it reads
/// its stdin may already have exited, so a broken pipe is expected; anything else fails.
pub fn give_stdin(mut stdin: std::process::ChildStdin, input: &[u8]) {
    use std::io::Write as _;
    match stdin.write_all(input) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => panic!("stdin: {e}"),
        _ => {}
    }
}
