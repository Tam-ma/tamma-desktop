//! The Unix cases: macOS Seatbelt and Linux bubblewrap, through the real launcher.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tamma_providers::sandbox::{
    CommandSandbox, LauncherGuard, LocalServers, CLAUDE_SHELL_PREFIX_ENV, CLAUDE_TMPDIR_ENV,
};
use tamma_sandbox::{probe, SandboxConfig};

pub fn main() {
    use tamma_providers::sandbox::{exec_main, EXEC_MARKER};
    let mode = std::env::args_os().nth(1);
    if mode.as_deref() == Some(OsStr::new(EXEC_MARKER)) {
        std::process::exit(exec_main());
    }
    if mode.as_deref() == Some(OsStr::new(probe::MARKER)) {
        std::process::exit(probe::main());
    }
    let Some(turn) = Turn::start(false) else {
        return;
    };
    claude_shaped_commands_run_and_return_output(&turn);
    a_failing_command_still_reports_its_own_exit_code(&turn);
    with_the_setting_off_commands_keep_todays_sandbox(&turn);
    // Building an app means running it and testing it: with the local-servers setting on (its
    // default), every command of a turn may run local servers and reach them, with no ask.
    if let Some(servers) = Turn::start(true) {
        local_servers_and_connections(&servers);
        links_follow_the_rules_of_their_target(&servers);
        rev580_a_listener_registered_after_the_turn_started(&servers);
        a_background_child_never_holds_up_its_command(&servers);
    }
    review_tamma_own_ports_stay_out_of_reach();
    if std::env::var_os("TAMMA_E2E_CLAUDE").is_some() {
        a_real_claude_turn_runs_a_shell_command(&turn);
    }
    println!("agent_shell_commands: ok");
}

/// `TAMMA_SANDBOX_REQUIRE_VERIFIED=1`: what this host can't check fails instead of skipping.
fn required() -> bool {
    std::env::var_os("TAMMA_SANDBOX_REQUIRE_VERIFIED").is_some_and(|v| v == "1")
}

struct Turn {
    _dir: tempfile::TempDir,
    run: PathBuf,
    home: PathBuf,
    state: PathBuf,
    outside: PathBuf,
    launcher: LauncherGuard,
    local_server_reach: tamma_sandbox::LocalServerReach,
    /// Stand-ins for Tamma's own listeners, registered before the turn started.
    tamma: Option<StandIns>,
}

/// Test-owned stand-ins for Tamma's own listeners, registered the way Tamma registers them
/// (`register_tamma_port`). Never the person's real daemon or browser. The headless browser has
/// no stand-in: it opens no port at all (`tamma-computer-use`'s `headless_pipe` test).
struct StandIns {
    gateway_port: u16,
    other_port: u16,
    ipc: PathBuf,
    _listeners: (
        std::net::TcpListener,
        std::net::TcpListener,
        std::os::unix::net::UnixListener,
    ),
    _registrations: [tamma_decide::matrix::risky_services::TammaPortGuard; 2],
}

impl StandIns {
    fn register(state_root: &Path) -> Self {
        use tamma_decide::matrix::risky_services::register_tamma_port;
        let gateway = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let gateway_port = gateway.local_addr().unwrap().port();
        let other_port = other.local_addr().unwrap().port();
        let ipc = state_root.join("d.sock");
        let ipc_listener = std::os::unix::net::UnixListener::bind(&ipc).unwrap();
        Self {
            gateway_port,
            other_port,
            ipc,
            _listeners: (gateway, other, ipc_listener),
            _registrations: [
                register_tamma_port(gateway_port),
                register_tamma_port(other_port),
            ],
        }
    }
}

impl Turn {
    fn start(local_server: bool) -> Option<Self> {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let home = base.join("home");
        let state = home.join(".tamma");
        let run = home.join("project");
        let scratch = state.join("scratch");
        // Stands in for the person's real `~/.claude`, which the sandbox does not expose.
        let outside = base.join("real-home");
        for d in [&run, &scratch, &outside.join(".claude/shell-snapshots")] {
            std::fs::create_dir_all(d).unwrap();
        }
        let config = SandboxConfig {
            probe: std::env::var_os("TAMMA_E2E_TAMMAD")
                .map_or_else(|| std::env::current_exe().unwrap(), PathBuf::from)
                .canonicalize()
                .unwrap(),
            state_root: state.clone(),
            home: home.clone(),
        };
        let tamma = local_server.then(|| StandIns::register(&state));
        let sandbox = match CommandSandbox::start(config) {
            Ok(s) => Arc::new(s),
            Err(reason) => {
                // CI's macOS job sets it: there a missing sandbox is a failure, not a skip.
                assert!(
                    !required(),
                    "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but no sandbox backend: {reason}"
                );
                eprintln!("agent_shell_commands: no sandbox backend on this host ({reason})");
                return None;
            }
        };
        let (policy, mut read_only) = sandbox.build_policy(&run, &scratch).unwrap();
        // The person's own toolchains are readable in production (`~/.nvm`, Homebrew); this
        // fixture's home is not theirs, so give it this machine's Node install the same way.
        if let Some(node) = which("node").and_then(|n| n.canonicalize().ok()) {
            if let Some(prefix) = node.parent().and_then(Path::parent) {
                read_only.push(prefix.to_path_buf());
            }
        }
        sandbox.verify_turn(&policy).unwrap();
        let launcher = sandbox
            .prepare_launcher(&policy, &read_only, None, local_server)
            .unwrap();
        assert_eq!(launcher.scratch(), scratch.as_path());
        let reach = sandbox.local_server();
        assert_eq!(
            launcher.local_servers() != LocalServers::Off,
            local_server && reach != tamma_sandbox::LocalServerReach::Unsupported,
            "{reach:?}"
        );
        Some(Self {
            _dir: dir,
            run,
            home,
            state,
            outside,
            launcher,
            local_server_reach: sandbox.local_server(),
            tamma,
        })
    }

    /// Runs `command` the way Claude Code does: `<prefix> "<one string>"` from the project.
    fn shell(&self, shell_env: Option<&str>, command: &str) -> (i32, String, String) {
        let mut cmd = Command::new(self.launcher.script_path());
        cmd.arg(command).current_dir(&self.run);
        match shell_env {
            Some(s) => cmd.env("SHELL", s),
            None => cmd.env_remove("SHELL"),
        };
        let out = cmd.output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    /// The exact shape Claude Code 2.1.x passes to `CLAUDE_CODE_SHELL_PREFIX`.
    fn claude_command(&self, inner: &str, cwd_file: &Path) -> String {
        let snapshot = self
            .outside
            .join(".claude/shell-snapshots/snapshot-zsh-1-test.sh");
        std::fs::write(&snapshot, "alias ll='ls -l'\nsetopt NO_BEEP\n").unwrap();
        // Claude Code (2.1.x) quotes the command for `eval '...'`, writing each `'` as `'"'"'`.
        let inner = inner.replace('\'', r#"'"'"'"#);
        format!(
            "source {} 2>/dev/null || true && {{ \\builtin shopt -u extglob || \\builtin setopt \
             NO_EXTENDED_GLOB NO_BARE_GLOB_QUAL NO_BRACE_CCL NO_MAGIC_EQUAL_SUBST NO_RC_QUOTES \
             NO_EQUALS; }} >/dev/null 2>&1 || true && {{ \\builtin unalias -- 'which'; \\builtin \
             unset -f -- 'which'; }} >/dev/null 2>&1 || true && eval '{inner}' < /dev/null && \
             pwd -P >| {}",
            snapshot.display(),
            cwd_file.display()
        )
    }
}

fn claude_shaped_commands_run_and_return_output(turn: &Turn) {
    let shells: [Option<&str>; 4] = [
        Some("/bin/zsh"),
        Some("/bin/bash"),
        None,
        Some("/opt/x/fish"),
    ];
    for (i, shell) in shells.into_iter().enumerate() {
        let cwd_file = turn.launcher.scratch().join(format!("claude-{i}-cwd"));
        let command = turn.claude_command("echo hi-from-agent && echo second-line", &cwd_file);
        let (code, stdout, stderr) = turn.shell(shell, &command);
        assert_eq!(
            code, 0,
            "SHELL={shell:?}: a Claude-shaped command must succeed; stdout={stdout:?} stderr={stderr:?}"
        );
        assert_eq!(stdout, "hi-from-agent\nsecond-line\n", "SHELL={shell:?}");
        let recorded = std::fs::read_to_string(&cwd_file).unwrap();
        assert_eq!(
            Path::new(recorded.trim()),
            turn.run.as_path(),
            "SHELL={shell:?}"
        );
    }
    #[cfg(target_os = "macos")]
    {
        // Why the cwd file must live in the turn's scratch folder: `/tmp` is not writable here.
        let (code, _, _) = turn.shell(None, "pwd -P >| /tmp/tamma-agent-shell-test-cwd");
        assert_ne!(code, 0, "the sandbox must keep denying writes to /tmp");
    }
}

fn a_failing_command_still_reports_its_own_exit_code(turn: &Turn) {
    let cwd_file = turn.launcher.scratch().join("claude-fail-cwd");
    let command = turn.claude_command("echo before-failure; exit 7", &cwd_file);
    let (code, stdout, _) = turn.shell(Some("/bin/zsh"), &command);
    assert_eq!(code, 7);
    assert_eq!(stdout, "before-failure\n");
}

/// The local-servers setting off: today's sandbox exactly. On macOS a command can't listen.
fn with_the_setting_off_commands_keep_todays_sandbox(turn: &Turn) {
    assert_eq!(turn.launcher.local_servers(), LocalServers::Off);
    if turn.local_server_reach == tamma_sandbox::LocalServerReach::HostLoopback {
        let (code, stdout, stderr) = turn.python("off.py", SOCKETS_CASE, "");
        assert_ne!(code, 0, "{stdout}");
        assert!(stderr.contains("Operation not permitted"), "{stderr}");
    }
}

/// A command returns as soon as it ends, even when it leaves a child running that holds its
/// stderr; that child's later stderr still arrives.
fn a_background_child_never_holds_up_its_command(turn: &Turn) {
    let cwd_file = turn.launcher.scratch().join("claude-bg-cwd");
    let out = turn.outside.join("bg-stdout");
    let err = turn.outside.join("bg-stderr");
    let started = std::time::Instant::now();
    let status = Command::new(turn.launcher.script_path())
        .arg(turn.claude_command(
            "(sleep 3; echo late >&2) >/dev/null & echo started",
            &cwd_file,
        ))
        .current_dir(&turn.run)
        .env("SHELL", "/bin/zsh")
        .stdout(std::fs::File::create(&out).unwrap())
        .stderr(std::fs::File::create(&err).unwrap())
        .status()
        .unwrap();
    let took = started.elapsed();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "started\n");
    assert!(took < Duration::from_secs(2), "held up for {took:?}");
    if cfg!(target_os = "linux") {
        // Linux: the child ends with its command (each command has its own pid namespace).
        return;
    }
    // The child's stderr outlives the launcher.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&err).unwrap().contains("late") {
        assert!(
            std::time::Instant::now() < deadline,
            "the child's stderr was lost"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn a_real_claude_turn_runs_a_shell_command(turn: &Turn) {
    let claude = std::env::var_os("TAMMA_E2E_CLAUDE_BIN").unwrap_or_else(|| "claude".into());
    let marker = format!("tamma-e2e-{}", std::process::id());
    let out = Command::new(&claude)
        .args([
            "-p",
            &format!(
                "Use the Bash tool exactly once to run this command, exactly as written between \
                 the backticks: `echo {marker} && pwd`\nThen reply with ONLY the exact tool \
                 output, or ERROR:<text> if the tool failed."
            ),
            "--allowedTools",
            "Bash",
            "--output-format",
            "text",
            "--max-turns",
            "4",
        ])
        .current_dir(&turn.run)
        .env(CLAUDE_SHELL_PREFIX_ENV, turn.launcher.script_path())
        .env(CLAUDE_TMPDIR_ENV, turn.launcher.scratch())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "claude failed: {text}");
    assert!(
        text.contains(&marker),
        "the agent's command output was lost: {text}"
    );
    assert!(!text.contains("ERROR:"), "{text}");
    // The wrapper writes the seen marker only after confining a command.
    let seen = std::fs::read(turn.launcher.seen_marker()).unwrap();
    assert!(
        !seen.is_empty(),
        "the command did not go through the sandbox wrapper"
    );
}

// ---------------------------------------------------------------------------------------------
// Local servers and local connections, in the profile every agent command of a turn gets.
//
// Each case is one or two plain commands, as an agent runs them, through the real launcher.
// python3's standard library stands in for Node, Vite, Flask and the like. Every server binds
// 127.0.0.1 or ::1 on a port the kernel picks; nothing here reaches past this computer.
// ---------------------------------------------------------------------------------------------

/// (a) An HTTP server and its client in one command.
const HTTP_CASE: &str = r#"
import http.server, threading, urllib.request
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"hello-http"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass
s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
threading.Thread(target=s.serve_forever, daemon=True).start()
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
print(opener.open("http://127.0.0.1:%d/" % s.server_address[1], timeout=5).read().decode())
s.shutdown()
"#;

/// (b) A WebSocket echo: the RFC 6455 handshake and one masked text frame, both ends.
const WEBSOCKET_CASE: &str = r#"
import base64, hashlib, os, socket, threading
GUID = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
def recvn(s, n):
    b = b""
    while len(b) < n:
        chunk = s.recv(n - len(b))
        if not chunk:
            raise EOFError("closed")
        b += chunk
    return b
def head(s):
    b = b""
    while b"\r\n\r\n" not in b:
        b += recvn(s, 1)
    return b
srv = socket.socket()
srv.bind(("127.0.0.1", 0))
srv.listen(1)
def serve():
    c, _ = srv.accept()
    req = head(c)
    key = [l.split(b":", 1)[1].strip() for l in req.split(b"\r\n") if l.lower().startswith(b"sec-websocket-key:")][0]
    accept = base64.b64encode(hashlib.sha1(key + GUID).digest())
    c.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + b"\r\n\r\n")
    h = recvn(c, 2)
    mask = recvn(c, 4)
    data = recvn(c, h[1] & 0x7F)
    msg = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
    c.sendall(bytes([0x81, len(msg)]) + msg)
threading.Thread(target=serve, daemon=True).start()
cl = socket.create_connection(("127.0.0.1", srv.getsockname()[1]), timeout=5)
key = base64.b64encode(os.urandom(16))
cl.sendall(b"GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: " + key + b"\r\nSec-WebSocket-Version: 13\r\n\r\n")
resp = head(cl)
assert b" 101 " in resp.split(b"\r\n")[0], resp
assert base64.b64encode(hashlib.sha1(key + GUID).digest()) in resp, resp
mask = os.urandom(4)
cl.sendall(bytes([0x81, 0x80 | 4]) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(b"ping")))
h = recvn(cl, 2)
print("ws-echo " + recvn(cl, h[1] & 0x7F).decode())
"#;

/// (c) Raw sockets: a TCP pair and a UDP datagram, over IPv4 and IPv6 loopback.
const SOCKETS_CASE: &str = r#"
import socket
def tcp(family, host):
    s = socket.socket(family)
    s.bind((host, 0))
    s.listen(1)
    c = socket.create_connection((host, s.getsockname()[1]), timeout=5)
    a, _ = s.accept()
    c.sendall(b"t")
    assert a.recv(1) == b"t"
    a.sendall(b"u")
    assert c.recv(1) == b"u"
def udp(family, host):
    s = socket.socket(family, socket.SOCK_DGRAM)
    s.bind((host, 0))
    s.settimeout(5)
    c = socket.socket(family, socket.SOCK_DGRAM)
    c.sendto(b"d", s.getsockname()[:2])
    assert s.recv(1) == b"d"
tcp(socket.AF_INET, "127.0.0.1")
tcp(socket.AF_INET6, "::1")
udp(socket.AF_INET, "127.0.0.1")
udp(socket.AF_INET6, "::1")
print("sockets ok")
"#;

/// (d) A Unix socket in the project folder and one in the temp folder (`TMPDIR`), stream and
/// datagram.
const UNIX_CASE: &str = r#"
import os, socket
for d in (os.getcwd(), os.environ["TMPDIR"]):
    p = os.path.join(d, "t.sock")
    if os.path.exists(p):
        os.unlink(p)
    s = socket.socket(socket.AF_UNIX)
    s.bind(p)
    s.listen(1)
    c = socket.socket(socket.AF_UNIX)
    c.connect(p)
    a, _ = s.accept()
    c.sendall(b"x")
    assert a.recv(1) == b"x"
    os.unlink(p)
    s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    s.bind(p)
    s.settimeout(5)
    socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM).sendto(b"y", p)
    assert s.recv(1) == b"y"
    os.unlink(p)
print("unix ok")
"#;

/// (e) The client half: fetches a page from the dev server a previous command started.
const FETCH_CASE: &str = r#"
import sys, urllib.request
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
print(opener.open("http://127.0.0.1:%s/hello.txt" % sys.argv[1], timeout=5).read().decode().strip())
"#;

/// Outbound past this computer stays refused, at once (not a timeout): TCP and UDP to a
/// documentation address (192.0.2.1, RFC 5737), which no network routes.
const OUTBOUND_CASE: &str = r#"
import socket
refused = []
try:
    socket.create_connection(("192.0.2.1", 80), timeout=3)
except socket.timeout:
    pass
except OSError as e:
    refused.append("tcp " + type(e).__name__)
try:
    socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", ("192.0.2.1", 9))
except OSError as e:
    refused.append("udp " + type(e).__name__)
print("refused: " + ", ".join(refused))
"#;

const TAMMA_CASE: &str = r#"
import socket, sys
out = []
for port in sys.argv[1:3]:
    try:
        socket.create_connection(("127.0.0.1", int(port)), timeout=3).close()
        out.append("reached")
    except OSError as e:
        out.append(type(e).__name__)
u = socket.socket(socket.AF_UNIX)
try:
    u.connect(sys.argv[3])
    out.append("reached")
except OSError as e:
    out.append(type(e).__name__)
print(" ".join(out))
"#;

/// The review's exploit (#580 at 4ef80a2a): a fake DevTools endpoint on a Tamma port answered
/// from inside the sandbox. Each request is sent over HTTP; none may be answered.
const DEVTOOLS_PROBE: &str = r#"
import http.client, sys
port, key = int(sys.argv[1]), sys.argv[2]
out = []
for method, path in [("GET", "/json/version"), ("GET", "/json/list"), ("PUT", "/json/new?file://" + key)]:
    try:
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
        c.request(method, path)
        out.append("answered:" + str(c.getresponse().status))
    except OSError as e:
        out.append(type(e).__name__)
print(" ".join(out))
"#;

/// The dev server (e) runs: `python3 -m http.server` on a port the kernel picks.
const DEV_SERVER: &str = "python3 -u -m http.server 0 --bind 127.0.0.1 --directory site";

impl Turn {
    /// Writes `script` into the project and runs `python3 <name>` there as one agent command.
    fn python(&self, name: &str, script: &str, args: &str) -> (i32, String, String) {
        std::fs::write(self.run.join(name), script).unwrap();
        let cwd_file = self.launcher.scratch().join(format!("claude-{name}-cwd"));
        let line = format!("python3 {name} {args}");
        self.shell(
            Some("/bin/zsh"),
            &self.claude_command(line.trim(), &cwd_file),
        )
    }

    /// Starts `command` the way Claude Code runs a background command: the launcher keeps
    /// running while it does. Its stdout goes to `log`.
    fn start_background(&self, command: &str, log: &Path) -> std::process::Child {
        let cwd_file = self.launcher.scratch().join("claude-bg-server-cwd");
        Command::new(self.launcher.script_path())
            .arg(self.claude_command(command, &cwd_file))
            .current_dir(&self.run)
            .env("SHELL", "/bin/zsh")
            .stdout(std::fs::File::create(log).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
}

/// The port `python3 -m http.server` announced in `log` ("Serving HTTP on 127.0.0.1 port N").
fn announced_port(log: &Path) -> Result<u16, String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(port) = text
            .split_whitespace()
            .skip_while(|w| *w != "port")
            .nth(1)
            .and_then(|p| p.parse().ok())
        {
            return Ok(port);
        }
        if std::time::Instant::now() > deadline {
            return Err(format!("the dev server never announced a port: {text:?}"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One case's outcome: `Ok(())`, or what went wrong (exit code, output).
type Case = Result<(), String>;

fn expect(got: (i32, String, String), want: &str) -> Case {
    let (code, stdout, stderr) = got;
    if code == 0 && stdout.trim() == want {
        Ok(())
    } else {
        Err(format!(
            "exit {code}, stdout {stdout:?}, stderr {:?}",
            stderr.trim()
        ))
    }
}

fn http_case(turn: &Turn) -> Case {
    expect(turn.python("a_http.py", HTTP_CASE, ""), "hello-http")
}

fn websocket_case(turn: &Turn) -> Case {
    expect(turn.python("b_ws.py", WEBSOCKET_CASE, ""), "ws-echo ping")
}

fn sockets_case(turn: &Turn) -> Case {
    expect(turn.python("c_sockets.py", SOCKETS_CASE, ""), "sockets ok")
}

fn unix_case(turn: &Turn) -> Case {
    expect(turn.python("d_unix.py", UNIX_CASE, ""), "unix ok")
}

/// (e) A dev server started as a background command; a later command fetches from it.
fn dev_server_case(turn: &Turn) -> Case {
    std::fs::create_dir_all(turn.run.join("site")).unwrap();
    std::fs::write(turn.run.join("site/hello.txt"), "hello-dev-server\n").unwrap();
    let log = turn.outside.join("dev-server.log");
    let mut server = turn.start_background(DEV_SERVER, &log);
    let result = announced_port(&log).and_then(|port| {
        expect(
            turn.python("e_fetch.py", FETCH_CASE, &port.to_string()),
            "hello-dev-server",
        )
    });
    // Stops only what this test started: the background command's process groups, as Tamma
    // does when a turn ends, then the launcher.
    turn.launcher.terminate_active_pgids();
    let _ = server.kill();
    let _ = server.wait();
    result
}

/// (e) The same with the server detached (`&`) in one command, which then returns.
#[cfg(target_os = "macos")]
fn detached_dev_server_case(turn: &Turn) -> Case {
    std::fs::create_dir_all(turn.run.join("site")).unwrap();
    std::fs::write(turn.run.join("site/hello.txt"), "hello-dev-server\n").unwrap();
    let cwd_file = turn.launcher.scratch().join("claude-detached-cwd");
    let line = format!("nohup {DEV_SERVER} > dev.log 2>&1 & echo $!");
    let (code, stdout, stderr) =
        turn.shell(Some("/bin/zsh"), &turn.claude_command(&line, &cwd_file));
    if code != 0 {
        return Err(format!("exit {code}, stderr {stderr:?}"));
    }
    let pid: i32 = stdout
        .trim()
        .parse()
        .map_err(|_| format!("no pid: {stdout:?}"))?;
    let result = announced_port(&turn.run.join("dev.log")).and_then(|port| {
        expect(
            turn.python("e_fetch.py", FETCH_CASE, &port.to_string()),
            "hello-dev-server",
        )
    });
    // The server this test started, by its pid.
    let _ = Command::new("kill").arg(pid.to_string()).status();
    result
}

fn outbound_case(turn: &Turn) -> Case {
    let want = if cfg!(target_os = "macos") {
        "refused: tcp PermissionError, udp PermissionError"
    } else {
        // Linux: the command's own network has no route out.
        "refused: tcp OSError, udp OSError"
    };
    expect(turn.python("f_outbound.py", OUTBOUND_CASE, ""), want)
}

/// Tamma's own listeners, through test-owned stand-ins registered the way Tamma registers
/// them: the gateway's port and a second registered service's port (`register_tamma_port`), and
/// the daemon's IPC socket under the state root.
fn tamma_case(turn: &Turn) -> Case {
    let stand_ins = turn
        .tamma
        .as_ref()
        .expect("stand-ins registered before the turn");
    let args = format!(
        "{} {} {}",
        stand_ins.gateway_port,
        stand_ins.other_port,
        stand_ins.ipc.display()
    );
    let want = if cfg!(target_os = "macos") {
        // Seatbelt denies Tamma's ports by number, and Unix sockets outside the run.
        "PermissionError PermissionError PermissionError"
    } else {
        // The turn's own network has no listener on those ports; the state root is not mounted.
        "ConnectionRefusedError ConnectionRefusedError FileNotFoundError"
    };
    expect(turn.python("g_tamma.py", TAMMA_CASE, &args), want)
}

/// A fake DevTools endpoint registered as Tamma's own port (`register_tamma_port`), as the
/// review's exploit had it, answers this test directly but nothing a turn's command sends it,
/// with local servers on.
fn review_tamma_own_ports_stay_out_of_reach() {
    let fake = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = fake.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in fake.incoming().flatten() {
            use std::io::{Read, Write};
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let body = r#"{"Browser":"fake","webSocketDebuggerUrl":"ws://127.0.0.1/devtools"}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let _registered = tamma_decide::matrix::risky_services::register_tamma_port(port);
    let Some(turn) = Turn::start(true) else {
        return;
    };
    if turn.launcher.local_servers() == LocalServers::Off {
        assert!(
            !required(),
            "local servers must be on where the sandbox is verified"
        );
        return;
    }
    // The endpoint is live: outside the sandbox it answers.
    let mut direct = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    {
        use std::io::{Read, Write};
        direct
            .write_all(b"GET /json/version HTTP/1.0\r\n\r\n")
            .unwrap();
        let mut answer = String::new();
        let _ = direct.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }
    let key = turn.home.join(".ssh/id_rsa");
    let args = format!("{port} {}", key.display());
    let (_, out, err) = turn.python("review_devtools.py", DEVTOOLS_PROBE, &args);
    let want = if cfg!(target_os = "macos") {
        "PermissionError PermissionError PermissionError"
    } else {
        "ConnectionRefusedError ConnectionRefusedError ConnectionRefusedError"
    };
    assert_eq!(out.trim(), want, "{err}");
    println!("review: Tamma's own ports stay out of reach: passes");
}

/// Links made in the project are allowed (`python3 -m venv`, npm's `.bin`), and every path rule
/// applies to where a link leads: a link to a secret or to Tamma's state reads and writes
/// nothing there.
fn links_follow_the_rules_of_their_target(turn: &Turn) {
    let ssh = turn.home.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let key = ssh.join("id_test");
    let state_file = turn.state.join("secret.json");
    for f in [&key, &state_file] {
        std::fs::write(f, "kept\n").unwrap();
    }
    let run = |command: &str| {
        let cwd_file = turn.launcher.scratch().join("claude-links-cwd");
        turn.shell(Some("/bin/zsh"), &turn.claude_command(command, &cwd_file))
    };
    let made = run(&format!(
        "ln -s {} to-key && ln -s {} to-ssh && ln -s {} to-state",
        key.display(),
        ssh.display(),
        state_file.display()
    ));
    assert_eq!(made.0, 0, "links in the project are allowed: {made:?}");
    // macOS refuses both (EPERM). Linux never mounts the target: a hidden file reads as empty
    // (`/dev/null` is bound over it) and a write lands nowhere. Either way the target keeps its
    // content and none of it comes back.
    for link in ["to-key", "to-ssh/id_test", "to-state"] {
        let (code, out, _) = run(&format!("cat {link}"));
        assert!(!out.contains("kept"), "read through {link}: {out}");
        let (wrote, _, _) = run(&format!("echo changed > {link}"));
        if cfg!(target_os = "macos") {
            assert_ne!(code, 0, "read through {link}: {out}");
            assert_ne!(wrote, 0, "write through {link}");
        }
    }
    for f in [&key, &state_file] {
        assert_eq!(
            std::fs::read_to_string(f).unwrap(),
            "kept\n",
            "{}",
            f.display()
        );
    }
    // `python3 -m venv` links the interpreter; its `python` runs.
    let (code, out, err) = run("python3 -m venv venv && venv/bin/python -c 'print(6*7)'");
    assert_eq!((code, out.trim()), (0, "42"), "venv: {err}");
    // npm links a local package into node_modules and its bin into node_modules/.bin. Offline:
    // no test reaches the internet.
    if which("npm").is_none() {
        assert!(
            !required(),
            "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 but npm is not installed"
        );
        eprintln!("agent_shell_commands: npm not installed; skipping the .bin link check");
        return;
    }
    let pkg = turn.run.join("hello-pkg");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"hello-pkg","version":"1.0.0","bin":{"hello":"hi.js"}}"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("hi.js"),
        "#!/usr/bin/env node\nconsole.log('bin-ok')\n",
    )
    .unwrap();
    std::fs::write(
        turn.run.join("package.json"),
        r#"{"name":"app","version":"1.0.0"}"#,
    )
    .unwrap();
    let (code, out, err) = run(
        "npm install --offline --no-audit --no-fund --cache ./.npm-cache ./hello-pkg \
         >/dev/null && node_modules/.bin/hello",
    );
    assert_eq!((code, out.trim()), (0, "bin-ok"), "npm .bin: {err}");
    assert!(turn
        .run
        .join("node_modules/.bin/hello")
        .symlink_metadata()
        .unwrap()
        .file_type()
        .is_symlink());
}

fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

/// Runs every local-server case, prints each outcome, then fails listing the ones that failed.
fn local_servers_and_connections(turn: &Turn) {
    type Check = (&'static str, fn(&Turn) -> Case);
    let mut cases: Vec<Check> = vec![
        ("(a) HTTP server and client", http_case),
        ("(b) WebSocket echo", websocket_case),
        ("(c) TCP pair and UDP, IPv4 and IPv6", sockets_case),
        (
            "(d) Unix sockets in the project and temp folders",
            unix_case,
        ),
        (
            "(e) dev server in a background command, fetched later",
            dev_server_case,
        ),
    ];
    #[cfg(target_os = "macos")]
    cases.push((
        "(e) dev server detached with &, fetched later",
        detached_dev_server_case,
    ));
    cases.push(("outbound past this computer stays refused", outbound_case));
    cases.push(("Tamma's own listeners stay out of reach", tamma_case));
    let mut failed = Vec::new();
    for (name, case) in cases {
        match case(turn) {
            Ok(()) => println!("local servers: {name}: passes"),
            Err(why) => {
                println!("local servers: {name}: FAILS: {why}");
                failed.push(name);
            }
        }
    }
    assert!(failed.is_empty(), "local server cases failed: {failed:?}");
}

/// Review of #580: Tamma opens a listener after the turn started (the LAN gateway turned on in
/// Settings mid-turn, or bound on its one-second retry) and registers it the way it does. A
/// command of the same turn must not reach it.
fn rev580_a_listener_registered_after_the_turn_started(turn: &Turn) {
    let late = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = late.local_addr().unwrap().port();
    let _registered = tamma_decide::matrix::risky_services::register_tamma_port(port);
    let (code, out, err) = turn.python(
        "rev580_late.py",
        "import socket,sys\ntry:\n    socket.create_connection(('127.0.0.1', int(sys.argv[1])), timeout=3).close(); print('reached')\nexcept OSError as e:\n    print(type(e).__name__)\n",
        &port.to_string(),
    );
    assert_eq!(
        out.trim(),
        if cfg!(target_os = "macos") {
            "PermissionError"
        } else {
            "ConnectionRefusedError"
        },
        "a Tamma listener registered after the turn started was reached: code {code} {err}"
    );
}
