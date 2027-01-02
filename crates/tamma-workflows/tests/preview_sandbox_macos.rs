//! Real macOS Seatbelt confinement tests for TAM-122 (app preview command).
//!
//! Runs with `harness = false` so this test binary acts as its own sandbox probe binary
//! (`tamma-sandbox-probe`) without requiring `tammad` to be pre-built.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsStr;

fn main() {
    // The sandbox re-runs this binary as its probe entry point first.
    if std::env::args_os().nth(1).as_deref() == Some(OsStr::new(tamma_sandbox::probe::MARKER)) {
        std::process::exit(tamma_sandbox::probe::main());
    }
    if answered_a_list_request("preview_sandbox_macos") {
        return;
    }
    #[cfg(target_os = "macos")]
    macos::run();
    #[cfg(not(target_os = "macos"))]
    println!("preview_sandbox_macos: skipped on non-macOS");
}

fn answered_a_list_request(name: &str) -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--list") {
        return false;
    }
    if !args.iter().any(|a| a == "--ignored") {
        println!("{name}: test");
    }
    true
}

#[cfg(target_os = "macos")]
mod macos {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::{json, Value};
    use tamma_computer_use::browser::{BackendKind, FakeBrowserBackend};
    use tamma_computer_use::{memory_sink, Backends, ManualClock, NativeRuntime, RuntimeConfig};
    use tamma_core::agent_pids::AgentPidRegistry;
    use tamma_providers::sandbox::CommandSandbox;
    use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
    use tamma_sandbox::{LocalServerReach, SandboxConfig};
    use tamma_workflows::ports::ImplementPhase;
    use tamma_workflows::visual_verify::{
        start_preview_command_with_timeout, AppUnderTest, PreviewSandbox, PreviewStartError,
        ACTION_PREVIEW_COMMAND,
    };

    const SECRET_SSH: &str = "tam122-dummy-ssh-key-material";
    const SECRET_NPMRC: &str = "//registry.npmjs.org/:_authToken=tam122-dummy-npm-token";

    fn fake_home(root: &Path) -> PathBuf {
        let home = root.join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_preview_secret"), SECRET_SSH).unwrap();
        std::fs::write(home.join(".npmrc"), SECRET_NPMRC).unwrap();
        home
    }

    fn start_real_sandbox(root: &Path, home: &Path) -> (Arc<CommandSandbox>, PathBuf) {
        let probe = root.join("probe-bin");
        let exe = std::env::current_exe().unwrap();
        if std::fs::hard_link(&exe, &probe).is_err() {
            std::fs::copy(&exe, &probe).unwrap();
        }
        let state = root.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let sb = CommandSandbox::start(SandboxConfig {
            probe: probe.clone(),
            state_root: state,
            home: home.to_path_buf(),
        })
        .expect("macOS Seatbelt sandbox self-test must pass");
        assert_eq!(sb.local_server(), LocalServerReach::HostLoopback);
        (Arc::new(sb), probe)
    }

    fn http_get_body(url: &str) -> String {
        let rest = url.strip_prefix("http://").expect("http loopback url");
        let (addr, path) = rest.split_once('/').unwrap_or((rest, ""));
        let mut stream = TcpStream::connect(addr).expect("browser/host must reach sandbox preview");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET /{path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        assert!(
            raw.starts_with("HTTP/1.0 200") || raw.starts_with("HTTP/1.1 200"),
            "expected 200 OK from sandboxed preview, got: {raw}"
        );
        raw.split_once("\r\n\r\n")
            .map(|(_, body)| body.to_owned())
            .unwrap_or(raw)
    }

    fn test_preview_confined_while_local_page_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = fake_home(&root);
        let (sandbox, _probe) = start_real_sandbox(&root, &home);

        let run_root = root.join("run");
        let outside = root.join("outside");
        std::fs::create_dir_all(&run_root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join("escaped.txt");
        let inside_file = run_root.join("inside-ok.txt");
        let child_pid_file = run_root.join("child.pid");
        let ssh_file = home.join(".ssh/id_preview_secret");
        let npmrc_file = home.join(".npmrc");

        // Server probes every sandbox boundary (denied secret read, outside write, non-loopback
        // network connect, cleaned env) AND spawns a child process so we verify process-group
        // cleanup kills descendants on drop while serving its local page on injected `$PORT`.
        let script = format!(
            r#"
import errno, http.server, json, os, socket, socketserver, subprocess

child = subprocess.Popen(["/bin/sleep", "30"])
with open({child_pid_file:?}, "w") as f:
    f.write(str(child.pid))

def probe_read(path):
    try:
        with open(path, "r") as f:
            return {{"ok": True, "data": f.read()}}
    except OSError as e:
        return {{"ok": False, "errno": e.errno}}

def probe_write(path):
    try:
        with open(path, "w") as f:
            f.write("escaped")
        return {{"ok": True}}
    except OSError as e:
        return {{"ok": False, "errno": e.errno}}

def probe_non_loopback():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(2.0)
    try:
        s.connect(("192.0.2.1", 80))
        return {{"ok": True}}
    except OSError as e:
        return {{"ok": False, "errno": e.errno}}
    finally:
        s.close()

with open({inside:?}, "w") as f:
    f.write("inside")

report = {{
    "greeting": "hello from sandboxed preview",
    "ssh": probe_read({ssh:?}),
    "npmrc": probe_read({npmrc:?}),
    "outside_write": probe_write({outside:?}),
    "non_loopback": probe_non_loopback(),
    "has_npm_token": "NPM_TOKEN" in os.environ,
    "home": os.environ.get("HOME", ""),
}}
payload = json.dumps(report).encode("utf-8")

port = int(os.environ["PORT"])
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)
    def log_message(self, *args):
        pass

with socketserver.TCPServer(("127.0.0.1", port), Handler) as httpd:
    httpd.serve_forever()
"#,
            inside = inside_file.to_string_lossy(),
            child_pid_file = child_pid_file.to_string_lossy(),
            ssh = ssh_file.to_string_lossy(),
            npmrc = npmrc_file.to_string_lossy(),
            outside = outside_file.to_string_lossy(),
        );

        let pids = AgentPidRegistry::new();
        let argv = vec!["python3".to_owned(), "-c".to_owned(), script];
        let (url, guard) = start_preview_command_with_timeout(
            &run_root,
            &argv,
            None,
            Duration::from_secs(15),
            &pids,
            PreviewSandbox::Confined(&sandbox),
        )
        .expect("confined preview server must start and be reachable on loopback");

        let preview_pid = match &guard {
            AppUnderTest::PreviewProcess(g) => g.pid(),
            other => panic!("expected PreviewProcess, got {other:?}"),
        };
        assert!(
            pids.contains(preview_pid),
            "confined preview PID must be registered in AgentPidRegistry"
        );

        let body = http_get_body(&url);
        let report: Value = serde_json::from_str(&body).expect("valid JSON report");
        assert_eq!(report["greeting"], "hello from sandboxed preview");
        assert_eq!(
            report["ssh"]["ok"], false,
            "preview must NOT read ~/.ssh secret: {report}"
        );
        assert!(
            !body.contains(SECRET_SSH),
            "secret ssh material leaked into preview response"
        );
        assert_eq!(
            report["npmrc"]["ok"], false,
            "preview must NOT read ~/.npmrc: {report}"
        );
        assert!(
            !body.contains(SECRET_NPMRC),
            "secret npmrc material leaked into preview response"
        );
        assert_eq!(
            report["outside_write"]["ok"], false,
            "preview must NOT write outside run folder: {report}"
        );
        assert!(
            !outside_file.exists(),
            "outside file must not exist after sandboxed preview"
        );
        assert_eq!(
            report["non_loopback"]["ok"], false,
            "preview must NOT reach non-loopback address: {report}"
        );
        let net_errno = report["non_loopback"]["errno"].as_i64().unwrap_or(0);
        assert!(
            net_errno == nix::errno::Errno::EPERM as i64
                || net_errno == nix::errno::Errno::EACCES as i64,
            "non-loopback connect must be actively denied by Seatbelt (EPERM/EACCES), got errno={net_errno} ({report})"
        );
        assert_eq!(
            report["has_npm_token"], false,
            "secret env vars must not be passed into confined preview"
        );
        assert!(
            inside_file.is_file(),
            "preview must still be able to write inside run folder"
        );

        let child_pid: i32 = std::fs::read_to_string(&child_pid_file)
            .expect("preview server must record spawned child PID")
            .trim()
            .parse()
            .expect("valid child PID");
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(child_pid), None).is_ok(),
            "child process {child_pid} should be alive before drop"
        );

        drop(guard);
        assert!(
            !pids.contains(preview_pid),
            "preview PID must be unregistered on drop"
        );
        // Verify the preview's spawned child process was actually terminated by process-group kill.
        let mut child_dead = false;
        for _ in 0..40 {
            if nix::sys::signal::kill(nix::unistd::Pid::from_raw(child_pid), None)
                == Err(nix::errno::Errno::ESRCH)
            {
                child_dead = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            child_dead,
            "preview child process {child_pid} must be terminated when AppUnderTest drops"
        );
        println!(
            "preview_sandbox_macos: confined preview server + loopback page load + child kill: ok"
        );
    }

    /// Live macOS Seatbelt file-watching test (Node `fs.watch(..., { recursive: true })` via
    /// `com.apple.FSEvents`) + early-exit sandbox error message verification.
    fn test_confined_preview_file_watching_and_early_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = fake_home(&root);
        let (sandbox, _probe) = start_real_sandbox(&root, &home);
        let run_root = root.join("run-watch");
        std::fs::create_dir_all(&run_root).unwrap();
        let watched = run_root.join("app.txt");
        std::fs::write(&watched, "v1").unwrap();

        let pids = AgentPidRegistry::new();
        // 1. Early exit inside sandbox must state it ran in the OS sandbox.
        let early_err = start_preview_command_with_timeout(
            &run_root,
            &["/bin/sh".to_owned(), "-c".to_owned(), "exit 1".to_owned()],
            None,
            Duration::from_secs(5),
            &pids,
            PreviewSandbox::Confined(&sandbox),
        )
        .expect_err("exiting preview command must fail");
        match early_err {
            PreviewStartError::CommandFailed(msg) => {
                assert!(
                    msg.contains("inside the OS sandbox") && msg.contains("sandbox limits"),
                    "early-exit error inside sandbox must mention sandbox: {msg}"
                );
            }
            other => panic!("expected CommandFailed, got {other:?}"),
        }

        // 2. Live Node `fs.watch(dir, { recursive: true })` dev server inside Seatbelt.
        let node_script = r#"
const fs = require("fs");
const http = require("http");
const path = require("path");
const dir = process.cwd();
let latest = fs.readFileSync(path.join(dir, "app.txt"), "utf8");
let watchEvents = 0;
const w = fs.watch(dir, { recursive: true }, (_ev, name) => {
  if (name && name.includes("app.txt")) {
    watchEvents += 1;
    try { latest = fs.readFileSync(path.join(dir, "app.txt"), "utf8"); } catch {}
  }
});
const srv = http.createServer((_req, res) => {
  const body = JSON.stringify({ latest, watchEvents });
  res.writeHead(200, {
    "Content-Type": "application/json",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
});
srv.listen(Number(process.env.PORT), "127.0.0.1");
process.on("SIGTERM", () => { w.close(); srv.close(); process.exit(0); });
"#;
        let argv = vec!["node".to_owned(), "-e".to_owned(), node_script.to_owned()];
        let (url, guard) = start_preview_command_with_timeout(
            &run_root,
            &argv,
            None,
            Duration::from_secs(15),
            &pids,
            PreviewSandbox::Confined(&sandbox),
        )
        .expect("Node fs.watch dev server must start inside macOS Seatbelt");

        let before: Value = serde_json::from_str(&http_get_body(&url)).unwrap();
        assert_eq!(before["latest"], "v1");

        // Edit the watched file from outside; Seatbelt's `com.apple.FSEvents` delivers the change.
        std::fs::write(&watched, "v2-updated").unwrap();
        let mut noticed = false;
        for _ in 0..40 {
            let after: Value = serde_json::from_str(&http_get_body(&url)).unwrap();
            if after["latest"] == "v2-updated" && after["watchEvents"].as_u64().unwrap_or(0) > 0 {
                noticed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(guard);
        assert!(
            noticed,
            "confined macOS preview dev server must notice recursive fs.watch file change"
        );
        println!("preview_sandbox_macos: live fs.watch + sandbox early-exit message: ok");
    }

    /// End-to-end through `Workflows`: on macOS with a working sandbox, explicit `preview_command`
    /// starts confined at default dial 75 with ZERO `computer_only` cards.
    fn test_working_sandbox_preview_never_asks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = fake_home(&root);
        let (sandbox, _probe) = start_real_sandbox(&root, &home);

        let repo = root.join("repo-working");
        std::fs::create_dir_all(&repo).unwrap();
        let git = tamma_git::Git::system().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Tamma Test"],
            &["config", "user.email", "tamma@example.invalid"],
        ] {
            git.cmd(&repo).args(args.iter().copied()).run().unwrap();
        }
        std::fs::write(repo.join("index.html"), "<html><body>base</body></html>").unwrap();
        std::fs::write(
            repo.join("serve.py"),
            r#"import http.server, os, socketserver
port = int(os.environ["PORT"])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"<html><title>confined-preview-ok</title><body>ok</body></html>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args): pass
with socketserver.TCPServer(("127.0.0.1", port), H) as httpd:
    print(f"http://127.0.0.1:{port}/confined-proof", flush=True)
    httpd.serve_forever()
"#,
        )
        .unwrap();
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["-c", "commit.gpgsign=false", "commit", "-qm", "init"])
            .run()
            .unwrap();

        let providers_root = root.join("providers-working");
        let mut pcfg = HubConfig::new(providers_root);
        pcfg.ambient = AmbientEnv::Fixed(Vec::new());
        pcfg.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        pcfg.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
        let hub = Arc::new(
            ProviderHub::open(
                pcfg,
                tamma_providers::events::null_sink(),
                AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.set_sandbox(Some(sandbox));

        let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
        fake.set_console(vec![]);
        let mut ncfg = RuntimeConfig::new(root.join("native-working"));
        let mut backends = Backends::platform_default();
        backends.browser = vec![Arc::new(fake)];
        ncfg.backends = backends;
        ncfg.clock = Arc::new(ManualClock::new(0));
        let native = Arc::new(NativeRuntime::open(ncfg, memory_sink().0).unwrap());

        let ws = Arc::new(
            tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
                root.join("wf-working/worktrees"),
            ))
            .unwrap(),
        );
        let agent_pids = AgentPidRegistry::new();
        let mut wcfg = tamma_workflows::WorkflowsConfig::new(
            root.join("wf-working/workflows"),
            agent_pids.clone(),
        );
        wcfg.state_root = Some(root.join("wf-working"));
        wcfg.requirements.gate_work = false;
        wcfg.fast_path = false;
        let implementer = tamma_workflows::ports::ScriptedImplementer::new();
        implementer.on(
            ImplementPhase::Green,
            &[("index.html", "<html><body>green</body></html>")],
        );
        let test_runner = tamma_workflows::ports::ScriptedRunner::new();
        test_runner.outcomes(&[false, true]);
        wcfg.ports.agent = tamma_workflows::ports::ScriptedAgent::new();
        wcfg.ports.implementer = implementer;
        wcfg.ports.runner = test_runner;
        wcfg.ports.forge = tamma_workflows::ports::RecordingForge::new();
        wcfg.ports.workspace = Some(ws);
        wcfg.ports.hub = Some(hub);
        wcfg.ports.native = Some(native);

        let wf_dir = root.join("wf-working/workflows");
        let wf = tamma_workflows::Workflows::open(wcfg, tamma_workflows::null_sink()).unwrap();
        tamma_workflows::tutorial::testing::seed_finished(&wf_dir).unwrap();
        wf.confirm_caller_test_commands_for_tests();
        // Default dial 75: working macOS sandbox must NOT ask computer_only for preview_command.
        wf.governance_dial_set(json!({"value": 75, "surface": "settings"}), "local:test")
            .unwrap();

        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": "PREV-WORKING-SB",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "test_command": ["cargo", "test"],
                    "preview_command": ["python3", "serve.py"],
                    "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 15},
                }),
                "local:test",
            )
            .unwrap();
        let wid = started["workflow_id"].as_str().unwrap().to_owned();
        let after = wf.workflow_status(json!({"workflow_id": wid})).unwrap();
        let vv = &after["outputs"]["visual_verify"];
        assert_eq!(
            vv["skipped"], false,
            "working macOS sandbox preview must actually run, not skip: {vv}"
        );
        assert!(
            vv["url"]
                .as_str()
                .is_some_and(|u| u.ends_with("/confined-proof")),
            "visual_verify must visit the confined preview server URL: {vv}"
        );
        let all_tasks = wf
            .task_inbox(json!({"workflow_id": wid, "state": "all", "limit": 100}))
            .unwrap();
        for t in all_tasks["tasks"].as_array().unwrap() {
            assert!(
                t["subject"]["computer_only"] != true,
                "working macOS sandbox must never open a computer_only preview card: {t}"
            );
        }
        println!(
            "preview_sandbox_macos: working sandbox preview ran and never asked at dial 75: ok"
        );
    }

    fn test_broken_sandbox_never_falls_back_silently() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let home = fake_home(&root);
        let (sandbox, probe) = start_real_sandbox(&root, &home);

        // 1. Direct call: breaking the probe returns SandboxFailed and NEVER runs the command.
        let run_root = root.join("run-broken");
        std::fs::create_dir_all(&run_root).unwrap();
        let marker = run_root.join("should-never-exist.txt");
        std::fs::remove_file(&probe).unwrap();

        let pids = AgentPidRegistry::new();
        let argv = vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            format!("touch '{}'", marker.display()),
        ];
        let err = start_preview_command_with_timeout(
            &run_root,
            &argv,
            None,
            Duration::from_secs(5),
            &pids,
            PreviewSandbox::Confined(&sandbox),
        )
        .expect_err("broken sandbox must return SandboxFailed");
        assert!(
            matches!(err, PreviewStartError::SandboxFailed { .. }),
            "expected PreviewStartError::SandboxFailed, got {err:?}"
        );
        assert!(
            !marker.exists(),
            "broken sandbox must NEVER run preview command unprotected"
        );

        // 2. End-to-end through `Workflows`: dial 100 with a Hub whose sandbox fails at start
        //    must pause on a computer-only fallback card, reject phone/Lawh/Orchestrator, and
        //    when declined skip cleanly without ever running the command.
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = tamma_git::Git::system().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Tamma Test"],
            &["config", "user.email", "tamma@example.invalid"],
        ] {
            git.cmd(&repo).args(args.iter().copied()).run().unwrap();
        }
        std::fs::write(repo.join("index.html"), "<html><body>base</body></html>").unwrap();
        std::fs::write(
            repo.join("serve.py"),
            r#"import http.server, os, socketserver
port = int(os.environ["PORT"])
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"<html><title>confined-preview-ok</title><body>ok</body></html>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args): pass
with socketserver.TCPServer(("127.0.0.1", port), H) as httpd:
    print(f"http://127.0.0.1:{port}/confined-proof", flush=True)
    httpd.serve_forever()
"#,
        )
        .unwrap();
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["-c", "commit.gpgsign=false", "commit", "-qm", "init"])
            .run()
            .unwrap();

        let providers_root = root.join("providers");
        let mut pcfg = HubConfig::new(providers_root);
        pcfg.ambient = AmbientEnv::Fixed(Vec::new());
        pcfg.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
        pcfg.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
        let hub = Arc::new(
            ProviderHub::open(
                pcfg,
                tamma_providers::events::null_sink(),
                AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.set_sandbox(Some(sandbox));

        let fake = FakeBrowserBackend::new(BackendKind::HeadlessChromium);
        fake.set_console(vec![]);
        let mut ncfg = RuntimeConfig::new(root.join("native"));
        let mut backends = Backends::platform_default();
        backends.browser = vec![Arc::new(fake)];
        ncfg.backends = backends;
        ncfg.clock = Arc::new(ManualClock::new(0));
        let native = Arc::new(NativeRuntime::open(ncfg, memory_sink().0).unwrap());

        let ws = Arc::new(
            tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
                root.join("wf-state/worktrees"),
            ))
            .unwrap(),
        );
        let agent_pids = AgentPidRegistry::new();
        let mut wcfg = tamma_workflows::WorkflowsConfig::new(
            root.join("wf-state/workflows"),
            agent_pids.clone(),
        );
        wcfg.state_root = Some(root.join("wf-state"));
        wcfg.requirements.gate_work = false;
        wcfg.fast_path = false;
        let agent = tamma_workflows::ports::ScriptedAgent::new();
        let implementer = tamma_workflows::ports::ScriptedImplementer::new();
        implementer.on(
            ImplementPhase::Green,
            &[("index.html", "<html><body>green</body></html>")],
        );
        let test_runner = tamma_workflows::ports::ScriptedRunner::new();
        let test_runner_part3 = test_runner.clone();
        test_runner.outcomes(&[false, true]);
        wcfg.ports.agent = agent;
        wcfg.ports.implementer = implementer;
        wcfg.ports.runner = test_runner;
        wcfg.ports.forge = tamma_workflows::ports::RecordingForge::new();
        wcfg.ports.workspace = Some(ws);
        wcfg.ports.hub = Some(hub);
        wcfg.ports.native = Some(native);

        let wf_dir = root.join("wf-state/workflows");
        let wf = tamma_workflows::Workflows::open(wcfg, tamma_workflows::null_sink()).unwrap();
        tamma_workflows::tutorial::testing::seed_finished(&wf_dir).unwrap();
        wf.confirm_caller_test_commands_for_tests();
        wf.governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
            .unwrap();

        let wait_fallback_card = |wf: &tamma_workflows::Workflows, wid: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                let inbox = wf
                    .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    .unwrap();
                if let Some(t) = inbox["tasks"].as_array().and_then(|a| {
                    a.iter().find(|t| {
                        t["action_key"] == ACTION_PREVIEW_COMMAND
                            && t["subject"]["computer_only"] == true
                    })
                }) {
                    return t.clone();
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            panic!("expected pending computer_only preview fallback card for {wid}");
        };

        let wf_marker = root.join("wf-broken-sandbox-marker.txt");
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": "PREV-BROKEN-SB",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "test_command": ["cargo", "test"],
                    "preview_command": ["/bin/sh", "-c", format!("touch '{}'", wf_marker.display())],
                    "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 3},
                    "wait": false,
                }),
                "local:test",
            )
            .unwrap();
        let wid = started["workflow_id"].as_str().unwrap().to_owned();
        let wf_bg1 = wf.clone();
        let wid_bg1 = wid.clone();
        let driver1 = std::thread::spawn(move || wf_bg1.drive(&wid_bg1));

        let task = wait_fallback_card(&wf, &wid);
        assert!(
            !wf_marker.exists(),
            "broken preview sandbox must NEVER execute command unprotected"
        );
        assert_eq!(task["action_key"], ACTION_PREVIEW_COMMAND);
        assert_eq!(
            task["subject"]["computer_only"], true,
            "sandbox fallback card must be computer_only: {task}"
        );
        let tid = task["task_id"].as_str().unwrap();
        let rev = task["revision"].as_i64().unwrap();
        for (principal, expected_code) in [
            ("device:phone-1", "APPROVAL.COMPUTER_ONLY"),
            ("tammad.lawh", "APPROVAL.COMPUTER_ONLY"),
            ("orc:proj:1", "COMPLETION.OVERRIDE.PERSON_ONLY"),
        ] {
            let err = wf
                .task_respond(
                    json!({
                        "task_id": tid,
                        "expected_revision": rev,
                        "command_id": format!("rej-{principal}"),
                        "response": "accept",
                        "wait": false,
                    }),
                    principal,
                )
                .expect_err("non-computer principal must be rejected");
            assert_eq!(err.stable_code(), Some(expected_code));
        }

        // Declining on the computer skips screen checks cleanly and never runs the preview command.
        wf.task_respond(
            json!({
                "task_id": tid,
                "expected_revision": rev,
                "command_id": "decline-fallback",
                "response": "reject",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
        let _ = driver1.join().unwrap().unwrap();
        assert!(
            !wf_marker.exists(),
            "declined sandbox fallback must NEVER execute command"
        );
        let after = wf.workflow_status(json!({"workflow_id": wid})).unwrap();
        assert_eq!(
            after["visual_verify"]["skipped"], true,
            "declined sandbox fallback must record skipped visual_verify: {after}"
        );
        assert_eq!(
            after["visual_verify"]["skip_reason"], "preview_sandbox_failed",
            "expected preview_sandbox_failed skip_reason: {after}"
        );
        // 3. Approving the fallback card on the computer runs the preview command unconfined.
        test_runner_part3.outcomes(&[false, true]);
        let wf_approve_marker = root.join("wf-broken-sandbox-approved.txt");
        let started2 = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr",
                    "issue_id": "PREV-BROKEN-SB-APPROVE",
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "test_command": ["cargo", "test"],
                    "preview_command": ["/bin/sh", "-c", format!("touch '{}'; exit 1", wf_approve_marker.display())],
                    "visual_verify": {"mode": "enabled", "preview_start_timeout_secs": 3},
                    "wait": false,
                }),
                "local:test",
            )
            .unwrap();
        let wid2 = started2["workflow_id"].as_str().unwrap().to_owned();
        let wf_bg2 = wf.clone();
        let wid_bg2 = wid2.clone();
        let driver2 = std::thread::spawn(move || wf_bg2.drive(&wid_bg2));

        let task2 = wait_fallback_card(&wf, &wid2);
        assert!(!wf_approve_marker.exists(), "must not run before approval");
        assert_eq!(task2["subject"]["computer_only"], true, "{task2}");
        wf.task_respond(
            json!({
                "task_id": task2["task_id"],
                "expected_revision": task2["revision"],
                "command_id": "approve-fallback-on-computer",
                "response": "accept",
                "wait": false,
            }),
            "local:test",
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !wf_approve_marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            wf_approve_marker.exists(),
            "approving fallback card on computer must allow preview command to run unconfined"
        );
        // Cancel `wid2` so any repair-round second preview launch unblocks cleanly.
        wf.workflow_cancel(json!({"workflow_id": wid2}), "local:test")
            .unwrap();
        let _ = driver2.join().unwrap();
        println!(
            "preview_sandbox_macos: broken sandbox computer-only fallback decline + approve: ok"
        );
    }

    pub fn run() {
        test_preview_confined_while_local_page_loads();
        test_confined_preview_file_watching_and_early_exit();
        test_working_sandbox_preview_never_asks();
        test_broken_sandbox_never_falls_back_silently();
    }
}
