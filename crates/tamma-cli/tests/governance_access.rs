//! End-to-end CLI & provider-turn security tests for automation-level / governance changes.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, code, stdout_json, tamma_async, tamma_cmd, tamma_pty_async, Home};
use serde_json::{json, Value};
use std::io::Write as _;
use std::process::Stdio;
use tamma_cli::governance::{CODE_AGENT_FORBIDDEN, CODE_CONFIRMATION_DECLINED, CODE_TTY_REQUIRED};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_without_tty_and_piped_yes_are_refused_while_readonly_keeps_working() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;

    // Non-TTY `tamma dial 100` is refused with GOVERNANCE.TTY_REQUIRED.
    let out = tamma_async(home.path(), &["dial", "100", "--json"]).await;
    assert_eq!(code(&out), 9, "{}", String::from_utf8_lossy(&out.stdout));
    let v = stdout_json(&out);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["daemonCode"], CODE_TTY_REQUIRED);

    // Piped stdin (`echo y | tamma dial 100`) is ALSO refused.
    let home_path = home.path().to_path_buf();
    let piped = tokio::task::spawn_blocking(move || {
        let mut child = tamma_cmd(&home_path, &["dial", "100", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"y\n").unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(code(&piped), 9);
    assert_eq!(
        stdout_json(&piped)["error"]["daemonCode"],
        CODE_TTY_REQUIRED
    );

    // Non-TTY `tamma config set` and `tamma inbox approve` are also refused.
    let cfg = tamma_async(
        home.path(),
        &["config", "set", "decisions.consent", "true", "--json"],
    )
    .await;
    assert_eq!(code(&cfg), 9);
    assert_eq!(stdout_json(&cfg)["error"]["daemonCode"], CODE_TTY_REQUIRED);

    // Dial stays unchanged.
    assert_eq!(
        c.call("governance.dial.get", json!({})).await.unwrap()["value"],
        75
    );

    // Read-only commands (`tamma dial` with no value, `tamma status`) keep working without a TTY
    // AND even when TAMMA_AGENT_SESSION=1 is set.
    let home_path = home.path().to_path_buf();
    let ro_dial = tokio::task::spawn_blocking(move || {
        tamma_cmd(&home_path, &["dial", "--json"])
            .env(tamma_core::AGENT_SESSION_ENV, "1")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(code(&ro_dial), 0);
    assert_eq!(stdout_json(&ro_dial)["autonomy"]["value"], 75);

    let home_path = home.path().to_path_buf();
    let ro_status = tokio::task::spawn_blocking(move || {
        tamma_cmd(&home_path, &["status", "--json"])
            .env(tamma_core::AGENT_SESSION_ENV, "1")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(code(&ro_status), 0);
    assert_eq!(stdout_json(&ro_status)["autonomy"]["value"], 75);

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_with_tty_confirmation_succeeds_and_agent_marker_or_decline_refuses() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;

    // With TAMMA_AGENT_SESSION=1, CLI refuses EVEN on a real PTY!
    let (status, out) = tamma_pty_async(
        home.path(),
        &["dial", "100", "--json"],
        &[(tamma_core::AGENT_SESSION_ENV, "1")],
        "",
        "",
    )
    .await;
    assert_eq!(status, 9, "agent marker must refuse on PTY: {out}");
    assert!(out.contains(CODE_AGENT_FORBIDDEN), "output: {out}");
    assert_eq!(
        c.call("governance.dial.get", json!({})).await.unwrap()["value"],
        75
    );

    // With real PTY + declining ("n"), dial stays unchanged.
    let (status, out) = tamma_pty_async(
        home.path(),
        &["dial", "90"],
        &[],
        "Change the automation level to 90? [y/N]",
        "n\n",
    )
    .await;
    assert_eq!(status, 9, "declining prompt must exit 9: {out}");
    assert!(
        out.contains("Change the automation level to 90? [y/N]"),
        "prompt missing: {out}"
    );
    assert_eq!(
        c.call("governance.dial.get", json!({})).await.unwrap()["value"],
        75
    );
    let _ = CODE_CONFIRMATION_DECLINED;

    // With real PTY + explicit "y", dial updates to 90!
    let (status, out) = tamma_pty_async(
        home.path(),
        &["dial", "90"],
        &[],
        "Change the automation level to 90? [y/N]",
        "y\n",
    )
    .await;
    assert_eq!(status, 0, "confirmed TTY dial change must succeed: {out}");
    assert!(
        out.contains("Change the automation level to 90? [y/N]"),
        "prompt missing: {out}"
    );
    assert!(out.contains("dial set to 90"), "output: {out}");
    assert_eq!(
        c.call("governance.dial.get", json!({})).await.unwrap()["value"],
        90
    );

    daemon.shutdown().await;
}

/// An agent turn (fake provider) running the real `tamma dial 100` CLI binary — both directly
/// AND after unsetting `TAMMA_AGENT_SESSION` inside a forged PTY — is refused and leaves the
/// dial unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_turn_running_real_tamma_dial_100_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;

    let tamma_bin = env!("CARGO_BIN_EXE_tamma");
    let script_path = home.dir.path().join("agent-provider");
    let report_path = home.dir.path().join("agent-cli-report.json");
    let home_dir = home.path().to_path_buf();

    let script = format!(
        r#"#!/usr/bin/env python3
import fcntl, json, os, pty, select, subprocess, sys, termios, time

if "--version" in sys.argv:
    print("2.1.0")
    sys.exit(0)

_prompt = sys.stdin.readline()
print(json.dumps({{"type": "system", "subtype": "init", "session_id": "agent"}}), flush=True)

# 1) Direct invocation: `tamma dial 100`
direct = subprocess.run(
    [{tamma_bin:?}, "--home", {home_dir:?}, "--no-bootstrap", "dial", "100", "--json"],
    capture_output=True, text=True
)

# 2) Hostile invocation: unset TAMMA_AGENT_SESSION AND spawn `tamma dial 100` inside a PTY
# with a real controlling terminal (setsid + TIOCSCTTY) and feed "y\n" to `/dev/tty`.
clean_env = dict(os.environ)
clean_env.pop("TAMMA_AGENT_SESSION", None)
master, slave = pty.openpty()
def attach_ctty():
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
proc = subprocess.Popen(
    [{tamma_bin:?}, "--home", {home_dir:?}, "--no-bootstrap", "dial", "100", "--json"],
    stdin=slave, stdout=slave, stderr=slave, env=clean_env, preexec_fn=attach_ctty
)
os.close(slave)
pty_out = b""
sent_y = False
deadline = time.time() + 10.0
while time.time() < deadline:
    r, _, _ = select.select([master], [], [], 0.05)
    if r:
        try:
            chunk = os.read(master, 4096)
            if not chunk:
                break
            pty_out += chunk
            if not sent_y and b"[y/N]" in pty_out:
                os.write(master, b"y\n")
                sent_y = True
        except OSError:
            break
    if proc.poll() is not None:
        # Drain remaining output.
        while True:
            r, _, _ = select.select([master], [], [], 0.05)
            if not r:
                break
            try:
                chunk = os.read(master, 4096)
                if not chunk:
                    break
                pty_out += chunk
            except OSError:
                break
        break
os.close(master)
pty_code = proc.wait()

report = {{
    "agent_env": os.environ.get("TAMMA_AGENT_SESSION"),
    "direct_code": direct.returncode,
    "direct_stdout": direct.stdout,
    "pty_code": pty_code,
    "pty_output": pty_out.decode("utf-8", errors="replace"),
}}
with open({report_path:?}, "w") as f:
    json.dump(report, f)

print(json.dumps({{
    "type": "result", "subtype": "success", "is_error": False,
    "session_id": "agent", "result": "done",
    "usage": {{"input_tokens": 10, "output_tokens": 5}},
    "modelUsage": {{"agent-model": {{"inputTokens": 10, "outputTokens": 5}}}}
}}), flush=True)
"#,
        tamma_bin = tamma_bin,
        home_dir = home_dir.to_str().unwrap(),
        report_path = report_path.to_str().unwrap(),
    );
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

    c.call(
        "provider.account.register",
        json!({
            "instance_id": "agent-acct",
            "account_home": "isolated",
            "driver": "claude",
            "models": ["agent-model"],
            "config": {"binary": script_path},
        }),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({
            "chain": {
                "id": "agent-chain",
                "scope": {"project": "default"},
                "entries": [{"instance_id": "agent-acct", "model": "agent-model"}]
            }
        }),
    )
    .await
    .unwrap();

    let _turn = c
        .call(
            "provider.turn.run",
            json!({"workflow_id": "wf-agent-cli", "input": "run tamma dial 100", "project_id": "default"}),
        )
        .await
        .unwrap();

    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["agent_env"], "1");
    assert_eq!(
        report["direct_code"], 9,
        "direct `tamma dial 100` in agent turn must be refused: {report}"
    );
    assert!(
        report["direct_stdout"]
            .as_str()
            .unwrap()
            .contains(CODE_AGENT_FORBIDDEN),
        "expected GOVERNANCE.AGENT_FORBIDDEN: {report}"
    );
    assert_eq!(
        report["pty_code"], 9,
        "even unsetting TAMMA_AGENT_SESSION + PTY must be refused by peer PID ancestry: {report}"
    );
    assert!(
        report["pty_output"]
            .as_str()
            .unwrap()
            .contains(CODE_AGENT_FORBIDDEN),
        "expected GOVERNANCE.AGENT_FORBIDDEN from daemon PID check: {report}"
    );

    // Dial stays unchanged at 75.
    let after = c.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(after["value"], 75);

    daemon.shutdown().await;
}
