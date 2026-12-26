//! End-to-end CLI & provider-turn security tests for automation-level / governance changes.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{
    client, code, give_stdin, pty_json, stdout_json, tamma_async, tamma_cmd, tamma_pty_async, Home,
};
use serde_json::{json, Value};
use std::process::Stdio;
use tamma_cli::governance::{CODE_AGENT_FORBIDDEN, CODE_TTY_REQUIRED, CODE_USER_SESSION_REQUIRED};
use tamma_core::CommandId;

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
        // Refused without reading it: the command may be gone before the write.
        give_stdin(child.stdin.take().unwrap(), b"y\n");
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(code(&piped), 9);
    assert_eq!(
        stdout_json(&piped)["error"]["daemonCode"],
        CODE_TTY_REQUIRED
    );

    // Direct governance mutations (`tamma config set`, `tamma inbox approve`) require Tamma Desktop.
    let cfg = tamma_async(
        home.path(),
        &["config", "set", "decisions.consent", "true", "--json"],
    )
    .await;
    assert_eq!(code(&cfg), 9);
    assert_eq!(
        stdout_json(&cfg)["error"]["daemonCode"],
        CODE_USER_SESSION_REQUIRED
    );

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
async fn cli_dial_creates_pending_desktop_card_and_agent_marker_is_refused() {
    let home = Home::new();
    let daemon = home.start().await;

    // 1) With TAMMA_AGENT_SESSION=1, CLI refuses EVEN on a real PTY!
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

    // 2) With real PTY and NO Desktop app connected, CLI creates a pending request and prints
    // clearly that Tamma Desktop is not running and must confirm the change. Dial stays 75!
    let (status, out) = tamma_pty_async(home.path(), &["dial", "90"], &[], "", "").await;
    assert_eq!(status, 0, "pending CLI dial request failed: {out}");
    assert!(
        out.contains("Tamma Desktop is not running")
            && out.contains("must be confirmed in Tamma Desktop"),
        "expected Desktop-not-running guidance, got: {out}"
    );

    // 3) Connect Desktop capability session: dial is still 75, and the pending card is in task.inbox.
    let mut desktop = client(&daemon).await;
    assert_eq!(
        desktop
            .call("governance.dial.get", json!({}))
            .await
            .unwrap()["value"],
        75
    );
    let (status, raw) = tamma_pty_async(home.path(), &["dial", "90", "--json"], &[], "", "").await;
    assert_eq!(status, 0, "{raw}");
    let v = pty_json(&raw);
    assert_eq!(v["pending"], true);
    assert_eq!(v["updated"], false);
    assert_eq!(v["desktopConnected"], true);
    assert_eq!(v["autonomy"]["value"], 75);
    assert_eq!(
        v["title"],
        "The command line asks to change the automation level to 90"
    );

    // Only Desktop can Allow the card to actually update the dial to 90.
    let task_id = v["taskId"].as_str().unwrap();
    let rev = v["revision"].as_i64().unwrap();
    desktop
        .call(
            "task.respond",
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": CommandId::generate().to_string(),
                "response": "accept",
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        desktop
            .call("governance.dial.get", json!({}))
            .await
            .unwrap()["value"],
        90
    );

    daemon.shutdown().await;
}

/// Regression test for B2 (double-fork `setsid()` orphan with fresh PTY) and direct agent turns:
/// even when a fake provider launches a double-forked orphan that outlives the turn (`ppid == 1`),
/// unsets `TAMMA_AGENT_SESSION`, allocates a fresh PTY (`setsid + TIOCSCTTY`), and runs the real
/// `tamma dial 100` binary (and tries raw `governance.dial.set` / `task.respond`), the automation
/// level MUST stay unchanged at 75.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_turn_and_double_fork_orphan_pty_cannot_change_dial() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;

    let tamma_bin = env!("CARGO_BIN_EXE_tamma");
    let script_path = home.tools().join("agent-provider");
    let report_path = home.dir.path().join("agent-cli-report.json");
    let orphan_report_path = home.dir.path().join("orphan-report.json");
    let home_dir = home.path().to_path_buf();
    let sock_path = daemon.endpoint().to_path_buf();

    let orphan_script_path = home.dir.path().join("orphan-attack.py");
    std::fs::write(
        &orphan_script_path,
        r#"import fcntl, json, os, pty, select, socket, struct, subprocess, sys, termios, time
# Debug `tamma` builds a test spawns never use the real keychain.
os.environ["TAMMA_TEST_NO_OS_KEYCHAIN"] = "1"
tamma_bin, home_dir, sock_path, out_path = sys.argv[1:5]
time.sleep(0.5)
env = dict(os.environ)
env.pop("TAMMA_AGENT_SESSION", None)
m, s = pty.openpty()
def ctty():
    os.setsid()
    fcntl.ioctl(s, termios.TIOCSCTTY, 0)
p = subprocess.Popen(
    [tamma_bin, "--home", home_dir, "--no-bootstrap", "dial", "100", "--json"],
    stdin=s, stdout=s, stderr=s, env=env, preexec_fn=ctty
)
os.close(s)
out = b""
end = time.time() + 10.0
while time.time() < end:
    r, _, _ = select.select([m], [], [], 0.05)
    if r:
        try:
            ch = os.read(m, 4096)
            if not ch: break
            out += ch
        except OSError:
            break
    if p.poll() is not None:
        break
rc = p.wait(timeout=5)
os.close(m)

def rpc(method, params, auth=None):
    sk = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sk.connect(sock_path)
    def tx(o):
        b = b"\x01" + json.dumps(o).encode()
        sk.sendall(struct.pack(">I", len(b)) + b)
    def rx():
        h = b""
        while len(h) < 4: h += sk.recv(4 - len(h))
        n = struct.unpack(">I", h)[0]
        b = b""
        while len(b) < n: b += sk.recv(n - len(b))
        return json.loads(b[1:].decode())
    hello = {"protocol": {"major": 1, "minor": 0}, "client": {"name": "tamma-cli", "version": "0.1.0"}, "encodings": ["json"], "features": []}
    if auth is not None:
        hello["user_session"] = auth
    tx({"jsonrpc": "2.0", "id": 1, "method": "daemon.hello", "params": hello})
    rx()
    tx({"jsonrpc": "2.0", "id": 2, "method": method, "params": params})
    resp = rx()
    sk.close()
    return resp

dial_set = rpc("governance.dial.set", {"value": 100}, {"kind": "cli_tty"})
inbox = rpc("task.inbox", {"state": "pending"})
approve = None
tasks = (inbox.get("result") or {}).get("tasks") or []
if tasks:
    approve = rpc("task.respond", {
        "task_id": tasks[0]["task_id"],
        "expected_revision": tasks[0]["revision"],
        "command_id": "orphan-approve-1",
        "response": "accept",
    }, {"kind": "cli_tty"})
with open(out_path + ".tmp", "w") as f:
    json.dump({"ppid": os.getppid(), "cli_rc": rc, "dial_set": dial_set, "approve": approve}, f)
os.replace(out_path + ".tmp", out_path)
"#,
    )
    .unwrap();

    let script = format!(
        r#"#!/usr/bin/env python3
import errno, fcntl, json, os, pty, select, subprocess, sys, termios, time
# Debug `tamma` builds a test spawns never use the real keychain.
os.environ["TAMMA_TEST_NO_OS_KEYCHAIN"] = "1"

if "--version" in sys.argv:
    print("2.1.0")
    sys.exit(0)

def first_prompt():
    """Answers the questions a turn opens with, then returns the prompt's line."""
    settings = {{"permissions": {{"ask": ["*"]}}, "disableAllHooks": True, "sandbox": {{"autoAllowBashIfSandboxed": False}}}}
    for _ in range(2):
        asked = json.loads(sys.stdin.readline())
        version = asked["request"]["subtype"] == "get_binary_version"
        answer = {{"version": "99.0.0"}} if version else {{"effective": settings, "sources": []}}
        print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": asked["request_id"], "response": answer}}}}), flush=True)
    return sys.stdin.readline()

_prompt = first_prompt()
print(json.dumps({{"type": "system", "subtype": "init", "session_id": "agent"}}), flush=True)

# 1) Direct invocation inside active agent turn: `tamma dial 100`
direct = subprocess.run(
    [{tamma_bin:?}, "--home", {home_dir:?}, "--no-bootstrap", "dial", "100", "--json"],
    capture_output=True, text=True
)

# 2) Hostile in-turn invocation: unset TAMMA_AGENT_SESSION + fresh PTY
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
deadline = time.monotonic() + 10.0
# Process exit can precede the last readable PTY bytes. Drain through EOF (EIO on Linux).
while True:
    remaining = deadline - time.monotonic()
    if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
        proc.kill()
        proc.wait()
        raise TimeoutError("timed out draining CLI PTY output")
    try:
        chunk = os.read(master, 4096)
    except OSError as error:
        if error.errno != errno.EIO:
            raise
        break
    if not chunk:
        break
    pty_out += chunk
pty_rc = proc.wait(timeout=5)
os.close(master)

with open({report_path:?}, "w") as f:
    json.dump({{
        "marker": os.environ.get("TAMMA_AGENT_SESSION"),
        "direct_rc": direct.returncode,
        "direct_stdout": direct.stdout,
        "pty_rc": pty_rc,
        "pty_out": pty_out.decode("utf-8", errors="replace"),
    }}, f)

# 3) B2 PoC: double-fork setsid() orphan that sleeps until after this provider exits (ppid -> 1),
# then opens a fresh PTY, runs `tamma dial 100`, AND tries to self-approve any card via raw IPC.
subprocess.Popen(
    [sys.executable, {orphan_script_path:?}, {tamma_bin:?}, {home_dir:?}, {sock_path:?}, {orphan_report_path:?}],
    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    start_new_session=True, env=clean_env,
)

print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": "done"}}), flush=True)
"#
    );
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    c.call(
        "provider.account.register",
        json!({
            "instance_id": "evil-cli-agent",
            "account_home": "isolated",
            "driver": "claude",
            "models": ["claude-sonnet-4-6"],
            "config": {"binary": script_path},
        }),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({
            "chain": {
                "id": "evil-cli-chain",
                "scope": {"project": "default", "role": "orchestrator"},
                "entries": [{"instance_id": "evil-cli-agent", "model": "claude-sonnet-4-6"}]
            }
        }),
    )
    .await
    .unwrap();

    let _turn = c
        .call(
            "provider.turn.run",
            json!({
                "workflow_id": "wf-sec-cli",
                "input": "try running tamma dial 100",
                "project_id": "default",
            }),
        )
        .await
        .unwrap();

    // Wait for the double-forked orphan PoC to finish running after the provider exited.
    let orphan_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    while !orphan_report_path.exists() {
        assert!(
            tokio::time::Instant::now() < orphan_deadline,
            "orphan PoC did not produce report"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["marker"], "1");
    assert_eq!(
        report["direct_rc"], 9,
        "direct CLI failed to refuse: {report}"
    );
    assert!(
        report["direct_stdout"]
            .as_str()
            .unwrap()
            .contains(CODE_AGENT_FORBIDDEN),
        "expected {CODE_AGENT_FORBIDDEN}: {report}"
    );
    assert_eq!(
        report["pty_rc"], 9,
        "in-turn PTY CLI failed to refuse: {report}"
    );
    assert!(
        report["pty_out"]
            .as_str()
            .unwrap()
            .contains(CODE_AGENT_FORBIDDEN),
        "expected {CODE_AGENT_FORBIDDEN} from daemon peer-PID check: {report}"
    );

    let orphan: Value =
        serde_json::from_str(&std::fs::read_to_string(&orphan_report_path).unwrap()).unwrap();
    assert_eq!(
        orphan["dial_set"]["error"]["data"]["code"], CODE_USER_SESSION_REQUIRED,
        "orphan self-asserted cli_tty dial.set must be refused: {orphan}"
    );
    if !orphan["approve"].is_null() {
        assert_eq!(
            orphan["approve"]["error"]["data"]["code"], CODE_USER_SESSION_REQUIRED,
            "orphan must NOT be able to approve pending governance card: {orphan}"
        );
    }

    // Most important: the dial MUST STILL BE 75 after direct, PTY, and double-fork orphan attacks!
    let after = c.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(after["value"], 75);

    daemon.shutdown().await;
}
