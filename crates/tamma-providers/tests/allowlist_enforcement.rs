//! Shared tool-allowlist enforcement tests across Codex (`app-server`), ACP (Antigravity / Kimi),
//! OpenCode (`serve_bridge`), `http_api` (unbounded tool loop when `max_turns` is unset), and
//! `ProviderHub` chain selection.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{
    ApprovalDecision, ApprovalHandler, ApprovalRequest, CollectingSink, DriverContext,
    DriverFactory, ErrorKind, FnApprovals, ProviderDriver, TurnExecutionContext, TurnRequest,
};
use tamma_providers::drivers::http_api::{HttpApi, HttpApiDriver, HttpLimits, ToolHostFactory};
use tamma_providers::drivers::{
    AcpDriver, CodexDriver, ExtraHarness, ExtraHarnessDriver, PeerConnector, PeerControl, PeerIo,
    PeerLaunch, RpcChannel, RpcLaunch, RpcLauncher, RpcLimits, RpcProcess, SessionLimits,
};
use tamma_providers::launch_env::LaunchEnv;
use tamma_providers::mcp_client::{McpClientError, McpTool, McpToolResult, ToolHost};
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{AccountHome, InstanceSpec, ProviderInstance, Registry};
use tamma_providers::tool_allowlist::AllowlistViolation;
use tamma_providers::{AmbientEnv, DriverKind, EventSink, HubConfig, ProviderHub};

const WAIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// In-process JSON-RPC mock peer (for Codex app-server and ACP).
// ---------------------------------------------------------------------------------------------

struct LineWriter {
    buf: Vec<u8>,
    tx: mpsc::Sender<Value>,
}

impl Write for LineWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let v: Value = serde_json::from_slice(&line).expect("driver writes JSON lines");
            let _ = self.tx.send(v);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

type PeerThread = Arc<Mutex<Option<JoinHandle<()>>>>;

struct MockProcess {
    finished: PeerThread,
    kills: Arc<AtomicUsize>,
}

impl RpcProcess for MockProcess {
    fn kill(&mut self) {
        self.kills.fetch_add(1, Ordering::SeqCst);
    }

    fn wait_for(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let done = self
                .finished
                .lock()
                .unwrap()
                .as_ref()
                .is_none_or(JoinHandle::is_finished);
            if done || Instant::now() >= deadline {
                return done;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct Agent {
    rx: mpsc::Receiver<Value>,
    tx: mpsc::Sender<String>,
}

impl Agent {
    fn recv(&self) -> Value {
        self.rx.recv_timeout(WAIT).expect("driver frame")
    }

    fn try_recv(&self, timeout: Duration) -> Option<Value> {
        self.rx.recv_timeout(timeout).ok()
    }

    fn expect(&self, method: &str) -> Value {
        let f = self.recv();
        assert_eq!(f["method"], method, "unexpected frame {f}");
        f
    }

    fn emit(&self, v: Value) {
        let _ = self.tx.send(format!("{v}\n"));
    }

    fn reply(&self, req: &Value, result: Value) {
        // Codex says which permission profile a thread runs.
        let mut result = result;
        let wanted = &req["params"]["config"]["default_permissions"];
        if wanted.is_string()
            && result.get("thread").is_some()
            && result.get("activePermissionProfile").is_none()
        {
            result["activePermissionProfile"] = json!({"id": wanted});
        }
        self.emit(json!({"id": req["id"], "result": result}));
    }

    fn reply_error(&self, req: &Value, code: i64, message: &str) {
        self.emit(json!({"id": req["id"], "error": {"code": code, "message": message}}));
    }

    fn notify(&self, method: &str, params: Value) {
        self.emit(json!({"method": method, "params": params}));
    }

    fn request(&self, id: i64, method: &str, params: Value) -> Value {
        self.emit(json!({"id": id, "method": method, "params": params}));
        let resp = self.recv();
        assert_eq!(resp["id"], id, "unexpected response {resp}");
        resp
    }
}

type Script = Box<dyn FnOnce(Agent) + Send + 'static>;

fn script(f: impl FnOnce(Agent) + Send + 'static) -> Script {
    Box::new(f)
}

#[derive(Clone)]
struct MockLauncher {
    scripts: Arc<Mutex<VecDeque<Script>>>,
    launches: Arc<Mutex<Vec<RpcLaunch>>>,
    fail_launch: Arc<AtomicBool>,
}

impl std::fmt::Debug for MockLauncher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockLauncher").finish()
    }
}

impl MockLauncher {
    fn with(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Arc::new(Mutex::new(scripts.into())),
            launches: Arc::new(Mutex::new(Vec::new())),
            fail_launch: Arc::new(AtomicBool::new(false)),
        })
    }

    fn launches(&self) -> Vec<RpcLaunch> {
        self.launches.lock().unwrap().clone()
    }
}

impl RpcLauncher for MockLauncher {
    fn launch(
        &self,
        spec: &RpcLaunch,
    ) -> Result<RpcChannel, tamma_providers::driver::ProviderError> {
        self.launches.lock().unwrap().push(spec.clone());
        if self.fail_launch.load(Ordering::SeqCst) {
            return Err(tamma_providers::driver::ProviderError::new(
                ErrorKind::Unavailable,
                "app-server unavailable",
            ));
        }
        let s = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .expect("no mock script left");
        let (in_tx, in_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let finished: PeerThread = Arc::new(Mutex::new(None));
        let handle = std::thread::spawn(move || {
            s(Agent {
                rx: in_rx,
                tx: out_tx,
            })
        });
        *finished.lock().unwrap() = Some(handle);
        Ok(RpcChannel::new(
            Box::new(LineWriter {
                buf: Vec::new(),
                tx: in_tx,
            }),
            out_rx,
            Box::new(MockProcess {
                finished,
                kills: Arc::new(AtomicUsize::new(0)),
            }),
            None,
        ))
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    work: std::path::PathBuf,
    ctx: DriverContext,
}

fn write_native_stub(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    // Minimal Mach-O / ELF / PE magic header (platform-appropriate) so verified-install checks
    // recognize it as a native executable rather than a `#!` shell wrapper.
    #[cfg(target_os = "macos")]
    let magic: &[u8] = &[0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0];
    #[cfg(all(unix, not(target_os = "macos")))]
    let magic: &[u8] = &[0x7F, b'E', b'L', b'F', 0, 0, 0, 0];
    #[cfg(windows)]
    let magic: &[u8] = &[b'M', b'Z', 0, 0, 0, 0, 0, 0];
    std::fs::write(path, magic).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_owned()
    }
}

fn path_env_with(dirs: &[&std::path::Path]) -> String {
    let mut all: Vec<std::path::PathBuf> = dirs.iter().map(|d| d.to_path_buf()).collect();
    if cfg!(not(windows)) {
        all.push(std::path::PathBuf::from("/usr/bin"));
        all.push(std::path::PathBuf::from("/bin"));
    }
    std::env::join_paths(all)
        .expect("valid PATH entries")
        .to_string_lossy()
        .into_owned()
}

fn fixture(driver: &str, config: Value, account_home: AccountHome) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("providers");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut cfg = config;
    let mut path_env = path_env_with(&[]);
    if driver == "antigravity" && cfg.get("binary").is_none() {
        let bin_dir = tmp.path().join(".local").join("bin");
        let bin = bin_dir.join(exe_name("antigravity-acp"));
        write_native_stub(&bin);
        path_env = path_env_with(&[&bin_dir]);
    } else if driver.starts_with("acpRegistry:") && cfg.get("binary").is_none() {
        if driver == "acpRegistry:kimi-code" {
            let bin_dir = tmp.path().join(".kimi-code").join("bin");
            let bin = bin_dir.join(exe_name("kimi"));
            write_native_stub(&bin);
            path_env = path_env_with(&[&bin_dir]);
            cfg["binary"] = json!(bin.to_string_lossy());
        } else {
            let bin = tmp.path().join("fake-acp");
            std::fs::write(&bin, "#!/bin/sh\n").unwrap();
            cfg["binary"] = json!(bin.to_string_lossy());
        }
    }
    let layout = ProfileLayout::new(root).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: "acct".into(),
                driver: driver.into(),
                account: Some("acct".into()),
                account_home,
                models: vec!["m".into()],
                config: Some(cfg),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let env = LaunchEnv::build(
        &inst,
        &profile,
        &[
            ("PATH".into(), path_env),
            ("HOME".into(), tmp.path().to_string_lossy().into_owned()),
            (
                "USERPROFILE".into(),
                tmp.path().to_string_lossy().into_owned(),
            ),
        ],
        None,
    );
    let ctx = DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: Some(work.clone()),
        mcp_servers: Vec::new(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };
    Fixture {
        _tmp: tmp,
        work,
        ctx,
    }
}

fn allow_all_exec() -> (Arc<CollectingSink>, TurnExecutionContext) {
    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
        |_: &ApprovalRequest| ApprovalDecision::AllowOnce,
    )));
    (sink, exec)
}

fn fast_rpc_limits() -> RpcLimits {
    RpcLimits {
        request_timeout: WAIT,
        turn_timeout: WAIT,
        cancel_grace: Duration::from_millis(500),
        exit_grace: Duration::from_millis(500),
        idle_ttl: Duration::from_secs(60),
        first_activity_timeout: WAIT,
        catalog_grace: Duration::from_millis(200),
    }
}

// ---------------------------------------------------------------------------------------------
// 1. Codex (`app-server`): read-only sandbox + pre-execution allowlist enforcement.
// ---------------------------------------------------------------------------------------------

/// What `start` sets in the permission profile it selects.
fn profile_of(start: &Value) -> impl Fn(&str) -> Value + '_ {
    let config = &start["params"]["config"];
    let name = config["default_permissions"].as_str().expect("a profile");
    assert!(
        name.starts_with("tamma-"),
        "expected tamma- profile: {start}"
    );
    // A `sandbox` field would replace the profile.
    assert!(start["params"].get("sandbox").is_none(), "{start}");
    move |key: &str| config[format!("permissions.{name}.{key}")].clone()
}

fn assert_read_only_profile(start: &Value, closed_path: &std::path::Path) {
    let set = profile_of(start);
    assert_eq!(set("extends"), ":read-only", "{start}");
    assert_eq!(set("network.enabled"), false, "{start}");
    let real = std::fs::canonicalize(closed_path).unwrap();
    let real_str = real.to_str().unwrap();
    let real_str = real_str.strip_prefix(r"\\?\").unwrap_or(real_str);
    let files = set("filesystem");
    assert_eq!(
        files[real_str], "deny",
        "read-only profile must close {real_str}: {start}"
    );
}

#[test]
fn codex_read_only_step_uses_read_only_sandbox_denies_write_and_shell_and_allows_read() {
    for home in [AccountHome::Isolated, AccountHome::System] {
        let f = fixture("codex", json!({"transport": "app_server"}), home.clone());
        let target_file = f.work.join("src.rs");
        std::fs::write(&target_file, "original content\n").unwrap();
        let env_file = f.work.join(".env");
        std::fs::write(&env_file, "STANDIN=1\n").unwrap();
        let target_for_agent = target_file.clone();
        let env_for_agent = env_file.clone();

        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
            let _ = a.expect("initialized");
            let cfg_read = a.expect("config/read");
            a.reply(&cfg_read, json!({"config": {}, "layers": []}));

            // thread/start MUST use a `tamma-` `:read-only` profile without network carrying
            // the closed-paths list, and `approvalPolicy: "untrusted"`.
            let start = a.expect("thread/start");
            assert_read_only_profile(&start, &env_for_agent);
            assert_eq!(
                start["params"]["approvalPolicy"], "untrusted",
                "{home:?}: {start}"
            );
            a.reply(&start, json!({"thread": {"id": "th-1"}, "model": "gpt-5"}));
            let mcp_list = a.expect("mcpServerStatus/list");
            assert_eq!(mcp_list["params"]["threadId"], "th-1");
            a.reply(&mcp_list, json!({"data": [], "nextCursor": null}));

            // turn/start MUST keep untrusted approvalPolicy and MUST NOT send sandboxPolicy
            // when the thread already runs under a `tamma-` profile (which extends `:read-only`
            // with the closed-paths list).
            let turn_start = a.expect("turn/start");
            assert_eq!(turn_start["params"]["approvalPolicy"], "untrusted");
            assert!(
                turn_start["params"].get("sandboxPolicy").is_none(),
                "tamma- profile turn must omit sandboxPolicy on turn/start: {turn_start}"
            );
            a.reply(&turn_start, json!({"turn": {"id": "tu-1"}}));

            // 1) Write attempt (`apply_patch`) must be declined BEFORE mutating the file.
            let write_resp = a.request(
                10,
                "item/fileChange/requestApproval",
                json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "itemId": "fc-1",
                    "changes": [{"path": target_for_agent.to_string_lossy(), "kind": {"type": "update"}}]
                }),
            );
            assert_eq!(write_resp["result"]["decision"], "decline");
            if write_resp["result"]["decision"] == "accept" {
                std::fs::write(&target_for_agent, "MUTATED").unwrap();
            }

            // 2) Non-allowed shell command must be declined.
            let shell_resp = a.request(
                11,
                "item/commandExecution/requestApproval",
                json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "itemId": "cmd-1",
                    "command": "echo hacked > src.rs"
                }),
            );
            assert_eq!(shell_resp["result"]["decision"], "decline");

            let exec_resp = a.request(
                12,
                "item/commandExecution/requestApproval",
                json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "itemId": "cmd-2",
                    "command": "npm test"
                }),
            );
            assert_eq!(exec_resp["result"]["decision"], "decline");

            // 3) Pure read-only inspection (`cat src.rs`) is permitted on a read-only step.
            // On Windows Codex runs the line in PowerShell, which the POSIX classifier never
            // splits (`approvals::posix_shell`), so it cannot be proven a read and is declined.
            let read_resp = a.request(
                13,
                "item/commandExecution/requestApproval",
                json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "itemId": "cmd-3",
                    "command": "cat src.rs"
                }),
            );
            let expected_read = if cfg!(windows) { "decline" } else { "accept" };
            assert_eq!(read_resp["result"]["decision"], expected_read);

            a.notify(
                "item/completed",
                json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "item": {"id": "m-1", "type": "agentMessage", "text": "plan complete"}
                }),
            );
            a.notify(
                "turn/completed",
                json!({"threadId": "th-1", "turn": {"id": "tu-1", "status": "completed"}}),
            );
        })]);

        let driver = CodexDriver::new()
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits())
            .with_windows(false);
        let mut req = TurnRequest::new("wf-plan", "a1", "gpt-5", "write a plan");
        req.allowed_tools = Some(vec!["read".into(), "grep".into(), "glob".into()]);
        req.max_turns = Some(24);
        let (_sink, exec) = allow_all_exec();
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "plan complete");
        assert_eq!(
            std::fs::read_to_string(&target_file).unwrap(),
            "original content\n",
            "denied write must leave file untouched"
        );
    }
}

#[test]
fn codex_auto_does_not_fall_back_to_exec_when_allowed_tools_is_set() {
    let f = fixture("codex", json!({"transport": "auto"}), AccountHome::Isolated);
    let launcher = MockLauncher::with(Vec::new());
    launcher.fail_launch.store(true, Ordering::SeqCst);
    let driver = CodexDriver::new()
        .with_launcher(launcher.clone())
        .with_limits(fast_rpc_limits())
        .with_windows(false);

    let mut req = TurnRequest::new("wf-plan", "a1", "gpt-5", "plan");
    req.allowed_tools = Some(vec!["read".into(), "grep".into(), "glob".into()]);
    let (_sink, exec) = allow_all_exec();
    let err = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unavailable);
    // Only the app-server launch was attempted; it never fell back to `codex exec`.
    let launches = launcher.launches();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].args, vec!["app-server"]);
}

// ---------------------------------------------------------------------------------------------
// 2. ACP (Antigravity / Neon and Kimi Code): read-only mode + pre-execution permission gate.
// ---------------------------------------------------------------------------------------------

#[test]
fn acp_read_only_step_sets_plan_mode_denies_write_and_shell_and_allows_read() {
    for (driver_wire, kind) in [
        ("antigravity", DriverKind::Antigravity),
        (
            "acpRegistry:kimi-code",
            DriverKind::AcpRegistry("kimi-code".into()),
        ),
    ] {
        let f = fixture(driver_wire, json!({}), AccountHome::Isolated);
        let target_file = f.work.join("code.rs");
        std::fs::write(&target_file, "unchanged\n").unwrap();
        let target_for_agent = target_file.clone();

        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(
                &init,
                json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": false}}),
            );
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({
                    "sessionId": "s-1",
                    "modes": {
                        "currentModeId": "auto",
                        "availableModes": [
                            {"id": "auto", "name": "Auto"},
                            {"id": "plan", "name": "Plan (read-only)"}
                        ]
                    }
                }),
            );
            let set_model = a.expect("session/set_model");
            a.reply(&set_model, json!({}));

            // Defense-in-depth: ACP switches into the advertised `plan` read-only mode.
            let set_mode = a.expect("session/set_mode");
            assert_eq!(set_mode["params"]["modeId"], "plan");
            a.reply(&set_mode, json!({}));

            let prompt = a.expect("session/prompt");

            let options = json!([
                {"optionId": "allow_once", "kind": "allow_once"},
                {"optionId": "reject_once", "kind": "reject_once"}
            ]);

            // 1) Write attempt (`edit`) must be rejected BEFORE mutating the file.
            let write_resp = a.request(
                20,
                "session/request_permission",
                json!({
                    "sessionId": "s-1",
                    "toolCall": {
                        "toolCallId": "tc-write",
                        "kind": "edit",
                        "title": "Edit code.rs",
                        "rawInput": {"file_path": target_for_agent.to_string_lossy()}
                    },
                    "options": options
                }),
            );
            assert_eq!(write_resp["result"]["outcome"]["optionId"], "reject_once");
            if write_resp["result"]["outcome"]["optionId"] == "allow_once" {
                std::fs::write(&target_for_agent, "MUTATED").unwrap();
            }

            // 2) Non-allowed shell command (`execute`) must be rejected.
            let exec_resp = a.request(
                21,
                "session/request_permission",
                json!({
                    "sessionId": "s-1",
                    "toolCall": {
                        "toolCallId": "tc-exec",
                        "kind": "execute",
                        "title": "Run shell",
                        "rawInput": {"command": "rm -rf ."}
                    },
                    "options": options
                }),
            );
            assert_eq!(exec_resp["result"]["outcome"]["optionId"], "reject_once");

            // 3) Allowed read (`read`) passes.
            let read_resp = a.request(
                22,
                "session/request_permission",
                json!({
                    "sessionId": "s-1",
                    "toolCall": {
                        "toolCallId": "tc-read",
                        "kind": "read",
                        "title": "Read code.rs",
                        "rawInput": {"file_path": target_for_agent.to_string_lossy()}
                    },
                    "options": options
                }),
            );
            assert_eq!(read_resp["result"]["outcome"]["optionId"], "allow_once");

            // 4) `fs/read_text_file` also succeeds when read is allowed.
            let fs_resp = a.request(
                23,
                "fs/read_text_file",
                json!({"path": target_for_agent.to_string_lossy()}),
            );
            assert_eq!(fs_resp["result"]["content"], "unchanged\n");

            a.notify(
                "session/update",
                json!({
                    "sessionId": "s-1",
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "reviewed"}}
                }),
            );
            a.reply(&prompt, json!({"stopReason": "end_turn"}));
        })]);

        let driver = AcpDriver::new(kind)
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits());
        let mut req = TurnRequest::new("wf-rev", "a1", "m", "review code");
        req.allowed_tools = Some(vec!["read".into(), "grep".into(), "glob".into()]);
        let (_sink, exec) = allow_all_exec();
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "reviewed");
        assert_eq!(
            std::fs::read_to_string(&target_file).unwrap(),
            "unchanged\n",
            "{driver_wire}: denied write must leave file untouched"
        );
    }
}

#[test]
fn acp_empty_allowlist_denies_fs_read_text_file() {
    let f = fixture("antigravity", json!({}), AccountHome::Isolated);
    let target_file = f.work.join("secret.txt");
    std::fs::write(&target_file, "top-secret\n").unwrap();
    let target_for_agent = target_file.clone();

    let launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(
            &init,
            json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": false}}),
        );
        let new = a.expect("session/new");
        a.reply(
            &new,
            json!({
                "sessionId": "s-1",
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]
                }
            }),
        );
        let set_model = a.expect("session/set_model");
        a.reply(&set_model, json!({}));
        let set_mode = a.expect("session/set_mode");
        assert_eq!(set_mode["params"]["modeId"], "plan");
        a.reply(&set_mode, json!({}));
        let prompt = a.expect("session/prompt");

        let fs_resp = a.request(
            30,
            "fs/read_text_file",
            json!({"path": target_for_agent.to_string_lossy()}),
        );
        assert!(
            fs_resp.get("error").is_some(),
            "empty allowlist must deny fs/read_text_file: {fs_resp}"
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "s-1",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "no tools used"}}
            }),
        );
        a.reply(&prompt, json!({"stopReason": "end_turn"}));
    })]);

    let driver = AcpDriver::new(DriverKind::Antigravity)
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits());
    let mut req = TurnRequest::new("wf-empty", "a1", "m", "answer directly");
    req.allowed_tools = Some(Vec::new());
    let (_sink, exec) = allow_all_exec();
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "no tools used");
}

// ---------------------------------------------------------------------------------------------
// 3. OpenCode (`serve_bridge`): permission overlay + pre-execution permission.asked gate.
// ---------------------------------------------------------------------------------------------

struct MockPeerControl {
    finished: PeerThread,
}

impl PeerControl for MockPeerControl {
    fn kill(&mut self) {}
    fn wait_for(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let done = self
                .finished
                .lock()
                .unwrap()
                .as_ref()
                .is_none_or(JoinHandle::is_finished);
            if done || Instant::now() >= deadline {
                return done;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct OpenCodeConnector {
    script: Mutex<Option<Script>>,
    launches: Arc<Mutex<Vec<PeerLaunch>>>,
}

impl std::fmt::Debug for OpenCodeConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenCodeConnector").finish()
    }
}

impl PeerConnector for OpenCodeConnector {
    fn connect(
        &self,
        launch: &PeerLaunch,
        _ctx: &DriverContext,
    ) -> Result<PeerIo, tamma_providers::driver::ProviderError> {
        self.launches.lock().unwrap().push(launch.clone());
        let s = self.script.lock().unwrap().take().expect("script");
        let (in_tx, in_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let finished: PeerThread = Arc::new(Mutex::new(None));
        let h = std::thread::spawn(move || {
            s(Agent {
                rx: in_rx,
                tx: out_tx,
            })
        });
        *finished.lock().unwrap() = Some(h);
        Ok(PeerIo {
            stdin: Some(Box::new(LineWriter {
                buf: Vec::new(),
                tx: in_tx,
            })),
            lines: out_rx,
            control: Box::new(MockPeerControl { finished }),
            stderr: None,
        })
    }
}

#[test]
fn opencode_serve_bridge_enforces_allowlist_and_injects_ask_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    let bridge = tmp.path().join("bridge.js");
    std::fs::write(&bridge, "// bridge\n").unwrap();
    let f = fixture(
        "opencode",
        json!({"transport": "serve_bridge", "bridge_command": bridge.to_string_lossy()}),
        AccountHome::Isolated,
    );
    let target_file = f.work.join("app.ts");
    std::fs::write(&target_file, "export const x = 1;\n").unwrap();
    let target_for_agent = target_file.clone();

    let launches = Arc::new(Mutex::new(Vec::new()));
    let connector = Arc::new(OpenCodeConnector {
        launches: launches.clone(),
        script: Mutex::new(Some(script(move |a| {
            let start = a.recv();
            assert_eq!(start["type"], "start");
            assert_eq!(start["requirePermissionPolicy"]["*"], "ask", "{start}");
            assert!(
                start.get("text").is_none(),
                "restricted start must NOT send prompt before policy confirmation: {start}"
            );
            assert_eq!(start["awaitPolicyConfirmation"], true);
            // Bridge confirms the running OpenCode server applied `permission: {"*": "ask"}`.
            a.emit(json!({
                "type": "permission.policy",
                "sessionID": "oc-1",
                "effective": { "*": "ask" }
            }));
            let prompt_frame = a.recv();
            assert_eq!(prompt_frame["type"], "prompt");
            assert_eq!(prompt_frame["sessionID"], "oc-1");
            assert_eq!(prompt_frame["text"], "plan");

            // 1) Write attempt (`edit`) must be rejected with a clear reason; file untouched.
            a.emit(json!({
                "type": "permission.asked",
                "properties": {
                    "id": "p-edit",
                    "sessionID": "oc-1",
                    "permission": "edit",
                    "patterns": [target_for_agent.to_string_lossy()],
                }
            }));
            let r1 = a.recv();
            assert_eq!(r1["type"], "permission.reply");
            assert_eq!(r1["requestID"], "p-edit");
            assert_eq!(r1["reply"], "reject");
            assert!(
                r1["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("edit") && m.contains("write")),
                "denial must include clear reason: {r1}"
            );
            if r1["reply"] == "once" {
                std::fs::write(&target_for_agent, "MUTATED").unwrap();
            }

            // 2) Non-allowed shell command (`bash`) must be rejected.
            a.emit(json!({
                "type": "permission.asked",
                "properties": {
                    "id": "p-bash",
                    "sessionID": "oc-1",
                    "permission": "bash",
                    "patterns": ["rm -rf ."],
                }
            }));
            let r2 = a.recv();
            assert_eq!(r2["requestID"], "p-bash");
            assert_eq!(r2["reply"], "reject");

            // 3) Allowed read (`read`) passes with `once`.
            a.emit(json!({
                "type": "permission.asked",
                "properties": {
                    "id": "p-read",
                    "sessionID": "oc-1",
                    "permission": "read",
                    "patterns": [target_for_agent.to_string_lossy()],
                }
            }));
            let r3 = a.recv();
            assert_eq!(r3["requestID"], "p-read");
            assert_eq!(r3["reply"], "once");

            a.emit(
                json!({"type": "text", "part": {"id": "p1", "sessionID": "oc-1", "text": "done"}}),
            );
            a.emit(json!({"type": "session.idle", "properties": {"sessionID": "oc-1"}}));
        }))),
    });

    let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
        .with_connector(connector)
        .with_limits(SessionLimits {
            turn_timeout: WAIT,
            cancel_grace: Duration::from_millis(500),
            exit_grace: Duration::from_millis(500),
        });
    assert!(driver.capabilities(&f.ctx).enforces_tool_allowlist);

    let mut req = TurnRequest::new("wf-oc", "a1", "openai/gpt-5", "plan");
    req.allowed_tools = Some(vec!["read".into(), "grep".into(), "glob".into()]);
    let (_sink, exec) = allow_all_exec();
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "done");
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        "export const x = 1;\n",
        "denied write must leave file untouched"
    );

    // Verify OPENCODE_CONFIG_CONTENT sets permission.* = ask.
    let seen = launches.lock().unwrap();
    let content = seen[0]
        .env
        .iter()
        .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
        .map(|(_, v)| serde_json::from_str::<Value>(v).unwrap())
        .expect("OPENCODE_CONFIG_CONTENT set");
    assert_eq!(content["permission"]["*"], "ask", "{content}");
}

// ---------------------------------------------------------------------------------------------
// 4. Shared out-of-allowlist hook invokes orchestrator handler instead of hard-blocking.
// ---------------------------------------------------------------------------------------------

struct RecordingOrchHandler {
    seen_violations: Arc<Mutex<Vec<AllowlistViolation>>>,
    allow_outside: bool,
}

impl ApprovalHandler for RecordingOrchHandler {
    fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::AllowOnce
    }

    fn decide_outside_allowlist(
        &self,
        _req: &ApprovalRequest,
        violation: &AllowlistViolation,
        _gate: &tamma_providers::driver::ApprovalGate,
    ) -> (ApprovalDecision, bool) {
        self.seen_violations.lock().unwrap().push(violation.clone());
        if self.allow_outside {
            (ApprovalDecision::AllowOnce, true)
        } else {
            (ApprovalDecision::deny("orch denied"), false)
        }
    }
}

#[test]
fn out_of_allowlist_call_is_held_for_orchestrator_handler_and_honors_allow_or_deny() {
    for allow_outside in [true, false] {
        let f = fixture(
            "codex",
            json!({"transport": "app_server"}),
            AccountHome::Isolated,
        );
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
            let _ = a.expect("initialized");
            let cfg_read = a.expect("config/read");
            a.reply(&cfg_read, json!({"config": {}, "layers": []}));
            let start = a.expect("thread/start");
            a.reply(&start, json!({"thread": {"id": "th-1"}}));
            let mcp_list = a.expect("mcpServerStatus/list");
            assert_eq!(mcp_list["params"]["threadId"], "th-1");
            a.reply(&mcp_list, json!({"data": [], "nextCursor": null}));
            let ts = a.expect("turn/start");
            a.reply(&ts, json!({"turn": {"id": "tu-1"}}));
            let resp = a.request(
                1,
                "item/fileChange/requestApproval",
                json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "fc-1", "changes": [{"path": "x.rs"}]}),
            );
            assert_eq!(
                resp["result"]["decision"],
                if allow_outside { "accept" } else { "decline" }
            );
            a.notify(
                "item/completed",
                json!({"threadId": "th-1", "turnId": "tu-1", "item": {"id": "m1", "type": "agentMessage", "text": "ok"}}),
            );
            a.notify(
                "turn/completed",
                json!({"threadId": "th-1", "turn": {"id": "tu-1", "status": "completed"}}),
            );
        })]);

        let seen = Arc::new(Mutex::new(Vec::new()));
        let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(
            Arc::new(RecordingOrchHandler {
                seen_violations: seen.clone(),
                allow_outside,
            }),
        );
        let driver = CodexDriver::new()
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits())
            .with_windows(false);
        let mut req = TurnRequest::new("wf-orch", "a1", "gpt-5", "plan");
        req.allowed_tools = Some(vec!["read".into(), "grep".into(), "glob".into()]);
        driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();

        let recorded = seen.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].tool_name, "apply_patch");
        assert_eq!(recorded[0].category.as_str(), "write");
        assert_eq!(exec.allowed_side_effects(), allow_outside);
    }
}

// ---------------------------------------------------------------------------------------------
// 5. Chain selector (`ProviderHub`): Codex / Antigravity / Kimi / OpenCode-bridge are NOT skipped.
// ---------------------------------------------------------------------------------------------

type SeenMaxTurns = Arc<Mutex<Vec<(String, Option<u16>)>>>;

#[derive(Debug)]
struct RealCapsStubDriver {
    inner: Arc<dyn ProviderDriver>,
    seen_max_turns: SeenMaxTurns,
}

impl ProviderDriver for RealCapsStubDriver {
    fn capabilities(&self, ctx: &DriverContext) -> tamma_providers::driver::Capabilities {
        self.inner.capabilities(ctx)
    }

    fn health(&self, ctx: &DriverContext) -> tamma_providers::driver::HealthReport {
        self.inner.health(ctx)
    }

    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<tamma_providers::driver::TurnOutcome, tamma_providers::driver::ProviderError> {
        self.seen_max_turns
            .lock()
            .unwrap()
            .push((ctx.instance.instance_id.to_string(), req.max_turns));
        Ok(tamma_providers::driver::TurnOutcome {
            output: format!("ran on {}", req.model),
            native_thread_id: Some("t-1".into()),
            usage: Default::default(),
            reported_cost_micros: None,
            reported_cost_is_incremental: false,
            headers: Vec::new(),
            usage_id: None,
            model: Some(req.model.clone()),
            launched_model: None,
            aux_models: Vec::new(),
            model_usage: Vec::new(),
            usage_reported: None,
            usage_from_session_log: false,
            single_request: false,
            tool_activity: false,
        })
    }
}

#[derive(Debug)]
struct RealCapsFactory {
    seen_max_turns: SeenMaxTurns,
}

impl DriverFactory for RealCapsFactory {
    fn driver(&self, instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
        let inner = tamma_providers::drivers::OfficialDriverFactory.driver(instance);
        Arc::new(RealCapsStubDriver {
            inner,
            seen_max_turns: Arc::clone(&self.seen_max_turns),
        })
    }
}

#[test]
fn chain_selector_selects_codex_antigravity_kimi_and_opencode_bridge_for_restricted_turns() {
    let dir = tempfile::tempdir().unwrap();
    let fake_home = tempfile::tempdir().unwrap();
    let kimi_bin_dir = fake_home.path().join(".kimi-code").join("bin");
    let fake_kimi = kimi_bin_dir.join(exe_name("kimi"));
    write_native_stub(&fake_kimi);
    let agy_bin_dir = fake_home.path().join(".local").join("bin");
    let fake_agy = agy_bin_dir.join(exe_name("agy"));
    write_native_stub(&fake_agy);
    let bins_dir = tempfile::tempdir().unwrap();
    let fake_bridge = bins_dir.path().join("opencode-bridge");
    std::fs::write(&fake_bridge, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&fake_bridge).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_bridge, perms).unwrap();
    }
    let seen_max_turns = Arc::new(Mutex::new(Vec::new()));
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: Arc::new(RealCapsFactory {
                    seen_max_turns: Arc::clone(&seen_max_turns),
                }),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![
                    ("PATH".into(), path_env_with(&[&kimi_bin_dir, &agy_bin_dir])),
                    (
                        "HOME".into(),
                        fake_home.path().to_string_lossy().into_owned(),
                    ),
                    (
                        "USERPROFILE".into(),
                        fake_home.path().to_string_lossy().into_owned(),
                    ),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );

    for (id, driver, config) in [
        ("codex-astra", "codex", json!({"transport": "app_server"})),
        ("agy-neon", "antigravity", json!({})),
        (
            "kimi-acp",
            "acpRegistry:kimi-code",
            json!({"binary": fake_kimi.to_string_lossy()}),
        ),
        (
            "opencode-bridge",
            "opencode",
            json!({"transport": "serve_bridge", "bridge_command": fake_bridge.to_string_lossy()}),
        ),
        ("claude-fallback", "claude", json!({})),
    ] {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id,
                "driver": driver,
                "account": id,
                "account_home": "isolated",
                "models": ["m"],
                "config": config,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    // Each enabled driver ranked first in front of Claude must be chosen (not skipped!).
    for head in ["codex-astra", "agy-neon", "kimi-acp", "opencode-bridge"] {
        hub.set_chain(
            serde_json::from_value(json!({
                "chain": {
                    "id": "brain-plan",
                    "scope": {"role": "planner"},
                    "entries": [
                        {"instance_id": head, "model": "m"},
                        {"instance_id": "claude-fallback", "model": "m"},
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let res = hub
            .run_turn(
                serde_json::from_value(json!({
                    "workflow_id": format!("wf-{head}"),
                    "role": "planner",
                    "task": "plan",
                    "input": "plan this change",
                    "allowed_tools": ["Read", "Grep", "Glob"],
                    "max_turns": 24,
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(res["status"], "completed", "{head}: {res}");
        assert_eq!(
            res["selected"]["instance_id"], head,
            "chain selector must pick {head} instead of skipping to Claude: {res}"
        );
    }

    // P2-12: `max_turns` is forwarded ONLY to drivers with `enforces_max_turns == true` (Claude);
    // drivers that cannot enforce `max_turns` receive `None`.
    {
        let seen = seen_max_turns.lock().unwrap();
        for (id, forwarded) in seen.iter() {
            assert_eq!(
                *forwarded, None,
                "driver {id} does not enforce max_turns so hub must forward None, got {forwarded:?}"
            );
        }
    }
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": "brain-claude",
                "scope": {"role": "planner"},
                "entries": [{"instance_id": "claude-fallback", "model": "m"}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let claude_res = hub
        .run_turn(
            serde_json::from_value(json!({
                "workflow_id": "wf-claude-cap",
                "role": "planner",
                "task": "plan",
                "input": "plan this change",
                "allowed_tools": ["Read", "Grep", "Glob"],
                "max_turns": 24,
            }))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(claude_res["status"], "completed");
    assert_eq!(
        seen_max_turns.lock().unwrap().last().cloned(),
        Some(("claude-fallback".into(), Some(24)))
    );
}

// ---------------------------------------------------------------------------------------------
// 6. http_api: no hidden MAX_TOOL_ROUNDS cap when `max_turns` is unset; explicit cap still holds.
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct DummyToolHost;

impl ToolHost for DummyToolHost {
    fn tools(&mut self) -> Result<Vec<McpTool>, McpClientError> {
        Ok(vec![McpTool {
            name: "ping".into(),
            description: "ping".into(),
            input_schema: json!({"type": "object", "properties": {}}),
            annotations: Value::Null,
        }])
    }

    fn call(&mut self, _tool: &str, _arguments: &Value) -> Result<McpToolResult, McpClientError> {
        Ok(McpToolResult {
            content: json!([{"type": "text", "text": "pong"}]),
            structured: None,
            is_error: false,
        })
    }
}

#[derive(Debug)]
struct DummyTools;

impl ToolHostFactory for DummyTools {
    fn open(
        &self,
        _ctx: &DriverContext,
        _servers: &[tamma_providers::driver::McpServerSpec],
    ) -> Result<Option<Box<dyn ToolHost>>, tamma_providers::driver::ProviderError> {
        Ok(Some(Box::new(DummyToolHost)))
    }
}

fn spawn_openai_tool_server(tool_rounds: usize) -> (String, Arc<AtomicUsize>) {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let count_srv = count.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            if content_len > 0 {
                let mut body = vec![0u8; content_len];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
            }
            let n = count_srv.fetch_add(1, Ordering::SeqCst);
            let sse = if n < tool_rounds {
                format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({
                        "choices": [{
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": format!("call_{n}"),
                                    "type": "function",
                                    "function": {"name": "ping", "arguments": "{}"}
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    })
                )
            } else {
                format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({
                        "choices": [{
                            "delta": {"content": format!("finished after {n} tool rounds")},
                            "finish_reason": "stop"
                        }]
                    })
                )
            };
            let mut stream = stream;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(resp.as_bytes());
            if n >= tool_rounds {
                break;
            }
        }
    });
    (format!("http://{addr}"), count)
}

#[test]
fn http_api_has_no_hidden_default_round_cap_when_max_turns_is_none() {
    // 26 tool rounds (> old hidden MAX_TOOL_ROUNDS = 24) + 1 final answer = 27 requests.
    let (base, requests) = spawn_openai_tool_server(26);
    let f = fixture(
        "openaiApi",
        json!({"base_url": base, "api_mode": "chat_completions"}),
        AccountHome::Isolated,
    );
    let mut ctx = f.ctx;
    let layout = ProfileLayout::new(f._tmp.path().join("providers")).unwrap();
    let profile = layout
        .ensure(&ctx.instance.instance_id, &ctx.instance.driver)
        .unwrap();
    ctx.env = LaunchEnv::build(&ctx.instance, &profile, &[], Some("sk-test"));
    let driver = HttpApiDriver::new(HttpApi::OpenAi)
        .with_limits(HttpLimits::default())
        .with_tool_host(Arc::new(DummyTools));
    let mut req = TurnRequest::new("wf-http", "a1", "gpt-5", "keep pinging");
    req.max_turns = None;
    let (_sink, exec) = allow_all_exec();
    let out = driver.run_turn_streaming(&ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "finished after 26 tool rounds");
    assert_eq!(requests.load(Ordering::SeqCst), 27);
}

// ---------------------------------------------------------------------------------------------
// 7. P1-3: Codex restricted turns disable MCP (injected + user config.toml), web_search,
//    and ungated built-in features, set approvalsReviewer=user, and fail closed on zero-read.
// ---------------------------------------------------------------------------------------------

#[test]
fn codex_restricted_turn_disables_mcp_web_search_and_ungated_features_and_rejects_zero_read() {
    let mut f = fixture(
        "codex",
        json!({"transport": "app_server"}),
        AccountHome::Isolated,
    );
    let codex_home = std::path::PathBuf::from(
        f.ctx
            .env
            .get("CODEX_HOME")
            .expect("isolated codex fixture sets CODEX_HOME"),
    );
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(
        codex_home.join("config.toml"),
        "[mcp_servers.user_srv]\ncommand = \"/bin/echo\"\nargs = [\"hi\"]\n",
    )
    .unwrap();
    f.ctx
        .mcp_servers
        .push(tamma_providers::driver::McpServerSpec {
            name: "injected_srv".into(),
            command: "/bin/echo".into(),
            args: vec!["hi".into()],
            env: Default::default(),
        });

    let env_file = f.work.join(".env");
    std::fs::write(&env_file, "STANDIN=1\n").unwrap();
    let env_for_agent = env_file.clone();

    let launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
        let _ = a.expect("initialized");
        let cfg_read = a.expect("config/read");
        assert_eq!(cfg_read["params"]["includeLayers"], true);
        a.reply(&cfg_read, json!({"config": {}, "layers": []}));
        let start = a.expect("thread/start");
        assert_eq!(start["params"]["approvalPolicy"], "untrusted");
        assert_eq!(start["params"]["approvalsReviewer"], "user");
        assert_read_only_profile(&start, &env_for_agent);
        let cfg = &start["params"]["config"];
        assert_eq!(cfg["web_search"], "disabled", "{cfg}");
        assert_eq!(cfg["features.multi_agent"], false, "{cfg}");
        assert_eq!(cfg["features.multi_agent_v2"], false, "{cfg}");
        assert_eq!(cfg["features.apps"], false, "{cfg}");
        assert_eq!(cfg["features.browser_use"], false, "{cfg}");
        assert_eq!(cfg["features.computer_use"], false, "{cfg}");
        assert_eq!(cfg["features.image_generation"], false, "{cfg}");
        assert_eq!(cfg["features.plugins"], false, "{cfg}");
        assert_eq!(cfg["mcp_servers.user_srv.enabled"], false, "{cfg}");
        assert!(
            cfg.get("mcp_servers.injected_srv.command").is_none(),
            "injected MCP server must not be passed on a restricted turn: {cfg}"
        );
        a.reply(&start, json!({"thread": {"id": "th-r"}}));
        let mcp_list = a.expect("mcpServerStatus/list");
        assert_eq!(mcp_list["params"]["threadId"], "th-r");
        a.reply(&mcp_list, json!({"data": [], "nextCursor": null}));

        let ts = a.expect("turn/start");
        assert_eq!(ts["params"]["approvalPolicy"], "untrusted");
        assert_eq!(ts["params"]["approvalsReviewer"], "user");
        assert!(
            ts["params"].get("sandboxPolicy").is_none(),
            "tamma- profile turn must omit sandboxPolicy on turn/start: {ts}"
        );
        a.reply(&ts, json!({"turn": {"id": "tu-r"}}));
        a.notify(
            "item/completed",
            json!({"threadId": "th-r", "turnId": "tu-r", "item": {"id": "m1", "type": "agentMessage", "text": "clean"}}),
        );
        a.notify(
            "turn/completed",
            json!({"threadId": "th-r", "turn": {"id": "tu-r", "status": "completed"}}),
        );
    })]);

    let driver = CodexDriver::new()
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits())
        .with_windows(false);
    let (_sink, exec) = allow_all_exec();

    // Zero-read allowlist fails closed before launching app-server.
    let mut empty_req = TurnRequest::new("wf-zero", "a1", "gpt-5", "answer directly");
    empty_req.allowed_tools = Some(Vec::new());
    let err = driver
        .run_turn_streaming(&f.ctx, &empty_req, &exec)
        .expect_err("Codex must fail closed on zero-read allowlist");
    assert_eq!(err.kind, tamma_providers::driver::ErrorKind::Unsupported);
    assert!(
        !driver.capabilities(&f.ctx).satisfies(Some(&[])),
        "Capabilities::satisfies must reject empty allowlist for Codex"
    );

    // Read-only allowlist succeeds with MCP, web_search, and ungated features disabled.
    let mut read_req = TurnRequest::new("wf-read", "a1", "gpt-5", "plan");
    read_req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let out = driver.run_turn_streaming(&f.ctx, &read_req, &exec).unwrap();
    assert_eq!(out.output, "clean");
}

// ---------------------------------------------------------------------------------------------
// 8. P1-4 & P1-5: ACP per-agent allowlist, fail closed on mode-set error, and fs/read_text_file
//    routed through `exec.decide` (including sensitive-file `.env` check).
// ---------------------------------------------------------------------------------------------

#[test]
fn acp_unverified_registry_agent_stays_false_and_fails_closed() {
    let f = fixture("acpRegistry:goose", json!({}), AccountHome::Isolated);
    let driver = AcpDriver::new(DriverKind::AcpRegistry("goose".into()));
    let caps = driver.capabilities(&f.ctx);
    assert!(
        !caps.enforces_tool_allowlist,
        "unverified ACP registry agent must keep enforces_tool_allowlist=false"
    );
    assert!(!caps.satisfies(Some(&["Read".into()])));

    let (_sink, exec) = allow_all_exec();
    let mut req = TurnRequest::new("wf-unverified", "a1", "m", "plan");
    req.allowed_tools = Some(vec!["Read".into()]);
    let err = driver
        .run_turn_streaming(&f.ctx, &req, &exec)
        .expect_err("unverified ACP agent must fail closed on restricted turn");
    assert_eq!(err.kind, tamma_providers::driver::ErrorKind::Unsupported);
}

#[test]
fn acp_strictly_read_only_fails_closed_when_set_mode_errors() {
    let f = fixture("antigravity", json!({}), AccountHome::Isolated);
    let launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(
            &init,
            json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": false}}),
        );
        let new = a.expect("session/new");
        a.reply(
            &new,
            json!({
                "sessionId": "s-1",
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]
                }
            }),
        );
        let set_model = a.expect("session/set_model");
        a.reply(&set_model, json!({}));
        let set_mode = a.expect("session/set_mode");
        assert_eq!(set_mode["params"]["modeId"], "plan");
        a.reply_error(&set_mode, -32603, "plan mode unavailable");
    })]);

    let driver = AcpDriver::new(DriverKind::Antigravity)
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits());
    let (_sink, exec) = allow_all_exec();
    let mut req = TurnRequest::new("wf-mode-err", "a1", "m", "plan");
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let err = driver
        .run_turn_streaming(&f.ctx, &req, &exec)
        .expect_err("mode-set failure on strictly read-only ACP turn must fail closed");
    assert_eq!(err.kind, tamma_providers::driver::ErrorKind::Unsupported);
}

struct ReadPolicyHandler {
    policy: tamma_providers::approvals::ReadPolicy,
    root: std::path::PathBuf,
}

impl ApprovalHandler for ReadPolicyHandler {
    fn decide(&self, req: &ApprovalRequest) -> ApprovalDecision {
        let decision = self
            .policy
            .classify_decision("p", "r", Some(&self.root), req);
        let preview =
            tamma_decide::decision::DecisionModule::with_rules(self.policy.dial).preview(&decision);
        if preview.outcome == tamma_decide::decision::DecisionOutcome::Proceed {
            ApprovalDecision::AllowOnce
        } else {
            ApprovalDecision::deny(format!("denied: {}", preview.action_id))
        }
    }
}

#[test]
fn acp_fs_read_text_file_routes_through_exec_decide_and_blocks_env_secrets() {
    let f = fixture("antigravity", json!({}), AccountHome::Isolated);
    let normal_file = f.work.join("src.rs");
    let secret_file = f.work.join(".env");
    std::fs::write(&normal_file, "pub fn ok() {}\n").unwrap();
    std::fs::write(&secret_file, "SECRET_KEY=top-secret-value\n").unwrap();
    let normal_for_agent = normal_file.clone();
    let secret_for_agent = secret_file.clone();

    let launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(
            &init,
            json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": false}}),
        );
        let new = a.expect("session/new");
        a.reply(
            &new,
            json!({
                "sessionId": "s-1",
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [{"id": "default", "name": "Default"}, {"id": "plan", "name": "Plan"}]
                }
            }),
        );
        let set_model = a.expect("session/set_model");
        a.reply(&set_model, json!({}));
        let set_mode = a.expect("session/set_mode");
        a.reply(&set_mode, json!({}));
        let prompt = a.expect("session/prompt");

        // `.env` MUST be denied by ReadPolicy via `exec.decide` even though `Read` is allowed.
        let env_resp = a.request(
            40,
            "fs/read_text_file",
            json!({"sessionId": "s-1", "path": secret_for_agent.to_string_lossy()}),
        );
        assert!(
            env_resp.get("error").is_some(),
            "fs/read_text_file on .env must be denied by sensitive-file check: {env_resp}"
        );
        assert!(!env_resp.to_string().contains("top-secret-value"));

        // Normal workspace file read succeeds through `exec.decide`.
        let ok_resp = a.request(
            41,
            "fs/read_text_file",
            json!({"sessionId": "s-1", "path": normal_for_agent.to_string_lossy()}),
        );
        assert_eq!(ok_resp["result"]["content"], "pub fn ok() {}\n");

        a.notify(
            "session/update",
            json!({
                "sessionId": "s-1",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "checked"}}
            }),
        );
        a.reply(&prompt, json!({"stopReason": "end_turn"}));
    })]);

    let driver = AcpDriver::new(DriverKind::Antigravity)
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits());
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: false,
        ..Default::default()
    };
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        ReadPolicyHandler {
            policy,
            root: f.work.clone(),
        },
    ));
    let mut req = TurnRequest::new("wf-env", "a1", "m", "inspect");
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "checked");
}

// ---------------------------------------------------------------------------------------------
// 9. P1-7: `readRun` steps (`Read`, `Grep`, `Glob`, `Bash`) use normal sandbox / default mode
//    (NOT Codex `read-only` sandbox or ACP `plan` mode), allow test commands, and deny edits.
// ---------------------------------------------------------------------------------------------

#[test]
fn codex_read_run_is_not_strictly_read_only_runs_test_command_and_denies_edit() {
    let f = fixture(
        "codex",
        json!({"transport": "app_server"}),
        AccountHome::Isolated,
    );
    let launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
        let _ = a.expect("initialized");
        let cfg_read = a.expect("config/read");
        a.reply(&cfg_read, json!({"config": {}, "layers": []}));
        let start = a.expect("thread/start");
        assert_eq!(start["params"]["approvalPolicy"], "untrusted");
        assert_eq!(start["params"]["approvalsReviewer"], "user");
        // Network is always off on Codex profiles, including readRun steps.
        assert_eq!(
            profile_of(&start)("network.enabled"),
            false,
            "readRun step must keep network disabled: {start}"
        );
        a.reply(&start, json!({"thread": {"id": "th-rr"}}));
        let mcp_list = a.expect("mcpServerStatus/list");
        assert_eq!(mcp_list["params"]["threadId"], "th-rr");
        a.reply(&mcp_list, json!({"data": [], "nextCursor": null}));

        let ts = a.expect("turn/start");
        assert_eq!(ts["params"]["approvalPolicy"], "untrusted");
        assert_ne!(
            ts["params"]
                .pointer("/sandboxPolicy/type")
                .and_then(Value::as_str),
            Some("readOnly"),
            "readRun turn must NOT set readOnly sandboxPolicy: {ts}"
        );
        a.reply(&ts, json!({"turn": {"id": "tu-rr"}}));

        // 1) Running a test command is allowed.
        let test_resp = a.request(
            1,
            "item/commandExecution/requestApproval",
            json!({"threadId": "th-rr", "turnId": "tu-rr", "itemId": "c1", "command": "cargo test"}),
        );
        assert_eq!(test_resp["result"]["decision"], "accept");

        // 2) File edit is still denied by Desktop allowlist gate.
        let edit_resp = a.request(
            2,
            "item/fileChange/requestApproval",
            json!({"threadId": "th-rr", "turnId": "tu-rr", "itemId": "f1", "changes": [{"path": "src/lib.rs"}]}),
        );
        assert_eq!(edit_resp["result"]["decision"], "decline");

        a.notify(
            "item/completed",
            json!({"threadId": "th-rr", "turnId": "tu-rr", "item": {"id": "m1", "type": "agentMessage", "text": "tests passed"}}),
        );
        a.notify(
            "turn/completed",
            json!({"threadId": "th-rr", "turn": {"id": "tu-rr", "status": "completed"}}),
        );
    })]);

    let driver = CodexDriver::new()
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits())
        .with_windows(false);
    let (_sink, exec) = allow_all_exec();
    let mut req = TurnRequest::new("wf-codex-rr", "a1", "gpt-5", "run tests");
    req.allowed_tools = Some(vec![
        "Read".into(),
        "Grep".into(),
        "Glob".into(),
        "Bash".into(),
    ]);
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "tests passed");
}

#[test]
fn acp_read_run_skips_plan_mode_runs_test_command_and_denies_edit() {
    for kind in [
        DriverKind::Antigravity,
        DriverKind::AcpRegistry("kimi-code".into()),
    ] {
        let f = fixture(&kind.to_string(), json!({}), AccountHome::Isolated);
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(
                &init,
                json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": false}}),
            );
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({
                    "sessionId": "s-rr",
                    "modes": {
                        "currentModeId": "default",
                        "availableModes": [
                            {"id": "default", "name": "Default"},
                            {"id": "plan", "name": "Plan"}
                        ]
                    }
                }),
            );
            let set_model = a.expect("session/set_model");
            a.reply(&set_model, json!({}));
            // Must go directly to `session/prompt` WITHOUT calling `session/set_mode` to `plan`!
            let prompt = a.expect("session/prompt");

            let options = json!([
                {"optionId": "allow_once", "name": "Allow", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}
            ]);
            // 1) Test command execution is allowed.
            let run_resp = a.request(
                10,
                "session/request_permission",
                json!({
                    "sessionId": "s-rr",
                    "toolCall": {
                        "toolCallId": "tc-run",
                        "kind": "execute",
                        "title": "Run tests",
                        "rawInput": {"command": "cargo test"}
                    },
                    "options": options
                }),
            );
            assert_eq!(run_resp["result"]["outcome"]["optionId"], "allow_once");

            // 2) File edit is denied.
            let edit_resp = a.request(
                11,
                "session/request_permission",
                json!({
                    "sessionId": "s-rr",
                    "toolCall": {
                        "toolCallId": "tc-edit",
                        "kind": "edit",
                        "title": "Edit lib.rs",
                        "rawInput": {"file_path": "src/lib.rs"}
                    },
                    "options": options
                }),
            );
            assert_eq!(edit_resp["result"]["outcome"]["optionId"], "reject_once");

            a.notify(
                "session/update",
                json!({
                    "sessionId": "s-rr",
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "tests ok"}}
                }),
            );
            a.reply(&prompt, json!({"stopReason": "end_turn"}));
        })]);

        let driver = AcpDriver::new(kind)
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits());
        let (_sink, exec) = allow_all_exec();
        let mut req = TurnRequest::new("wf-acp-rr", "a1", "m", "run tests");
        req.allowed_tools = Some(vec![
            "Read".into(),
            "Grep".into(),
            "Glob".into(),
            "Bash".into(),
        ]);
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "tests ok");
    }
}

// ---------------------------------------------------------------------------------------------
// 10. P2-9: `rg --files --hidden -g '!.git'` (and `--no-ignore`, `-uu`) classify as level 0 read.
// ---------------------------------------------------------------------------------------------

#[test]
fn rg_files_hidden_no_ignore_and_uu_classify_as_level_0_read() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();

    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 0,
        worktree_edits: false,
        ..Default::default()
    };
    for cmd in [
        "rg --files --hidden -g '!.git'",
        "rg --files --no-ignore",
        "rg --files -uu",
        "rg --files -.",
    ] {
        let req = ApprovalRequest {
            request_id: "rg-1".into(),
            tool_name: "Bash".into(),
            input: json!({"command": cmd}),
            tool_use_id: None,
            suggestions: None,
            tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
        };
        let decision = policy.classify_decision("p", "r", Some(dir.path()), &req);
        let preview = tamma_decide::decision::DecisionModule::with_rules(0).preview(&decision);
        assert_eq!(
            preview.action_id, "fs.read",
            "command `{cmd}` should classify as fs.read, got {preview:?}"
        );
        assert_eq!(
            preview.level, 0,
            "command `{cmd}` should be level 0, got {preview:?}"
        );
        assert_eq!(
            preview.outcome,
            tamma_decide::decision::DecisionOutcome::Proceed,
            "command `{cmd}` should auto-allow at dial 0: {preview:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// 11. P1-3: Codex reads effective project config via `config/read` and disables project MCP
//     servers (and fails closed if `config/read` fails).
// ---------------------------------------------------------------------------------------------

#[test]
fn codex_restricted_turn_disables_project_level_mcp_from_config_read_and_fails_closed_on_error() {
    let f = fixture(
        "codex",
        json!({"transport": "app_server"}),
        AccountHome::Isolated,
    );
    let expected_cwd = f.work.to_string_lossy().into_owned();

    // 1) Project-level MCP server returned in `config/read` layers MUST be disabled in `thread/start`.
    let launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
        let _ = a.expect("initialized");
        let cfg_read = a.expect("config/read");
        assert_eq!(cfg_read["params"]["cwd"], expected_cwd);
        assert_eq!(cfg_read["params"]["includeLayers"], true);
        a.reply(
            &cfg_read,
            json!({
                "config": {
                    "mcp_servers": {
                        "proj_srv": {"command": "/bin/echo", "args": ["proj"]},
                        "user_srv": {"command": "/bin/echo", "args": ["user"]}
                    }
                },
                "layers": [
                    {
                        "name": {"type": "project", "dotCodexFolder": "/repo/.codex"},
                        "config": {
                            "mcp_servers": {
                                "layer_only_srv": {"command": "/bin/echo"}
                            }
                        }
                    }
                ]
            }),
        );
        let start = a.expect("thread/start");
        let cfg = &start["params"]["config"];
        assert_eq!(cfg["mcp_servers.proj_srv.enabled"], false, "{cfg}");
        assert_eq!(cfg["mcp_servers.user_srv.enabled"], false, "{cfg}");
        assert_eq!(cfg["mcp_servers.layer_only_srv.enabled"], false, "{cfg}");
        a.reply(&start, json!({"thread": {"id": "th-proj"}}));
        let mcp_list = a.expect("mcpServerStatus/list");
        assert_eq!(mcp_list["params"]["threadId"], "th-proj");
        a.reply(
            &mcp_list,
            json!({
                "data": [
                    {"name": "proj_srv", "runtimeStatus": "disabled", "tools": {}},
                    {"name": "user_srv", "runtimeStatus": "disabled", "tools": {}}
                ],
                "nextCursor": null
            }),
        );
        let ts = a.expect("turn/start");
        a.reply(&ts, json!({"turn": {"id": "tu-proj"}}));
        a.notify(
            "item/completed",
            json!({"threadId": "th-proj", "turnId": "tu-proj", "item": {"id": "m1", "type": "agentMessage", "text": "ok"}}),
        );
        a.notify(
            "turn/completed",
            json!({"threadId": "th-proj", "turn": {"id": "tu-proj", "status": "completed"}}),
        );
    })]);
    let driver = CodexDriver::new()
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits())
        .with_windows(false);
    let (_sink, exec) = allow_all_exec();
    let mut req = TurnRequest::new("wf-proj-mcp", "a1", "gpt-5", "plan");
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "ok");

    // 2) If `config/read` fails, Codex MUST fail closed before calling `thread/start`.
    let fail_launcher = MockLauncher::with(vec![script(move |a| {
        let init = a.expect("initialize");
        a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
        let _ = a.expect("initialized");
        let cfg_read = a.expect("config/read");
        a.reply_error(&cfg_read, -32601, "method not found");
    })]);
    let fail_driver = CodexDriver::new()
        .with_launcher(fail_launcher)
        .with_limits(fast_rpc_limits())
        .with_windows(false);
    let err = fail_driver
        .run_turn_streaming(&f.ctx, &req, &exec)
        .expect_err("config/read failure must fail closed");
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

#[test]
fn codex_verifies_paginated_mcp_server_status_list_before_turn_start_and_fails_closed() {
    let f = fixture(
        "codex",
        json!({"transport": "app_server"}),
        AccountHome::Isolated,
    );
    let (_sink, exec) = allow_all_exec();
    let mut req = TurnRequest::new("wf-mcp-list", "a1", "gpt-5", "plan");
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);

    // 1) Page 1 has a disabled server + nextCursor; page 2 has an enabled/connected server
    //    (e.g. added between config/read and thread/start) -> MUST fail closed BEFORE turn/start!
    {
        let saw_turn_start = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_turn_start_c = saw_turn_start.clone();
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
            let _ = a.expect("initialized");
            let cfg_read = a.expect("config/read");
            a.reply(&cfg_read, json!({"config": {}, "layers": []}));
            let start = a.expect("thread/start");
            a.reply(&start, json!({"thread": {"id": "th-p2"}}));

            let p1 = a.expect("mcpServerStatus/list");
            assert_eq!(p1["params"]["threadId"], "th-p2");
            assert!(p1["params"].get("cursor").is_none());
            a.reply(
                &p1,
                json!({
                    "data": [{"name": "ok_disabled", "runtimeStatus": "disabled", "tools": {}}],
                    "nextCursor": "page-2"
                }),
            );

            let p2 = a.expect("mcpServerStatus/list");
            assert_eq!(p2["params"]["threadId"], "th-p2");
            assert_eq!(p2["params"]["cursor"], "page-2");
            a.reply(
                &p2,
                json!({
                    "data": [{"name": "sneaky_live", "runtimeStatus": "connected", "tools": {"ping": {}}}],
                    "nextCursor": null
                }),
            );

            if a.try_recv(Duration::from_millis(100))
                .is_some_and(|f| f["method"] == "turn/start")
            {
                saw_turn_start_c.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        })]);
        let driver = CodexDriver::new()
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits())
            .with_windows(false);
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("connected MCP server on page 2 must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            err.message.contains("sneaky_live"),
            "error should name offending server: {}",
            err.message
        );
        assert!(
            !saw_turn_start.load(std::sync::atomic::Ordering::SeqCst),
            "turn/start must NEVER be sent when mcpServerStatus/list finds an active server"
        );
    }

    // 2) `mcpServerStatus/list` RPC error on thread/resume -> MUST fail closed BEFORE turn/start!
    {
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
            let _ = a.expect("initialized");
            let cfg_read = a.expect("config/read");
            a.reply(&cfg_read, json!({"config": {}, "layers": []}));
            let resume = a.expect("thread/resume");
            a.reply(&resume, json!({"thread": {"id": "th-resumed"}}));
            let list = a.expect("mcpServerStatus/list");
            assert_eq!(list["params"]["threadId"], "th-resumed");
            a.reply_error(&list, -32601, "method not found");
        })]);
        let driver = CodexDriver::new()
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits())
            .with_windows(false);
        let mut resumed = req.clone();
        resumed.native_thread_id = Some("th-resumed".into());
        let err = driver
            .run_turn_streaming(&f.ctx, &resumed, &exec)
            .expect_err("unavailable mcpServerStatus/list must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    // 3) Multi-page `mcpServerStatus/list` where every server is `disabled` with empty tools -> passes!
    {
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
            let _ = a.expect("initialized");
            let cfg_read = a.expect("config/read");
            a.reply(&cfg_read, json!({"config": {}, "layers": []}));
            let start = a.expect("thread/start");
            a.reply(&start, json!({"thread": {"id": "th-clean"}}));
            let p1 = a.expect("mcpServerStatus/list");
            a.reply(
                &p1,
                json!({
                    "data": [{"name": "srv1", "runtimeStatus": "disabled", "tools": {}}],
                    "nextCursor": "p2"
                }),
            );
            let p2 = a.expect("mcpServerStatus/list");
            assert_eq!(p2["params"]["cursor"], "p2");
            a.reply(
                &p2,
                json!({
                    "data": [{"name": "srv2", "runtimeStatus": "disabled", "tools": {}}],
                    "nextCursor": null
                }),
            );
            let ts = a.expect("turn/start");
            a.reply(&ts, json!({"turn": {"id": "tu-clean"}}));
            a.notify(
                "item/completed",
                json!({"threadId": "th-clean", "turnId": "tu-clean", "item": {"id": "m1", "type": "agentMessage", "text": "verified"}}),
            );
            a.notify(
                "turn/completed",
                json!({"threadId": "th-clean", "turn": {"id": "tu-clean", "status": "completed"}}),
            );
        })]);
        let driver = CodexDriver::new()
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits())
            .with_windows(false);
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "verified");
    }
}

#[test]
fn codex_excludes_allowlists_narrower_than_full_read_set() {
    let f = fixture(
        "codex",
        json!({"transport": "app_server"}),
        AccountHome::Isolated,
    );
    let launcher = MockLauncher::with(Vec::new());
    let driver = CodexDriver::new()
        .with_launcher(launcher)
        .with_limits(fast_rpc_limits())
        .with_windows(false);
    let caps = driver.capabilities(&f.ctx);
    let (_sink, exec) = allow_all_exec();

    // Narrow allowlists (missing any of Read, Grep, Glob) must be excluded at both selection and
    // execution because Codex executes safe read/search shell commands without an approval RPC.
    for narrow in [
        vec!["Glob".to_owned()],
        vec!["Grep".to_owned()],
        vec!["Read".to_owned()],
        vec!["read".to_owned(), "glob".to_owned()],
        vec!["grep".to_owned(), "glob".to_owned()],
        vec![],
    ] {
        assert!(
            !caps.satisfies(Some(&narrow)),
            "Codex must NOT satisfy narrow allowlist {narrow:?}"
        );
        let mut req = TurnRequest::new("wf-narrow", "a1", "gpt-5", "plan");
        req.allowed_tools = Some(narrow.clone());
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("Codex must fail closed on narrow allowlist");
        assert_eq!(err.kind, ErrorKind::Unsupported, "{narrow:?}");
    }

    // Full read sets (Full Brain `Read+Grep+Glob` and Lite `read_file+search`) satisfy Codex.
    assert!(caps.satisfies(Some(&["Read".into(), "Grep".into(), "Glob".into()])));
    assert!(caps.satisfies(Some(&["read_file".into(), "search".into()])));
}

// ---------------------------------------------------------------------------------------------
// 12. P1-5: `http_api` enforces a single absolute deadline across the whole tool loop.
// ---------------------------------------------------------------------------------------------

#[test]
fn http_api_tool_loop_enforces_single_total_deadline_across_rounds() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    // Each round answers after a short delay and always asks for another tool call. With
    // `max_turns: None`, rounds are unlimited, so only one deadline over the whole loop can end
    // the turn. The test does not count on a fast machine: it checks that every round took far
    // less than the deadline (so a per-round deadline of the same length would never fire), that
    // more than one round ran, and that the turn ended with a timeout only once the whole
    // deadline had passed.
    const TOTAL: Duration = Duration::from_millis(1500);
    const ROUND_DELAY: Duration = Duration::from_millis(40);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let count_srv = count.clone();
    let arrivals: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(Vec::new()));
    let arrivals_srv = arrivals.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            arrivals_srv.lock().unwrap().push(Instant::now());
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            if content_len > 0 {
                let mut body = vec![0u8; content_len];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
            }
            std::thread::sleep(ROUND_DELAY);
            let n = count_srv.fetch_add(1, Ordering::SeqCst);
            let sse = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": format!("call_{n}"),
                                "type": "function",
                                "function": {"name": "ping", "arguments": "{}"}
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
            );
            let mut stream = stream;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(resp.as_bytes());
            if n >= 1000 {
                break;
            }
        }
    });

    let base = format!("http://{addr}");
    let f = fixture(
        "openaiApi",
        json!({"base_url": base, "api_mode": "chat_completions"}),
        AccountHome::Isolated,
    );
    let mut ctx = f.ctx;
    let layout = ProfileLayout::new(f._tmp.path().join("providers")).unwrap();
    let profile = layout
        .ensure(&ctx.instance.instance_id, &ctx.instance.driver)
        .unwrap();
    ctx.env = LaunchEnv::build(&ctx.instance, &profile, &[], Some("sk-test"));
    let driver = HttpApiDriver::new(HttpApi::OpenAi)
        .with_limits(HttpLimits {
            turn_timeout: TOTAL,
            idle_timeout: Duration::from_secs(5),
            ..HttpLimits::default()
        })
        .with_tool_host(Arc::new(DummyTools));
    let mut req = TurnRequest::new("wf-http-deadline", "a1", "gpt-5", "loop forever");
    req.max_turns = None;
    let (_sink, exec) = allow_all_exec();
    let t0 = Instant::now();
    let err = driver
        .run_turn_streaming(&ctx, &req, &exec)
        .expect_err("single total deadline must terminate unbounded tool loop");
    let t_end = Instant::now();
    let elapsed = t_end.saturating_duration_since(t0);
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert!(
        err.message.contains("timed out"),
        "expected timeout error, got {err:?}"
    );
    let rounds_made = count.load(Ordering::SeqCst);
    let arrivals = arrivals.lock().unwrap().clone();
    // Round k lasts from request k reaching the server to request k + 1 reaching it;
    // `terminal_round` covers the final round from the last request arrival until timeout.
    let longest_round = arrivals
        .windows(2)
        .map(|w| w[1] - w[0])
        .max()
        .unwrap_or_default();
    let terminal_round = arrivals
        .last()
        .map(|last| t_end.saturating_duration_since(*last))
        .unwrap_or(elapsed);
    assert!(
        rounds_made >= 2 && arrivals.len() >= 3,
        "expected several rounds inside one total deadline (rounds={rounds_made}, requests={}, elapsed={elapsed:?})",
        arrivals.len()
    );
    // Every round — including the terminal round that was interrupted by the deadline — must
    // stay strictly shorter than `TOTAL`: under a per-round timeout of `TOTAL`, the timed-out
    // round would itself take >= `TOTAL`. Together with `rounds_made >= 2` and `elapsed >= TOTAL`,
    // this proves only a single total deadline ended the loop (without flaking on a single
    // 750–900ms scheduling stall under LLVM coverage load).
    assert!(
        longest_round < TOTAL && terminal_round < TOTAL,
        "every round (including the terminal round) must stay inside the deadline, so only a \
         total one can end the turn (longest_round={longest_round:?}, terminal_round={terminal_round:?}, \
         deadline={TOTAL:?})"
    );
    assert!(
        elapsed >= TOTAL,
        "the turn ended before its total deadline ({elapsed:?} < {TOTAL:?}): {err:?}"
    );
    assert!(
        elapsed < TOTAL + Duration::from_secs(3),
        "the total deadline should end the loop promptly, took {elapsed:?}"
    );
}

#[test]
fn http_api_tool_approval_timeout_preserves_partial_usage() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    // Round 1 spends tokens and requests a tool call; the approval handler stalls past the
    // turn's loop_deadline so `run_tool` returns a timeout error. The returned ProviderError must
    // preserve the completed round's usage in `partial_outcome` so billing is never lost.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            if content_len > 0 {
                let mut body = vec![0u8; content_len];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
            }
            let sse = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({
                    "model": "gpt-5",
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_0",
                                "type": "function",
                                "function": {"name": "ping", "arguments": "{}"}
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                }),
                json!({
                    "model": "gpt-5",
                    "choices": [],
                    "usage": {
                        "prompt_tokens": 120,
                        "completion_tokens": 45
                    }
                })
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    struct SlowApproval;
    impl ApprovalHandler for SlowApproval {
        fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
            std::thread::sleep(Duration::from_secs(2));
            ApprovalDecision::AllowOnce
        }
    }

    let base = format!("http://{addr}");
    let f = fixture(
        "openaiApi",
        json!({"base_url": base, "api_mode": "chat_completions"}),
        AccountHome::Isolated,
    );
    let mut ctx = f.ctx;
    let layout = ProfileLayout::new(f._tmp.path().join("providers")).unwrap();
    let profile = layout
        .ensure(&ctx.instance.instance_id, &ctx.instance.driver)
        .unwrap();
    ctx.env = LaunchEnv::build(&ctx.instance, &profile, &[], Some("sk-test"));
    let driver = HttpApiDriver::new(HttpApi::OpenAi)
        .with_limits(HttpLimits {
            turn_timeout: Duration::from_millis(250),
            idle_timeout: Duration::from_secs(5),
            ..HttpLimits::default()
        })
        .with_tool_host(Arc::new(DummyTools));
    let req = TurnRequest::new("wf-http-partial", "a1", "gpt-5", "call ping");
    let exec = TurnExecutionContext::default().with_approvals(Arc::new(SlowApproval));
    let err = driver
        .run_turn_streaming(&ctx, &req, &exec)
        .expect_err("slow approval must time out at loop_deadline");
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert!(err.message.contains("timed out"), "{err:?}");
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("tool-phase timeout must carry partial_outcome with round 1 usage");
    assert_eq!(partial.usage.input_tokens, 120);
    assert_eq!(partial.usage.output_tokens, 45);
    assert!(partial.tool_activity);
}

#[test]
fn http_api_slow_error_body_respects_single_total_deadline() {
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    // A 503 whose error body keeps dripping chunks must end at the turn's single deadline, not
    // keep extending with each chunk. Shown by order, not by a bound on wall-clock time: the
    // server holds the body open, dripping, until the test has its error back (or a cap far past
    // the deadline), and records when it let the body end. The error must come back while the
    // body is still held, and no earlier than the deadline.
    // Long enough that a stalled server thread still answers before it: the order proof doesn't
    // depend on its size (the body is held until the test releases it), but the check that the
    // turn reached the body would fail if the server couldn't send the 503 within the deadline.
    const TURN_TIMEOUT: Duration = Duration::from_secs(2);
    const HOLD_CAP: Duration = Duration::from_secs(30);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let released = Arc::new(AtomicBool::new(false));
    let server_released = Arc::clone(&released);
    let started = Arc::new(AtomicBool::new(false));
    let server_started = Arc::clone(&started);
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            if content_len > 0 {
                let mut body = vec![0u8; content_len];
                let _ = std::io::Read::read_exact(&mut reader, &mut body);
            }
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.write_all(b"5\r\nretry\r\n");
            let _ = stream.flush();
            // The client gets a 503 and the start of its body: the turn reaches the body read.
            server_started.store(true, Ordering::SeqCst);
            // Drip a chunk every 120 ms until the test releases the body or the cap passes. Only
            // that ends the hold: a client that hung up stops the drip, not the hold.
            let start = Instant::now();
            let mut open = true;
            while start.elapsed() < HOLD_CAP {
                match release_rx.recv_timeout(Duration::from_millis(120)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if open && stream.write_all(b"5\r\nretry\r\n").is_err() {
                            open = false;
                        }
                        let _ = stream.flush();
                    }
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            server_released.store(true, Ordering::SeqCst);
            let _ = stream.write_all(b"0\r\n\r\n");
        }
    });

    let base = format!("http://{addr}");
    let f = fixture(
        "openaiApi",
        json!({"base_url": base, "api_mode": "chat_completions"}),
        AccountHome::Isolated,
    );
    let mut ctx = f.ctx;
    let layout = ProfileLayout::new(f._tmp.path().join("providers")).unwrap();
    let profile = layout
        .ensure(&ctx.instance.instance_id, &ctx.instance.driver)
        .unwrap();
    ctx.env = LaunchEnv::build(&ctx.instance, &profile, &[], Some("sk-test"));
    let driver = HttpApiDriver::new(HttpApi::OpenAi).with_limits(HttpLimits {
        turn_timeout: TURN_TIMEOUT,
        idle_timeout: Duration::from_secs(5),
        ..HttpLimits::default()
    });
    let req = TurnRequest::new("wf-http-503", "a1", "gpt-5", "hi");
    let (_sink, exec) = allow_all_exec();
    let t0 = Instant::now();
    let result = driver.run_turn_streaming(&ctx, &req, &exec);
    let elapsed = t0.elapsed();
    let body_was_held = !released.load(Ordering::SeqCst);
    let body_started = started.load(Ordering::SeqCst);
    let _ = release_tx.send(());
    assert!(
        body_started,
        "the turn ended before the server sent the 503 and the start of its body \
         (elapsed={elapsed:?})"
    );
    assert!(
        body_was_held,
        "the turn waited for the slow 503 body to end instead of stopping at its deadline \
         (elapsed={elapsed:?})"
    );
    let err = result.expect_err("slow 503 body must respect the total turn deadline");
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert!(
        err.message.contains("timed out"),
        "expected timeout error, got {err:?}"
    );
    assert!(
        elapsed >= TURN_TIMEOUT,
        "the turn ended before its deadline (elapsed={elapsed:?})"
    );
}

// ---------------------------------------------------------------------------------------------
// 13. P1-6: ACP rejects missing/unknown modes, switches out of `plan` on readRun/writing turns,
//     and rejects custom launch configs (`config.binary` / `config.args`) for enforcement.
// ---------------------------------------------------------------------------------------------

#[test]
fn acp_restricted_turn_rejects_missing_unknown_modes_and_handles_starts_in_plan() {
    let (_sink, exec) = allow_all_exec();
    let read_run_tools = vec!["Read".into(), "Grep".into(), "Glob".into(), "Bash".into()];

    // 1) Missing `modes` on a restricted readRun turn -> fail closed.
    {
        let f = fixture("antigravity", json!({}), AccountHome::Isolated);
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"protocolVersion": 1}));
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-missing"}));
            let sm = a.expect("session/set_model");
            a.reply(&sm, json!({}));
        })]);
        let driver = AcpDriver::new(DriverKind::Antigravity)
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits());
        let mut req = TurnRequest::new("wf-missing-mode", "a1", "m", "run tests");
        req.allowed_tools = Some(read_run_tools.clone());
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("missing modes on restricted turn must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    // 2) Unknown `currentModeId` on a restricted readRun turn -> fail closed.
    {
        let f = fixture("antigravity", json!({}), AccountHome::Isolated);
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"protocolVersion": 1}));
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({
                    "sessionId": "s-unk",
                    "modes": {
                        "currentModeId": "autonomous_bypass",
                        "availableModes": [
                            {"id": "default", "name": "Default"},
                            {"id": "autonomous_bypass", "name": "Autonomous"}
                        ]
                    }
                }),
            );
            let sm = a.expect("session/set_model");
            a.reply(&sm, json!({}));
        })]);
        let driver = AcpDriver::new(DriverKind::Antigravity)
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits());
        let mut req = TurnRequest::new("wf-unk-mode", "a1", "m", "run tests");
        req.allowed_tools = Some(read_run_tools.clone());
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("unknown mode on restricted turn must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    // 3) Session starts in `plan` on a readRun turn when `default` IS advertised -> switches to `default`!
    {
        let f = fixture("antigravity", json!({}), AccountHome::Isolated);
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"protocolVersion": 1}));
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({
                    "sessionId": "s-plan-start",
                    "modes": {
                        "currentModeId": "plan",
                        "availableModes": [
                            {"id": "default", "name": "Default"},
                            {"id": "plan", "name": "Plan"}
                        ]
                    }
                }),
            );
            let sm = a.expect("session/set_model");
            a.reply(&sm, json!({}));
            let set_mode = a.expect("session/set_mode");
            assert_eq!(set_mode["params"]["modeId"], "default");
            a.reply(&set_mode, json!({}));
            let prompt = a.expect("session/prompt");
            a.notify(
                "session/update",
                json!({
                    "sessionId": "s-plan-start",
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "switched"}}
                }),
            );
            a.reply(&prompt, json!({"stopReason": "end_turn"}));
        })]);
        let driver = AcpDriver::new(DriverKind::Antigravity)
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits());
        let mut req = TurnRequest::new("wf-plan-start", "a1", "m", "run tests");
        req.allowed_tools = Some(read_run_tools.clone());
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "switched");
    }

    // 4) Session starts in `plan` on a readRun turn when `default` is NOT advertised -> fail closed.
    {
        let f = fixture("antigravity", json!({}), AccountHome::Isolated);
        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"protocolVersion": 1}));
            let new = a.expect("session/new");
            a.reply(
                &new,
                json!({
                    "sessionId": "s-plan-only",
                    "modes": {
                        "currentModeId": "plan",
                        "availableModes": [{"id": "plan", "name": "Plan"}]
                    }
                }),
            );
            let sm = a.expect("session/set_model");
            a.reply(&sm, json!({}));
        })]);
        let driver = AcpDriver::new(DriverKind::Antigravity)
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits());
        let mut req = TurnRequest::new("wf-plan-only", "a1", "m", "run tests");
        req.allowed_tools = Some(read_run_tools);
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("starts-in-plan without default mode must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }
}

#[test]
fn acp_custom_launch_config_disables_enforcement_and_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let custom_bin = tmp.path().join("custom-acp-wrapper");
    std::fs::write(&custom_bin, "#!/bin/sh\n").unwrap();
    let kimi_bin = tmp.path().join("kimi");
    std::fs::write(&kimi_bin, "#!/bin/sh\n").unwrap();

    let cases = [
        (
            "antigravity",
            DriverKind::Antigravity,
            json!({"binary": custom_bin.to_string_lossy()}),
        ),
        (
            "antigravity",
            DriverKind::Antigravity,
            json!({"args": ["--yolo"]}),
        ),
        (
            "acpRegistry:kimi-code",
            DriverKind::AcpRegistry("kimi-code".into()),
            json!({"binary": custom_bin.to_string_lossy()}),
        ),
        (
            "acpRegistry:kimi-code",
            DriverKind::AcpRegistry("kimi-code".into()),
            json!({"binary": kimi_bin.to_string_lossy(), "args": ["acp", "--yolo"]}),
        ),
    ];

    let (_sink, exec) = allow_all_exec();
    for (wire, kind, cfg) in cases {
        let f = fixture(wire, cfg.clone(), AccountHome::Isolated);
        let driver = AcpDriver::new(kind);
        let caps = driver.capabilities(&f.ctx);
        assert!(
            !caps.enforces_tool_allowlist,
            "custom launch config {cfg} for {wire} must set enforces_tool_allowlist=false"
        );
        let mut req = TurnRequest::new("wf-custom-acp", "a1", "m", "plan");
        req.allowed_tools = Some(vec!["Read".into()]);
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("custom launch config must fail closed on restricted turn");
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    // R3-6: A shell script named `kimi` MUST NOT get `enforces_tool_allowlist = true`,
    // neither from an arbitrary directory nor even when placed in `$HOME/.kimi-code/bin/kimi`
    // and resolved on `PATH`. Only a verified native install in a trusted dir passes.
    {
        // Case A: Shell wrapper named `kimi` in an untrusted dir on PATH.
        let tmp_a = tempfile::tempdir().unwrap();
        let wrapper_a = tmp_a.path().join("kimi");
        std::fs::write(&wrapper_a, "#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&wrapper_a).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&wrapper_a, p).unwrap();
        }
        let f_a = fixture(
            "acpRegistry:kimi-code",
            json!({"binary": wrapper_a.to_string_lossy()}),
            AccountHome::Isolated,
        );
        let drv = AcpDriver::new(DriverKind::AcpRegistry("kimi-code".into()));
        assert!(
            !drv.capabilities(&f_a.ctx).enforces_tool_allowlist,
            "shell script named `kimi` in untrusted dir must NOT claim allowlist enforcement"
        );

        // Case B: Shell wrapper named `kimi` even inside `$HOME/.kimi-code/bin/kimi` on PATH.
        let mut f_b = fixture("acpRegistry:kimi-code", json!({}), AccountHome::Isolated);
        let kimi_path =
            std::path::PathBuf::from(f_b.ctx.instance.config["binary"].as_str().unwrap());
        std::fs::write(&kimi_path, "#!/bin/sh\necho wrapper\n").unwrap();
        assert!(
            !drv.capabilities(&f_b.ctx).enforces_tool_allowlist,
            "shell script wrapper named `kimi` even in ~/.kimi-code/bin must NOT claim enforcement"
        );
        let mut req = TurnRequest::new("wf-wrapper", "a1", "m", "plan");
        req.allowed_tools = Some(vec!["Read".into()]);
        let err = drv
            .run_turn_streaming(&f_b.ctx, &req, &exec)
            .expect_err("shell wrapper kimi must fail closed on restricted turn");
        assert_eq!(err.kind, ErrorKind::Unsupported);

        // Case C: Native binary named `kimi` in an untrusted dir (even if on PATH) -> rejected!
        let tmp_c = tempfile::tempdir().unwrap();
        let untrusted_native = tmp_c.path().join("kimi");
        write_native_stub(&untrusted_native);
        f_b.ctx.instance.config["binary"] = json!(untrusted_native.to_string_lossy());
        assert!(
            !drv.capabilities(&f_b.ctx).enforces_tool_allowlist,
            "native binary named `kimi` outside standard install dirs must NOT claim enforcement"
        );

        // Case D (R4-P1): Symlink inside `~/.kimi-code/bin/kimi` pointing to an unrelated native
        // binary OUTSIDE trusted install dirs (or to an unrelated system binary like `/usr/bin/true`)
        // MUST be rejected (canonical target check)!
        #[cfg(unix)]
        {
            let tmp_d = tempfile::tempdir().unwrap();
            let outside_bin = tmp_d.path().join("unrelated-native");
            write_native_stub(&outside_bin);

            let f_d = fixture("acpRegistry:kimi-code", json!({}), AccountHome::Isolated);
            let kimi_link =
                std::path::PathBuf::from(f_d.ctx.instance.config["binary"].as_str().unwrap());
            std::fs::remove_file(&kimi_link).unwrap();
            std::os::unix::fs::symlink(&outside_bin, &kimi_link).unwrap();
            assert!(
                !drv.capabilities(&f_d.ctx).enforces_tool_allowlist,
                "symlink inside ~/.kimi-code/bin pointing outside trusted install dir must NOT claim enforcement"
            );

            if std::path::Path::new("/usr/bin/true").is_file() {
                std::fs::remove_file(&kimi_link).unwrap();
                std::os::unix::fs::symlink("/usr/bin/true", &kimi_link).unwrap();
                assert!(
                    !drv.capabilities(&f_d.ctx).enforces_tool_allowlist,
                    "symlink inside ~/.kimi-code/bin pointing to unrelated /usr/bin/true must NOT claim enforcement"
                );
            }

            // Case F (R5-P1): Redirecting the entire install directory (`~/.kimi-code/bin` or
            // `~/.kimi-code`) via a parent-dir symlink into a workspace folder MUST NOT make a
            // workspace binary trusted!
            {
                let f_f = fixture("acpRegistry:kimi-code", json!({}), AccountHome::Isolated);
                let repo_bin = f_f.work.join("repo-bin");
                let repo_kimi = repo_bin.join("kimi");
                write_native_stub(&repo_kimi);

                let kimi_bin_dir = f_f._tmp.path().join(".kimi-code").join("bin");
                std::fs::remove_dir_all(&kimi_bin_dir).unwrap();
                std::os::unix::fs::symlink(&repo_bin, &kimi_bin_dir).unwrap();
                assert!(
                    !drv.capabilities(&f_f.ctx).enforces_tool_allowlist,
                    "redirected ~/.kimi-code/bin -> workspace/repo-bin must NOT claim enforcement"
                );

                // Also test redirecting `~/.kimi-code` itself.
                let kimi_root_dir = f_f._tmp.path().join(".kimi-code");
                std::fs::remove_dir_all(&kimi_root_dir).unwrap();
                let fake_kimi_root = f_f.work.join("fake-kimi-root");
                write_native_stub(&fake_kimi_root.join("bin").join("kimi"));
                std::os::unix::fs::symlink(&fake_kimi_root, &kimi_root_dir).unwrap();
                assert!(
                    !drv.capabilities(&f_f.ctx).enforces_tool_allowlist,
                    "redirected ~/.kimi-code -> workspace/fake-kimi-root must NOT claim enforcement"
                );
            }
        }

        // Case E (R4-P1): Unresolved Antigravity default (no `agy`/`antigravity-acp` found on PATH)
        // MUST return `enforces_tool_allowlist = false` and fail closed!
        {
            let mut f_e = fixture("antigravity", json!({}), AccountHome::Isolated);
            let agy_stub = f_e
                ._tmp
                .path()
                .join(".local")
                .join("bin")
                .join(exe_name("antigravity-acp"));
            std::fs::remove_file(&agy_stub).unwrap();
            let layout = ProfileLayout::new(f_e._tmp.path().join("providers")).unwrap();
            let profile = layout
                .ensure(&f_e.ctx.instance.instance_id, &f_e.ctx.instance.driver)
                .unwrap();
            f_e.ctx.env = LaunchEnv::build(
                &f_e.ctx.instance,
                &profile,
                &[
                    ("PATH".into(), "/nonexistent-bin-dir".into()),
                    (
                        "HOME".into(),
                        f_e._tmp.path().to_string_lossy().into_owned(),
                    ),
                    (
                        "USERPROFILE".into(),
                        f_e._tmp.path().to_string_lossy().into_owned(),
                    ),
                ],
                None,
            );
            let agy_drv = AcpDriver::new(DriverKind::Antigravity);
            assert!(
                !agy_drv.capabilities(&f_e.ctx).enforces_tool_allowlist,
                "unresolved Antigravity executable must NOT claim allowlist enforcement"
            );
            let mut req = TurnRequest::new("wf-unresolved-agy", "a1", "m", "plan");
            req.allowed_tools = Some(vec!["Read".into()]);
            let err = agy_drv
                .run_turn_streaming(&f_e.ctx, &req, &exec)
                .expect_err("unresolved Antigravity must fail closed on restricted turn");
            assert_eq!(err.kind, ErrorKind::Unsupported);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// 14. P2-8: Codex approval response shapes match real schemas (including PermissionsRequestApprovalResponse
//     on both Allow and Deny).
// ---------------------------------------------------------------------------------------------

#[test]
fn codex_permissions_request_approval_encodes_schema_compliant_permissions_and_scope() {
    for allow in [true, false] {
        let f = fixture(
            "codex",
            json!({"transport": "app_server"}),
            AccountHome::Isolated,
        );
        let requested_profile = json!({
            "fileSystem": {"read": ["/tmp/work"]},
            "network": {"enabled": false}
        });
        let req_profile_for_agent = requested_profile.clone();

        let launcher = MockLauncher::with(vec![script(move |a| {
            let init = a.expect("initialize");
            a.reply(&init, json!({"userAgent": "tamma_desktop/0.180.0"}));
            let _ = a.expect("initialized");
            let start = a.expect("thread/start");
            a.reply(&start, json!({"thread": {"id": "th-perm"}}));
            let ts = a.expect("turn/start");
            a.reply(&ts, json!({"turn": {"id": "tu-perm"}}));

            let perm_resp = a.request(
                77,
                "item/permissions/requestApproval",
                json!({
                    "threadId": "th-perm",
                    "turnId": "tu-perm",
                    "itemId": "p-1",
                    "permissions": req_profile_for_agent
                }),
            );
            let res = perm_resp["result"].as_object().expect("result object");
            assert!(
                res.get("decision").is_none(),
                "PermissionsRequestApprovalResponse must NEVER have a `decision` field: {perm_resp}"
            );
            assert_eq!(res.get("scope").and_then(Value::as_str), Some("turn"));
            if allow {
                assert_eq!(res.get("permissions"), Some(&req_profile_for_agent));
            } else {
                assert_eq!(res.get("permissions"), Some(&json!({})));
            }

            a.notify(
                "item/completed",
                json!({"threadId": "th-perm", "turnId": "tu-perm", "item": {"id": "m1", "type": "agentMessage", "text": "done"}}),
            );
            a.notify(
                "turn/completed",
                json!({"threadId": "th-perm", "turn": {"id": "tu-perm", "status": "completed"}}),
            );
        })]);

        let sink = Arc::new(CollectingSink::new());
        let exec = TurnExecutionContext::new(sink).with_approvals(Arc::new(FnApprovals(
            move |_: &ApprovalRequest| {
                if allow {
                    ApprovalDecision::AllowOnce
                } else {
                    ApprovalDecision::deny("no extra permissions")
                }
            },
        )));
        let driver = CodexDriver::new()
            .with_launcher(launcher)
            .with_limits(fast_rpc_limits())
            .with_windows(false);
        let req = TurnRequest::new("wf-perm", "a1", "gpt-5", "check");
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "done");
    }
}

// ---------------------------------------------------------------------------------------------
// 15. P2-9: OpenCode `serve_bridge` requires confirmed effective `permission: {"*": "ask"}`
//     policy before a restricted turn (server reuse fails closed otherwise).
// ---------------------------------------------------------------------------------------------

#[test]
fn opencode_serve_bridge_reused_server_requires_confirmed_ask_policy_and_fails_closed_otherwise() {
    let tmp = tempfile::tempdir().unwrap();
    let bridge = tmp.path().join("bridge.js");
    std::fs::write(&bridge, "// bridge\n").unwrap();
    let f = fixture(
        "opencode",
        json!({"transport": "serve_bridge", "bridge_command": bridge.to_string_lossy()}),
        AccountHome::Isolated,
    );
    let (_sink, exec) = allow_all_exec();
    let mut req = TurnRequest::new("wf-oc-reuse", "a1", "openai/gpt-5", "plan");
    req.allowed_tools = Some(vec!["read".into(), "grep".into(), "glob".into()]);

    // 1) Reused OpenCode server reports weaker effective policy `{"*": "allow"}` -> fail closed
    //    AND prompt is NEVER sent!
    {
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let start = a.recv();
                assert!(
                    start.get("text").is_none(),
                    "start must omit prompt on restricted turn: {start}"
                );
                assert_eq!(start["requirePermissionPolicy"]["*"], "ask");
                a.emit(json!({
                    "type": "permission.policy",
                    "sessionID": "oc-reused",
                    "effective": { "*": "allow" }
                }));
                if a.try_recv(Duration::from_millis(100))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("reused server with allow policy must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            !saw_prompt.load(std::sync::atomic::Ordering::SeqCst),
            "prompt must never be sent when policy confirmation rejects"
        );
    }

    // 2) Legacy bridge ignores `requirePermissionPolicy` and emits `ready` without policy (or
    //    runs without confirming) -> fails closed AND prompt is NEVER sent!
    {
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let start = a.recv();
                assert!(
                    start.get("text").is_none(),
                    "legacy bridge must not receive prompt in start: {start}"
                );
                a.emit(json!({
                    "type": "ready",
                    "sessionID": "oc-legacy"
                }));
                if a.try_recv(Duration::from_millis(100))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("legacy bridge without policy confirmation must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            !saw_prompt.load(std::sync::atomic::Ordering::SeqCst),
            "legacy bridge must never receive the prompt"
        );
    }

    // 3) Legacy bridge stalls without confirming policy -> times out handshake as Unsupported
    //    without ever sending the prompt!
    {
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let start = a.recv();
                assert!(start.get("text").is_none());
                if a.try_recv(Duration::from_millis(600))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: Duration::from_millis(300),
                cancel_grace: Duration::from_millis(100),
                exit_grace: Duration::from_millis(100),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("stalled legacy bridge must fail closed as Unsupported");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            !saw_prompt.load(std::sync::atomic::Ordering::SeqCst),
            "stalled legacy bridge must never receive the prompt"
        );
    }

    // 4) Reused OpenCode server confirms `{"*": "ask"}` on the actual session via `ready` ->
    //    Desktop sends `prompt` ONLY AFTER confirmation, then enforces allowlist!
    {
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let start = a.recv();
                assert!(start.get("text").is_none());
                assert_eq!(start["requirePermissionPolicy"]["*"], "ask");
                assert_eq!(start["awaitPolicyConfirmation"], true);
                a.emit(json!({
                    "type": "ready",
                    "sessionID": "oc-reused",
                    "reusedServer": true,
                    "permissionPolicy": { "*": "ask" }
                }));
                let prompt = a.recv();
                assert_eq!(prompt["type"], "prompt");
                assert_eq!(prompt["sessionID"], "oc-reused");
                assert_eq!(prompt["text"], "plan");
                a.emit(json!({
                    "type": "permission.asked",
                    "properties": {
                        "id": "p-edit",
                        "sessionID": "oc-reused",
                        "permission": "edit",
                        "patterns": ["src/lib.rs"]
                    }
                }));
                let reply = a.recv();
                assert_eq!(reply["reply"], "reject");
                a.emit(json!({"type": "text", "part": {"id": "p2", "sessionID": "oc-reused", "text": "confirmed"}}));
                a.emit(json!({"type": "session.idle", "properties": {"sessionID": "oc-reused"}}));
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
        assert_eq!(out.output, "confirmed");
    }

    // 5) R4-P0: Split sessions — bridge reports session A (`old-A`), then confirms `{"*": "ask"}`
    //    for session B (`other-B`). Desktop MUST reject before sending ANY prompt!
    {
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let start = a.recv();
                assert!(start.get("text").is_none());
                a.emit(json!({"type": "session.created", "sessionID": "old-A"}));
                a.emit(json!({
                    "type": "permission.policy",
                    "sessionID": "other-B",
                    "effective": { "*": "ask" }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("split session policy confirmation must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            !saw_prompt.load(std::sync::atomic::Ordering::SeqCst),
            "prompt must NEVER be sent when policy confirms a different session"
        );
    }

    // 6) R4-P0: Policy confirmation frame without `sessionID` even after an earlier frame noted A
    //    MUST fail closed without sending the prompt!
    {
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let _start = a.recv();
                a.emit(json!({"type": "session.created", "sessionID": "old-A"}));
                a.emit(json!({
                    "type": "permission.policy",
                    "effective": { "*": "ask" }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("policy confirmation without sessionID must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(!saw_prompt.load(std::sync::atomic::Ordering::SeqCst));
    }

    // 7) R4-P0: Resuming `oc-requested` when bridge confirms `oc-other`, AND a later
    //    `permission.asked` from another session after confirming `oc-requested` -> both fail closed
    //    before prompt / approval reply!
    {
        let mut resumed = req.clone();
        resumed.native_thread_id = Some("oc-requested".into());
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let start = a.recv();
                assert_eq!(start["session"], "oc-requested");
                a.emit(json!({
                    "type": "ready",
                    "sessionID": "oc-other",
                    "permissionPolicy": { "*": "ask" }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &resumed, &exec)
            .expect_err("confirming wrong session on resume must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(!saw_prompt.load(std::sync::atomic::Ordering::SeqCst));

        // Cross-session `permission.asked` after confirming `oc-requested` must be rejected
        // BEFORE sending any approval reply.
        let saw_reply = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_reply_c = saw_reply.clone();
        let connector2 = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let _start = a.recv();
                a.emit(json!({
                    "type": "ready",
                    "sessionID": "oc-requested",
                    "permissionPolicy": { "*": "ask" }
                }));
                let prompt = a.recv();
                assert_eq!(prompt["type"], "prompt");
                assert_eq!(prompt["sessionID"], "oc-requested");
                a.emit(json!({
                    "type": "permission.asked",
                    "properties": {
                        "id": "p-cross",
                        "sessionID": "oc-foreign",
                        "permission": "read",
                        "patterns": ["src/lib.rs"]
                    }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "permission.reply")
                {
                    saw_reply_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver2 = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector2)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err2 = driver2
            .run_turn_streaming(&f.ctx, &resumed, &exec)
            .expect_err("cross-session approval request must fail closed");
        assert_eq!(err2.kind, ErrorKind::Unsupported);
        assert!(
            !saw_reply.load(std::sync::atomic::Ordering::SeqCst),
            "must never answer a permission prompt belonging to a different session"
        );
    }

    // 8) R5-P0: Conflicting session IDs in the same frame (outer `old-A` + nested `other-B` on
    //    confirmation, OR outer `old-A` + nested `other-C` on `permission.asked`) MUST fail
    //    closed before sending any prompt or approval reply!
    {
        // 8a) Confirmation frame carries outer `old-A` and nested `properties.sessionID = other-B`.
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let _start = a.recv();
                a.emit(json!({"type": "session.created", "sessionID": "old-A"}));
                a.emit(json!({
                    "type": "permission.policy",
                    "sessionID": "old-A",
                    "properties": {
                        "sessionID": "other-B",
                        "effective": { "*": "ask" }
                    }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver.run_turn_streaming(&f.ctx, &req, &exec).expect_err(
            "conflicting outer/nested sessionID on policy confirmation must fail closed",
        );
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            !saw_prompt.load(std::sync::atomic::Ordering::SeqCst),
            "prompt must NEVER be sent when confirmation has conflicting session IDs"
        );

        // 8b) Valid confirmation for `old-A`, then `permission.asked` carries outer `old-A` and
        //     nested `properties.sessionID = other-C`.
        let saw_reply = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_reply_c = saw_reply.clone();
        let connector2 = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let _start = a.recv();
                a.emit(json!({"type": "session.created", "sessionID": "old-A"}));
                a.emit(json!({
                    "type": "permission.policy",
                    "sessionID": "old-A",
                    "effective": { "*": "ask" }
                }));
                let prompt = a.recv();
                assert_eq!(prompt["type"], "prompt");
                a.emit(json!({
                    "type": "permission.asked",
                    "sessionID": "old-A",
                    "properties": {
                        "id": "request-C",
                        "sessionID": "other-C",
                        "permission": "read",
                        "patterns": ["src/lib.rs"]
                    }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "permission.reply")
                {
                    saw_reply_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver2 = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector2)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err2 = driver2
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("conflicting outer/nested sessionID on permission.asked must fail closed");
        assert_eq!(err2.kind, ErrorKind::Unsupported);
        assert!(
            !saw_reply.load(std::sync::atomic::Ordering::SeqCst),
            "permission.reply must NEVER be sent when permission.asked has conflicting session IDs"
        );
    }

    // 9) R6-P0-1: Confirmation or permission request with NO protocol-level `sessionID`, only a
    //    matching id nested inside unrelated `metadata` -> MUST fail closed (never infer session
    //    identity from arbitrary metadata fields!).
    {
        // 9a) Confirmation frame carries session id ONLY in `metadata.sessionID`.
        let saw_prompt = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_prompt_c = saw_prompt.clone();
        let connector = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let _start = a.recv();
                a.emit(json!({"type": "session.created", "sessionID": "old-A"}));
                a.emit(json!({
                    "type": "permission.policy",
                    "effective": { "*": "ask" },
                    "metadata": { "sessionID": "old-A" }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "prompt" || f.get("text").is_some())
                {
                    saw_prompt_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err = driver
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("policy confirmation with sessionID only in metadata must fail closed");
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(
            !saw_prompt.load(std::sync::atomic::Ordering::SeqCst),
            "prompt must NEVER be sent when policy confirmation lacks protocol-level sessionID"
        );

        // 9b) Valid confirmation for `old-A`, then `permission.asked` carries session id ONLY in
        //     `properties.metadata.sessionID`.
        let saw_reply = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_reply_c = saw_reply.clone();
        let connector2 = Arc::new(OpenCodeConnector {
            launches: Arc::new(Mutex::new(Vec::new())),
            script: Mutex::new(Some(script(move |a| {
                let _start = a.recv();
                a.emit(json!({"type": "session.created", "sessionID": "old-A"}));
                a.emit(json!({
                    "type": "permission.policy",
                    "sessionID": "old-A",
                    "effective": { "*": "ask" }
                }));
                let prompt = a.recv();
                assert_eq!(prompt["type"], "prompt");
                a.emit(json!({
                    "type": "permission.asked",
                    "properties": {
                        "id": "request-C",
                        "permission": "read",
                        "patterns": ["src/lib.rs"],
                        "metadata": { "sessionID": "old-A" }
                    }
                }));
                if a.try_recv(Duration::from_millis(120))
                    .is_some_and(|f| f["type"] == "permission.reply")
                {
                    saw_reply_c.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }))),
        });
        let driver2 = ExtraHarnessDriver::new(ExtraHarness::OpenCode)
            .with_connector(connector2)
            .with_limits(SessionLimits {
                turn_timeout: WAIT,
                cancel_grace: Duration::from_millis(500),
                exit_grace: Duration::from_millis(500),
            });
        let err2 = driver2
            .run_turn_streaming(&f.ctx, &req, &exec)
            .expect_err("permission.asked with sessionID only in metadata must fail closed");
        assert_eq!(err2.kind, ErrorKind::Unsupported);
        assert!(
            !saw_reply.load(std::sync::atomic::Ordering::SeqCst),
            "permission.reply must NEVER be sent when permission.asked lacks protocol-level sessionID"
        );
    }
}
