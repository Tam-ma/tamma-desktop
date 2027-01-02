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
        let ssh_file = home.join(".ssh/id_preview_secret");
        let npmrc_file = home.join(".npmrc");

        // Server probes every sandbox boundary (denied secret read, outside write, non-loopback
        // network connect, cleaned env) while serving its local page on injected `$PORT`.
        let script = format!(
            r#"
import errno, http.server, json, os, socket, socketserver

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

        drop(guard);
        assert!(
            !pids.contains(preview_pid),
            "preview PID must be unregistered on drop"
        );
        println!("preview_sandbox_macos: confined preview server + loopback page load: ok");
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
                }),
                "local:test",
            )
            .unwrap();
        let wid = started["workflow_id"].as_str().unwrap().to_owned();
        let st = wf.workflow_status(json!({"workflow_id": wid})).unwrap();
        assert_eq!(
            st["status"], "waiting",
            "broken preview sandbox must pause for computer-only fallback, got: {st}"
        );
        assert!(
            !wf_marker.exists(),
            "broken preview sandbox must NEVER execute command unprotected"
        );

        let inbox = wf
            .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
            .unwrap();
        let task = inbox["tasks"].as_array().unwrap().first().unwrap();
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
                "wait": true,
            }),
            "local:test",
        )
        .unwrap();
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
        println!("preview_sandbox_macos: broken sandbox computer-only fallback + decline skip: ok");
    }

    pub fn run() {
        test_preview_confined_while_local_page_loads();
        test_broken_sandbox_never_falls_back_silently();
    }
}
