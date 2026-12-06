//! An agent's shell commands must run inside Tamma's command sandbox and return their output.
//!
//! Drives the real per-turn `CLAUDE_CODE_SHELL_PREFIX` launcher script, which re-executes this
//! binary as `tamma-sandbox-exec` (the daemon's entry point) under the host's OS sandbox.
//!
//! Regression for v0.1.40/v0.1.41 on macOS: every agent Bash call exited 1 with no output.
//! Claude Code hands the prefix one string that starts with `source <shell snapshot> || true`
//! and ends with `pwd -P >| <tmpdir>/claude-*-cwd`. The launcher ran it with POSIX `/bin/sh`,
//! where a failing `source` is fatal, and the default `/tmp` cwd file is not writable inside
//! the sandbox.
//!
//! Set `TAMMA_E2E_CLAUDE=1` to also run a real Claude Code turn through the launcher, and
//! `TAMMA_E2E_TAMMAD=<path>` to confine commands with a built `tammad` instead of this binary.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tamma_providers::sandbox::{
    CommandSandbox, LauncherGuard, CLAUDE_SHELL_PREFIX_ENV, CLAUDE_TMPDIR_ENV,
};
use tamma_sandbox::{probe, SandboxConfig};

fn main() {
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
    a_turn_without_the_local_server_setting_changes_nothing(&turn);
    if turn.local_server_reach == tamma_sandbox::LocalServerReach::HostLoopback {
        let Some(open) = Turn::start(true) else {
            return;
        };
        only_a_ticketed_command_runs_a_local_test_server(&open);
        a_background_child_never_holds_up_a_watched_command(&open);
    } else {
        assert!(
            !(required() && cfg!(target_os = "macos")),
            "TAMMA_SANDBOX_REQUIRE_VERIFIED=1 on macOS, but no local test server to check"
        );
    }
    // Building an app means running it and testing it: with the local-servers setting on (its
    // default), every command of a turn may run local servers and reach them.
    if let Some(servers) = Turn::start(true) {
        local_servers_and_connections(&servers);
    }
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
    outside: PathBuf,
    launcher: LauncherGuard,
    local_server_reach: tamma_sandbox::LocalServerReach,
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
            state_root: state,
            home,
        };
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
        let (policy, read_only) = sandbox.build_policy(&run, &scratch).unwrap();
        if cfg!(not(unix)) {
            return None;
        }
        sandbox.verify_turn(&policy).unwrap();
        let launcher = sandbox
            .prepare_launcher(&policy, &read_only, None, local_server)
            .unwrap();
        assert_eq!(launcher.scratch(), scratch.as_path());
        assert_eq!(launcher.local_server().is_some(), local_server);
        Some(Self {
            _dir: dir,
            run,
            outside,
            launcher,
            local_server_reach: sandbox.local_server(),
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

/// A test that runs a server on a port the kernel picks, the way the roombook and gridcalc
/// tests do (`server.listen(0)`), with python3 standing in for Node. One plain command with no
/// quote, like a confirmed test command; [`write_server`] puts the script in a folder.
const SERVER_TEST: &str = "python3 serve.py";

fn write_server(dir: &Path) {
    std::fs::write(
        dir.join("serve.py"),
        "import socket\n\
         s = socket.socket(); s.bind(('127.0.0.1', 0)); s.listen(1)\n\
         c = socket.create_connection(('127.0.0.1', s.getsockname()[1]), 2)\n\
         print('served')\n",
    )
    .unwrap();
}

fn a_turn_without_the_local_server_setting_changes_nothing(turn: &Turn) {
    write_server(&turn.run);
    let cwd_file = turn.launcher.scratch().join("claude-off-cwd");
    let command = turn.claude_command(SERVER_TEST, &cwd_file);
    let (code, stdout, stderr) = turn.shell(Some("/bin/zsh"), &command);
    if turn.local_server_reach == tamma_sandbox::LocalServerReach::HostLoopback {
        assert_ne!(code, 0, "{stdout}");
        // Today's behaviour exactly: no note, nothing recorded.
        assert!(!stderr.contains("tamma: the sandbox refused"), "{stderr}");
    }
}

/// Writes a ticket as Tamma does: an owner-only file named by the nonce, holding the SHA-256 (hex)
/// of the one command it is for.
fn write_ticket(dir: &Path, nonce: &str, command: &str) {
    use sha2::{Digest, Sha256};
    let path = dir.join(nonce);
    std::fs::write(&path, hex::encode(Sha256::digest(command.as_bytes()))).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

fn only_a_ticketed_command_runs_a_local_test_server(turn: &Turn) {
    write_server(&turn.run);
    let files = turn.launcher.local_server().unwrap().clone();
    let cwd_file = turn.launcher.scratch().join("claude-ls-cwd");
    // 1. No ticket: the listen is refused, the agent hears why, and Tamma records it.
    let (code, stdout, stderr) = turn.shell(
        Some("/bin/zsh"),
        &turn.claude_command(SERVER_TEST, &cwd_file),
    );
    assert_ne!(code, 0, "{stdout}");
    assert!(
        stderr.contains(tamma_providers::sandbox::LOCAL_SERVER_REFUSED_NOTE),
        "{stderr}"
    );
    assert!(files.refused_marker.is_file());
    // 2. A ticket Tamma wrote: that one command runs its server.
    let ticket = "0123456789abcdef0123456789abcdef".replace('0', "a");
    write_ticket(&files.tickets_dir, &ticket, SERVER_TEST);
    let ticketed = tamma_providers::sandbox::with_local_server_ticket(SERVER_TEST, &ticket);
    let (code, stdout, stderr) =
        turn.shell(Some("/bin/zsh"), &turn.claude_command(&ticketed, &cwd_file));
    assert_eq!((code, stdout.as_str()), (0, "served\n"), "{stderr}");
    assert!(!files.tickets_dir.join(&ticket).exists(), "redeemed");
    // 3. The same ticket again, or a forged one: refused as before.
    for forged in [ticket.clone(), ticket.replace('a', "b")] {
        let again = tamma_providers::sandbox::with_local_server_ticket(SERVER_TEST, &forged);
        let (code, _, stderr) =
            turn.shell(Some("/bin/zsh"), &turn.claude_command(&again, &cwd_file));
        assert_ne!(code, 0, "{stderr}");
    }
    // 4. A valid ticket on another command: refused, whether the server comes after the
    //    approved command or the ticket is only echoed in front of the server.
    for (i, attack) in [
        format!(
            "{} ; {SERVER_TEST}",
            tamma_providers::sandbox::with_local_server_ticket("true", "NONCE")
        ),
        format!(
            "echo {} ; {SERVER_TEST}",
            tamma_providers::sandbox::with_local_server_ticket("true", "NONCE")
        ),
    ]
    .iter()
    .enumerate()
    {
        let nonce = ticket.replace('a', &format!("{}", i + 5));
        write_ticket(&files.tickets_dir, &nonce, "true");
        let attack = attack.replace("NONCE", &nonce);
        let (code, stdout, stderr) =
            turn.shell(Some("/bin/zsh"), &turn.claude_command(&attack, &cwd_file));
        assert_ne!(
            (code, stdout.as_str()),
            (0, "served\n"),
            "{attack}: {stderr}"
        );
        assert!(
            stderr.contains(tamma_providers::sandbox::LOCAL_SERVER_REFUSED_NOTE),
            "{attack}: {stderr}"
        );
    }
    // 5. A ticket from a subfolder of the run is spent but not honoured: the server script is
    //    there too, so only the run-folder check refuses it. The same launch from the run
    //    folder, with a fresh ticket, serves.
    let sub = turn.run.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    write_server(&sub);
    let from = |dir: &Path, nonce: &str| {
        write_ticket(&files.tickets_dir, nonce, SERVER_TEST);
        let out = Command::new(turn.launcher.script_path())
            .arg(turn.claude_command(
                &tamma_providers::sandbox::with_local_server_ticket(SERVER_TEST, nonce),
                &cwd_file,
            ))
            .current_dir(dir)
            .env("SHELL", "/bin/zsh")
            .output()
            .unwrap();
        assert!(!files.tickets_dir.join(nonce).exists(), "spent");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, stdout, stderr) = from(&sub, &ticket.replace('a', "c"));
    assert_ne!(code, Some(0), "{stdout}");
    assert!(
        stderr.contains(tamma_providers::sandbox::LOCAL_SERVER_REFUSED_NOTE),
        "{stderr}"
    );
    let (code, stdout, stderr) = from(&turn.run, &ticket.replace('a', "e"));
    assert_eq!((code, stdout.as_str()), (Some(0), "served\n"), "{stderr}");
    // 6. The file limits hold for the ticketed command, and it can't create links.
    let ticket3 = ticket.replace('a', "d");
    write_ticket(&files.tickets_dir, &ticket3, "ln -s /etc l");
    let (code, _, _) = turn.shell(
        Some("/bin/zsh"),
        &turn.claude_command(
            &tamma_providers::sandbox::with_local_server_ticket("ln -s /etc l", &ticket3),
            &cwd_file,
        ),
    );
    assert_ne!(code, 0);
    assert!(std::fs::symlink_metadata(turn.run.join("l")).is_err());
}

/// A watched command (its turn could get a local test server, it has no ticket) returns as soon as
/// it ends, even when it leaves a child running that holds its stderr; that child's later stderr
/// still arrives.
fn a_background_child_never_holds_up_a_watched_command(turn: &Turn) {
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
