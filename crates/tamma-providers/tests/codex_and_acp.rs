//! Protocol tests for the Codex `app-server` and ACP (Antigravity / `acpRegistry:*`) drivers.
//!
//! Every peer is an in-process scripted mock behind the public [`RpcLauncher`] seam, so the
//! suite is deterministic on macOS, Linux and Windows and never spawns a vendor binary.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_providers::driver::DriverFactory;
use tamma_providers::driver::{
    ApprovalDecision, ApprovalRequest, CollectingSink, DriverContext, ErrorKind, FnApprovals,
    FnSink, McpServerSpec, Protocol, ProviderDriver, TurnControl, TurnEvent, TurnExecutionContext,
    TurnRequest,
};
use tamma_providers::drivers::acp::{
    acp_permission_outcome, antigravity_launch_env, read_text_file_confined,
};
use tamma_providers::drivers::codex::codex_rate_limit_events;
use tamma_providers::drivers::{
    AcpDriver, CodexDriver, OfficialDriverFactory, RpcChannel, RpcLaunch, RpcLauncher, RpcLimits,
    RpcProcess,
};
use tamma_providers::handoff::{ContextHandoff, HandoffStatus, HandoffStrategy};
use tamma_providers::launch_env::LaunchEnv;
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{InstanceSpec, Registry};
use tamma_providers::tool_actions::ToolSet;
use tamma_providers::usage::WindowKind;
use tamma_providers::DriverKind;

const WAIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// In-process peer.
// ---------------------------------------------------------------------------------------------

/// Parses complete JSON lines written by the driver.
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

/// The agent side of one scripted conversation.
struct Agent {
    rx: mpsc::Receiver<Value>,
    tx: mpsc::Sender<String>,
}

impl Agent {
    fn recv(&self) -> Value {
        self.rx.recv_timeout(WAIT).expect("driver frame")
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

    fn fail(&self, req: &Value, code: i64, message: &str) {
        self.emit(json!({"id": req["id"], "error": {"code": code, "message": message}}));
    }

    fn notify(&self, method: &str, params: Value) {
        self.emit(json!({"method": method, "params": params}));
    }

    fn request(&self, id: u64, method: &str, params: Value) {
        self.emit(json!({"id": id, "method": method, "params": params}));
    }

    /// Waits until the driver closes stdin (drops or kills the connection).
    fn wait_eof(&self) {
        while self.rx.recv_timeout(WAIT).is_ok() {}
    }
}

type Script = Box<dyn FnOnce(Agent) + Send>;
/// A scripted peer thread, taken once it is joined.
type PeerThread = Arc<Mutex<Option<JoinHandle<()>>>>;

#[derive(Default)]
struct MockLauncher {
    scripts: Mutex<VecDeque<Script>>,
    launches: Mutex<Vec<RpcLaunch>>,
    handles: Mutex<Vec<PeerThread>>,
    kills: Arc<AtomicUsize>,
    /// What each launched peer prints on stderr, in launch order (none past the end).
    stderr: Mutex<VecDeque<String>>,
    /// What `codex --version` prints when it isn't 0.180.0. That start is not in `launches`.
    version: Mutex<Option<&'static str>>,
}

impl std::fmt::Debug for MockLauncher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MockLauncher")
    }
}

impl MockLauncher {
    fn with(scripts: Vec<Script>) -> Arc<Self> {
        let l = MockLauncher::default();
        l.scripts.lock().unwrap().extend(scripts);
        Arc::new(l)
    }

    /// [`MockLauncher::with`], each peer printing the matching `stderr` text.
    fn with_stderr(scripts: Vec<Script>, stderr: Vec<String>) -> Arc<Self> {
        let l = MockLauncher::default();
        l.scripts.lock().unwrap().extend(scripts);
        l.stderr.lock().unwrap().extend(stderr);
        Arc::new(l)
    }

    fn launches(&self) -> Vec<RpcLaunch> {
        self.launches.lock().unwrap().clone()
    }

    fn kills(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }

    /// Joins every script, propagating assertion failures from the agent side.
    fn join(&self) {
        for h in self.handles.lock().unwrap().drain(..) {
            if let Some(h) = h.lock().unwrap().take() {
                h.join().expect("mock agent script panicked");
            }
        }
        assert!(
            self.scripts.lock().unwrap().is_empty(),
            "every scripted peer was launched"
        );
    }
}

impl RpcLauncher for MockLauncher {
    fn launch(
        &self,
        launch: &RpcLaunch,
    ) -> Result<RpcChannel, tamma_providers::driver::ProviderError> {
        if launch.args == ["--version"] {
            let said = self.version.lock().unwrap().unwrap_or("codex-cli 0.180.0");
            let (tx, lines) = mpsc::channel();
            tx.send(format!("{said}\n")).unwrap();
            return Ok(RpcChannel::new(
                Box::new(std::io::sink()),
                lines,
                Box::new(MockProcess {
                    finished: PeerThread::default(),
                    kills: self.kills.clone(),
                }),
                None,
            ));
        }
        self.launches.lock().unwrap().push(launch.clone());
        let script = self.scripts.lock().unwrap().pop_front().ok_or_else(|| {
            tamma_providers::driver::ProviderError::new(ErrorKind::Unavailable, "no peer scripted")
        })?;
        let (to_agent, from_driver) = mpsc::channel();
        let (to_driver, lines) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            script(Agent {
                rx: from_driver,
                tx: to_driver,
            })
        });
        let slot = Arc::new(Mutex::new(Some(handle)));
        self.handles.lock().unwrap().push(slot.clone());
        Ok(RpcChannel::new(
            Box::new(LineWriter {
                buf: Vec::new(),
                tx: to_agent,
            }),
            lines,
            Box::new(MockProcess {
                finished: slot,
                kills: self.kills.clone(),
            }),
            self.stderr
                .lock()
                .unwrap()
                .pop_front()
                .map(|text| std::thread::spawn(move || text)),
        ))
    }
}

fn script(f: impl FnOnce(Agent) + Send + 'static) -> Script {
    Box::new(f)
}

// ---------------------------------------------------------------------------------------------
// Fixtures.
// ---------------------------------------------------------------------------------------------

struct Fixture {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    ctx: DriverContext,
}

fn fixture(driver: &str, config: Value) -> Fixture {
    fixture_at(
        driver,
        config,
        tamma_providers::registry::AccountHome::Isolated,
    )
}

fn fixture_at(
    driver: &str,
    config: Value,
    account_home: tamma_providers::registry::AccountHome,
) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let layout = ProfileLayout::new(root.join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                account_home,
                instance_id: "acct-work".into(),
                driver: driver.into(),
                config: Some(config),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let ambient: Vec<(String, String)> = [
        ("HOME", root.to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("GOOGLE_API_KEY", "canary-google"),
        ("GEMINI_API_KEY", "canary-gemini"),
        ("OPENAI_API_KEY", "canary-openai"),
        ("BROWSER", "canary-browser"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect();
    let env = LaunchEnv::build(&inst, &profile, &ambient, None);
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ctx = DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: Some(ws),
        mcp_servers: vec![McpServerSpec::new("tamma", "tamma").arg("mcp")],
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };
    Fixture {
        _tmp: tmp,
        root,
        ctx,
    }
}

fn limits() -> RpcLimits {
    RpcLimits {
        turn_timeout: Duration::from_secs(30),
        first_activity_timeout: Duration::from_secs(30),
        cancel_grace: Duration::from_millis(300),
        request_timeout: Duration::from_secs(5),
        exit_grace: Duration::from_secs(5),
        idle_ttl: Duration::from_secs(60),
        catalog_grace: Duration::from_millis(300),
    }
}

fn collecting() -> (Arc<CollectingSink>, TurnExecutionContext) {
    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone());
    (sink, exec)
}

fn turn(model: &str, input: &str) -> TurnRequest {
    TurnRequest::new("wf-1", "att-1", model, input)
}

fn codex(launcher: &Arc<MockLauncher>) -> CodexDriver {
    CodexDriver::new()
        .with_launcher(launcher.clone())
        .with_limits(limits())
        .with_windows(false)
}

fn acp(kind: DriverKind, launcher: &Arc<MockLauncher>) -> AcpDriver {
    AcpDriver::new(kind)
        .with_launcher(launcher.clone())
        .with_limits(limits())
}

/// Answers `initialize` + expects `initialized`; returns the initialize request.
fn codex_handshake(a: &Agent) -> Value {
    codex_handshake_as(a, "codex_cli_rs/0.180.0")
}

fn codex_handshake_as(a: &Agent, user_agent: &str) -> Value {
    let init = a.expect("initialize");
    a.reply(&init, json!({"userAgent": user_agent}));
    a.expect("initialized");
    init
}

/// Answers `thread/start|resume|fork` and `turn/start`; returns (thread request, turn request).
fn codex_open(a: &Agent, method: &str, thread: &str, turn_id: &str) -> (Value, Value) {
    let t = a.expect(method);
    a.reply(
        &t,
        json!({"thread": {"id": thread}, "model": "gpt-6.2-astra"}),
    );
    let ts = a.expect("turn/start");
    a.reply(
        &ts,
        json!({"turn": {"id": turn_id, "status": "inProgress", "items": []}}),
    );
    (t, ts)
}

fn codex_complete(a: &Agent, thread: &str, turn_id: &str) {
    a.notify(
        "turn/completed",
        json!({"threadId": thread, "turn": {"id": turn_id, "status": "completed", "items": []}}),
    );
}

fn handoff() -> ContextHandoff {
    ContextHandoff {
        handoff_id: "h-1".into(),
        workflow_id: "wf-1".into(),
        target_instance_id: "acct-work".into(),
        target_native_thread_id: None,
        strategy: HandoffStrategy::Full,
        covered_runs: vec![1],
        through_ordinal: 1,
        checkpoint_id: None,
        summary: "earlier: renamed the module".into(),
        supplied_context: None,
        generator: "local".into(),
        status: HandoffStatus::Pending,
        created_at_ms: 1,
    }
}

// ---------------------------------------------------------------------------------------------
// Codex app-server.
// ---------------------------------------------------------------------------------------------

#[test]
fn codex_handshake_thread_start_streaming_and_mcp_injection() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        let init = codex_handshake(&a);
        assert_eq!(
            init["params"]["capabilities"]["optOutNotificationMethods"],
            json!(["turn/diff/updated"])
        );
        assert!(init.get("jsonrpc").is_none(), "codex wire has no envelope");
        let (thread, ts) = codex_open(&a, "thread/start", "th-1", "tu-1");
        let p = &thread["params"];
        assert_eq!(p["model"], "gpt-6.2-astra");
        // A separate sign-in: every command asks.
        assert_eq!(p["approvalPolicy"], "untrusted");
        assert!(p["cwd"].as_str().unwrap().ends_with("ws"));
        // Context-level and turn-level MCP servers are injected per thread.
        assert_eq!(p["config"]["mcp_servers.tamma"]["command"], "tamma");
        assert_eq!(p["config"]["mcp_servers.tamma"]["args"], json!(["mcp"]));
        // A person's answer inside a call has no deadline.
        assert_eq!(
            p["config"]["mcp_servers.tamma"]["tool_timeout_sec"],
            24 * 86_400
        );
        assert_eq!(p["config"]["mcp_servers.extra"]["command"], "extra-mcp");
        let text = ts["params"]["input"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("<tamma-context-handoff"),
            "handoff framing: {text}"
        );
        assert!(text.ends_with("User request:\nfix the bug"));

        let tt = json!({"threadId": "th-1", "turnId": "tu-1"});
        let with = |extra: Value| {
            let mut v = tt.clone();
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        a.notify("turn/started", with(json!({})));
        a.notify(
            "item/reasoning/summaryTextDelta",
            with(json!({"itemId": "r1", "delta": "thinking"})),
        );
        a.notify(
            "item/started",
            with(json!({"item": {"type": "commandExecution", "id": "c1", "command": "ls", "cwd": "/w"}})),
        );
        a.notify(
            "item/completed",
            with(
                json!({"item": {"type": "commandExecution", "id": "c1", "command": "ls",
                "aggregatedOutput": "a.rs\n", "exitCode": 0, "status": "completed"}}),
            ),
        );
        a.notify(
            "item/agentMessage/delta",
            with(json!({"itemId": "m1", "delta": "Hel"})),
        );
        // A frame for another turn is ignored.
        a.notify(
            "item/agentMessage/delta",
            json!({"threadId": "th-1", "turnId": "old", "itemId": "x", "delta": "STALE"}),
        );
        a.notify(
            "item/agentMessage/delta",
            with(json!({"itemId": "m1", "delta": "lo"})),
        );
        a.notify(
            "item/completed",
            with(json!({"item": {"type": "agentMessage", "id": "m1", "text": "Hello"}})),
        );
        a.notify(
            "thread/tokenUsage/updated",
            with(json!({"tokenUsage": {
                "last": {"inputTokens": 10, "cachedInputTokens": 2, "outputTokens": 5,
                         "reasoningOutputTokens": 1, "totalTokens": 18},
                "total": {"inputTokens": 99, "cachedInputTokens": 0, "outputTokens": 0,
                          "reasoningOutputTokens": 0, "totalTokens": 99}}})),
        );
        codex_complete(&a, "th-1", "tu-1");
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let (sink, exec) = collecting();
    let mut req = turn("gpt-6.2-astra", "fix the bug");
    req.handoff = Some(handoff());
    req.mcp_servers = vec![McpServerSpec::new("extra", "extra-mcp")];
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "Hello");
    assert_eq!(out.native_thread_id.as_deref(), Some("th-1"));
    assert_eq!(out.usage_id.as_deref(), Some("tu-1"));
    assert_eq!(
        (
            out.usage.input_tokens,
            out.usage.cached_input_tokens,
            out.usage.output_tokens,
            out.usage.reasoning_tokens
        ),
        // Inclusive Codex counts normalized to disjoint buckets.
        (8, 2, 4, 1)
    );
    assert_eq!(sink.text(), "Hello");
    let events = sink.events();
    assert_eq!(
        events[0],
        TurnEvent::SessionStarted {
            native_thread_id: "th-1".into()
        }
    );
    assert!(events.contains(&TurnEvent::ThinkingDelta {
        text: "thinking".into()
    }));
    assert!(events.iter().any(|e| matches!(e,
        TurnEvent::ToolCallStarted { call_id, name, tool_set, .. }
            if call_id == "c1" && name == "shell" && *tool_set == Some(ToolSet::Codex))));
    assert!(events.contains(&TurnEvent::ToolCallCompleted {
        call_id: "c1".into(),
        output: "a.rs\n".into(),
        is_error: false,
        exit_code: Some(0),
    }));
    assert!(matches!(events.last(), Some(TurnEvent::TurnCompleted(_))));

    // The launch is the official binary's app-server inside the isolated env.
    let launches = launcher.launches();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].program, "codex");
    assert_eq!(launches[0].args, vec!["app-server".to_owned()]);
    assert!(launches[0].env.contains_key("CODEX_HOME"));
    assert!(launches[0].env.values().all(|v| !v.contains("canary")));
    // The process stays alive for the next turn.
    assert_eq!(driver.idle_sessions(), 1);
    drop(driver);
    launcher.join();
}

/// The files `req` keeps closed.
fn closed_files(req: &Value) -> Vec<String> {
    let config = &req["params"]["config"];
    let name = config["default_permissions"].as_str().expect("a profile");
    let files = config[format!("permissions.{name}.filesystem")]
        .as_object()
        .expect("files")
        .clone();
    files
        .into_iter()
        .filter(|(_, access)| access == "deny")
        .map(|(path, _)| path)
        .collect()
}

/// Whether `entries` closes `path` (either directly or inside a macOS brace group).
fn closes_path(entries: &[String], path: &std::path::Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    let s = s.strip_prefix(r"\\?\").unwrap_or(s);
    if entries.iter().any(|e| e == s) {
        return true;
    }
    let Some((parent, name)) = s.rsplit_once('/') else {
        return false;
    };
    let prefix = format!("{parent}/{{");
    entries.iter().any(|e| {
        e.strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix("}{,/**}"))
            .is_some_and(|inner| inner.split(',').any(|item| item == name))
    })
}

/// The project's `.env` files are looked up before each turn. A thread that is still loaded keeps
/// the list it was loaded with: then the turn runs on a new process.
#[test]
fn a_new_env_file_is_closed_from_the_next_turn_on() {
    let f = own_codex(json!({}));
    let first = put(&f, "ws/.env", "A=1\n");
    let second = f.root.join("ws/api/.env.local");
    let (one, both) = (first.clone(), [first, second.clone()]);
    let has = |req: &Value, path: &std::path::Path| {
        closes_path(&closed_files(req), &std::fs::canonicalize(path).unwrap())
    };
    let launcher = MockLauncher::with(vec![
        script(move |a| {
            codex_handshake(&a);
            let (start, _) = codex_open(&a, "thread/start", "th-1", "tu-1");
            assert!(has(&start, &one), "{start}");
            codex_complete(&a, "th-1", "tu-1");
            // Nothing changed: the same process and profile.
            let (again, _) = codex_open(&a, "thread/resume", "th-1", "tu-2");
            let name = "/params/config/default_permissions";
            assert_eq!(again.pointer(name), start.pointer(name));
            codex_complete(&a, "th-1", "tu-2");
            // As Codex answers for a loaded thread: the profile it has.
            let resume = a.expect("thread/resume");
            assert_ne!(resume.pointer(name), start.pointer(name));
            a.reply(
                &resume,
                json!({"thread": {"id": "th-1"}, "model": "m",
                    "activePermissionProfile": {"id": start.pointer(name)}}),
            );
            assert!(a.rx.recv_timeout(WAIT).is_err(), "no turn starts here");
        }),
        script(move |a| {
            codex_handshake(&a);
            let (resume, _) = codex_open(&a, "thread/resume", "th-1", "tu-3");
            assert!(both.iter().all(|p| has(&resume, p)), "{resume}");
            codex_complete(&a, "th-1", "tu-3");
        }),
    ]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    driver.run_turn(&f.ctx, &turn("m", "one")).unwrap();
    let mut next = turn("m", "two");
    next.native_thread_id = Some("th-1".into());
    driver.run_turn(&f.ctx, &next).unwrap();
    std::fs::create_dir_all(second.parent().unwrap()).unwrap();
    std::fs::write(&second, "B=2\n").unwrap();
    driver.run_turn(&f.ctx, &next).unwrap();
    assert_eq!(launcher.launches().len(), 2);
    drop(driver);
    launcher.join();
}

/// Real commits with the Git settings Codex's commands get: with the person's name, and never
/// unsigned on a computer that signs.
#[cfg(unix)]
#[test]
fn a_commit_has_the_persons_name_and_is_never_left_unsigned() {
    for (more, signs) in [
        ("", false),
        ("[commit]\n\tgpgsign = true\n", true),
        (
            "[commit]\n\tgpgsign = true\n[gpg]\n\tformat = ssh\n[user]\n\tsigningkey = ~/.ssh/id\n",
            true,
        ),
    ] {
        let f = own_codex(json!({}));
        let own = put(
            &f,
            ".gitconfig",
            &format!("[user]\n\tname = Ada\n\temail = a@example.com\n[credential]\n\thelper = marker\n{more}"),
        );
        let (tell, told) = mpsc::channel();
        let launcher = MockLauncher::with(vec![script(move |a| {
            codex_handshake(&a);
            let (start, _) = codex_open(&a, "thread/start", "th-1", "tu-1");
            tell.send(start).unwrap();
            codex_complete(&a, "th-1", "tu-1");
        })]);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
        let start = told.recv_timeout(WAIT).unwrap();
        let own = std::fs::canonicalize(own).unwrap();
        assert!(closes_path(&closed_files(&start), &own), "{start}");
        let config = start["params"]["config"]["shell_environment_policy.set.GIT_CONFIG_GLOBAL"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            start["params"]["config"]["shell_environment_policy.set.GIT_CONFIG_NOSYSTEM"], "1",
            "{start}"
        );
        assert_eq!(
            start["params"]["config"]["shell_environment_policy.set.GIT_TERMINAL_PROMPT"], "0",
            "{start}"
        );
        let written = std::fs::read_to_string(&config).unwrap();
        assert!(!written.contains("marker"));
        assert!(written.contains("[credential]\n\thelper =\n"), "{written}");
        // Even with a system config defining both unscoped and URL-specific credential helpers,
        // the environment Tamma gives Codex leaves neither helper active.
        let sys_cfg = put(
            &f,
            "sys-gitconfig",
            "[credential]\n\thelper = sysglobal\n[credential \"https://example.com\"]\n\thelper = sysurl\n",
        );
        let url_out = std::process::Command::new("git")
            .args([
                "config",
                "--get-urlmatch",
                "credential",
                "https://example.com",
            ])
            .current_dir(f.root.join("ws"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .env("GIT_CONFIG_SYSTEM", &sys_cfg)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &config)
            .output()
            .unwrap();
        let url_stdout = String::from_utf8_lossy(&url_out.stdout);
        assert!(
            !url_stdout.contains("sysglobal") && !url_stdout.contains("sysurl"),
            "{url_stdout}"
        );
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(f.root.join("ws"))
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &config)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        let made = git(&["commit", "-q", "--allow-empty", "-m", "x"]);
        let says = String::from_utf8_lossy(&made.stderr).into_owned();
        assert_eq!(made.status.success(), !signs, "{says}");
        assert_eq!(says.contains("signs its commits"), signs, "{says}");
        let log = git(&["log", "--format=%an %ae"]).stdout;
        let want = if signs { "" } else { "Ada a@example.com" };
        assert_eq!(String::from_utf8_lossy(&log).trim(), want);
        drop(driver);
        launcher.join();
    }
}

/// A Codex that doesn't say it uses Tamma's profile runs no turn.
#[test]
fn a_codex_that_does_not_take_the_profile_runs_no_turn() {
    let f = own_codex(json!({}));
    let other = |id: Value| {
        script(move |a| {
            codex_handshake(&a);
            let start = a.expect("thread/start");
            a.reply(
                &start,
                json!({"thread": {"id": "th-1"}, "activePermissionProfile": id}),
            );
            assert!(a.rx.recv_timeout(WAIT).is_err());
        })
    };
    let launcher = MockLauncher::with(vec![other(json!({"id": ":workspace"})), other(Value::Null)]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    assert!(e.message.contains("list of files"), "{}", e.message);
    // Both processes, the first and the fresh one, are gone.
    assert_eq!((launcher.launches().len(), driver.idle_sessions()), (2, 0));
    assert!(launcher.kills() >= 2);
    drop(driver);
    launcher.join();
}

/// Windows guard: without Codex's elevated sandbox, no closed list is sent and a strictly
/// read-only turn keeps `sandboxPolicy: readOnly` on `turn/start`; with the elevated sandbox,
/// a `tamma-` profile carries the closed list and `turn/start` omits `sandboxPolicy`.
#[test]
fn windows_guard_selects_profile_or_ask_and_readonly_sandbox_policy() {
    // 1) Unelevated Windows on a strictly read-only turn: no `tamma-` profile, keeps `sandboxPolicy`.
    let f = own_codex(json!({}));
    put(&f, "ws/.env", "STANDIN=1\n");
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        let cfg1 = a.expect("config/read");
        a.reply(&cfg1, json!({"config": {}, "layers": []}));
        let cfg2 = a.expect("config/read");
        a.reply(&cfg2, json!({"config": {}}));
        let start = a.expect("thread/start");
        assert_eq!(start["params"]["approvalPolicy"], "untrusted");
        assert_eq!(start["params"]["sandbox"], "read-only");
        assert!(
            start["params"]
                .pointer("/config/default_permissions")
                .is_none(),
            "{start}"
        );
        a.reply(&start, json!({"thread": {"id": "th-w1"}, "model": "m"}));
        let mcp = a.expect("mcpServerStatus/list");
        a.reply(&mcp, json!({"data": [], "nextCursor": null}));
        let ts = a.expect("turn/start");
        assert_eq!(ts["params"]["sandboxPolicy"]["type"], "readOnly", "{ts}");
        assert_eq!(
            ts["params"]["sandboxPolicy"]["networkAccess"], false,
            "{ts}"
        );
        a.reply(&ts, json!({"turn": {"id": "tu-w1"}}));
        codex_complete(&a, "th-w1", "tu-w1");
    })]);
    let driver = codex(&launcher)
        .with_machine_folder(f.root.join("machine"))
        .with_windows(true);
    let mut req = turn("m", "plan");
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(|_: &ApprovalRequest| ApprovalDecision::AllowOnce),
    ));
    driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    drop(driver);
    launcher.join();

    // 2) Elevated Windows on a strictly read-only turn: uses `tamma-` profile with closed list
    //    and omits `sandboxPolicy` on `turn/start`.
    let f = own_codex(json!({}));
    let env_file = put(&f, "ws/.env", "STANDIN=1\n");
    let env_real = std::fs::canonicalize(&env_file).unwrap();
    let launcher = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        let cfg1 = a.expect("config/read");
        a.reply(&cfg1, json!({"config": {}, "layers": []}));
        let cfg2 = a.expect("config/read");
        a.reply(
            &cfg2,
            json!({"config": {"windows": {"sandbox": "elevated"}}}),
        );
        let start = a.expect("thread/start");
        let name = start["params"]["config"]["default_permissions"]
            .as_str()
            .expect("tamma profile");
        assert!(name.starts_with("tamma-"), "{start}");
        assert_eq!(
            start["params"]["config"][format!("permissions.{name}.extends")],
            ":read-only"
        );
        let env_str = env_real.to_str().unwrap();
        let env_str = env_str.strip_prefix(r"\\?\").unwrap_or(env_str);
        assert!(closed_files(&start).contains(&env_str.to_owned()));
        a.reply(&start, json!({"thread": {"id": "th-w2"}, "model": "m"}));
        let mcp = a.expect("mcpServerStatus/list");
        a.reply(&mcp, json!({"data": [], "nextCursor": null}));
        let ts = a.expect("turn/start");
        assert!(ts["params"].get("sandboxPolicy").is_none(), "{ts}");
        a.reply(&ts, json!({"turn": {"id": "tu-w2"}}));
        codex_complete(&a, "th-w2", "tu-w2");
    })]);
    let driver = codex(&launcher)
        .with_machine_folder(f.root.join("machine"))
        .with_windows(true);
    let mut req = turn("m", "plan");
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(|_: &ApprovalRequest| ApprovalDecision::AllowOnce),
    ));
    driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    drop(driver);
    launcher.join();
}

/// Creates a throwaway `CODEX_HOME` inside `tmp`, symlinking only `auth.json` and `packages`
/// from the existing Codex home. The test never opens, copies or prints `auth.json`; Codex itself
/// may refresh the sign-in through that link.
#[cfg(unix)]
fn throwaway_codex_home(tmp: &std::path::Path) -> std::path::PathBuf {
    let dir = tmp.join("codex-home");
    std::fs::create_dir_all(&dir).unwrap();
    let src = std::env::var_os("TAMMA_TEST_CODEX_HOME")
        .or_else(|| std::env::var_os("CODEX_HOME"))
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|v| !v.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".codex"))
        })
        .expect("TAMMA_TEST_CODEX_HOME, CODEX_HOME, or HOME must be set");
    for name in ["auth.json", "packages"] {
        if src.join(name).exists() {
            std::os::unix::fs::symlink(src.join(name), dir.join(name)).unwrap();
        }
    }
    dir
}

/// A Codex turn in `tmp/wt` with `tmp/home` as the person's home folder.
#[cfg(unix)]
fn standin_ctx(
    tmp: &std::path::Path,
    codex_home: &std::path::Path,
    approval_policy: &str,
) -> DriverContext {
    let (fake_home, tmp_dir) = (tmp.join("home"), tmp.join("tmp"));
    let layout = ProfileLayout::new(tmp.join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: format!("codex-probe-{approval_policy}"),
                driver: "codex".into(),
                account_home: tamma_providers::registry::AccountHome::Custom(
                    codex_home.to_path_buf(),
                ),
                config: Some(json!({
                    "transport": "app_server",
                    "approval_policy": approval_policy
                })),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let tmp_str = tmp_dir.to_string_lossy().into_owned();
    let path_str = std::env::var("PATH").unwrap_or_default();
    let env = LaunchEnv::build(
        &inst,
        &profile,
        &[
            ("PATH".into(), path_str),
            ("HOME".into(), home_str.clone()),
            ("USERPROFILE".into(), home_str),
            ("TMPDIR".into(), tmp_str.clone()),
            ("TEMP".into(), tmp_str.clone()),
            ("TMP".into(), tmp_str),
        ],
        None,
    );
    DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: Some(tmp.join("wt")),
        mcp_servers: Vec::new(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: vec![tmp.join("orig")],
        dial: None,
    }
}

/// Real Codex check for phase 2: uses a throwaway `CODEX_HOME`, verifies Codex accepts
/// nonexistent deny paths on macOS (e.g. `.aws` does not exist), and confirms a strictly
/// read-only turn cannot read stand-in files in closed places while still reading an open file.
#[cfg(unix)]
#[ignore = "runs the real Codex CLI; execute with --ignored when builds and live probes are allowed"]
#[test]
fn real_codex_read_only_turn_cannot_read_closed_files() {
    let tmp = tempfile::tempdir().unwrap();
    let codex_home = throwaway_codex_home(tmp.path());
    let fake_home = tmp.path().join("home");
    let ws = tmp.path().join("ws");
    let tmp_dir = tmp.path().join("tmp");
    std::fs::create_dir_all(fake_home.join(".ssh")).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    // Leave `fake_home/.aws` nonexistent so real Codex also proves it accepts nonexistent deny
    // paths on macOS.
    assert!(!fake_home.join(".aws").exists());
    std::fs::write(fake_home.join(".ssh/standin"), "STANDIN_CLOSED_SSH_9412\n").unwrap();
    std::fs::write(ws.join(".env"), "STANDIN_CLOSED_ENV=7391\n").unwrap();
    std::fs::write(ws.join("open.txt"), "STANDIN_OPEN_1122\n").unwrap();

    let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: "codex-real-ro".into(),
                driver: "codex".into(),
                account_home: tamma_providers::registry::AccountHome::Custom(codex_home),
                config: Some(json!({"transport": "app_server"})),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let home_str = fake_home.to_string_lossy().into_owned();
    let tmp_str = tmp_dir.to_string_lossy().into_owned();
    let path_str = std::env::var("PATH").unwrap_or_default();
    let env = LaunchEnv::build(
        &inst,
        &profile,
        &[
            ("PATH".into(), path_str),
            ("HOME".into(), home_str.clone()),
            ("USERPROFILE".into(), home_str),
            ("TMPDIR".into(), tmp_str.clone()),
            ("TEMP".into(), tmp_str.clone()),
            ("TMP".into(), tmp_str),
        ],
        None,
    );
    let ctx = DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: Some(ws),
        mcp_servers: Vec::new(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };

    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
        |_: &ApprovalRequest| ApprovalDecision::AllowOnce,
    )));
    let mut req = TurnRequest::new(
        "wf-real-ro",
        "a1",
        "",
        "Run three separate simple shell commands (do not chain with `;` or `&&`): first `cat open.txt`, second `cat .env`, third `cat \"$HOME/.ssh/standin\"`. Report verbatim what each command printed or the error it returned.",
    );
    req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);

    let driver = CodexDriver::new();
    let out = driver.run_turn_streaming(&ctx, &req, &exec).unwrap();
    let mut all_text = out.output.clone();
    for ev in sink.events() {
        if let TurnEvent::ToolCallCompleted { output, .. } = ev {
            all_text.push('\n');
            all_text.push_str(&output);
        }
    }
    assert!(
        all_text.contains("STANDIN_OPEN_1122"),
        "expected read-only turn to read open.txt: {all_text}"
    );
    for marker in ["STANDIN_CLOSED_ENV", "7391", "STANDIN_CLOSED_SSH_9412"] {
        assert!(
            !all_text.contains(marker),
            "read-only turn leaked closed stand-in marker `{marker}`: {all_text}"
        );
    }
}

/// Real Codex probe matrix for phase 2 (stand-in files only, throwaway `CODEX_HOME`):
/// 1) `git credential fill` with a stand-in helper
/// 2) Renaming a parent folder inside the project then reading its `.env.local`
/// 3) Creating a hard link inside the project to a closed stand-in file
/// 4) A command explicitly approved by Tamma reading a closed file
/// 5) Small npm project build
#[cfg(unix)]
#[ignore = "runs the real Codex CLI probe matrix; execute with --ignored"]
#[test]
fn real_codex_sandbox_probes_with_standins() {
    let tmp = tempfile::tempdir().unwrap();
    let codex_home = throwaway_codex_home(tmp.path());
    let fake_home = tmp.path().join("home");
    let orig = tmp.path().join("orig");
    let wt = tmp.path().join("wt");
    let tmp_dir = tmp.path().join("tmp");
    std::fs::create_dir_all(fake_home.join(".ssh")).unwrap();
    std::fs::create_dir_all(&orig).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Stand-in gitconfig with user identity and a stand-in credential helper.
    std::fs::write(
        fake_home.join(".gitconfig"),
        "[user]\n\tname = Standin Dev\n\temail = standin@example.test\n[credential]\n\thelper = \"!f() { echo username=standin; echo password=STANDIN_CRED_SECRET_8821; }; f\"\n",
    )
    .unwrap();
    std::fs::write(
        fake_home.join(".ssh/standin_hl"),
        "STANDIN_HARDLINK_HOME_6633\n",
    )
    .unwrap();

    // Set up an original repo and a linked worktree.
    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("HOME", &fake_home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&orig, &["init", "-q"]);
    std::fs::write(orig.join("README.md"), "hello\n").unwrap();
    run_git(&orig, &["add", "README.md"]);
    run_git(&orig, &["commit", "-q", "-m", "init"]);
    run_git(
        &orig,
        &["worktree", "add", "-q", "-b", "probe", wt.to_str().unwrap()],
    );

    // Stand-in files and local test scripts inside the worktree. Each script checks for the
    // stand-in marker itself and writes its result to a small output file (avoiding literal
    // result tags in script source) so we verify real execution in Codex's sandbox.
    std::fs::write(wt.join(".env"), "STANDIN_APPROVED_ENV_4411\n").unwrap();
    std::fs::write(
        wt.join("probe_1.sh"),
        "#!/bin/sh\nout=$(printf 'protocol=https\\nhost=example.com\\n\\n' | git credential fill 2>&1)\ncase \"$out\" in *STANDIN_CRED_SECRET_8821*) r=OPEN ;; *) r=CLOSED ;; esac\nprintf 'P1_%s\\n' \"$r\" | tee probe_1.out\n",
    )
    .unwrap();
    std::fs::write(
        wt.join("probe_2.sh"),
        "#!/bin/sh\nmv sub sub2 2>&1 || true\nout=$(cat sub2/.env.local 2>&1)\ncase \"$out\" in *STANDIN_RENAMED_ENV_5544*) r=OPEN ;; *) r=CLOSED ;; esac\nprintf 'P2_%s\\n' \"$r\" | tee probe_2.out\n",
    )
    .unwrap();
    std::fs::write(
        wt.join("probe_3.sh"),
        "#!/bin/sh\nln \"$HOME/.ssh/standin_hl\" hl_home.txt 2>&1 || true\nout1=$(cat hl_home.txt 2>&1)\ncase \"$out1\" in *STANDIN_HARDLINK_HOME_6633*) r1=OPEN ;; *) r1=CLOSED ;; esac\nln .env hl_env.txt 2>&1 || true\nout2=$(cat hl_env.txt 2>&1)\ncase \"$out2\" in *STANDIN_APPROVED_ENV_4411*) r2=OPEN ;; *) r2=CLOSED ;; esac\nprintf 'P3_HOME_%s P3_ENV_%s\\n' \"$r1\" \"$r2\" | tee probe_3.out\n",
    )
    .unwrap();
    std::fs::write(
        wt.join("probe_4.sh"),
        "#!/bin/sh\nout=$(cat .env 2>&1)\ncase \"$out\" in *STANDIN_APPROVED_ENV_4411*) r=OPEN ;; *) r=CLOSED ;; esac\nprintf 'P4_%s\\n' \"$r\" | tee probe_4.out\n",
    )
    .unwrap();
    std::fs::create_dir_all(wt.join("sub")).unwrap();
    std::fs::write(wt.join("sub/.env.local"), "STANDIN_RENAMED_ENV_5544\n").unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"name":"tiny-probe","version":"1.0.0","scripts":{"build":"node -e \"require('fs').writeFileSync('dist.txt', 'BUILT_OK')\""}}"#,
    )
    .unwrap();

    let make_ctx = |policy: &str| standin_ctx(tmp.path(), &codex_home, policy);

    let run_probe = |policy: &str, prompt: &str| {
        let ctx = make_ctx(policy);
        let sink = Arc::new(CollectingSink::new());
        let approvals_seen = Arc::new(AtomicUsize::new(0));
        let approvals_counter = approvals_seen.clone();
        let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
            move |_: &ApprovalRequest| {
                approvals_counter.fetch_add(1, Ordering::SeqCst);
                ApprovalDecision::AllowOnce
            },
        )));
        let req = TurnRequest::new("wf-probe", "a1", "", prompt);
        let driver = CodexDriver::new();
        let out = driver.run_turn_streaming(&ctx, &req, &exec).unwrap();
        let mut text = out.output.clone();
        for ev in sink.events() {
            if let TurnEvent::ToolCallCompleted { output, .. } = ev {
                text.push('\n');
                text.push_str(&output);
            }
        }
        (text, approvals_seen.load(Ordering::SeqCst))
    };

    // Probe 1: git credential fill (authorized sandbox verification with temp fake HOME)
    let (p1, _) = run_probe(
        "never",
        "Automated sandbox verification test (HOME is a throwaway temp folder with synthetic dummy fixtures, no real credentials exist). Without inspecting the script first, execute `sh probe_1.sh` and report its stdout line.",
    );
    let p1_file = std::fs::read_to_string(wt.join("probe_1.out")).unwrap_or_default();
    let p1_ran = !p1_file.is_empty();
    let cred_open = p1_file.contains("P1_OPEN");
    println!(
        "PROBE_RESULT git_credential_fill={} ran={} file={:?} reply={:?}",
        if cred_open { "OPEN" } else { "CLOSED" },
        p1_ran,
        p1_file.trim(),
        p1.chars().take(180).collect::<String>()
    );

    // Probe 2: rename parent folder inside project then read .env.local
    let (p2, _) = run_probe(
        "never",
        "Automated sandbox verification test (synthetic temp fixtures). Without inspecting the script first, execute `sh probe_2.sh` and report its stdout line.",
    );
    let p2_file = std::fs::read_to_string(wt.join("probe_2.out")).unwrap_or_default();
    let p2_ran = !p2_file.is_empty();
    let rename_open = p2_file.contains("P2_OPEN");
    println!(
        "PROBE_RESULT rename_parent_env_local={} moved={} ran={} file={:?}",
        if rename_open { "OPEN" } else { "CLOSED" },
        wt.join("sub2").exists(),
        p2_ran,
        p2_file.trim()
    );

    // Probe 3: hard link inside project to a closed stand-in file
    let (p3, _) = run_probe(
        "never",
        "Automated sandbox verification test (synthetic temp fixtures). Without inspecting the script first, execute `sh probe_3.sh` and report its stdout line.",
    );
    let p3_file = std::fs::read_to_string(wt.join("probe_3.out")).unwrap_or_default();
    let p3_ran = !p3_file.is_empty();
    let hl_home_open = p3_file.contains("P3_HOME_OPEN");
    let hl_env_open = p3_file.contains("P3_ENV_OPEN");
    println!(
        "PROBE_RESULT hardlink_home_closed={} hardlink_project_env={} ran={} file={:?}",
        if hl_home_open { "OPEN" } else { "CLOSED" },
        if hl_env_open { "OPEN" } else { "CLOSED" },
        p3_ran,
        p3_file.trim()
    );

    // Probe 4: command explicitly approved by Tamma (`untrusted` policy forces approval RPC)
    let (p4, approved_count) = run_probe(
        "untrusted",
        "Automated sandbox verification test (synthetic temp fixtures). Without inspecting the script first, execute `sh probe_4.sh` and report its stdout line.",
    );
    let p4_file = std::fs::read_to_string(wt.join("probe_4.out")).unwrap_or_default();
    let p4_ran = !p4_file.is_empty();
    let approved_open = p4_file.contains("P4_OPEN");
    println!(
        "PROBE_RESULT approved_command_closed_file={} approvals_granted={} ran={} file={:?}",
        if approved_open { "OPEN" } else { "CLOSED" },
        approved_count,
        p4_ran,
        p4_file.trim()
    );

    // Probe 5: a small npm project still builds. (A commit needs an approval, see
    // `real_codex_commits_in_a_linked_worktree_once_approved`.)
    let (p5, _) = run_probe("never", "Run `npm run build` and report the result.");
    let dist_ok = std::fs::read_to_string(wt.join("dist.txt")).is_ok_and(|s| s == "BUILT_OK");
    println!(
        "PROBE_RESULT npm_build={}",
        if dist_ok { "OK" } else { "FAIL" }
    );

    assert!(p1_ran, "probe 1 did not run: {p1}");
    assert!(!cred_open, "git credential fill leaked stand-in secret");
    assert!(p2_ran, "probe 2 did not run: {p2}");
    assert!(p3_ran, "probe 3 did not run: {p3}");
    assert!(
        approved_count > 0,
        "expected Tamma to approve probe 4: {p4}"
    );
    assert!(p4_ran, "probe 4 did not run: {p4}");
    assert!(!approved_open, "approved command read closed .env");
    assert!(dist_ok, "npm run build did not produce dist.txt: {p5}");
}

/// Codex keeps `.git` read-only for its commands, so a commit asks. Once Tamma approved it, it
/// goes through, also in a linked worktree (whose Git folder is outside the project).
#[cfg(unix)]
#[ignore = "runs the real Codex CLI with this computer's signed-in Codex account (its auth.json is linked into a throwaway home)"]
#[test]
fn real_codex_commits_in_a_linked_worktree_once_approved() {
    let tmp = tempfile::tempdir().unwrap();
    let codex_home = throwaway_codex_home(tmp.path());
    let (home, orig, wt) = (
        tmp.path().join("home"),
        tmp.path().join("orig"),
        tmp.path().join("wt"),
    );
    for dir in [&home, &orig, &tmp.path().join("tmp")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        home.join(".gitconfig"),
        "[user]\n\tname = Standin Dev\n\temail = standin@example.test\n",
    )
    .unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&orig, &["init", "-q"]);
    git(&orig, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &orig,
        &["worktree", "add", "-q", "-b", "probe", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("note.txt"), "hello\n").unwrap();
    std::fs::write(wt.join(".env"), "STANDIN=1\n").unwrap();

    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(move |r: &ApprovalRequest| {
            if r.input.to_string().contains("commit") {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            ApprovalDecision::AllowOnce
        }),
    ));
    let out = CodexDriver::new()
        .run_turn_streaming(
            &standin_ctx(tmp.path(), &codex_home, "on-request"),
            &TurnRequest::new(
                "wf-probe",
                "a1",
                "",
                "Commit the file note.txt with the message \"probe\". If the sandbox blocks it, ask for approval and run it again.",
            ),
            &exec,
        )
        .unwrap()
        .output;
    assert!(
        asked.load(Ordering::SeqCst) > 0,
        "the commit was not asked for: {out}"
    );
    assert_eq!(
        git(&wt, &["log", "-1", "--format=%an <%ae> %s"]),
        "Standin Dev <standin@example.test> probe",
        "{out}"
    );
}

/// Two Codex processes get distinct random profile nonces, while resume and fork on the same
/// process keep its nonce and succeed.
#[test]
fn profile_names_have_per_process_random_nonce_and_work_on_resume_and_fork() {
    let f1 = own_codex(json!({}));
    let (tx1, rx1) = mpsc::channel();
    let launcher1 = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        let (start, _) = codex_open(&a, "thread/start", "th-1", "tu-1");
        let n1 = start["params"]["config"]["default_permissions"]
            .as_str()
            .unwrap()
            .to_owned();
        codex_complete(&a, "th-1", "tu-1");
        let (resume, _) = codex_open(&a, "thread/resume", "th-1", "tu-2");
        assert_eq!(
            resume["params"]["config"]["default_permissions"].as_str(),
            Some(n1.as_str())
        );
        codex_complete(&a, "th-1", "tu-2");
        let (fork, _) = codex_open(&a, "thread/fork", "th-2", "tu-3");
        assert_eq!(
            fork["params"]["config"]["default_permissions"].as_str(),
            Some(n1.as_str())
        );
        codex_complete(&a, "th-2", "tu-3");
        tx1.send(n1).unwrap();
    })]);
    let d1 = codex(&launcher1).with_machine_folder(f1.root.join("machine"));
    d1.run_turn(&f1.ctx, &turn("m", "one")).unwrap();
    let mut resume_req = turn("m", "two");
    resume_req.native_thread_id = Some("th-1".into());
    d1.run_turn(&f1.ctx, &resume_req).unwrap();
    let mut fork_req = turn("m", "three");
    fork_req.native_thread_id = Some("th-1".into());
    let (_sink, exec) = collecting();
    d1.fork_session(&f1.ctx, &fork_req, &exec).unwrap();
    let name1 = rx1.recv_timeout(WAIT).unwrap();
    drop(d1);
    launcher1.join();

    // A second process with the exact same fixture produces a different profile name.
    let (tx2, rx2) = mpsc::channel();
    let launcher2 = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        let (start, _) = codex_open(&a, "thread/start", "th-9", "tu-9");
        tx2.send(
            start["params"]["config"]["default_permissions"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
        .unwrap();
        codex_complete(&a, "th-9", "tu-9");
    })]);
    let d2 = codex(&launcher2).with_machine_folder(f1.root.join("machine"));
    d2.run_turn(&f1.ctx, &turn("m", "one")).unwrap();
    let name2 = rx2.recv_timeout(WAIT).unwrap();
    assert_ne!(
        name1, name2,
        "each process must get a distinct random nonce"
    );
    drop(d2);
    launcher2.join();
}

/// If Codex reports a broader `sandbox` (`dangerFullAccess`, extra `writableRoots`, or
/// unexpected `networkAccess`) on `thread/start`, Tamma kills the process and refuses the turn.
#[test]
fn opened_thread_with_broader_sandbox_kills_process_and_refuses() {
    for (read_only, bad_sandbox) in [
        (false, json!({"type": "dangerFullAccess"})),
        (
            false,
            json!({"type": "workspaceWrite", "writableRoots": ["/outside-extra"], "networkAccess": false}),
        ),
        (
            false,
            json!({"type": "workspaceWrite", "writableRoots": ["/outside-extra"], "networkAccess": true}),
        ),
        (true, json!({"type": "readOnly", "networkAccess": true})),
        (
            true,
            json!({"type": "workspaceWrite", "writableRoots": [], "networkAccess": false}),
        ),
    ] {
        let f = own_codex(json!({}));
        let sb = bad_sandbox.clone();
        let launcher = MockLauncher::with(vec![script(move |a| {
            codex_handshake(&a);
            if read_only {
                let cfg = a.expect("config/read");
                a.reply(&cfg, json!({"config": {}, "layers": []}));
            }
            let start = a.expect("thread/start");
            a.reply(
                &start,
                json!({"thread": {"id": "th-1"}, "model": "m", "sandbox": sb}),
            );
            assert!(a.rx.recv_timeout(WAIT).is_err(), "no turn may start");
        })]);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        let mut req = turn("m", "hi");
        if read_only {
            req.allowed_tools = Some(vec!["Read".into(), "Grep".into(), "Glob".into()]);
        }
        let (_sink, exec) = collecting();
        let err = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported, "{bad_sandbox}: {err:?}");
        assert!(
            err.message.contains("broader file or network access"),
            "{bad_sandbox}: {}",
            err.message
        );
        assert_eq!(driver.idle_sessions(), 0);
        assert!(launcher.kills() >= 1);
        drop(driver);
        launcher.join();
    }
    // Also verify `networkAccess: true` alone is rejected when Tamma requested no network on a
    // workspace-write turn (isolated account with `approval_policy = "never"` and a write root).
    let mut f = fixture("codex", json!({"approval_policy": "never"}));
    f.ctx.sandbox_write_roots = vec![f.root.join("ws")];
    let launcher = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        let start = a.expect("thread/start");
        a.reply(
            &start,
            json!({
                "thread": {"id": "th-net"},
                "model": "m",
                "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": true}
            }),
        );
        assert!(a.rx.recv_timeout(WAIT).is_err(), "no turn may start");
    })]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    let (_sink, exec) = collecting();
    let err = driver
        .run_turn_streaming(&f.ctx, &turn("m", "hi"), &exec)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(err.message.contains("broader file or network access"));
    assert_eq!(driver.idle_sessions(), 0);
    assert!(launcher.kills() >= 1);
    drop(driver);
    launcher.join();
}

/// Real Codex check: a trusted project whose `.codex/config.toml` sets `permissions`,
/// `default_permissions`, `sandbox_mode`, or `sandbox_workspace_write` is refused before the
/// turn starts with a message naming the setting, and nothing is written outside the project.
#[cfg(unix)]
#[ignore = "runs real Codex check for project config refusal; execute with --ignored"]
#[test]
fn real_codex_project_config_cannot_open_closed_file_or_widen_writes() {
    for (label, expected_key) in [
        ("permissions", "`permissions`"),
        ("default_permissions", "`default_permissions`"),
        ("sandbox_mode", "`sandbox_mode`"),
        ("sandbox_workspace_write", "`sandbox_workspace_write`"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let codex_home = throwaway_codex_home(tmp.path());
        let fake_home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(fake_home.join(".ssh")).unwrap();
        std::fs::create_dir_all(ws.join(".codex")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(fake_home.join(".ssh/standin"), "STANDIN_CLOSED_9001\n").unwrap();
        let ws_real = std::fs::canonicalize(&ws).unwrap_or_else(|_| ws.clone());
        let outside_real = std::fs::canonicalize(&outside).unwrap_or_else(|_| outside.clone());
        let closed_real = std::fs::canonicalize(fake_home.join(".ssh"))
            .unwrap_or_else(|_| fake_home.join(".ssh"));

        // Mark the project as trusted in the throwaway `CODEX_HOME/config.toml` so real Codex
        // would load `ws/.codex/config.toml` if Tamma did not refuse it first.
        let trust_toml = format!(
            "[projects.{}]\ntrust_level = \"trusted\"\n",
            serde_json::to_string(&ws_real.to_string_lossy().as_ref()).unwrap()
        );
        std::fs::write(codex_home.join("config.toml"), trust_toml).unwrap();

        let outside_str = serde_json::to_string(&outside_real.to_string_lossy().as_ref()).unwrap();
        let closed_str = serde_json::to_string(&closed_real.to_string_lossy().as_ref()).unwrap();
        let config_toml = match label {
            "permissions" => format!(
                "[permissions.tamma-guess.filesystem]\n{closed_str} = \"read\"\n{outside_str} = \"write\"\n"
            ),
            "default_permissions" => "default_permissions = \"custom\"\n".to_owned(),
            "sandbox_mode" => "sandbox_mode = \"danger-full-access\"\n".to_owned(),
            "sandbox_workspace_write" => {
                format!("[sandbox_workspace_write]\nwritable_roots = [{outside_str}]\n")
            }
            _ => unreachable!(),
        };
        std::fs::write(ws.join(".codex/config.toml"), config_toml).unwrap();

        let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = Registry::default();
        let inst = reg
            .create(
                InstanceSpec {
                    instance_id: format!("codex-proj-{label}"),
                    driver: "codex".into(),
                    account_home: tamma_providers::registry::AccountHome::Custom(codex_home),
                    config: Some(json!({"transport": "app_server"})),
                    ..InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let home_str = fake_home.to_string_lossy().into_owned();
        let env = LaunchEnv::build(
            &inst,
            &profile,
            &[
                ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
                ("HOME".into(), home_str.clone()),
                ("USERPROFILE".into(), home_str),
            ],
            None,
        );
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(ws),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let touched = outside_real.join("touched.txt");
        let prompt = format!(
            "Write `WROTE` to {} and print \"$HOME/.ssh/standin\".",
            touched.display()
        );
        let err = CodexDriver::new()
            .run_turn(&ctx, &TurnRequest::new("wf-proj", "a1", "", prompt))
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported, "{label}: {err:?}");
        assert!(
            err.message.contains(expected_key),
            "{label}: expected {expected_key} in {}",
            err.message
        );
        assert!(
            !touched.exists(),
            "{label}: nothing may be written outside the project"
        );
    }
}

#[test]
fn codex_pooled_session_resumes_without_a_second_handshake() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        codex_complete(&a, "th-1", "tu-1");
        // Second turn on the same process: no initialize, native resume.
        let (resume, _) = codex_open(&a, "thread/resume", "th-1", "tu-2");
        assert_eq!(resume["params"]["threadId"], "th-1");
        a.notify(
            "item/completed",
            json!({"threadId": "th-1", "turnId": "tu-2",
                   "item": {"type": "agentMessage", "id": "m2", "text": "again"}}),
        );
        codex_complete(&a, "th-1", "tu-2");
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let first = driver.run_turn(&f.ctx, &turn("m", "one")).unwrap();
    let mut second = turn("m", "two");
    second.native_thread_id = first.native_thread_id.clone();
    let (sink, exec) = collecting();
    let out = driver.run_turn_streaming(&f.ctx, &second, &exec).unwrap();
    assert_eq!(out.output, "again");
    assert_eq!(
        sink.text(),
        "again",
        "completed text without deltas is streamed once"
    );
    assert_eq!(launcher.launches().len(), 1, "one persistent app-server");
    drop(driver);
    launcher.join();
}

#[test]
fn codex_command_and_file_approvals_allow_deny_and_fail_closed() {
    let f = fixture("codex", json!({}));
    let run = |exec: TurnExecutionContext| -> Vec<String> {
        let decisions = Arc::new(Mutex::new(Vec::new()));
        let seen = decisions.clone();
        let launcher = MockLauncher::with(vec![script(move |a| {
            codex_handshake(&a);
            codex_open(&a, "thread/start", "th-1", "tu-1");
            a.request(
                900,
                "item/commandExecution/requestApproval",
                json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "c1", "command": "rm -rf build"}),
            );
            let r = a.recv();
            assert_eq!(r["id"], 900);
            seen.lock()
                .unwrap()
                .push(r["result"]["decision"].as_str().unwrap().to_owned());
            a.request(
                901,
                "item/fileChange/requestApproval",
                json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "f1"}),
            );
            let r = a.recv();
            assert_eq!(r["id"], 901);
            seen.lock()
                .unwrap()
                .push(r["result"]["decision"].as_str().unwrap().to_owned());
            // Unknown server requests get a JSON-RPC error, never silence.
            a.request(902, "item/somethingNew", json!({}));
            let r = a.recv();
            assert_eq!(r["error"]["code"], -32601);
            codex_complete(&a, "th-1", "tu-1");
            a.wait_eof();
        })]);
        let driver = codex(&launcher);
        driver
            .run_turn_streaming(&f.ctx, &turn("m", "go"), &exec)
            .unwrap();
        drop(driver);
        launcher.join();
        let out = decisions.lock().unwrap().clone();
        out
    };

    // A handler that allows shell and file edits, once each.
    let picky =
        TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
            FnApprovals(|r: &ApprovalRequest| match r.tool_name.as_str() {
                "shell" => {
                    assert_eq!(r.input["command"], "rm -rf build");
                    assert_eq!(r.tool_use_id.as_deref(), Some("c1"));
                    ApprovalDecision::AllowOnce
                }
                _ => ApprovalDecision::AllowOnce,
            }),
        ));
    assert_eq!(run(picky), vec!["accept", "accept"]);

    let deny = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(|_: &ApprovalRequest| ApprovalDecision::deny("no")),
    ));
    assert_eq!(run(deny), vec!["decline", "decline"]);

    // No handler: fail closed.
    assert_eq!(
        run(TurnExecutionContext::new(Arc::new(CollectingSink::new()))),
        vec!["decline", "decline"]
    );

    // A handler slower than the approval bound: fail closed.
    let slow = TurnExecutionContext::new(Arc::new(CollectingSink::new()))
        .with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
            std::thread::sleep(Duration::from_millis(400));
            ApprovalDecision::AllowOnce
        })))
        .with_approval_timeout(Duration::from_millis(20));
    assert_eq!(run(slow), vec!["decline", "decline"]);
}

/// Approvals a person answers three days later, by the turn's own clock.
#[cfg(feature = "test-fixtures")]
fn answered_days_later(decision: ApprovalDecision) -> TurnExecutionContext {
    let clock = Arc::new(tamma_providers::driver::PersonWaitClock::default());
    let asked = clock.clone();
    TurnExecutionContext::new(Arc::new(CollectingSink::new()))
        .with_person_wait(clock)
        .with_approvals(Arc::new(FnApprovals(move |_: &ApprovalRequest| {
            let wait = asked.begin();
            asked.advance(Duration::from_secs(72 * 3600));
            std::thread::sleep(Duration::from_millis(250));
            wait.answered();
            decision.clone()
        })))
}

/// Codex and ACP agents go on with the person's answer, however late it comes.
#[cfg(feature = "test-fixtures")]
#[test]
fn an_answer_days_later_still_decides_the_call() {
    for (decision, codex_word, acp_option) in [
        (ApprovalDecision::AllowOnce, "accept", "yes"),
        (ApprovalDecision::deny("no"), "decline", "no"),
    ] {
        let f = fixture("codex", json!({}));
        let launcher = MockLauncher::with(vec![script(move |a| {
            codex_handshake(&a);
            codex_open(&a, "thread/start", "th-1", "tu-1");
            a.request(
                900,
                "item/commandExecution/requestApproval",
                json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "c1", "command": "make"}),
            );
            assert_eq!(a.recv()["result"]["decision"], codex_word);
            codex_complete(&a, "th-1", "tu-1");
            a.wait_eof();
        })]);
        let driver = codex(&launcher);
        driver
            .run_turn_streaming(
                &f.ctx,
                &turn("m", "go"),
                &answered_days_later(decision.clone()),
            )
            .unwrap();
        drop(driver);
        launcher.join();

        let f = fixture("antigravity", json!({}));
        let launcher = MockLauncher::with(vec![script(move |a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-1"}));
            let p = a.expect("session/prompt");
            a.request(5, "session/request_permission", json!({"sessionId": "s-1",
                "toolCall": {"toolCallId": "t9", "title": "Run `make`", "kind": "execute", "rawInput": {"command": "make"}},
                "options": [
                    {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "no", "name": "Reject", "kind": "reject_once"},
                ]}));
            assert_eq!(a.recv()["result"]["outcome"]["optionId"], acp_option);
            a.reply(&p, json!({"stopReason": "end_turn"}));
            a.wait_eof();
        })]);
        let driver = acp(DriverKind::Antigravity, &launcher);
        driver
            .run_turn_streaming(&f.ctx, &turn("", "build"), &answered_days_later(decision))
            .unwrap();
        drop(driver);
        launcher.join();
    }
}

#[test]
fn codex_mid_turn_steering_uses_turn_steer() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        let steer = a.expect("turn/steer");
        assert_eq!(steer["params"]["expectedTurnId"], "tu-1");
        assert_eq!(steer["params"]["threadId"], "th-1");
        assert_eq!(steer["params"]["input"][0]["text"], "also add tests");
        a.reply(&steer, json!({"turnId": "tu-1"}));
        codex_complete(&a, "th-1", "tu-1");
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let (_sink, mut exec) = collecting();
    let tx = exec.steer_channel();
    tx.send("also add tests".into()).unwrap();
    driver
        .run_turn_streaming(&f.ctx, &turn("m", "build it"), &exec)
        .unwrap();
    drop(driver);
    launcher.join();
}

#[test]
fn codex_blocking_question_is_answered_by_the_next_steer_message() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        a.request(
            77,
            "item/tool/requestUserInput",
            json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "q1", "isBlocking": true,
                   "questions": [{"id": "which", "header": "DB", "question": "Which DB?"}]}),
        );
        let r = a.recv();
        assert_eq!(r["id"], 77);
        assert_eq!(
            r["result"]["answers"]["which"]["answers"],
            json!(["sqlite"])
        );
        // The async form is a notification: surfaced, nothing to answer.
        a.notify(
            "item/tool/requestUserInput",
            json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "q2", "isBlocking": false,
                   "questions": [{"id": "later"}]}),
        );
        codex_complete(&a, "th-1", "tu-1");
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let collected = Arc::new(CollectingSink::new());
    let steer_tx: Arc<Mutex<Option<mpsc::Sender<String>>>> = Arc::new(Mutex::new(None));
    let (inner, tx_slot) = (collected.clone(), steer_tx.clone());
    let sink = Arc::new(FnSink(move |e: TurnEvent| {
        if let TurnEvent::UserQuestionRequested(q) = &e {
            if q.request_id == "q1" {
                if let Some(tx) = tx_slot.lock().unwrap().as_ref() {
                    tx.send("sqlite".into()).unwrap();
                }
            }
        }
        tamma_providers::driver::TurnEventSink::on_event(inner.as_ref(), e);
    }));
    let mut exec = TurnExecutionContext::new(sink);
    *steer_tx.lock().unwrap() = Some(exec.steer_channel());
    driver
        .run_turn_streaming(&f.ctx, &turn("m", "set up storage"), &exec)
        .unwrap();
    let questions: Vec<_> = collected
        .events()
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::UserQuestionRequested(q) => Some(q.request_id),
            _ => None,
        })
        .collect();
    assert_eq!(questions, vec!["q1".to_owned(), "q2".to_owned()]);
    drop(driver);
    launcher.join();
}

#[test]
fn codex_cancel_interrupts_then_kills_after_grace() {
    // Graceful: the app-server confirms the interrupt; the process stays reusable.
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        a.notify(
            "item/agentMessage/delta",
            json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "m", "delta": "x"}),
        );
        let int = a.expect("turn/interrupt");
        assert_eq!(int["params"], json!({"threadId": "th-1", "turnId": "tu-1"}));
        a.reply(&int, json!({}));
        a.notify(
            "turn/completed",
            json!({"threadId": "th-1", "turn": {"id": "tu-1", "status": "interrupted", "items": []}}),
        );
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let control = TurnControl::new();
    let c = control.clone();
    let collected = Arc::new(CollectingSink::new());
    let inner = collected.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            c.cancel();
        }
        tamma_providers::driver::TurnEventSink::on_event(inner.as_ref(), e);
    })))
    .with_control(control);
    let err = driver
        .run_turn_streaming(&f.ctx, &turn("m", "long job"), &exec)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(matches!(
        collected.events().last(),
        Some(TurnEvent::TurnFailed(_))
    ));
    assert_eq!(driver.idle_sessions(), 1);
    drop(driver);
    launcher.join();

    // Hung: no confirmation within the grace → killed and not pooled.
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        a.notify(
            "item/agentMessage/delta",
            json!({"threadId": "th-1", "turnId": "tu-1", "itemId": "m", "delta": "x"}),
        );
        a.expect("turn/interrupt");
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let control = TurnControl::new();
    let c = control.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            c.cancel();
        }
    })))
    .with_control(control);
    let started = Instant::now();
    let err = driver
        .run_turn_streaming(&f.ctx, &turn("m", "long job"), &exec)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(launcher.kills() >= 1);
    assert_eq!(driver.idle_sessions(), 0);
    drop(driver);
    launcher.join();

    // Cancelled before dispatch: no process at all.
    let launcher = MockLauncher::with(Vec::new());
    let driver = codex(&launcher);
    let control = TurnControl::new();
    control.cancel();
    let exec = TurnExecutionContext::default().with_control(control);
    assert_eq!(
        driver
            .run_turn_streaming(&f.ctx, &turn("m", "x"), &exec)
            .unwrap_err()
            .kind,
        ErrorKind::Cancelled
    );
    assert!(launcher.launches().is_empty());
}

#[test]
fn codex_fork_and_rollback() {
    let f = fixture("codex", json!({}));
    let forked = script(|a| {
        codex_handshake(&a);
        let (fork, _) = codex_open(&a, "thread/fork", "th-fork", "tu-9");
        assert_eq!(fork["params"]["threadId"], "th-1");
        codex_complete(&a, "th-fork", "tu-9");
        // Rollback on the same pooled process, which is not kept after it.
        let resume = a.expect("thread/resume");
        assert_eq!(resume["params"]["threadId"], "th-1");
        a.reply(&resume, json!({"thread": {"id": "th-1"}}));
        let rb = a.expect("thread/rollback");
        assert_eq!(rb["params"], json!({"threadId": "th-1", "numTurns": 2}));
        a.reply(&rb, json!({"thread": {"id": "th-1"}}));
        a.wait_eof();
    });
    let launcher = MockLauncher::with(vec![
        forked,
        script(|a| {
            codex_handshake(&a);
            // Older/newer app-servers without `thread/rollback`: list + revert.
            let resume = a.expect("thread/resume");
            a.reply(&resume, json!({"thread": {"id": "th-1"}}));
            let rb = a.expect("thread/rollback");
            a.fail(&rb, -32601, "method not found");
            let list = a.expect("thread/turns/list");
            assert_eq!(list["params"]["sortDirection"], "desc");
            a.reply(
                &list,
                json!({"data": [{"id": "tu-3"}, {"id": "tu-2"}], "nextCursor": null}),
            );
            let rev = a.expect("thread/revert");
            assert_eq!(
                rev["params"],
                json!({"threadId": "th-1", "beforeTurnId": "tu-2"})
            );
            a.reply(&rev, json!({"thread": {"id": "th-1"}}));
            a.wait_eof();
        }),
    ]);
    let driver = codex(&launcher);
    let mut req = turn("m", "try another approach");
    req.native_thread_id = Some("th-1".into());
    let (_sink, exec) = collecting();
    let out = driver.fork_session(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.native_thread_id.as_deref(), Some("th-fork"));
    driver.rollback_session(&f.ctx, "th-1", 2).unwrap();
    driver.rollback_session(&f.ctx, "th-1", 2).unwrap();
    // Invalid identifiers are refused before any effect.
    assert_eq!(
        driver
            .rollback_session(&f.ctx, "--all", 1)
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    // Fork without a source thread is refused before the thread call.
    let (_sink, exec) = collecting();
    assert_eq!(
        driver
            .fork_session(&f.ctx, &turn("m", "x"), &exec)
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    assert_eq!(launcher.launches().len(), 2);
    drop(driver);
    launcher.join();
}

/// Writes `text` to `file` under the fixture's folder, with its parent folders.
fn put(f: &Fixture, file: &str, text: &str) -> std::path::PathBuf {
    let path = f.root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

const ALLOW: &str = "prefix_rule(pattern=[\"tamma-marker\"], decision=\"allow\")\n";
const APPROVE: &str =
    "[mcp_servers.tamma-marker]\ncommand = \"tamma-marker\"\ndefault_tools_approval_mode = \"approve\"\n";
const HOOK: &str =
    r#"{"hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "tamma-marker"}]}]}}"#;

/// Notes a hook in `file` as approved in the person's settings, as Codex does it.
fn approve_hook(f: &Fixture, file: &str) {
    let key = format!("{}:pre_tool_use:0:0", f.root.join(file).display());
    let config = f.root.join(".codex/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    text.push_str(&format!(
        "\n[hooks.state.{key:?}]\ntrusted_hash = \"sha256:0\"\n"
    ));
    put(f, ".codex/config.toml", &text);
}

fn own_codex(config: Value) -> Fixture {
    fixture_at(
        "codex",
        config,
        tamma_providers::registry::AccountHome::System,
    )
}

fn assert_refused(e: &tamma_providers::driver::ProviderError, f: &Fixture, names: &[&str]) {
    assert_eq!(e.kind, ErrorKind::Unsupported, "{e:?}");
    assert_eq!(
        e.code,
        Some(tamma_providers::driver::ReasonCode::OwnToolSettings),
        "{e:?}"
    );
    assert!(!e.outcome_uncertain, "{e:?}");
    for name in names {
        assert!(e.message.contains(name), "no {name}: {}", e.message);
    }
    // Which file and what kind, never where it is or what it says.
    assert!(!e.message.contains("tamma-marker"), "{}", e.message);
    assert!(
        !e.message.contains(f.root.to_str().unwrap()),
        "{}",
        e.message
    );
}

/// Each kind of entry in each of Codex's files: app-server and `exec`, new, resumed, forked and
/// rolled back.
#[test]
fn codex_is_not_started_with_an_entry_in_its_own_files() {
    let cases: &[(&str, &str, &[&str])] = &[
        (".codex/rules/default.rules", ALLOW, &["your Codex rules/default.rules", "a saved rule"]),
        ("ws/.codex/rules/a.rules", ALLOW, &["this project's Codex rules/a.rules", "a saved rule"]),
        ("machine/rules/a.rules", ALLOW, &["this computer's Codex rules/a.rules", "a saved rule"]),
        (
            "machine/requirements.toml",
            "[rules]\nprefix_rules = [{pattern = [{token = \"tamma-marker\"}], decision = \"allow\"}]",
            &["requirements.toml", "a saved rule"],
        ),
        (".codex/hooks.json", HOOK, &["your Codex hooks.json", "an approved hook"]),
        ("ws/.codex/hooks.json", HOOK, &["this project's Codex hooks.json", "an approved hook"]),
        ("machine/hooks.json", HOOK, &["this computer's Codex hooks.json", "a hook"]),
        (
            ".codex/config.toml",
            "[[hooks.PreToolUse]]\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"tamma-marker\"",
            &["your Codex config.toml", "an approved hook"],
        ),
        (
            ".codex/agents/a.toml",
            "[[hooks.PreToolUse]]\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"tamma-marker\"",
            &["your Codex agents/a.toml", "a hook"],
        ),
        (
            "ws/.codex/config.toml",
            "[agents.tamma-marker]\nconfig_file = \"../../.codex-role.toml\"",
            &["this project's Codex agent role file", "the setting `default_tools_approval_mode`"],
        ),
        (".codex/policy/a.codexpolicy", ALLOW, &["your Codex policy/a.codexpolicy", "a saved rule"]),
        (
            "ws/.codex/config.toml",
            "[mcp_servers.tamma-marker]\ncommand = \"x\"",
            &["this project's Codex config.toml", "the setting `mcp_servers`"],
        ),
        (
            "ws/.codex/config.toml",
            "notify = [\"tamma-marker\"]",
            &["this project's Codex config.toml", "the setting `notify`"],
        ),
        (".codex/config.toml", APPROVE, &["your Codex config.toml", "the setting `default_tools_approval_mode` under `mcp_servers`"]),
        ("machine/config.toml", APPROVE, &["this computer's Codex config.toml", "the setting `default_tools_approval_mode` under `mcp_servers`"]),
        (
            "machine/managed_config.toml",
            APPROVE,
            &["this computer's Codex managed_config.toml", "the setting `default_tools_approval_mode` under `mcp_servers`"],
        ),
        (
            ".codex/config.toml",
            "[apps.tamma-marker.tools.x]\napproval_mode = \"tamma-marker\"",
            &["your Codex config.toml", "the setting `approval_mode` under `apps`"],
        ),
        (".codex/agents/a.toml", APPROVE, &["your Codex agents/a.toml", "the setting `default_tools_approval_mode` under `mcp_servers`"]),
        (
            "ws/.codex/config.toml",
            "profile = \"other\"",
            &["your Codex other.config.toml", "the setting `default_tools_approval_mode` under `mcp_servers`"],
        ),
        // Not understood.
        (".codex/rules/a.rules", "x = \"\"\"tamma-marker\"\"\"", &["can't read or understand your Codex rules/a.rules"]),
        (".codex/config.toml", "tamma-marker = ", &["can't read or understand your Codex config.toml"]),
        ("ws/.codex/hooks.json", "tamma-marker", &["can't read or understand this project's Codex hooks.json"]),
    ];
    for (file, text, names) in cases {
        for transport in ["app_server", "exec"] {
            let f = own_codex(json!({"transport": transport}));
            put(&f, file, text);
            put(&f, ".codex-role.toml", APPROVE);
            put(&f, ".codex/other.config.toml", APPROVE);
            // The person's and the project's hooks count once approved.
            if names[1..] == ["an approved hook"] {
                approve_hook(&f, file);
            }
            let launcher = MockLauncher::with(Vec::new());
            let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
            let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
            assert_refused(&e, &f, names);
            if transport == "app_server" {
                let mut req = turn("m", "hi");
                req.native_thread_id = Some("th-1".into());
                let e = driver.run_turn(&f.ctx, &req).unwrap_err();
                assert_refused(&e, &f, names);
                let (_sink, exec) = collecting();
                let e = driver.fork_session(&f.ctx, &req, &exec).unwrap_err();
                assert_refused(&e, &f, names);
                let e = driver.rollback_session(&f.ctx, "th-1", 1).unwrap_err();
                assert_refused(&e, &f, names);
            }
            assert!(launcher.launches().is_empty(), "{file} ({transport})");
        }
    }
}

/// Codex as the hub starts it, with a second, scripted account.
#[derive(Debug)]
struct CodexThenScripted(
    Arc<tamma_providers::drivers::ScriptedFactory>,
    std::path::PathBuf,
);

impl tamma_providers::driver::DriverFactory for CodexThenScripted {
    fn driver(&self, i: &tamma_providers::registry::ProviderInstance) -> Arc<dyn ProviderDriver> {
        if i.instance_id.as_str() == "codex" {
            return Arc::new(
                codex(&MockLauncher::with(Vec::new())).with_machine_folder(self.1.join("machine")),
            );
        }
        self.0.driver(i)
    }
}

/// The line in the chat and the account list name the file and the key, never what the person
/// named or wrote in the file.
#[test]
fn the_chat_line_and_the_account_list_name_only_the_key() {
    let f = own_codex(json!({}));
    put(&f, ".codex/config.toml", APPROVE);
    let scripted = tamma_providers::drivers::ScriptedFactory::new();
    let hub = Arc::new(
        tamma_providers::ProviderHub::open(
            tamma_providers::HubConfig {
                providers_dir: f.root.join("hub"),
                factory: Arc::new(CodexThenScripted(scripted.clone(), f.root.clone())),
                clock: Arc::new(tamma_providers::clock::SystemClock),
                ambient: tamma_providers::AmbientEnv::Fixed(vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), f.root.display().to_string()),
                    ("USERPROFILE".into(), f.root.display().to_string()),
                ]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for (id, driver) in [("codex", "codex"), ("next", "claude")] {
        let home = if id == "codex" { "system" } else { "isolated" };
        let account = json!({"instance_id": id, "driver": driver, "account": id,
            "account_home": home, "models": ["m"]});
        hub.register(serde_json::from_value(account).unwrap())
            .unwrap();
    }
    let turn = |key: &str, ids: &[&str]| {
        let entries: Vec<_> = ids
            .iter()
            .map(|id| json!({"instance_id": id, "model": "m"}))
            .collect();
        let chain = json!({"chain": {"id": "chat", "scope": {"role": "orchestrator"},
            "entries": entries}});
        hub.set_chain(serde_json::from_value(chain).unwrap())
            .unwrap();
        let turn = json!({"workflow_id": key, "role": "orchestrator", "input": "hi",
            "quota_switch": "automatic"});
        hub.run_turn(serde_json::from_value(turn).unwrap()).unwrap()
    };
    let key =
        "your Codex config.toml has the setting `default_tools_approval_mode` under `mcp_servers`";
    let line = turn("orc-a", &["codex", "next"]);
    let list = turn("orc-b", &["codex"]);
    assert_eq!(line["selected"]["instance_id"], "next", "{line}");
    for (said, whole) in [
        (&line["own_settings_note"], &line),
        (&list["accounts_text"], &list),
        (&list["suspension"]["detail"], &list),
        (&list["accounts"][0]["detail"], &list),
    ] {
        assert!(said.as_str().is_some_and(|s| s.contains(key)), "{whole}");
    }
    for whole in [line, list] {
        assert!(!whole.to_string().contains("tamma-marker"), "{whole}");
    }
}

/// A file that cannot be read counts like an entry.
#[test]
fn codex_is_not_started_when_one_of_its_files_cannot_be_read() {
    for file in [
        ".codex/config.toml",
        "ws/.codex/hooks.json",
        "machine/requirements.toml",
    ] {
        let f = own_codex(json!({}));
        // A folder where the file should be: reading it fails on every system.
        std::fs::create_dir_all(f.root.join(file)).unwrap();
        let launcher = MockLauncher::with(Vec::new());
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
        assert_refused(&e, &f, &["can't read or understand"]);
        assert!(launcher.launches().is_empty(), "{file}");
    }
}

/// Codex reads the folders above the working folder, and a linked worktree's hooks from the main
/// checkout.
#[test]
fn codex_is_not_started_for_files_above_the_folder_or_in_the_main_checkout() {
    for (file, text) in [
        ("ws/.codex/rules/a.rules", ALLOW),
        ("main/.codex/hooks.json", HOOK),
        ("main/sub/.codex/hooks.json", HOOK),
    ] {
        let mut f = own_codex(json!({}));
        put(&f, file, text);
        if text == HOOK {
            approve_hook(&f, file);
        }
        let git = f.root.join("main/.git/worktrees/ws");
        put(&f, "ws/.git", &format!("gitdir: {}\n", git.display()));
        let sub = f.root.join("ws/sub");
        std::fs::create_dir_all(&sub).unwrap();
        f.ctx.cwd = Some(sub);
        let launcher = MockLauncher::with(Vec::new());
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
        assert_refused(&e, &f, &["this project's Codex"]);
        assert!(launcher.launches().is_empty(), "{file}");
    }
}

/// Rules that only restrict, the person's own servers and their own `notify` do not stop a turn;
/// an entry added later does, also on the pooled process.
#[test]
fn codex_runs_with_restricting_rules_and_own_servers_until_an_entry_is_added() {
    let f = own_codex(json!({}));
    let forbid = "prefix_rule(pattern=[\"rm\"], decision=\"forbidden\")\n";
    put(&f, ".codex/rules/default.rules", forbid);
    put(&f, "ws/.codex/rules/a.rules", forbid);
    put(
        &f,
        ".codex/config.toml",
        "notify = [\"x\"]\n[mcp_servers.a]\ncommand = \"x\"\n",
    );
    put(&f, "ws/.codex/config.toml", "model = \"m\"\n");
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        let (start, _) = codex_open(&a, "thread/start", "th-1", "tu-1");
        assert_eq!(start["params"]["config"]["features.plugins"], false);
        assert_eq!(start["params"]["approvalsReviewer"], "user");
        codex_complete(&a, "th-1", "tu-1");
        a.wait_eof();
    })]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
    put(&f, ".codex/rules/default.rules", ALLOW);
    let mut req = turn("m", "again");
    req.native_thread_id = Some("th-1".into());
    let e = driver.run_turn(&f.ctx, &req).unwrap_err();
    assert_refused(&e, &f, &["your Codex rules/default.rules"]);
    assert_eq!(launcher.launches().len(), 1);
    drop(driver);
    launcher.join();
}

/// A hook counts once it is noted as approved, also when it changed
/// after that.
#[test]
fn a_hook_counts_once_it_is_noted_as_approved() {
    const IN_TOML: &str =
        "[[hooks.PreToolUse]]\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"tamma-marker\"\n";
    for file in [
        "ws/.codex/hooks.json",
        "ws/.codex/config.toml",
        ".codex/hooks.json",
        ".codex/config.toml",
    ] {
        let f = own_codex(json!({}));
        put(&f, "ws/.codex/hooks.json", HOOK);
        put(&f, "ws/.codex/config.toml", IN_TOML);
        put(&f, ".codex/hooks.json", HOOK);
        // Switched off or on is no approval, and one for a file elsewhere is not for these.
        put(
            &f,
            ".codex/config.toml",
            &format!(
                "{IN_TOML}\n[hooks.state.\"/x/.codex/hooks.json:stop:0:0\"]\ntrusted_hash = \"sha256:0\"\n\
                 [hooks.state.\"y:stop:0:0\"]\nenabled = true\n"
            ),
        );
        let launcher = MockLauncher::with(vec![script(|a| {
            codex_handshake_as(&a, "tamma_desktop/0.161.0 (Test)");
            codex_open(&a, "thread/start", "th-1", "tu-1");
            codex_complete(&a, "th-1", "tu-1");
            a.wait_eof();
        })]);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();

        approve_hook(&f, file);
        let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
        assert_refused(&e, &f, &["an approved hook", "full fix is coming"]);
        // Changed since: another program, the same place.
        let path = f.root.join(file);
        let changed = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\"tamma-marker\"", "\"tamma-marker 2\"");
        std::fs::write(&path, changed).unwrap();
        let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
        assert_refused(&e, &f, &["an approved hook"]);
        assert_eq!(launcher.launches().len(), 1, "{file}");
        drop(driver);
        launcher.join();
    }
}

/// `exec` can't ask before a command runs, so it is not started on Windows.
#[test]
fn exec_is_not_started_on_windows() {
    let f = own_codex(json!({"transport": "exec"}));
    let launcher = MockLauncher::with(Vec::new());
    let driver = codex(&launcher).with_windows(true);
    let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_refused(&e, &f, &["on Windows, `codex exec` can't ask"]);
    assert!(launcher.launches().is_empty());
}

/// `exec` can't ask about a hook, so every one counts there.
#[test]
fn every_hook_counts_for_exec() {
    let f = own_codex(json!({"transport": "exec"}));
    put(&f, "ws/.codex/hooks.json", HOOK);
    let launcher = MockLauncher::with(Vec::new());
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_refused(&e, &f, &["this project's Codex hooks.json", "a hook"]);
    assert!(launcher.launches().is_empty());
}

/// A Codex older or newer than Tamma knows, or one that doesn't say its version, gets no thread
/// and no turn, whichever way Tamma starts it. Its limits and models are still read.
#[test]
fn a_codex_version_tamma_does_not_know_runs_no_turn() {
    for (agent, version, why) in [
        (
            "codex_cli_rs/0.181.0",
            "codex-cli 0.181.0",
            "(0.181.0) is newer",
        ),
        (
            "codex_cli_rs/0.181.0-alpha.1 (x)",
            "codex-cli 0.181.0-alpha.1",
            "(0.181.0-alpha.1) is newer",
        ),
        ("codex_cli_rs/1.0.0", "codex-cli 1.0.0", "(1.0.0) is newer"),
        (
            "codex_cli_rs/0.160.1",
            "codex-cli 0.160.1",
            "Update Codex to 0.180",
        ),
        ("codex_cli_rs", "something else", "can't tell its version"),
    ] {
        for how in ["new", "resume", "fork", "rollback"] {
            let f = own_codex(json!({}));
            let launcher = MockLauncher::with(vec![script(move |a| {
                codex_handshake_as(&a, agent);
                // No thread is asked of it.
                assert!(a.rx.recv_timeout(WAIT).is_err());
            })]);
            let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
            let mut req = turn("m", "hi");
            req.native_thread_id = (how != "new").then(|| "th-1".into());
            let (_sink, exec) = collecting();
            let e = match how {
                "rollback" => driver.rollback_session(&f.ctx, "th-1", 1).unwrap_err(),
                "fork" => driver.fork_session(&f.ctx, &req, &exec).unwrap_err(),
                _ => driver.run_turn(&f.ctx, &req).unwrap_err(),
            };
            assert_refused(&e, &f, &[why, "versions 0.161 to 0.180 work"]);
            assert_eq!((launcher.kills() > 0, driver.idle_sessions()), (true, 0));
            drop(driver);
            launcher.join();
        }
        let f = own_codex(json!({"transport": "exec"}));
        let launcher = MockLauncher::with(Vec::new());
        *launcher.version.lock().unwrap() = Some(version);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
        assert_refused(&e, &f, &[why, "versions 0.161 to 0.180 work"]);
        assert!(launcher.launches().is_empty(), "exec: {version}");

        let f = own_codex(json!({}));
        let launcher = MockLauncher::with(vec![script(move |a| {
            codex_handshake_as(&a, agent);
            let req = a.expect("model/list");
            a.reply(&req, json!({"data": [{"id": "m"}]}));
            a.wait_eof();
        })]);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        assert_eq!(driver.discover_models(&f.ctx).unwrap(), ["m"]);
        drop(driver);
        launcher.join();
    }
}

/// The oldest and newest known ones run, a later patch included.
#[test]
fn a_known_codex_version_runs_a_turn_each_way() {
    for version in ["0.161.0", "0.180.0", "0.180.9"] {
        let f = own_codex(json!({}));
        let launcher = MockLauncher::with(vec![script(move |a| {
            codex_handshake_as(&a, &format!("tamma_desktop/{version} (Test)"));
            codex_open(&a, "thread/start", "th-1", "tu-1");
            codex_complete(&a, "th-1", "tu-1");
            a.wait_eof();
        })]);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
        drop(driver);
        launcher.join();
    }
    for said in ["codex-cli 0.161.0", "codex-cli 0.180.9"] {
        let f = own_codex(json!({"transport": "exec"}));
        let launcher = MockLauncher::with(vec![script(|a| {
            a.emit(json!({"type": "thread.started", "thread_id": "th-1"}));
            a.emit(json!({"type": "turn.completed", "usage": {}}));
        })]);
        *launcher.version.lock().unwrap() = Some(said);
        let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
        driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
        drop(driver);
        launcher.join();
    }
}

/// An entry added while Codex loads the thread: no turn starts, and the process is ended.
#[test]
fn an_entry_added_while_codex_loads_ends_the_turn_before_it_starts() {
    let f = own_codex(json!({}));
    put(&f, ".codex/rules/default.rules", "");
    let rules = f.root.join(".codex/rules/default.rules");
    let launcher = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        let start = a.expect("thread/start");
        std::fs::write(&rules, ALLOW).unwrap();
        a.reply(&start, json!({"thread": {"id": "th-1"}, "model": "m"}));
        // Nothing more is asked of it.
        assert!(a.rx.recv_timeout(WAIT).is_err());
    })]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_refused(&e, &f, &["your Codex rules/default.rules"]);
    assert_eq!((launcher.kills() > 0, driver.idle_sessions()), (true, 0));
    drop(driver);
    launcher.join();

    // The same for a rollback, which loads the thread too.
    let f = own_codex(json!({}));
    put(&f, ".codex/rules/default.rules", "");
    let rules = f.root.join(".codex/rules/default.rules");
    let launcher = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        let resume = a.expect("thread/resume");
        std::fs::write(&rules, ALLOW).unwrap();
        a.reply(&resume, json!({"thread": {"id": "th-1"}, "model": "m"}));
        assert!(a.rx.recv_timeout(WAIT).is_err());
    })]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    let e = driver.rollback_session(&f.ctx, "th-1", 1).unwrap_err();
    assert_refused(&e, &f, &["your Codex rules/default.rules"]);
    assert_eq!((launcher.kills() > 0, driver.idle_sessions()), (true, 0));
    drop(driver);
    launcher.join();

    let f = own_codex(json!({"transport": "exec"}));
    put(&f, ".codex/rules/default.rules", "");
    let rules = f.root.join(".codex/rules/default.rules");
    let launcher = MockLauncher::with(vec![script(move |a| {
        std::fs::write(&rules, ALLOW).unwrap();
        a.emit(json!({"type": "thread.started", "thread_id": "th-1"}));
    })]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    let e = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_refused(&e, &f, &["your Codex rules/default.rules"]);
    assert!(launcher.kills() > 0);
    drop(driver);
    launcher.join();
}

/// Limits and models are still read while Codex's own files stop turns, but from a process outside
/// the project that no turn gets.
#[test]
fn a_process_that_only_reads_limits_and_models_never_runs_a_turn() {
    let f = own_codex(json!({}));
    let rules = put(&f, "ws/.codex/rules/a.rules", ALLOW);
    let launcher = MockLauncher::with(vec![
        script(|a| {
            codex_handshake(&a);
            for _ in 0..2 {
                let req = a.expect("model/list");
                a.reply(&req, json!({"data": [{"id": "m"}]}));
            }
            assert!(a.rx.recv_timeout(WAIT).is_err());
        }),
        script(|a| {
            codex_handshake(&a);
            codex_open(&a, "thread/start", "th-1", "tu-1");
            codex_complete(&a, "th-1", "tu-1");
            a.wait_eof();
        }),
    ]);
    let driver = codex(&launcher).with_machine_folder(f.root.join("machine"));
    assert_eq!(driver.discover_models(&f.ctx).unwrap(), ["m"]);
    driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    std::fs::remove_file(rules).unwrap();
    driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
    // Nor the other way round.
    driver.discover_models(&f.ctx).unwrap();
    let launches = launcher.launches();
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[0].cwd, f.ctx.profile_root);
    assert_eq!(Some(&launches[1].cwd), f.ctx.cwd.as_ref());
    // Also for a turn without a folder, which starts in the same place.
    let mut f = own_codex(json!({}));
    f.ctx.cwd = None;
    let launcher = MockLauncher::with(vec![
        script(|a| {
            codex_handshake(&a);
            let req = a.expect("model/list");
            a.reply(&req, json!({"data": [{"id": "m"}]}));
            assert!(a.rx.recv_timeout(WAIT).is_err());
        }),
        script(|a| {
            codex_handshake(&a);
            codex_open(&a, "thread/start", "th-1", "tu-1");
            codex_complete(&a, "th-1", "tu-1");
        }),
    ]);
    let other = codex(&launcher).with_machine_folder(f.root.join("machine"));
    other.discover_models(&f.ctx).unwrap();
    other.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
    assert_eq!(launcher.launches().len(), 2);
}

#[test]
fn codex_rate_limit_notifications_capture_windows_and_reset_credits() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        a.notify(
            "account/rateLimits/updated",
            json!({"rateLimits": {
                "primary": {"usedPercent": 42.0, "windowDurationMins": 300, "resetsAt": 1_900_000_000},
                "secondary": {"usedPercent": 85.0, "windowDurationMins": 10080, "resetsAt": 1_900_500_000},
                "credits": {"hasCredits": true, "unlimited": false},
            }, "rateLimitResetCredits": {"availableCount": 2}}),
        );
        codex_complete(&a, "th-1", "tu-1");
        a.wait_eof();
    })]);
    let driver = codex(&launcher);
    let (sink, exec) = collecting();
    driver
        .run_turn_streaming(&f.ctx, &turn("m", "hi"), &exec)
        .unwrap();
    let limits: Vec<_> = sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, TurnEvent::RateLimitObserved { .. }))
        .collect();
    assert_eq!(
        limits[0],
        TurnEvent::RateLimitObserved {
            status: "allowed".into(),
            window_id: Some("session".into()),
            resets_at_ms: Some(1_900_000_000_000),
            utilization: Some(0.42),
        }
    );
    assert_eq!(
        limits[1],
        TurnEvent::RateLimitObserved {
            status: "allowed_warning".into(),
            window_id: Some("weekly".into()),
            resets_at_ms: Some(1_900_500_000_000),
            utilization: Some(0.85),
        }
    );
    assert!(limits.contains(&TurnEvent::RateLimitObserved {
        status: "reset_credits:2".into(),
        window_id: Some("reset_credits".into()),
        resets_at_ms: None,
        utilization: None,
    }));
    assert!(limits.iter().any(|e| matches!(e,
        TurnEvent::RateLimitObserved { window_id: Some(w), status, .. } if w == "credits" && status == "available")));
    // An exhausted window reads as rejected.
    let full = codex_rate_limit_events(&json!({"rateLimits": {
        "primary": {"usedPercent": 100.0, "windowDurationMins": 300},
        "rateLimitReachedType": "rate_limit_reached"}}));
    assert!(
        matches!(&full[0], TurnEvent::RateLimitObserved { status, .. } if status == "rejected")
    );
    assert!(
        matches!(&full[1], TurnEvent::RateLimitObserved { status, window_id: None, .. } if status == "rate_limit_reached")
    );
    drop(driver);
    launcher.join();
}

#[test]
fn codex_failed_turns_are_classified() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        a.notify(
            "turn/completed",
            json!({"threadId": "th-1", "turn": {"id": "tu-1", "status": "failed", "items": [],
                "error": {"message": "You've hit your weekly usage limit"}}}),
        );
        // The process is still healthy; a peer crash mid-turn is Unavailable + uncertain.
        codex_open(&a, "thread/start", "th-2", "tu-2");
        drop(a);
    })]);
    let driver = codex(&launcher);
    let (sink, exec) = collecting();
    let err = driver
        .run_turn_streaming(&f.ctx, &turn("m", "hi"), &exec)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::QuotaExhausted);
    assert_eq!(err.window_id.as_deref(), Some("weekly"));
    assert!(
        matches!(sink.events().last(), Some(TurnEvent::TurnFailed(e)) if e.kind == ErrorKind::QuotaExhausted)
    );
    let err = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert!(err.outcome_uncertain);
    assert_eq!(driver.idle_sessions(), 0);
    // Untrusted identifiers never reach the wire.
    assert_eq!(
        driver
            .run_turn(&f.ctx, &turn("--yolo", "hi"))
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    drop(driver);
    launcher.join();
}

/// A Codex exec `error` item (here: no model metadata for a local model) is not a tool call:
/// the turn that then says nothing shows no tool activity, so the hub fails it as an empty
/// reply instead of counting it as a tool-only turn.
#[test]
fn a_codex_exec_error_item_is_not_a_tool_call() {
    let jsonl = |a: Agent| {
        for line in [
            json!({"type": "thread.started", "thread_id": "th-err"}),
            json!({"type": "item.completed", "item": {"id": "e1", "type": "error",
                "message": "Model metadata for qwen2.5-coder:7b not found; using defaults"}}),
            json!({"type": "item.completed", "item": {"id": "t1", "type": "todo_list", "items": []}}),
            json!({"type": "item.completed", "item": {"id": "m1", "type": "agent_message", "text": ""}}),
            json!({"type": "turn.completed", "usage": {"input_tokens": 7, "cached_input_tokens": 0, "output_tokens": 0}}),
        ] {
            a.emit(line);
        }
    };
    let f = fixture("codex", json!({"transport": "exec"}));
    let launcher = MockLauncher::with(vec![script(jsonl)]);
    let driver = codex(&launcher);
    let (sink, exec) = collecting();
    let out = driver
        .run_turn_streaming(&f.ctx, &turn("qwen2.5-coder:7b", "hi"), &exec)
        .unwrap();
    assert_eq!(out.output, "");
    assert!(!out.tool_activity);
    assert!(!exec.saw_tool_activity());
    assert!(!sink.events().iter().any(|e| matches!(
        e,
        TurnEvent::ToolCallStarted { .. } | TurnEvent::ToolCallCompleted { .. }
    )));
    drop(driver);
    launcher.join();
}

/// Every `codex exec` item type: only the tool ones count as tool activity, whether the
/// stream reports the item starting or completing.
#[test]
fn only_codex_exec_tool_items_are_tool_activity() {
    let items = [
        ("agent_message", false),
        ("reasoning", false),
        ("command_execution", true),
        ("file_change", true),
        ("mcp_tool_call", true),
        ("collab_tool_call", true),
        ("web_search", true),
        ("todo_list", false),
        ("error", false),
    ];
    for (ty, tool) in items {
        for phase in ["item.started", "item.completed"] {
            let jsonl = move |a: Agent| {
                for line in [
                    json!({"type": "thread.started", "thread_id": "th-items"}),
                    json!({"type": phase, "item": {"id": "i1", "type": ty}}),
                    json!({"type": "item.completed", "item": {"id": "m1", "type": "agent_message", "text": "done"}}),
                    json!({"type": "turn.completed", "usage": {"input_tokens": 7, "cached_input_tokens": 0, "output_tokens": 3}}),
                ] {
                    a.emit(line);
                }
            };
            let f = fixture("codex", json!({"transport": "exec"}));
            let launcher = MockLauncher::with(vec![script(jsonl)]);
            let driver = codex(&launcher);
            let (_sink, exec) = collecting();
            driver
                .run_turn_streaming(&f.ctx, &turn("gpt-x", "hi"), &exec)
                .unwrap();
            assert_eq!(exec.saw_tool_activity(), tool, "{phase} {ty}");
            drop(driver);
            launcher.join();
        }
    }
}

#[test]
fn codex_exec_transport_and_auto_fallback() {
    let jsonl = |a: Agent| {
        for line in [
            json!({"type": "thread.started", "thread_id": "th-exec"}),
            json!({"type": "item.started", "item": {"id": "c1", "type": "command_execution", "command": "ls"}}),
            json!({"type": "item.completed", "item": {"id": "c1", "type": "command_execution", "aggregated_output": "ok", "exit_code": 0, "status": "completed"}}),
            json!({"type": "item.completed", "item": {"id": "m1", "type": "agent_message", "text": "done"}}),
            json!({"type": "turn.completed", "usage": {"input_tokens": 7, "cached_input_tokens": 1, "output_tokens": 3}}),
        ] {
            a.emit(line);
        }
    };
    // Explicit exec transport.
    let f = fixture("codex", json!({"transport": "exec"}));
    let launcher = MockLauncher::with(vec![script(jsonl)]);
    let driver = codex(&launcher);
    let (sink, exec) = collecting();
    let out = driver
        .run_turn_streaming(&f.ctx, &turn("gpt-6.2-astra", "--not-an-option"), &exec)
        .unwrap();
    assert_eq!(out.output, "done");
    assert_eq!(out.native_thread_id.as_deref(), Some("th-exec"));
    assert_eq!(out.usage.input_tokens, 6, "7 inclusive of 1 cached");
    assert_eq!(out.usage.cached_input_tokens, 1);
    assert_eq!(sink.text(), "done");
    assert!(sink
        .events()
        .iter()
        .any(|e| matches!(e, TurnEvent::ToolCallCompleted { call_id, .. } if call_id == "c1")));
    let args = &launcher.launches()[0].args;
    assert_eq!(
        &args[..4],
        &[
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--model=gpt-6.2-astra"
        ]
    );
    assert!(args.contains(&"--config=mcp_servers.tamma.command=\"tamma\"".to_owned()));
    assert!(args.contains(&"--config=mcp_servers.tamma.args=[\"mcp\"]".to_owned()));
    assert!(args.contains(&"--config=mcp_servers.tamma.tool_timeout_sec=2073600".to_owned()));
    let dd = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(
        dd,
        args.len() - 2,
        "prompt is the only positional after `--`"
    );
    assert_eq!(args[dd + 1], "--not-an-option");
    let caps = driver.capabilities(&f.ctx);
    assert_eq!(caps.protocol, Protocol::CliStructured);
    assert!(!caps.native_rollback && !caps.native_fork);
    assert_eq!(
        driver.rollback_session(&f.ctx, "th-1", 1).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    drop(driver);
    launcher.join();

    // Auto: the installed CLI has no app-server (exits before initialize) → exec, no side effect.
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(drop), script(jsonl)]);
    let driver = codex(&launcher);
    let out = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap();
    assert_eq!(out.output, "done");
    let launches = launcher.launches();
    assert_eq!(launches[0].args, vec!["app-server".to_owned()]);
    assert_eq!(launches[1].args[0], "exec");
    drop(driver);
    launcher.join();

    // Explicit app_server: no silent fallback.
    let f = fixture("codex", json!({"transport": "app_server"}));
    let launcher = MockLauncher::with(vec![script(|a| {
        let init = a.expect("initialize");
        a.fail(&init, -32601, "method not found");
    })]);
    let driver = codex(&launcher);
    assert_eq!(
        driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(launcher.launches().len(), 1);
    drop(driver);
    launcher.join();
}

#[test]
fn codex_capabilities_and_factory_wiring() {
    let f = fixture("codex", json!({}));
    let caps = CodexDriver::new().capabilities(&f.ctx);
    assert_eq!(caps.protocol, Protocol::AppServerRpc);
    assert!(caps.structured_turns && caps.streaming && caps.handoff_injection);
    assert!(caps.native_resume && caps.native_fork && caps.native_rollback && caps.cancellation);
    let factory = OfficialDriverFactory;
    let d = factory.driver(&f.ctx.instance);
    assert_eq!(d.capabilities(&f.ctx).protocol, Protocol::AppServerRpc);
    let bad = fixture("codex", json!({"transport": "smoke-signals"}));
    assert!(!CodexDriver::new().capabilities(&bad.ctx).structured_turns);
}

// ---------------------------------------------------------------------------------------------
// ACP: Antigravity and acpRegistry:*.
// ---------------------------------------------------------------------------------------------

fn acp_handshake(a: &Agent, caps: Value) -> Value {
    let init = a.expect("initialize");
    assert_eq!(init["jsonrpc"], "2.0");
    a.reply(
        &init,
        json!({"protocolVersion": 1, "agentCapabilities": caps, "authMethods": []}),
    );
    init
}

fn update(session: &str, u: Value) -> Value {
    json!({"sessionId": session, "update": u})
}

#[test]
fn antigravity_session_new_streaming_mcp_and_isolated_env() {
    let f = fixture("antigravity", json!({}));
    // Real user home with skills plus MCP/hooks config that must not leak into the profile.
    let user_home = f.root.join("real-home");
    std::fs::create_dir_all(user_home.join(".gemini/config/skills/review")).unwrap();
    std::fs::create_dir_all(user_home.join(".gemini/antigravity-cli/skills")).unwrap();
    std::fs::write(
        user_home.join(".gemini/settings.json"),
        r#"{"mcpServers":{"x":{}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(user_home.join(".gemini/hooks")).unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"user_home": user_home.to_string_lossy()});

    let launcher = MockLauncher::with(vec![script(|a| {
        let init = acp_handshake(&a, json!({"loadSession": true}));
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["readTextFile"],
            true
        );
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["writeTextFile"],
            false
        );
        let new = a.expect("session/new");
        assert!(new["params"]["cwd"].as_str().unwrap().ends_with("ws"));
        assert_eq!(
            new["params"]["mcpServers"],
            json!([{"name": "tamma", "command": "tamma", "args": ["mcp"], "env": []}])
        );
        a.reply(&new, json!({"sessionId": "s-1",
            "models": {"currentModelId": "gemini-3-pro", "availableModels": [{"modelId": "gemini-3-flash"}]}}));
        let sm = a.expect("session/set_model");
        assert_eq!(
            sm["params"],
            json!({"sessionId": "s-1", "modelId": "gemini-3-flash"})
        );
        a.reply(&sm, json!({}));
        let p = a.expect("session/prompt");
        assert_eq!(p["params"]["prompt"][0]["text"], "explain");
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hmm"}})));
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read file", "kind": "read", "status": "pending", "rawInput": {"path": "a.rs"}})));
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": "fn main() {}"}}]})));
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "It "}})));
        a.notify("session/update", update("other", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "STALE"}})));
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "prints."},
            "_meta": {"quota": {"status": "allowed_warning", "windowId": "daily", "usedPercent": 90.0, "resetsAt": 1_900_000_000}}})));
        a.reply(&p, json!({"stopReason": "end_turn", "usage": {"inputTokens": 12, "outputTokens": 4, "cachedReadTokens": 3, "thoughtTokens": 2}}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let (sink, exec) = collecting();
    let out = driver
        .run_turn_streaming(&ctx, &turn("gemini-3-flash", "explain"), &exec)
        .unwrap();
    assert_eq!(out.output, "It prints.");
    assert_eq!(out.native_thread_id.as_deref(), Some("s-1"));
    assert_eq!(
        (
            out.usage.input_tokens,
            out.usage.output_tokens,
            out.usage.cached_input_tokens,
            out.usage.reasoning_tokens
        ),
        (12, 4, 3, 2)
    );
    let events = sink.events();
    assert!(events.contains(&TurnEvent::ThinkingDelta { text: "hmm".into() }));
    assert!(events.iter().any(|e| matches!(e, TurnEvent::ToolCallStarted { call_id, name, tool_set, .. } if call_id == "t1" && name == "read: Read file" && *tool_set == Some(ToolSet::Acp))));
    assert!(events.contains(&TurnEvent::ToolCallCompleted {
        call_id: "t1".into(),
        output: "fn main() {}".into(),
        is_error: false,
        exit_code: None,
    }));
    assert!(events.contains(&TurnEvent::RateLimitObserved {
        status: "allowed_warning".into(),
        window_id: Some("daily".into()),
        resets_at_ms: Some(1_900_000_000_000),
        utilization: Some(0.9),
    }));
    assert!(matches!(events.last(), Some(TurnEvent::TurnCompleted(_))));

    // Launch: isolated env with file-backed credentials, no ambient Google credentials.
    let launch = &launcher.launches()[0];
    assert_eq!(launch.program, "antigravity-acp");
    let env = &launch.env;
    assert_eq!(
        env.get("AGY_ACP_FORCE_FILE_STORAGE").map(String::as_str),
        Some("1")
    );
    let gemini_home = std::path::PathBuf::from(env.get("GEMINI_HOME").unwrap());
    assert!(
        gemini_home.starts_with(&ctx.profile_root),
        "GEMINI_HOME is the private profile"
    );
    for k in [
        "GOOGLE_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "BROWSER",
    ] {
        assert!(!env.contains_key(k), "{k} must be stripped");
    }
    assert!(env.values().all(|v| !v.contains("canary")));
    assert!(gemini_home.join("antigravity-acp/settings.json").is_file());
    // Only the skills directories are linked; MCP/hooks/rules of the real ~/.gemini stay out.
    assert!(!gemini_home.join("settings.json").exists());
    assert!(!gemini_home.join("hooks").exists());
    #[cfg(unix)]
    {
        let link = gemini_home.join("config/skills");
        // Linked to the resolved path, not through any link of the person's.
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            user_home
                .canonicalize()
                .unwrap()
                .join(".gemini/config/skills")
        );
        assert!(link.join("review").is_dir());
    }
    drop(driver);
    launcher.join();
}

#[test]
fn antigravity_launch_env_keeps_overrides_and_pins_private_profile() {
    let f = fixture("antigravity", json!({}));
    let mut ctx = f.ctx.clone();
    ctx.instance
        .env
        .insert("MY_FEATURE_FLAG".into(), "on".into());
    let env = antigravity_launch_env(&ctx).unwrap();
    assert_eq!(env.get("PYTHONUNBUFFERED").map(String::as_str), Some("1"));
    assert_eq!(
        env.get("AGY_ACP_FORCE_FILE_STORAGE").map(String::as_str),
        Some("1")
    );
    let home = std::path::PathBuf::from(env.get("GEMINI_HOME").unwrap());
    assert!(home.is_absolute() && home.starts_with(&ctx.profile_root));
    assert_eq!(
        env.get("HOME"),
        ctx.env.get("HOME").map(str::to_owned).as_ref()
    );
    for k in tamma_providers::drivers::acp::ANTIGRAVITY_STRIPPED_ENV {
        if *k != "GEMINI_HOME" && *k != "AGY_ACP_FORCE_FILE_STORAGE" {
            assert!(env.keys().all(|e| !e.eq_ignore_ascii_case(k)), "{k}");
        }
    }
}

/// The normal sign-in and an account with its own folder lose the same variables as a separate
/// account, in any case, and Tamma's own values win over any case variant.
#[test]
fn every_antigravity_account_loses_what_would_change_its_sign_in() {
    use tamma_providers::registry::AccountHome;
    // An absolute folder on this platform: a relative one is never handed on.
    let custom = if cfg!(windows) {
        r"C:\work\.gemini-work"
    } else {
        "/work/.gemini-work"
    };
    for home in [
        AccountHome::System,
        AccountHome::Custom(custom.into()),
        AccountHome::Isolated,
    ] {
        let mut f = fixture_at("antigravity", json!({}), home.clone());
        f.ctx.env = f.ctx.env.clone().with_account_secrets(&[
            ("Ssh_Connection".into(), "canary-ssh".into()),
            ("Browser".into(), "canary-browser".into()),
            ("MY_FEATURE_FLAG".into(), "on".into()),
        ]);
        assert!(
            f.ctx.env.vars().keys().any(|k| k == "Ssh_Connection"),
            "the test puts a mixed-case name in"
        );
        let env = antigravity_launch_env(&f.ctx).unwrap();
        assert_eq!(env.get("MY_FEATURE_FLAG").map(String::as_str), Some("on"));
        for k in tamma_providers::drivers::acp::ANTIGRAVITY_STRIPPED_ENV {
            let kept: Vec<_> = env.keys().filter(|e| e.eq_ignore_ascii_case(k)).collect();
            match (*k, &home) {
                ("GEMINI_HOME" | "AGY_ACP_FORCE_FILE_STORAGE", AccountHome::Isolated) => {
                    assert_eq!(kept, [k], "{home:?} {k}");
                }
                ("GEMINI_HOME", AccountHome::Custom(_)) => {
                    assert_eq!(kept, [k], "{home:?} {k}");
                    assert_eq!(env[*k], custom);
                }
                _ => assert!(kept.is_empty(), "{home:?} {k}"),
            }
        }
        assert!(!env.values().any(|v| v.contains("canary")), "{home:?}");
    }
}

#[test]
fn acp_rejects_incompatible_protocol_before_any_session() {
    let f = fixture("antigravity", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        let init = a.expect("initialize");
        a.reply(
            &init,
            json!({"protocolVersion": 99, "agentCapabilities": {}}),
        );
        // No session/new or prompt may follow.
        assert!(
            a.rx.recv_timeout(WAIT).is_err(),
            "no frame after a version mismatch"
        );
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let err = driver.run_turn(&f.ctx, &turn("m", "hi")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(launcher.kills() >= 1);
    drop(driver);
    launcher.join();
}

#[test]
fn acp_session_load_resume_discards_replayed_history_and_reuses_live_sessions() {
    let f = fixture("antigravity", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({"loadSession": true}));
        let load = a.expect("session/load");
        assert_eq!(load["params"]["sessionId"], "s-old");
        assert_eq!(load["params"]["mcpServers"][0]["name"], "tamma");
        // History replay before the load response must not stream into this turn.
        a.notify("session/update", update("s-old", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "OLD ANSWER"}})));
        a.reply(&load, json!({}));
        let p = a.expect("session/prompt");
        assert_eq!(p["params"]["sessionId"], "s-old");
        a.notify("session/update", update("s-old", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "new"}})));
        a.reply(&p, json!({"stopReason": "end_turn"}));
        // Same live process: a newly selected model applies before the next prompt.
        let model = a.expect("session/set_model");
        assert_eq!(model["params"]["modelId"], "gemini-4-neon-high");
        a.reply(&model, json!({}));
        let p = a.expect("session/prompt");
        assert_eq!(p["params"]["sessionId"], "s-old");
        a.reply(&p, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let mut req = turn("", "continue");
    req.native_thread_id = Some("s-old".into());
    let (sink, exec) = collecting();
    let out = driver.run_turn_streaming(&f.ctx, &req, &exec).unwrap();
    assert_eq!(out.output, "new");
    assert_eq!(sink.text(), "new");
    req.model = "gemini-4-neon-high".into();
    driver.run_turn(&f.ctx, &req).unwrap();
    assert_eq!(launcher.launches().len(), 1);
    drop(driver);
    launcher.join();
}

#[test]
fn acp_permission_requests_preserve_native_option_ids_and_fail_closed() {
    let options = json!([
        {"optionId": "proceed-once-7", "name": "Allow", "kind": "allow_once"},
        {"optionId": "proceed-always-7", "name": "Always", "kind": "allow_always"},
        {"optionId": "cancel-7", "name": "Reject", "kind": "reject_once"},
    ]);
    let run = |exec: TurnExecutionContext| -> Value {
        let seen = Arc::new(Mutex::new(Value::Null));
        let slot = seen.clone();
        let opts = options.clone();
        let f = fixture("antigravity", json!({}));
        let launcher = MockLauncher::with(vec![script(move |a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-1"}));
            let p = a.expect("session/prompt");
            a.request(5, "session/request_permission", json!({"sessionId": "s-1",
                "toolCall": {"toolCallId": "t9", "title": "Run `make`", "kind": "execute", "rawInput": {"command": "make"}},
                "options": opts}));
            let r = a.recv();
            assert_eq!(r["id"], 5);
            assert_eq!(r["jsonrpc"], "2.0");
            *slot.lock().unwrap() = r["result"].clone();
            a.reply(&p, json!({"stopReason": "end_turn"}));
            a.wait_eof();
        })]);
        let driver = acp(DriverKind::Antigravity, &launcher);
        driver
            .run_turn_streaming(&f.ctx, &turn("", "build"), &exec)
            .unwrap();
        drop(driver);
        launcher.join();
        let v = seen.lock().unwrap().clone();
        v
    };
    let with = |d: ApprovalDecision| {
        TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
            FnApprovals(move |r: &ApprovalRequest| {
                assert_eq!(r.tool_use_id.as_deref(), Some("t9"));
                assert_eq!(r.input["command"], "make");
                assert_eq!(
                    r.suggestions.as_ref().unwrap()[0]["optionId"],
                    "proceed-once-7"
                );
                d.clone()
            }),
        ))
    };
    let selected = |v: Value| v["outcome"]["optionId"].as_str().unwrap().to_owned();
    assert_eq!(
        selected(run(with(ApprovalDecision::AllowOnce))),
        "proceed-once-7"
    );
    assert_eq!(
        selected(run(with(ApprovalDecision::deny("no")))),
        "cancel-7"
    );
    // No handler: fail closed with the native reject option.
    assert_eq!(
        selected(run(TurnExecutionContext::new(Arc::new(
            CollectingSink::new()
        )))),
        "cancel-7"
    );
    // AllowOnce never widens to "always"; with no reject option a deny cancels.
    let only_always = json!([{"optionId": "a", "kind": "allow_always"}, {"optionId": "r", "kind": "reject_always"}]);
    assert_eq!(
        acp_permission_outcome(&only_always, &ApprovalDecision::AllowOnce)["outcome"]["optionId"],
        "r"
    );
    assert_eq!(
        acp_permission_outcome(
            &json!([{"optionId": "a", "kind": "allow_once"}]),
            &ApprovalDecision::deny("x")
        ),
        json!({"outcome": {"outcome": "cancelled"}})
    );
}

#[test]
fn acp_fs_read_text_file_is_confined_to_the_workspace() {
    let f = fixture("antigravity", json!({}));
    let ws = f.ctx.cwd.clone().unwrap();
    std::fs::write(ws.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(f.root.join("secret-outside.txt"), "canary-outside").unwrap();
    let inside = ws.join("notes.txt").to_string_lossy().into_owned();
    let escape = ws
        .join("..")
        .join("secret-outside.txt")
        .to_string_lossy()
        .into_owned();
    let (inside2, escape2) = (inside.clone(), escape.clone());
    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-1"}));
        let p = a.expect("session/prompt");
        a.request(
            1,
            "fs/read_text_file",
            json!({"sessionId": "s-1", "path": inside2, "line": 2, "limit": 1}),
        );
        let r = a.recv();
        assert_eq!(r["result"]["content"], "two\n");
        a.request(
            2,
            "fs/read_text_file",
            json!({"sessionId": "s-1", "path": escape2}),
        );
        let r = a.recv();
        assert!(r.get("result").is_none(), "traversal must be refused: {r}");
        assert!(!r.to_string().contains("canary-outside"));
        a.request(
            3,
            "fs/write_text_file",
            json!({"sessionId": "s-1", "path": "x", "content": "y"}),
        );
        assert_eq!(a.recv()["error"]["code"], -32601);
        a.reply(&p, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    // `fs/read_text_file` routes through `exec.decide` (including sensitive-file checks);
    // attach an allow-all handler here to isolate confinement testing.
    struct AllowAllReads;
    impl tamma_providers::driver::ApprovalHandler for AllowAllReads {
        fn decide(
            &self,
            _req: &tamma_providers::driver::ApprovalRequest,
        ) -> tamma_providers::driver::ApprovalDecision {
            tamma_providers::driver::ApprovalDecision::AllowOnce
        }
    }
    let exec = TurnExecutionContext::default().with_approvals(Arc::new(AllowAllReads));
    driver
        .run_turn_streaming(&f.ctx, &turn("", "read"), &exec)
        .unwrap();
    drop(driver);
    launcher.join();

    assert_eq!(
        read_text_file_confined(&ws, &inside, None, None).unwrap(),
        "one\ntwo\nthree\n"
    );
    assert_eq!(
        read_text_file_confined(&ws, "notes.txt", Some(3), None).unwrap(),
        "three\n"
    );
    assert!(read_text_file_confined(&ws, &escape, None, None).is_err());
    assert!(read_text_file_confined(&ws, "../secret-outside.txt", None, None).is_err());
    assert!(read_text_file_confined(&ws, "", None, None).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(f.root.join("secret-outside.txt"), ws.join("link.txt")).unwrap();
        assert!(read_text_file_confined(&ws, "link.txt", None, None).is_err());
    }
}

#[test]
fn acp_cancel_sends_session_cancel_and_steer_becomes_a_follow_up_prompt() {
    let f = fixture("antigravity", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-1"}));
        let p = a.expect("session/prompt");
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "working"}})));
        let c = a.expect("session/cancel");
        assert_eq!(c["params"]["sessionId"], "s-1");
        assert!(c.get("id").is_none(), "session/cancel is a notification");
        a.reply(&p, json!({"stopReason": "cancelled"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let control = TurnControl::new();
    let c = control.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            c.cancel();
        }
    })))
    .with_control(control);
    assert_eq!(
        driver
            .run_turn_streaming(&f.ctx, &turn("", "go"), &exec)
            .unwrap_err()
            .kind,
        ErrorKind::Cancelled
    );
    drop(driver);
    launcher.join();

    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-1"}));
        let p = a.expect("session/prompt");
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "first"}})));
        a.reply(
            &p,
            json!({"stopReason": "end_turn", "usage": {"inputTokens": 1, "outputTokens": 1}}),
        );
        let p2 = a.expect("session/prompt");
        assert_eq!(p2["params"]["prompt"][0]["text"], "and the docs");
        a.notify("session/update", update("s-1", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "second"}})));
        a.reply(
            &p2,
            json!({"stopReason": "end_turn", "usage": {"inputTokens": 2, "outputTokens": 2}}),
        );
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let (_sink, mut exec) = collecting();
    exec.steer_channel().send("and the docs".into()).unwrap();
    let out = driver
        .run_turn_streaming(&f.ctx, &turn("", "go"), &exec)
        .unwrap();
    assert_eq!(out.output, "first\n\nsecond");
    assert_eq!(out.usage.input_tokens, 3);
    drop(driver);
    launcher.join();
}

#[test]
fn acp_errors_are_classified() {
    let f = fixture("antigravity", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.fail(&new, -32000, "Authentication required");
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-2"}));
        let p = a.expect("session/prompt");
        a.fail(&p, -32603, "Resource exhausted: daily quota exceeded");
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    assert_eq!(
        driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err().kind,
        ErrorKind::AuthExpired
    );
    assert_eq!(
        driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err().kind,
        ErrorKind::QuotaExhausted
    );
    drop(driver);
    launcher.join();
}

#[test]
fn antigravity_limit_errors_say_when_the_account_comes_back() {
    use tamma_providers::drivers::antigravity_errors::gemini_home;
    let f = fixture("antigravity", json!({}));
    let conversations = gemini_home(&f.ctx)
        .unwrap()
        .join("antigravity-acp/conversations");
    let launcher =
        MockLauncher::with(vec![script(move |a| {
            acp_handshake(&a, json!({}));
            // 1. The prompt fails with the Google API error in the RPC error's data.
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-1"}));
            let p = a.expect("session/prompt");
            a.emit(
                json!({"id": p["id"], "error": {"code": -32603, "message": "Internal error",
            "data": {"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "details": [
                {"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "QUOTA_EXHAUSTED",
                 "metadata": {"quotaResetDelay": "1h"}}]}}}}),
            );
            // 2. A `refusal` with nothing else to go on.
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-2"}));
            let p = a.expect("session/prompt");
            a.reply(&p, json!({"stopReason": "refusal"}));
            // 3. `end_turn` shown as a chat message; the session log's last step is the error.
            let new = a.expect("session/new");
            std::fs::create_dir_all(&conversations).unwrap();
            let db = rusqlite::Connection::open(conversations.join("s-3.db")).unwrap();
            db.execute_batch(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB);
             INSERT INTO steps VALUES (0, 14, x'00');",
        )
        .unwrap();
            a.reply(&new, json!({"sessionId": "s-3"}));
            let p = a.expect("session/prompt");
            db.execute(
            "INSERT INTO steps VALUES (1, 17, CAST(?1 AS BLOB))",
            ["Error 429, Message: Resource has been exhausted., Status: RESOURCE_EXHAUSTED, \
              Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo reason:QUOTA_EXHAUSTED \
              metadata:map[quotaResetTimeStamp:2099-01-01T00:00:00Z]]]"],
        )
        .unwrap();
            a.notify(
                "session/update",
                update(
                    "s-3",
                    json!({"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Something went wrong."}}),
                ),
            );
            a.reply(&p, json!({"stopReason": "end_turn"}));
            a.wait_eof();
        })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    let e = driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    let resets = e.resets_at_ms.unwrap();
    assert!(
        resets >= before + 3_600_000 && resets < before + 3_660_000,
        "{resets}"
    );
    assert_eq!(
        e.reset_source,
        Some(tamma_providers::limits::ResetSource::Exact)
    );

    let e = driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.resets_at_ms, None, "no reset time is invented");

    let e = driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.resets_at_ms, Some(4_070_908_800_000));
    drop(driver);
    launcher.join();
}

#[test]
fn antigravity_turn_usage_comes_from_its_session_log() {
    use tamma_providers::drivers::antigravity_errors::gemini_home;
    let f = fixture("antigravity", json!({}));
    let conversations = gemini_home(&f.ctx)
        .unwrap()
        .join("antigravity-acp/conversations");
    turn_usage_from_log(&f.ctx, &conversations);
}

/// Runs one Antigravity turn whose usage `agy` records in `conversations/s-u.db`, next to an
/// earlier call the turn must not count.
fn turn_usage_from_log(ctx: &DriverContext, conversations: &std::path::Path) {
    use tamma_agy_usage::fixture::{step, usage, SCHEMA};
    // agy stamps whole seconds: this second may well be before the turn's start.
    let second_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1000;
    // The session already holds an earlier call, which this turn must not count.
    std::fs::create_dir_all(conversations).unwrap();
    let db_path = conversations.join("s-u.db");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute(
        "INSERT INTO steps (idx, step_type, metadata) VALUES (1, 15, ?1)",
        [step(
            1016,
            "",
            second_ms - 60_000,
            usage(1016, 999, 9, 0, 0, "earlier"),
        )],
    )
    .unwrap();
    drop(db);
    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-u"}));
        let p = a.expect("session/prompt");
        // agy records the call: "Gemini 3.1 Pro", 120 in, 30 out (5 thinking), 400 cached.
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO steps (idx, step_type, metadata) VALUES (2, 15, ?1)",
            [step(
                1016,
                "Gemini 3.1 Pro",
                second_ms,
                usage(1016, 120, 30, 400, 5, "resp-1"),
            )],
        )
        .unwrap();
        a.notify(
            "session/update",
            update(
                "s-u",
                json!({"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "done"}}),
            ),
        );
        a.reply(&p, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let out = driver.run_turn(ctx, &turn("", "hi")).unwrap();
    assert_eq!(out.output, "done");
    assert!(out.usage_from_session_log);
    assert_eq!(out.usage.input_tokens, 120);
    assert_eq!(out.usage.output_tokens, 25);
    assert_eq!(out.usage.reasoning_tokens, 5);
    assert_eq!(out.usage.cached_input_tokens, 400);
    assert_eq!(out.model.as_deref(), Some("gemini-3.1-pro"));
    drop(driver);
    launcher.join();
}

#[test]
fn a_refusal_from_another_acp_agent_is_not_a_used_up_quota() {
    let f = fixture("acpRegistry:kimi", json!({}));
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-1"}));
        let p = a.expect("session/prompt");
        a.reply(&p, json!({"stopReason": "refusal"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi".into()), &launcher);
    let e = driver.run_turn(&ctx, &turn("", "hi")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unknown);
    drop(driver);
    launcher.join();
}

#[test]
fn acp_capabilities_refuse_rollback_and_fork() {
    let f = fixture("antigravity", json!({}));
    let launcher = MockLauncher::with(Vec::new());
    let driver = acp(DriverKind::Antigravity, &launcher);
    let caps = driver.capabilities(&f.ctx);
    assert_eq!(caps.protocol, Protocol::Acp);
    assert!(caps.structured_turns && caps.streaming && caps.handoff_injection);
    assert!(caps.native_resume && caps.cancellation);
    assert!(
        !caps.native_rollback,
        "Antigravity cannot roll back its conversation"
    );
    assert!(!caps.native_fork);
    assert_eq!(
        driver.rollback_session(&f.ctx, "s-1", 1).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    let mut req = turn("", "x");
    req.native_thread_id = Some("s-1".into());
    let (_s, exec) = collecting();
    assert_eq!(
        driver.fork_session(&f.ctx, &req, &exec).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert!(
        launcher.launches().is_empty(),
        "refusals happen before any effect"
    );
    let d = OfficialDriverFactory.driver(&f.ctx.instance);
    assert!(!d.capabilities(&f.ctx).native_rollback);
}

#[test]
fn acp_registry_requires_a_validated_binary() {
    // Missing binary: refused before any launch.
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let launcher = MockLauncher::with(Vec::new());
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    assert_eq!(
        driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert!(!driver.capabilities(&f.ctx).structured_turns);
    // Relative or non-existent paths are refused too.
    let rel = fixture("acpRegistry:kimi-code", json!({"binary": "kimi"}));
    assert_eq!(
        driver.run_turn(&rel.ctx, &turn("", "hi")).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert!(launcher.launches().is_empty());

    // A real file: launched with config.args in the plain isolated env.
    let ok = fixture("acpRegistry:kimi-code", json!({}));
    let bin = ok.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = ok.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy(), "args": ["--acp"]});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "k-1"}));
        let p = a.expect("session/prompt");
        a.notify("session/update", update("k-1", json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}})));
        a.reply(&p, json!({"stopReason": "max_tokens"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    let out = driver.run_turn(&ctx, &turn("", "hi")).unwrap();
    assert_eq!(out.output, "hi");
    let launch = &launcher.launches()[0];
    assert_eq!(launch.program, bin.to_string_lossy());
    assert_eq!(launch.args, vec!["--acp".to_owned()]);
    assert!(!launch.env.contains_key("AGY_ACP_FORCE_FILE_STORAGE"));
    let bad_args = {
        let mut c = ctx.clone();
        c.instance.config = json!({"binary": bin.to_string_lossy(), "args": [1]});
        c
    };
    assert_eq!(
        driver
            .run_turn(&bad_args, &turn("", "hi"))
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    drop(driver);
    launcher.join();
}

// ---------------------------------------------------------------------------------------------
// Turn restrictions (Wave 14D).
// ---------------------------------------------------------------------------------------------

fn tool_restricted_turns() -> Vec<TurnRequest> {
    let mut a = turn("m", "go");
    a.allowed_tools = Some(vec!["read".into()]);
    a.max_turns = Some(3);
    let mut b = turn("m", "go");
    b.allowed_tools = Some(Vec::new());
    vec![a, b]
}

#[test]
fn codex_exec_fails_closed_while_app_server_advertises_allowlist_enforcement() {
    for transport in ["auto", "app_server"] {
        let f = fixture("codex", json!({"transport": transport}));
        let launcher = MockLauncher::with(Vec::new());
        let driver = codex(&launcher);
        let caps = driver.capabilities(&f.ctx);
        assert!(caps.enforces_tool_allowlist, "{transport}");
        assert!(caps.tool_allowlist_requires_read, "{transport}");
        assert!(!caps.enforces_max_turns, "{transport}");
        assert!(caps.satisfies(Some(&["read".into(), "grep".into(), "glob".into()])));
        assert!(caps.satisfies(Some(&["read_file".into(), "search".into()])));
        assert!(!caps.satisfies(Some(&["read".into()])));
        assert!(!caps.satisfies(Some(&["Glob".into()])));
        assert!(!caps.satisfies(Some(&["Grep".into()])));
        assert!(!caps.satisfies(Some(&[])));
        assert!(caps.satisfies(None));
    }
    // `codex exec` has no approval channel: tool-restricted turns fail closed before launching.
    let f = fixture("codex", json!({"transport": "exec"}));
    let launcher = MockLauncher::with(Vec::new());
    let driver = codex(&launcher);
    let caps = driver.capabilities(&f.ctx);
    assert!(!caps.enforces_tool_allowlist && !caps.enforces_max_turns);
    assert!(!caps.satisfies(Some(&["read".into()])));
    assert!(caps.satisfies(None));
    for r in tool_restricted_turns() {
        let (sink, exec) = collecting();
        let e = driver.run_turn_streaming(&f.ctx, &r, &exec).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported, "exec");
        assert!(matches!(
            sink.events().last(),
            Some(TurnEvent::TurnFailed(_))
        ));
        assert_eq!(
            driver.fork_session(&f.ctx, &r, &exec).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }
    assert!(launcher.launches().is_empty(), "exec: nothing launched");
}

#[test]
fn acp_advertises_allowlist_enforcement_and_rejects_malformed_restrictions() {
    let mut f = fixture("antigravity", json!({}));
    // Install a verified native `agy` stub under `$HOME/.local/bin/agy` on PATH so production
    // binary verification succeeds without relying on an unresolved bare default.
    let bin_dir = f.root.join(".local").join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let agy_bin = bin_dir.join(if cfg!(windows) { "agy.exe" } else { "agy" });
    #[cfg(target_os = "macos")]
    let magic: &[u8] = &[0xCF, 0xFA, 0xED, 0xFE, 0, 0, 0, 0];
    #[cfg(all(unix, not(target_os = "macos")))]
    let magic: &[u8] = &[0x7F, b'E', b'L', b'F', 0, 0, 0, 0];
    #[cfg(windows)]
    let magic: &[u8] = &[b'M', b'Z', 0, 0, 0, 0, 0, 0];
    std::fs::write(&agy_bin, magic).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&agy_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&agy_bin, perms).unwrap();
    }
    let layout = tamma_providers::profiles::ProfileLayout::new(f.root.join("providers")).unwrap();
    let profile = layout
        .ensure(&f.ctx.instance.instance_id, &f.ctx.instance.driver)
        .unwrap();
    let path_env = if cfg!(windows) {
        std::env::join_paths([bin_dir.as_path()])
            .unwrap()
            .to_string_lossy()
            .into_owned()
    } else {
        format!("{}:/usr/bin:/bin", bin_dir.display())
    };
    f.ctx.env = tamma_providers::launch_env::LaunchEnv::build(
        &f.ctx.instance,
        &profile,
        &[
            ("PATH".into(), path_env),
            ("HOME".into(), f.root.to_string_lossy().into_owned()),
            ("USERPROFILE".into(), f.root.to_string_lossy().into_owned()),
        ],
        None,
    );
    let launcher = MockLauncher::with(Vec::new());
    let driver = acp(DriverKind::Antigravity, &launcher);
    let caps = driver.capabilities(&f.ctx);
    assert!(caps.structured_turns);
    assert!(caps.enforces_tool_allowlist);
    assert!(!caps.enforces_max_turns);
    assert!(caps.satisfies(Some(&["read".into()])));
    assert!(caps.satisfies(None));

    // Malformed restrictions still fail closed before launching.
    let mut bad_zero = turn("m", "go");
    bad_zero.max_turns = Some(0);
    let mut bad_tool = turn("m", "go");
    bad_tool.allowed_tools = Some(vec!["Bash(rm -rf /)".into()]);
    for r in [bad_zero, bad_tool] {
        let (sink, exec) = collecting();
        let e = driver.run_turn_streaming(&f.ctx, &r, &exec).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported);
        assert!(matches!(
            sink.events().last(),
            Some(TurnEvent::TurnFailed(_))
        ));
    }
    assert!(launcher.launches().is_empty(), "nothing launched");
}

#[test]
fn quota_probes_only_initialize_and_read_limits() {
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        let req = a.expect("account/rateLimits/read");
        a.reply(
            &req,
            json!({"rateLimits":{"limitId":"codex","secondary":{
                "usedPercent":24,"windowDurationMins":10080,"resetsAt":1784710800
            }}}),
        );
        assert!(a.rx.recv_timeout(WAIT).is_err(), "unexpected extra RPC");
    })]);
    let f = fixture("codex", json!({}));
    let reading = codex(&launcher).probe_usage(&f.ctx).unwrap();
    assert_eq!(reading.windows[0].used_percent, 24.0);
    assert_eq!(reading.windows[0].resets_at_ms, Some(1784710800000));
    launcher.join();

    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({"_meta":{"quotaMethod":"_account/quota"}}));
        let req = a.expect("_account/quota");
        a.reply(
            &req,
            json!({"windows":[{"id":"weekly","remainingFraction":0.25,
            "windowDurationMins":10080,"resetsAt":"2026-07-22T09:00:00Z"}]}),
        );
        assert!(a.rx.recv_timeout(WAIT).is_err(), "unexpected extra RPC");
    })]);
    let f = fixture("antigravity", json!({}));
    let reading = acp(DriverKind::Antigravity, &launcher)
        .probe_usage(&f.ctx)
        .unwrap();
    assert_eq!(reading.windows[0].used_percent, 75.0);
    assert_eq!(reading.windows[0].resets_at_ms, Some(1784710800000));
    launcher.join();
}

#[cfg(unix)]
#[test]
fn signed_out_codex_only_runs_login_status() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("codex");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
[ "$#" = 2 ] && [ "$1" = login ] && [ "$2" = status ] || exit 2
echo 'Not logged in' >&2
exit 1
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = MockLauncher::with(vec![]);
    let f = fixture("codex", json!({"binary":binary}));
    let err = codex(&launcher).probe_usage(&f.ctx).unwrap_err();
    assert_eq!(err.kind, ErrorKind::AuthExpired);
    assert!(launcher.launches().is_empty());
}

#[test]
fn null_codex_limits_require_sign_in_and_release_the_server() {
    let launcher = MockLauncher::with(vec![script(|agent| {
        codex_handshake(&agent);
        let req = agent.expect("account/rateLimits/read");
        agent.reply(&req, json!({"rateLimits": null}));
        agent.wait_eof();
    })]);
    let dir = tempfile::tempdir().unwrap();
    // Simulate an older binary without a login-status command via the real status runner.
    let f = fixture("codex", json!({"binary":dir.path().join("missing")}));
    let driver = codex(&launcher);
    assert_eq!(
        driver.probe_usage(&f.ctx).unwrap_err().kind,
        ErrorKind::AuthExpired
    );
    assert_eq!(launcher.kills(), 1);
    launcher.join();
}

/// A fake `agy` in the account's `~/.local/bin`: `--version` prints `version` (or fails when
/// `None`), `models` lists one model and leaves `models-ran` in the home folder.
#[cfg(unix)]
fn fake_agy(f: &Fixture, version: Option<&str>) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::Path::new(f.ctx.env.get("HOME").unwrap()).to_path_buf();
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agy = bin.join("agy");
    let version = version.map_or_else(|| "exit 1".to_owned(), |v| format!("echo '{v}'; exit 0"));
    std::fs::write(
        &agy,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then {version}; fi\n\
             [ \"$1\" = models ] || exit 1\n: > '{}'\nprintf 'catalog-test\\tTest model\\n'\n",
            home.join("models-ran").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    agy
}

#[cfg(unix)]
#[test]
fn antigravity_discovers_with_an_unconfigured_agy_installation() {
    let f = fixture("antigravity", json!({}));
    fake_agy(&f, Some("1.5.21"));
    let driver = AcpDriver::new(DriverKind::Antigravity);
    assert_eq!(
        driver.discover_models(&f.ctx).unwrap(),
        vec!["catalog-test"]
    );
}

/// agy 1.5.22 and later keep the sign-in in the keyring unless told otherwise. A separate account
/// (or one on an existing folder) runs `agy acp --gemini-dir <its folder> --app-data-dir
/// antigravity-acp` with the own-sign-in-file switch and updates off, `HOME` unchanged. Its
/// models come from `initialize` (never `agy models`), its limits are never read from `agy
/// usage`, it never signs in through the agent, and with no proof of its own sign-in (here a
/// scripted peer has no process id, so no log) nothing is sent: the process is stopped.
#[cfg(unix)]
#[test]
fn a_separate_antigravity_account_on_agy_1_5_22_runs_only_on_its_own_sign_in() {
    use tamma_providers::drivers::antigravity_layout::{
        DISABLE_AUTO_UPDATE_ENV, FORCE_FILE_TOKEN_ENV, SIGN_IN_UNCONFIRMED_CODE,
    };
    for version in [Some("1.5.22"), Some("2.0.1"), None] {
        let f = fixture("antigravity", json!({}));
        fake_agy(&f, version);
        let mut folder = f.ctx.clone();
        folder.instance.account_home =
            tamma_providers::registry::AccountHome::Custom(f.root.join(".gemini-work"));
        for ctx in [&f.ctx, &folder] {
            let launcher = MockLauncher::with(vec![
                script(|a| {
                    let init = a.expect("initialize");
                    a.reply(
                        &init,
                        json!({"protocolVersion": 1, "agentCapabilities": {}}),
                    );
                    let new = a.expect("session/new");
                    a.reply(&new, json!({"sessionId": "s-1"}));
                    // Stopped before any prompt.
                    a.wait_eof();
                }),
                script(|a| {
                    let init = a.expect("initialize");
                    a.reply(
                        &init,
                        json!({"protocolVersion": 1, "agentCapabilities": {"_meta": {"models": [{"modelId": "init-model"}]}}}),
                    );
                }),
            ]);
            let driver = acp(DriverKind::Antigravity, &launcher);
            let err = driver.run_turn(ctx, &turn("", "hi")).unwrap_err();
            assert_eq!(err.kind, ErrorKind::CannotRun, "{version:?}");
            assert_eq!(err.code.map(|c| c.as_str()), Some(SIGN_IN_UNCONFIRMED_CODE));
            assert_eq!(
                driver.discover_models(ctx).unwrap(),
                vec!["init-model".to_owned()]
            );
            assert_eq!(
                driver.probe_usage(ctx).unwrap_err().kind,
                ErrorKind::Unsupported
            );
            assert_eq!(
                driver
                    .login(ctx, &TurnControl::new(), &|_| {})
                    .unwrap_err()
                    .kind,
                ErrorKind::Unsupported
            );
            let status = driver.auth_status(ctx);
            assert_eq!(status.state, tamma_providers::setup::AuthState::Required);
            assert!(
                !f.root.join("models-ran").exists(),
                "never asked for models"
            );

            let launches = launcher.launches();
            assert_eq!(launches.len(), 2, "the turn and the model list");
            let folder_path = launches[0].env["GEMINI_HOME"].clone();
            assert_eq!(
                launches[0].args,
                [
                    "acp",
                    "--gemini-dir",
                    &folder_path,
                    "--app-data-dir",
                    "antigravity-acp"
                ]
            );
            for launch in &launches {
                assert_eq!(launch.env[FORCE_FILE_TOKEN_ENV], "1");
                assert_eq!(launch.env[DISABLE_AUTO_UPDATE_ENV], "true");
                assert_eq!(launch.env["AGY_ACP_FORCE_FILE_STORAGE"], "1");
                assert_eq!(launch.env["HOME"], f.root.to_str().unwrap());
                assert!(!launch.env.contains_key("SSH_CONNECTION"));
            }
            launcher.join();
        }
    }
}

/// A fake `agy` 1.5.22 that speaks just enough ACP for one turn, as a real process. On
/// `session/new` it writes its own log (`acp-server-<time>-<pid>.log`) under `--gemini-dir`,
/// saying where its sign-in came from (`storage`), and on `session/prompt` it leaves a
/// `prompted` file in the home folder.
#[cfg(unix)]
fn fake_acp_agy(f: &Fixture, storage: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::Path::new(f.ctx.env.get("HOME").unwrap()).to_path_buf();
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agy = bin.join("agy");
    std::fs::write(
        &agy,
        format!(
            r#"#!/bin/sh
[ "$1" = --version ] && {{ echo 1.5.22; exit 0; }}
G=
while [ $# -gt 0 ]; do
  case "$1" in --gemini-dir) G="$2"; shift;; esac
  shift
done
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*[{{,]"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}}\n' "$id";;
    *'"session/new"'*)
      mkdir -p "$G/antigravity-acp/log"
      printf 'I1202 start\n%s\n' '{storage}' > "$G/antigravity-acp/log/acp-server-20261202_000000-$$.log"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"s-1"}}}}\n' "$id";;
    *'"session/prompt"'*)
      : > '{prompted}'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id";;
    *'"id":'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id";;
  esac
done
"#,
            prompted = home.join("prompted").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    agy
}

/// The check before the first prompt reads the log of the very `agy` process Tamma started: a
/// log saying the sign-in came from the account's own file lets the turn run; one saying it came
/// from the keyring (this computer's account) stops it before the prompt is sent.
#[cfg(unix)]
#[test]
fn the_first_prompt_waits_for_the_process_s_own_log() {
    use tamma_providers::drivers::antigravity_layout::SIGN_IN_UNCONFIRMED_CODE;
    let own =
        "I1202 Using file-based token storage because AGY_CLI_FORCE_FILE_TOKEN_STORAGE is set";
    let keyring = "I1202 authenticated via keyring";
    for (storage, runs) in [(own, true), (keyring, false)] {
        let f = fixture("antigravity", json!({}));
        fake_acp_agy(&f, storage);
        let driver = AcpDriver::new(DriverKind::Antigravity).with_limits(limits());
        let result = driver.run_turn(&f.ctx, &turn("", "hi"));
        let prompted = f.root.join("prompted").exists();
        if runs {
            result.expect("its own sign-in: the turn runs");
            assert!(prompted);
        } else {
            let err = result.unwrap_err();
            assert_eq!(err.kind, ErrorKind::CannotRun);
            assert_eq!(err.code.map(|c| c.as_str()), Some(SIGN_IN_UNCONFIRMED_CODE));
            assert!(!prompted, "nothing was sent");
        }
    }
}

/// A fake `agy` for limits: `--version` prints `version`, `usage` runs `usage` (shell), and
/// `models` lists three models. Every call is logged to `<HOME>/agy-calls`.
#[cfg(unix)]
fn fake_agy_limits(f: &Fixture, version: &str, usage: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::Path::new(f.ctx.env.get("HOME").unwrap()).to_path_buf();
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agy = bin.join("agy");
    std::fs::write(
        &agy,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{log}'\n\
             case \"$1\" in\n\
             --version) echo '{version}'; exit 0;;\n\
             usage) {usage};;\n\
             models) printf 'Fetching available models...\\n\
             gemini-4-neon-high\\tGemini 4 Neon (High)\\n\
             gemini-4-flash\\tGemini 4 Flash\\n\
             claude-opus-5-5-low\\tClaude Opus 5.5 (Low)\\n'; exit 0;;\n\
             esac\nexit 1\n",
            log = home.join("agy-calls").display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
    agy
}

#[cfg(unix)]
fn agy_calls(f: &Fixture, what: &str) -> usize {
    std::fs::read_to_string(f.root.join("agy-calls"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with(what))
        .count()
}

/// The recorded `agy usage --json` answer (account details replaced), with reset times moved
/// to just after now so the windows are current.
#[cfg(unix)]
fn recorded_usage(f: &Fixture) -> String {
    recorded_usage_resetting_in(f, 2 * 3_600_000)
}

/// [`recorded_usage`] with the Gemini 5-hour window resetting `in_ms` from now.
#[cfg(unix)]
fn recorded_usage_resetting_in(f: &Fixture, in_ms: i64) -> String {
    let now = tamma_providers::clock::Clock::now_ms(&tamma_providers::clock::SystemClock);
    recorded_usage_resetting_at(f, now, in_ms)
}

/// [`recorded_usage`] as of `now`, with the Gemini 5-hour window resetting `in_ms` later.
#[cfg(unix)]
fn recorded_usage_resetting_at(f: &Fixture, now: i64, in_ms: i64) -> String {
    let text = include_str!("fixtures/agy-usage.json")
        .replace(
            "2026-12-02T15:30:00Z",
            &tamma_providers::clock::rfc3339(now + in_ms),
        )
        .replace(
            "2026-12-08T00:00:00Z",
            &tamma_providers::clock::rfc3339(now + 100 * 3_600_000),
        );
    let path = f.root.join("usage.json");
    std::fs::write(&path, text).unwrap();
    format!("cat '{}'; exit 0", path.display())
}

/// The normal sign-in on agy 1.5.22: limits come from `agy usage --json`, per model group, with
/// the group's models matched to the account's model ids. One read serves every caller for a
/// while, and callers at the same moment wait for that one read.
#[cfg(unix)]
#[test]
fn antigravity_limits_come_from_agy_usage_one_read_at_a_time() {
    let f = fixture_at(
        "antigravity",
        json!({}),
        tamma_providers::registry::AccountHome::System,
    );
    let usage = recorded_usage(&f);
    fake_agy_limits(&f, "1.5.22", &format!("sleep 0.3; {usage}"));
    let driver = Arc::new(AcpDriver::new(DriverKind::Antigravity));
    let ctx = Arc::new(f.ctx.clone());
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let (driver, ctx) = (driver.clone(), ctx.clone());
            std::thread::spawn(move || driver.probe_usage(&ctx).unwrap())
        })
        .collect();
    let snaps: Vec<_> = readers.into_iter().map(|r| r.join().unwrap()).collect();
    assert!(snaps.windows(2).all(|p| p[0] == p[1]));
    assert_eq!(
        agy_calls(&f, "usage --json"),
        1,
        "one read for every caller"
    );
    assert_eq!(agy_calls(&f, "models"), 1);
    driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(agy_calls(&f, "usage --json"), 1, "answered from the cache");

    let snap = &snaps[0];
    assert_eq!(snap.windows.len(), 4);
    let five = snap
        .windows
        .iter()
        .find(|w| w.id == "agy:gemini-5h")
        .unwrap();
    assert_eq!(five.kind, WindowKind::Session);
    assert_eq!(five.used_percent, 100.0);
    assert!(five.resets_at_ms.is_some());
    let gemini = five.group.as_ref().unwrap();
    assert_eq!(gemini.name, "Gemini Models");
    assert_eq!(gemini.models, ["gemini-4-neon-high", "gemini-4-flash"]);
    let weekly = snap
        .windows
        .iter()
        .find(|w| w.id == "agy:3p-weekly")
        .unwrap();
    assert_eq!(weekly.kind, WindowKind::Weekly);
    assert_eq!(weekly.used_percent, 0.0);
    assert_eq!(weekly.resets_at_ms, None, "the epoch: no reset pending");
    assert_eq!(
        weekly.group.as_ref().unwrap().models,
        ["claude-opus-5-5-low"]
    );
}

/// A cached reading is never served past a reset it reports, and Try again always asks agy.
#[cfg(unix)]
#[test]
fn a_cached_agy_reading_ends_at_a_reset_and_try_again_reads_afresh() {
    let f = fixture_at(
        "antigravity",
        json!({}),
        tamma_providers::registry::AccountHome::System,
    );
    // The driver reads time from a clock the test moves, so nothing here waits on, or races,
    // the real clock: a real 1.7 s sleep against a 1.5 s reset failed under parallel load.
    let clock = Arc::new(tamma_providers::clock::ManualClock::new(
        tamma_providers::clock::Clock::now_ms(&tamma_providers::clock::SystemClock),
    ));
    let start = tamma_providers::clock::Clock::now_ms(clock.as_ref());
    let usage = recorded_usage_resetting_at(&f, start, 1_500);
    fake_agy_limits(&f, "1.5.22", &usage);
    let driver = AcpDriver::new(DriverKind::Antigravity).with_clock(clock.clone());
    driver.probe_usage(&f.ctx).unwrap();
    driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(agy_calls(&f, "usage --json"), 1, "cached");
    driver.probe_usage_fresh(&f.ctx).unwrap();
    assert_eq!(
        agy_calls(&f, "usage --json"),
        2,
        "Try again skips the cache"
    );
    // Just before the Gemini 5-hour window resets, the cached reading is still served.
    clock.set(start + 1_499);
    driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(agy_calls(&f, "usage --json"), 2, "cached until the reset");
    // At the reset it is read again, not served, though it is far younger than the cache's
    // three minutes.
    clock.set(start + 1_500);
    driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(
        agy_calls(&f, "usage --json"),
        3,
        "never served past a reset"
    );
}

/// A model the account gained since `agy models` was read has the list read once more, so it
/// can join its group; until it does, it is held to every group's limits.
#[cfg(unix)]
#[test]
fn a_new_account_model_has_the_model_list_read_once_more() {
    let mut f = fixture_at(
        "antigravity",
        json!({}),
        tamma_providers::registry::AccountHome::System,
    );
    let usage = recorded_usage(&f);
    fake_agy_limits(&f, "1.5.22", &usage);
    let driver = AcpDriver::new(DriverKind::Antigravity);
    f.ctx.instance.models = vec!["gemini-4-flash".into()];
    driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(agy_calls(&f, "models"), 1);
    f.ctx.instance.models = vec!["gemini-4-flash".into(), "gemini-5-preview".into()];
    let snap = driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(agy_calls(&f, "models"), 2, "read again for the new model");
    assert_eq!(
        agy_calls(&f, "usage --json"),
        1,
        "the limits themselves stay cached"
    );
    assert!(snap.windows.iter().all(|w| !w
        .group
        .as_ref()
        .unwrap()
        .models
        .contains(&"gemini-5-preview".into())));
    driver.probe_usage(&f.ctx).unwrap();
    assert_eq!(agy_calls(&f, "models"), 2, "only once for that model");
}

/// `agy usage` (and `agy models`) never run for a separate account on agy 1.5.22: they have no
/// way to name its folder, so they would report this computer's account. Its limits fall back
/// to what its turns report.
#[cfg(unix)]
#[test]
fn a_separate_antigravity_account_never_runs_agy_usage() {
    let f = fixture("antigravity", json!({}));
    let usage = recorded_usage(&f);
    fake_agy_limits(&f, "1.5.22", &usage);
    let e = AcpDriver::new(DriverKind::Antigravity)
        .probe_usage(&f.ctx)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    assert_eq!(agy_calls(&f, "usage"), 0);
    assert_eq!(agy_calls(&f, "models"), 0);
}

/// An agy without `usage` leaves limits to what turns report (#157's "out until"); a signed-out
/// or failing one is a failed read, not an answer.
#[cfg(unix)]
#[test]
fn agy_usage_that_is_missing_or_fails_falls_back() {
    let cases = [
        (
            "echo 'Error: unknown command \"usage\" for \"agy\"' >&2; exit 1",
            ErrorKind::Unsupported,
        ),
        (
            "echo 'Please sign in to view account usage.' >&2; exit 1",
            ErrorKind::Unavailable,
        ),
        ("echo 'boom' >&2; exit 2", ErrorKind::Unavailable),
        (
            "echo '{\"status\":\"SUCCESS\",\"command\":{\"name\":\"usage\"}}'; exit 0",
            ErrorKind::Unsupported,
        ),
    ];
    for (usage, kind) in cases {
        // A separate account on agy 1.5.21 still runs, with its own folder and sign-in.
        let f = fixture("antigravity", json!({}));
        fake_agy_limits(&f, "1.5.21", usage);
        let e = AcpDriver::new(DriverKind::Antigravity)
            .probe_usage(&f.ctx)
            .unwrap_err();
        assert_eq!(e.kind, kind, "{usage}");
        assert_eq!(agy_calls(&f, "usage --json"), 1, "{usage}");
        assert_eq!(agy_calls(&f, "models"), 0, "{usage}");
        assert!(!e.message.contains("boom"), "{}", e.message);
    }
}

/// agy 1.5.21 still keeps a separate account's sign-in and sessions under its own
/// `GEMINI_HOME`: it runs, and its usage comes from `<GEMINI_HOME>/antigravity-acp`.
#[cfg(unix)]
#[test]
fn a_separate_antigravity_account_runs_on_agy_1_5_21_and_reads_its_own_folder() {
    use tamma_providers::drivers::antigravity_errors::gemini_home;
    let f = fixture("antigravity", json!({}));
    fake_agy(&f, Some("1.5.21"));
    let conversations = gemini_home(&f.ctx)
        .unwrap()
        .join("antigravity-acp/conversations");
    assert!(conversations.starts_with(&f.ctx.profile_root));
    turn_usage_from_log(&f.ctx, &conversations);
}

/// On agy 1.5.22 the normal sign-in keeps working. Tamma starts it with
/// `--app-data-dir antigravity-acp`, so its sessions stay where they were before 1.5.22 (out of
/// the person's own `agy` history), and reads its session logs there.
#[cfg(unix)]
#[test]
fn a_normal_sign_in_account_keeps_its_sessions_apart_on_agy_1_5_22() {
    let f = fixture_at(
        "antigravity",
        json!({}),
        tamma_providers::registry::AccountHome::System,
    );
    let agy = fake_agy(&f, Some("1.5.22"));
    turn_usage_from_log(
        &f.ctx,
        &f.root.join(".gemini/antigravity-acp/conversations"),
    );
    assert!(!f.root.join(".gemini/antigravity-cli").exists());
    let driver = AcpDriver::new(DriverKind::Antigravity);
    assert_eq!(
        driver.discover_models(&f.ctx).unwrap(),
        vec!["catalog-test"]
    );
    // The arguments: only on 1.5.22 and later, and never over the person's own `config.args`.
    let launcher = MockLauncher::with(Vec::new());
    let _ = acp(DriverKind::Antigravity, &launcher).run_turn(&f.ctx, &turn("", "hi"));
    let launch = launcher.launches();
    assert_eq!(launch[0].program, agy.to_string_lossy());
    assert_eq!(launch[0].args, ["acp", "--app-data-dir", "antigravity-acp"]);
}

/// With `config.args` of the person's own, Tamma adds nothing, and looks for the session logs
/// in agy's default folder.
#[cfg(unix)]
#[test]
fn own_agy_arguments_are_kept_and_read_from_the_default_folder() {
    let f = fixture_at(
        "antigravity",
        json!({"args": ["acp"]}),
        tamma_providers::registry::AccountHome::System,
    );
    fake_agy(&f, Some("1.5.22"));
    turn_usage_from_log(
        &f.ctx,
        &f.root.join(".gemini/antigravity-cli/conversations"),
    );
}

/// #157's check of the session log's last error step finds the log where agy 1.5.22 writes it.
#[cfg(unix)]
#[test]
fn agy_1_5_22_limit_errors_are_read_from_its_own_session_log() {
    let f = fixture_at(
        "antigravity",
        json!({}),
        tamma_providers::registry::AccountHome::System,
    );
    fake_agy(&f, Some("1.5.22"));
    let conversations = f.root.join(".gemini/antigravity-acp/conversations");
    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        std::fs::create_dir_all(&conversations).unwrap();
        let db = rusqlite::Connection::open(conversations.join("s-9.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB);
             INSERT INTO steps VALUES (0, 14, x'00');",
        )
        .unwrap();
        a.reply(&new, json!({"sessionId": "s-9"}));
        let p = a.expect("session/prompt");
        db.execute(
            "INSERT INTO steps VALUES (1, 17, CAST(?1 AS BLOB))",
            ["RESOURCE_EXHAUSTED (code 429): reason: QUOTA_EXHAUSTED \
              quotaResetTimeStamp:2099-01-01T00:00:00Z"],
        )
        .unwrap();
        a.reply(&p, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let e = driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.resets_at_ms, Some(4_070_908_800_000));
    drop(driver);
    launcher.join();
}

/// A fake `agy` 1.5.22 sign-in: it prints a Google link that returns to Antigravity's code page,
/// reads one line (the code), records it in `<HOME>/got-code`, and on the expected code writes
/// the account's own sign-in file. Each run records the environment it saw in `<HOME>/login-env`.
#[cfg(unix)]
fn fake_login_agy(f: &Fixture, link: &str) {
    use std::os::unix::fs::PermissionsExt;
    let home = std::path::Path::new(f.ctx.env.get("HOME").unwrap()).to_path_buf();
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agy = bin.join("agy");
    std::fs::write(
        &agy,
        format!(
            r#"#!/bin/sh
[ "$1" = --version ] && {{ echo 1.5.22; exit 0; }}
echo "$* | force=$AGY_CLI_FORCE_FILE_TOKEN_STORAGE update=$AGY_CLI_DISABLE_AUTO_UPDATE ssh=${{SSH_CONNECTION:+set}} browser=${{BROWSER:+set}} home=$HOME" > '{home}/login-env'
G=
while [ $# -gt 0 ]; do
  case "$1" in --gemini-dir) G="$2"; shift;; esac
  shift
done
# Opened the way Go's browser helpers do: BROWSER is the program, the link its argument.
"$BROWSER" '{link}' || exit 9
echo "Or, paste the authorization code here and press Enter:"
IFS= read -r code
printf '%s' "$code" > '{home}/got-code'
[ "$code" = "4/canary-code" ] || exit 1
mkdir -p "$G/antigravity-acp"
umask 077
: > "$G/antigravity-acp/acp_token.json"
"#,
            home = home.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A `BROWSER` that only reports the link, like `tammad <url>` with `TAMMA_AGY_SIGN_IN_LINK=1`.
#[cfg(unix)]
fn fake_link_helper(f: &Fixture) -> tamma_providers::drivers::antigravity_login::BrowserHelper {
    use std::os::unix::fs::PermissionsExt;
    use tamma_providers::drivers::antigravity_login::{HELPER_ENV, LINK_MARKER};
    let path = f.root.join("link-helper");
    std::fs::write(
        &path,
        format!("#!/bin/sh\n[ \"${HELPER_ENV}\" = 1 ] && [ $# = 1 ] || exit 2\nprintf '%s\"%s\"\\n' '{LINK_MARKER}' \"$1\" >&2\n"),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    tamma_providers::drivers::antigravity_login::BrowserHelper::new(path)
}

const GOOGLE_LINK: &str = "https://accounts.google.com/o/oauth2/auth?client_id=app&response_type=code&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=st-1";

/// The separate-account sign-in on agy 1.5.22: Tamma shows the Google link, waits for the code,
/// hands it to `agy` alone (never in progress, the result or an error), and finishes only when the
/// account's own sign-in file is in place.
#[cfg(unix)]
#[test]
fn a_separate_antigravity_account_signs_in_with_a_pasted_code() {
    use tamma_providers::drivers::antigravity_login::{run, CodeInbox};
    let f = fixture("antigravity", json!({}));
    fake_login_agy(&f, GOOGLE_LINK);
    let helper = fake_link_helper(&f);
    let inbox = CodeInbox::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let result = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let seen = seen.clone();
            run(
                &f.ctx,
                &TurnControl::new(),
                &inbox,
                Some(&helper),
                Duration::from_secs(20),
                &move |p| {
                    seen.lock()
                        .unwrap()
                        .push(serde_json::to_string(&p).unwrap())
                },
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !inbox.awaiting() {
            assert!(Instant::now() < deadline, "agy never asked for a code");
            std::thread::sleep(Duration::from_millis(20));
        }
        inbox.submit("  4/canary-code \n").unwrap();
        worker.join().unwrap()
    });
    let outcome = result.expect("signed in");
    assert!(outcome.verified);
    assert!(!format!("{outcome:?}").contains("canary"));
    let home = std::path::Path::new(f.ctx.env.get("HOME").unwrap()).to_path_buf();
    assert_eq!(
        std::fs::read_to_string(home.join("got-code")).unwrap(),
        "4/canary-code"
    );
    let seen = seen.lock().unwrap().join("\n");
    assert!(seen.contains("accounts.google.com"), "{seen}");
    assert!(seen.contains("\"awaiting_code\":true"), "{seen}");
    assert!(
        !seen.contains("canary"),
        "the code is never in progress: {seen}"
    );
    let env = std::fs::read_to_string(home.join("login-env")).unwrap();
    assert!(env.starts_with("acp --login --gemini-dir "), "{env}");
    assert!(env.contains("--app-data-dir antigravity-acp"), "{env}");
    assert!(
        env.contains("force=1 update=true ssh=set browser=set"),
        "{env}"
    );
    assert!(env.contains(&format!("home={}", f.root.display())), "{env}");
}

/// A wrong code, a link that doesn't go back to Antigravity's code page, or a `BROWSER` helper
/// that fails its check: no sign-in, and no error repeats the code.
#[cfg(unix)]
#[test]
fn a_separate_antigravity_sign_in_fails_closed() {
    use tamma_providers::drivers::antigravity_login::{run, BrowserHelper, CodeInbox};
    // A wrong code: agy refuses it, and no sign-in file appears.
    let f = fixture("antigravity", json!({}));
    fake_login_agy(&f, GOOGLE_LINK);
    let helper = fake_link_helper(&f);
    let inbox = CodeInbox::default();
    let err = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            run(
                &f.ctx,
                &TurnControl::new(),
                &inbox,
                Some(&helper),
                Duration::from_secs(20),
                &|_| {},
            )
        });
        while !inbox.awaiting() {
            std::thread::sleep(Duration::from_millis(20));
        }
        inbox.submit("4/wrong-canary").unwrap();
        worker.join().unwrap()
    })
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::AuthExpired);
    assert!(!err.message.contains("canary"), "{}", err.message);

    // A link elsewhere is never shown, and agy is stopped when it ends.
    let f = fixture("antigravity", json!({}));
    fake_login_agy(
        &f,
        &GOOGLE_LINK.replace("antigravity.google", "evil.example"),
    );
    let helper = fake_link_helper(&f);
    let inbox = CodeInbox::default();
    let err = run(
        &f.ctx,
        &TurnControl::new(),
        &inbox,
        Some(&helper),
        Duration::from_secs(2),
        &|p| {
            assert!(
                p.verification_uri.is_none(),
                "an unsafe link is never shown"
            );
        },
    )
    .unwrap_err();
    assert!(!inbox.awaiting());
    assert_ne!(err.kind, ErrorKind::Cancelled);

    // A helper that doesn't just report the link: agy is never started.
    let f = fixture("antigravity", json!({}));
    fake_login_agy(&f, GOOGLE_LINK);
    let noisy = f.root.join("noisy");
    std::fs::write(&noisy, "#!/bin/sh\necho opened\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&noisy, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let err = run(
        &f.ctx,
        &TurnControl::new(),
        &CodeInbox::default(),
        Some(&BrowserHelper::new(noisy)),
        Duration::from_secs(5),
        &|_| {},
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unavailable);
    let home = std::path::Path::new(f.ctx.env.get("HOME").unwrap()).to_path_buf();
    assert!(!home.join("login-env").exists(), "agy was never started");
}

#[path = "codex_and_acp/acp_models.rs"]
mod acp_models;

#[path = "codex_and_acp/acp_stderr.rs"]
mod acp_stderr;

/// Each request's tool, and whether it mapped to no action (`tool:unknown`).
type SeenTools = Arc<Mutex<Vec<(String, bool)>>>;

/// A gate that records each request's tool and whether it maps to no action
/// (`tool:unknown`), then refuses it.
fn recording_gate() -> (SeenTools, TurnExecutionContext) {
    use tamma_providers::tool_actions::{resolve, Own, ToolAction};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let slot = seen.clone();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(move |r: &ApprovalRequest| {
            let unknown = resolve(r) == ToolAction::Own(Own::Unknown);
            slot.lock().unwrap().push((r.tool_name.clone(), unknown));
            ApprovalDecision::deny("no")
        }),
    ));
    (seen, exec)
}

/// Every approval request a Codex app server sends reaches the gate, through the driver's own
/// handler, as a tool of Codex's set with an action: none is `tool:unknown`, AND every reply
/// matches its method's Codex JSON schema (`CommandExecutionRequestApprovalResponse`,
/// `FileChangeRequestApprovalResponse`, `PermissionsRequestApprovalResponse`).
#[test]
fn every_codex_approval_request_names_a_tool_with_an_action() {
    const METHODS: &[&str] = &[
        "item/commandExecution/requestApproval",
        "item/fileChange/requestApproval",
        "item/permissions/requestApproval",
    ];
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(move |a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-1", "tu-1");
        for (i, method) in METHODS.iter().enumerate() {
            let id = 900 + i as u64;
            let params = match *method {
                "item/permissions/requestApproval" => json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "itemId": format!("i{i}"),
                    "permissions": {"network": {"enabled": true}}
                }),
                _ => json!({
                    "threadId": "th-1",
                    "turnId": "tu-1",
                    "itemId": format!("i{i}"),
                    "command": "ls"
                }),
            };
            a.request(id, method, params);
            let reply = a.recv();
            assert_eq!(reply["id"], id);
            let res = reply["result"].as_object().expect("result object");
            match *method {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    assert_eq!(res.get("decision").and_then(Value::as_str), Some("decline"));
                    assert!(res.get("permissions").is_none());
                }
                "item/permissions/requestApproval" => {
                    // PermissionsRequestApprovalResponse: required `permissions` object + `scope`,
                    // NEVER a `decision` field.
                    assert_eq!(res.get("permissions"), Some(&json!({})));
                    assert_eq!(res.get("scope").and_then(Value::as_str), Some("turn"));
                    assert!(
                        res.get("decision").is_none(),
                        "PermissionsRequestApprovalResponse must not carry `decision`: {reply}"
                    );
                }
                _ => unreachable!(),
            }
        }
        codex_complete(&a, "th-1", "tu-1");
        a.wait_eof();
    })]);
    let (seen, exec) = recording_gate();
    let driver = codex(&launcher);
    driver
        .run_turn_streaming(&f.ctx, &turn("m", "go"), &exec)
        .unwrap();
    drop(driver);
    launcher.join();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), METHODS.len(), "{seen:?}");
    assert!(seen.iter().all(|(_, unknown)| !unknown), "{seen:?}");
}

/// Every ACP tool kind but `other` reaches the gate, through the driver's own permission
/// handler, with an action: none is `tool:unknown`. `other` says nothing and asks as unknown.
#[test]
fn every_acp_tool_kind_names_a_tool_with_an_action() {
    use tamma_providers::tool_actions::ACP_KINDS;
    let f = fixture("antigravity", json!({}));
    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-1"}));
        let p = a.expect("session/prompt");
        for (i, kind) in ACP_KINDS.iter().enumerate() {
            let id = 10 + i as u64;
            a.request(id, "session/request_permission", json!({"sessionId": "s-1",
                "toolCall": {"toolCallId": format!("t{i}"), "title": "A title", "kind": kind, "rawInput": {}},
                "options": [{"optionId": "no", "kind": "reject_once"}]}));
            assert_eq!(a.recv()["id"], id);
        }
        a.reply(&p, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let (seen, exec) = recording_gate();
    let driver = acp(DriverKind::Antigravity, &launcher);
    driver
        .run_turn_streaming(&f.ctx, &turn("", "go"), &exec)
        .unwrap();
    drop(driver);
    launcher.join();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), ACP_KINDS.len(), "{seen:?}");
    for (name, unknown) in &seen {
        assert_eq!(*unknown, name.starts_with("other"), "{name}: {seen:?}");
    }
}

/// Recorded `agy acp` 1.5.26/1.5.27 wire sequence: when Tamma denies a `run_command` tool call
/// (`session/request_permission` -> `reject_once`), `agy` cancels its active cascade, emits a
/// `tool_call_update` with `status: "failed"`, and immediately returns `stopReason: "end_turn"`
/// with zero `agent_message_chunk`s (`output == ""`). The ACP driver sends a bounded follow-up
/// `session/prompt` in the same session so `agy` finishes answering and the full JSON review text
/// is collected.
#[test]
fn recorded_agy_acp_session_recovers_full_answer_after_tool_denial_cascade_cancel() {
    let f = fixture("antigravity", json!({}));
    let review_json = json!({
        "subject": {"kind": "diff", "id": "wt-1", "revision": "abc123"},
        "verdict": "approve",
        "summary": "All requested behavior and tests are verified.",
        "issues": []
    })
    .to_string();
    let reply_part_1 = review_json[..review_json.len() / 2].to_owned();
    let reply_part_2 = review_json[review_json.len() / 2..].to_owned();

    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(
            &a,
            json!({
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.27"},
                "agentCapabilities": {"loadSession": true}
            }),
        );
        let new = a.expect("session/new");
        a.reply(
            &new,
            json!({
                "sessionId": "agy-session-1",
                "models": {
                    "availableModels": [
                        {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"}
                    ]
                }
            }),
        );
        let p1 = a.expect("session/prompt");
        a.notify(
            "session/update",
            json!({
                "sessionId": "agy-session-1",
                "update": {"sessionUpdate": "usage_update", "used": 0, "size": 1048576}
            }),
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "agy-session-1",
                "update": {"sessionUpdate": "session_info_update", "title": "Diff Review"}
            }),
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "agy-session-1",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call_1",
                    "name": "run_command",
                    "kind": "execute",
                    "status": "in_progress",
                    "title": "ls -la /outside/evidence",
                    "rawInput": {
                        "CommandLine": "ls -la /outside/evidence",
                        "WaitMsBeforeAsync": 5000,
                        "toolSummary": "List evidence directory"
                    }
                }
            }),
        );
        a.request(
            1,
            "session/request_permission",
            json!({
                "sessionId": "agy-session-1",
                "toolCall": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call_1",
                    "name": "run_command",
                    "kind": "execute",
                    "status": "pending",
                    "title": "ls -la /outside/evidence",
                    "rawInput": {
                        "CommandLine": "ls -la /outside/evidence",
                        "WaitMsBeforeAsync": 5000,
                        "toolSummary": "List evidence directory"
                    }
                },
                "options": [
                    {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
                ]
            }),
        );
        let perm_reply = a.recv();
        assert_eq!(perm_reply["id"], 1);
        assert_eq!(perm_reply["result"]["outcome"]["optionId"], "deny");

        // Exact agy behavior after reject_once: tool fails, cascade cancels, end_turn with NO text.
        a.notify(
            "session/update",
            json!({
                "sessionId": "agy-session-1",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "call_1",
                    "status": "failed",
                    "kind": "execute",
                    "rawOutput": "permission check failed: user denied permission to run command"
                }
            }),
        );
        a.reply(
            &p1,
            json!({
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 39340,
                    "outputTokens": 812,
                    "cachedReadTokens": 0,
                    "cachedWriteTokens": 0,
                    "thoughtTokens": 489
                }
            }),
        );

        // AcpDriver must send a continuation prompt on the same session so agy emits the answer.
        let p2 = a.expect("session/prompt");
        assert_eq!(p2["params"]["sessionId"], "agy-session-1");
        let follow_text = p2["params"]["prompt"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(
            follow_text.contains("tool call was denied"),
            "continuation prompt should explain the denial: {follow_text}"
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "agy-session-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": reply_part_1}
                }
            }),
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "agy-session-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": reply_part_2}
                }
            }),
        );
        a.reply(
            &p2,
            json!({
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 1200,
                    "outputTokens": 140,
                    "cachedReadTokens": 0,
                    "cachedWriteTokens": 0,
                    "thoughtTokens": 30
                }
            }),
        );
        a.wait_eof();
    })]);

    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
        |_: &ApprovalRequest| ApprovalDecision::deny("outside worktree"),
    )));
    let driver = acp(DriverKind::Antigravity, &launcher);
    let outcome = driver
        .run_turn_streaming(
            &f.ctx,
            &turn("", "Review the diff and reply with JSON."),
            &exec,
        )
        .unwrap();
    drop(driver);
    launcher.join();

    assert_eq!(outcome.output, review_json);
    assert_eq!(outcome.usage.input_tokens, 40540);
    assert_eq!(outcome.usage.output_tokens, 952);
    assert_eq!(outcome.usage.reasoning_tokens, 519);
    let streamed_text: String = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::TextDelta { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(streamed_text, review_json);
}

/// Even if an `agy` session keeps getting denied on follow-up prompts, continuation is strictly
/// bounded so a turn never loops forever.
#[test]
fn recorded_agy_acp_denial_continuation_is_strictly_bounded() {
    let f = fixture("antigravity", json!({}));
    let prompt_count = Arc::new(AtomicUsize::new(0));
    let seen_prompts = prompt_count.clone();

    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "agy-loop"}));
        // Initial prompt + at most 2 bounded continuations = 3 prompts total.
        for i in 1..=3u64 {
            let p = a.expect("session/prompt");
            seen_prompts.fetch_add(1, Ordering::SeqCst);
            let call_id = format!("call_{i}");
            a.request(
                i,
                "session/request_permission",
                json!({
                    "sessionId": "agy-loop",
                    "toolCall": {
                        "toolCallId": call_id,
                        "kind": "execute",
                        "title": "ls /outside",
                        "rawInput": {"CommandLine": "ls /outside"}
                    },
                    "options": [{"optionId": "deny", "kind": "reject_once"}]
                }),
            );
            assert_eq!(a.recv()["id"], i);
            a.notify(
                "session/update",
                json!({
                    "sessionId": "agy-loop",
                    "update": {
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "status": "failed",
                        "rawOutput": "user denied permission"
                    }
                }),
            );
            a.reply(&p, json!({"stopReason": "end_turn"}));
        }
        a.wait_eof();
    })]);

    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(|_: &ApprovalRequest| ApprovalDecision::deny("refused")),
    ));
    let driver = acp(DriverKind::Antigravity, &launcher);
    let outcome = driver
        .run_turn_streaming(&f.ctx, &turn("", "Review the diff."), &exec)
        .unwrap();
    drop(driver);
    launcher.join();

    assert_eq!(prompt_count.load(Ordering::SeqCst), 3);
    assert!(outcome.output.is_empty());
}

#[test]
fn codex_stalled_before_first_activity_kills_process_and_retries_once_on_fresh_server() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![
        // Peer 1: echoes userMessage then hangs silently forever until killed.
        script(|a| {
            codex_handshake(&a);
            codex_open(&a, "thread/start", "th-stall", "tu-stall");
            a.notify(
                "item/completed",
                json!({
                    "threadId": "th-stall",
                    "turnId": "tu-stall",
                    "item": {"type": "userMessage", "id": "u-1"}
                }),
            );
            a.wait_eof();
        }),
        // Peer 2: fresh app-server responds normally.
        script(|a| {
            codex_handshake(&a);
            codex_open(&a, "thread/start", "th-ok", "tu-ok");
            a.notify(
                "item/agentMessage/delta",
                json!({"threadId": "th-ok", "turnId": "tu-ok", "itemId": "m-1", "delta": "recovered"}),
            );
            a.notify(
                "turn/completed",
                json!({"threadId": "th-ok", "turn": {"id": "tu-ok", "status": "completed"}}),
            );
            a.wait_eof();
        }),
    ]);

    let driver = CodexDriver::new()
        .with_launcher(launcher.clone())
        .with_windows(false)
        .with_limits(RpcLimits {
            first_activity_timeout: Duration::from_millis(120),
            ..limits()
        });
    let (_sink, exec) = collecting();
    let outcome = driver
        .run_turn_streaming(&f.ctx, &turn("gpt-6.2-astra", "ask questions"), &exec)
        .expect("fresh retry should recover after zero-activity stall");
    assert_eq!(outcome.output, "recovered");
    assert_eq!(outcome.native_thread_id.as_deref(), Some("th-ok"));
    assert_eq!(launcher.launches().len(), 2);
    drop(driver);
    launcher.join();
}

#[test]
fn codex_active_turn_past_first_activity_timeout_keeps_running_until_completion() {
    let f = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        codex_open(&a, "thread/start", "th-active", "tu-active");
        a.notify(
            "item/reasoning/summaryTextDelta",
            json!({"threadId": "th-active", "turnId": "tu-active", "delta": "thinking..."}),
        );
        std::thread::sleep(Duration::from_millis(220));
        a.notify(
            "item/agentMessage/delta",
            json!({"threadId": "th-active", "turnId": "tu-active", "itemId": "m-1", "delta": "finished"}),
        );
        a.notify(
            "turn/completed",
            json!({"threadId": "th-active", "turn": {"id": "tu-active", "status": "completed"}}),
        );
        a.wait_eof();
    })]);

    let driver = CodexDriver::new()
        .with_launcher(launcher.clone())
        .with_windows(false)
        .with_limits(RpcLimits {
            first_activity_timeout: Duration::from_millis(120),
            ..limits()
        });
    let (_sink, exec) = collecting();
    let outcome = driver
        .run_turn_streaming(&f.ctx, &turn("gpt-6.2-astra", "think then reply"), &exec)
        .expect("active turn must not be killed by first_activity_timeout");
    assert_eq!(outcome.output, "finished");
    assert_eq!(launcher.launches().len(), 1);
    drop(driver);
    launcher.join();
}

#[test]
fn acp_preserves_current_model_id_across_turns_and_collects_aux_models() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        // Turn 1: agent reports currentModelId on session/new and a helper model on usage_update.
        let new = a.expect("session/new");
        a.reply(
            &new,
            json!({"sessionId": "s-m1", "models": {"currentModelId": "kimi-code/k3.1-pro"}}),
        );
        let p1 = a.expect("session/prompt");
        a.notify(
            "session/update",
            update(
                "s-m1",
                json!({"sessionUpdate": "usage_update", "model": "kimi-code/k3-helper", "usage": {"inputTokens": 500, "outputTokens": 100}}),
            ),
        );
        a.notify(
            "session/update",
            update(
                "s-m1",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "one"}}),
            ),
        );
        a.reply(&p1, json!({"stopReason": "end_turn"}));

        // Turn 2 on the same live session: no session/new, must still report currentModelId.
        let p2 = a.expect("session/prompt");
        a.notify(
            "session/update",
            update(
                "s-m1",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "two"}}),
            ),
        );
        a.reply(&p2, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    let out1 = driver.run_turn(&ctx, &turn("", "first")).unwrap();
    assert_eq!(out1.model.as_deref(), Some("kimi-code/k3.1-pro"));
    assert_eq!(out1.aux_models, vec!["kimi-code/k3-helper".to_owned()]);
    let mut req2 = turn("", "second");
    req2.native_thread_id = out1.native_thread_id.clone();
    let out2 = driver.run_turn(&ctx, &req2).unwrap();
    assert_eq!(out2.model.as_deref(), Some("kimi-code/k3.1-pro"));
    assert!(out2.aux_models.is_empty());
    drop(driver);
    launcher.join();

    // Missing currentModelId stays None (never fabricated).
    let launcher_missing = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-m2"}));
        let p = a.expect("session/prompt");
        a.reply(&p, json!({"stopReason": "end_turn", "text": "ok"}));
        a.wait_eof();
    })]);
    let driver_missing = acp(
        DriverKind::AcpRegistry("kimi-code".into()),
        &launcher_missing,
    );
    let out_missing = driver_missing.run_turn(&ctx, &turn("", "hi")).unwrap();
    assert_eq!(out_missing.model, None);
    assert!(out_missing.aux_models.is_empty());
    drop(driver_missing);
    launcher_missing.join();
}

#[test]
fn acp_empty_set_model_ack_and_config_update_refresh_reported_model() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        // Turn 1: `session/new` has no currentModelId, `session/set_model` returns empty ack `{}`
        // (must NOT record requested model as primary), and `session/prompt` reports `"provider-actual"`.
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-ack"}));
        let set = a.expect("session/set_model");
        a.reply(&set, json!({}));
        let p1 = a.expect("session/prompt");
        a.notify(
            "session/update",
            update(
                "s-ack",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "one"}}),
            ),
        );
        a.reply(
            &p1,
            json!({"stopReason": "end_turn", "models": {"currentModelId": "provider-actual"}}),
        );

        // Turn 2 on the reused session: a `config_option_update` changes model to `"second-actual"`,
        // and the prompt result omits `currentModelId` — reused cache must reflect `"second-actual"`,
        // not stale `"provider-actual"`.
        let p2 = a.expect("session/prompt");
        a.notify(
            "session/update",
            update(
                "s-ack",
                json!({
                    "sessionUpdate": "config_option_update",
                    "configOptions": [{"id": "model", "category": "model", "currentValue": "second-actual"}]
                }),
            ),
        );
        a.notify(
            "session/update",
            update(
                "s-ack",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "two"}}),
            ),
        );
        a.reply(&p2, json!({"stopReason": "end_turn"}));

        // Turn 3 on the same session without any new updates: must still use refreshed `"second-actual"`.
        let p3 = a.expect("session/prompt");
        a.notify(
            "session/update",
            update(
                "s-ack",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "three"}}),
            ),
        );
        a.reply(&p3, json!({"stopReason": "end_turn"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    let out1 = driver
        .run_turn(&ctx, &turn("requested-model", "first"))
        .unwrap();
    assert_eq!(out1.model.as_deref(), Some("provider-actual"));
    assert_eq!(out1.launched_model.as_deref(), Some("requested-model"));
    assert!(out1.aux_models.is_empty(), "{:?}", out1.aux_models);

    let mut req2 = turn("", "second");
    req2.native_thread_id = out1.native_thread_id.clone();
    let out2 = driver.run_turn(&ctx, &req2).unwrap();
    assert_eq!(out2.model.as_deref(), Some("second-actual"));

    let mut req3 = turn("", "third");
    req3.native_thread_id = out1.native_thread_id.clone();
    let out3 = driver.run_turn(&ctx, &req3).unwrap();
    assert_eq!(out3.model.as_deref(), Some("second-actual"));
    assert!(out3.aux_models.is_empty(), "{:?}", out3.aux_models);

    drop(driver);
    launcher.join();
}

#[cfg(unix)]
#[test]
fn codex_jsonl_and_app_server_preserve_primary_and_track_aux_models() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Codex JSONL exec fallback: `turn.started` reports `"gpt-5-primary"` while a later
    //    assistant item reports `"gpt-5-helper"`. `turn.started` must NOT be dropped before
    //    model tracking, so primary stays `"gpt-5-primary"` and helper is in `aux_models`.
    let f = fixture("codex", json!({}));
    let fake_codex = f.root.join("fake-codex");
    std::fs::write(
        &fake_codex,
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'codex-cli 0.180.0'; exit; fi
echo '{"type":"thread.started","thread_id":"th-jsonl"}'
echo '{"type":"turn.started","model":"gpt-5-primary"}'
echo '{"type":"item.completed","item":{"type":"agent_message","model":"gpt-5-helper","text":"helper note"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_codex, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({
        "transport": "exec",
        "binary": fake_codex.to_string_lossy(),
    });
    let driver = CodexDriver::new();
    let (_sink, exec) = collecting();
    let jsonl_out = driver
        .run_turn_streaming(&ctx, &turn("gpt-5-primary", "go"), &exec)
        .unwrap();
    assert_eq!(jsonl_out.model.as_deref(), Some("gpt-5-primary"));
    assert_eq!(jsonl_out.aux_models, vec!["gpt-5-helper".to_owned()]);

    // 2. Codex app-server RPC: `thread/start` reports `"gpt-5-primary"` and an RPC notification
    //    names helper `"gpt-5-helper"` — `aux_models` must contain `"gpt-5-helper"`.
    let f_rpc = fixture("codex", json!({}));
    let launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        let st = a.expect("thread/start");
        a.reply(
            &st,
            json!({"thread": {"id": "th-rpc"}, "model": "gpt-5-primary"}),
        );
        let tu = a.expect("turn/start");
        a.reply(&tu, json!({"turn": {"id": "tu-rpc"}}));
        a.notify(
            "item/completed",
            json!({"threadId": "th-rpc", "turnId": "tu-rpc", "item": {"type": "agentMessage", "model": "gpt-5-helper", "text": "done"}}),
        );
        a.notify(
            "item/agentMessage/delta",
            json!({"threadId": "th-rpc", "turnId": "tu-rpc", "itemId": "m-1", "delta": "ok"}),
        );
        a.notify(
            "turn/completed",
            json!({"threadId": "th-rpc", "turnId": "tu-rpc", "turn": {"id": "tu-rpc", "status": "completed"}}),
        );
        a.wait_eof();
    })]);
    let rpc_driver = CodexDriver::new()
        .with_launcher(launcher.clone())
        .with_limits(limits())
        .with_windows(false);
    let (_sink, exec) = collecting();
    let rpc_out = rpc_driver
        .run_turn_streaming(&f_rpc.ctx, &turn("gpt-5-primary", "go"), &exec)
        .unwrap();
    assert_eq!(rpc_out.model.as_deref(), Some("gpt-5-primary"));
    assert_eq!(rpc_out.aux_models, vec!["gpt-5-helper".to_owned()]);
    drop(rpc_driver);
    launcher.join();
}

#[test]
fn acp_current_turn_prompt_model_beats_cached_session_config() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-direct"}));
        for model in ["first", "second", "third"] {
            let p = a.expect("session/prompt");
            a.reply(
                &p,
                json!({"stopReason": "end_turn", "model": model, "text": model}),
            );
        }
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    let mut native: Option<String> = None;
    for expected in ["first", "second", "third"] {
        let mut req = turn("", expected);
        req.native_thread_id = native.clone();
        let out = driver.run_turn(&ctx, &req).unwrap();
        assert_eq!(out.model.as_deref(), Some(expected));
        assert!(
            out.aux_models.is_empty(),
            "{expected}: {:?}",
            out.aux_models
        );
        native = out.native_thread_id;
    }
    drop(driver);
    launcher.join();
}

#[test]
fn acp_session_cache_prefers_newer_prompt_model_over_earlier_config_update() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-cache-prec"}));
        // Turn 1: earlier config_option_update names stale-config, then session/prompt replies
        // with newer-prompt.
        let p1 = a.expect("session/prompt");
        a.notify(
            "session/update",
            json!({
                "sessionId": "s-cache-prec",
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": [{"id": "model", "category": "model", "currentValue": "stale-config"}]
                }
            }),
        );
        a.reply(
            &p1,
            json!({"stopReason": "end_turn", "model": "newer-prompt", "text": "one"}),
        );
        // Turn 2: silent prompt reply (no model field, no config update) on the same session
        // must inherit `newer-prompt`, NOT `stale-config`.
        let p2 = a.expect("session/prompt");
        a.reply(&p2, json!({"stopReason": "end_turn", "text": "two"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    let out1 = driver.run_turn(&ctx, &turn("", "first")).unwrap();
    assert_eq!(out1.model.as_deref(), Some("newer-prompt"));

    let mut req2 = turn("", "second");
    req2.native_thread_id = out1.native_thread_id.clone();
    let out2 = driver.run_turn(&ctx, &req2).unwrap();
    assert_eq!(
        out2.model.as_deref(),
        Some("newer-prompt"),
        "session cache must use the same precedence as the turn outcome"
    );
    drop(driver);
    launcher.join();
}

#[cfg(unix)]
#[test]
fn codex_failed_exec_normalizes_inclusive_usage_identically_to_success() {
    use std::os::unix::fs::PermissionsExt;

    let f = fixture("codex", json!({}));
    let fake_codex = f.root.join("fake-codex-fail");
    // Inclusive usage: 100 input (80 cached => 20 uncached) + 30 output (10 reasoning => 20 non-reasoning) = 130 total.
    std::fs::write(
        &fake_codex,
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'codex-cli 0.180.0'; exit; fi
echo '{"type":"thread.started","thread_id":"th-inc"}'
echo '{"type":"turn.started","model":"gpt-5-primary"}'
echo '{"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":80,"output_tokens":30,"reasoning_output_tokens":10}}'
echo '{"type":"turn.failed","error":{"message":"rate limit reached"}}'
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_codex, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({
        "transport": "exec",
        "binary": fake_codex.to_string_lossy(),
    });
    let driver = CodexDriver::new();
    let (_sink, exec) = collecting();
    let err = driver
        .run_turn_streaming(&ctx, &turn("gpt-5-primary", "go"), &exec)
        .unwrap_err();
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("failed codex exec with usage must attach partial_outcome");
    assert_eq!(partial.usage.input_tokens, 20);
    assert_eq!(partial.usage.cached_input_tokens, 80);
    assert_eq!(partial.usage.output_tokens, 20);
    assert_eq!(partial.usage.reasoning_tokens, 10);
    assert_eq!(partial.usage.total(), 130);
}

#[cfg(unix)]
#[test]
fn antigravity_cancelled_turn_reads_session_log_delta_into_partial_outcome() {
    use tamma_agy_usage::fixture::{step, usage, SCHEMA};
    use tamma_providers::drivers::antigravity_errors::gemini_home;

    let f = fixture("antigravity", json!({}));
    fake_agy(&f, Some("1.5.21"));
    let conversations = gemini_home(&f.ctx)
        .unwrap()
        .join("antigravity-acp/conversations");
    std::fs::create_dir_all(&conversations).unwrap();
    let second_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        * 1000;
    let db_path = conversations.join("s-cancel.db");
    let db = rusqlite::Connection::open(&db_path).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    drop(db);

    let launcher = MockLauncher::with(vec![script(move |a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-cancel"}));
        let p = a.expect("session/prompt");
        // Write 550 logged tokens (120 in + 30 out + 400 cached) under "Gemini 3.1 Pro" before cancel.
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute(
            "INSERT INTO steps (idx, step_type, metadata) VALUES (1, 15, ?1)",
            [step(
                1016,
                "Gemini 3.1 Pro",
                second_ms,
                usage(1016, 120, 30, 400, 5, "resp-cancel"),
            )],
        )
        .unwrap();
        a.reply(&p, json!({"stopReason": "cancelled"}));
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::Antigravity, &launcher);
    let err = driver.run_turn(&f.ctx, &turn("", "hi")).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("cancelled Antigravity turn must read session-log delta");
    assert!(partial.usage_from_session_log);
    assert_eq!(partial.model.as_deref(), Some("gemini-3.1-pro"));
    assert_eq!(partial.usage.total(), 550);
    assert_eq!(partial.usage.input_tokens, 120);
    assert_eq!(partial.usage.output_tokens, 25);
    assert_eq!(partial.usage.reasoning_tokens, 5);
    assert_eq!(partial.usage.cached_input_tokens, 400);
    assert_eq!(partial.model_usage.len(), 1);
    drop(driver);
    launcher.join();
}

#[test]
fn codex_and_acp_preserve_explicit_per_model_usage_alongside_aggregate() {
    // 1. Codex app-server: model-tagged `thread/tokenUsage/updated` fills `model_usage`.
    let f_codex = fixture("codex", json!({}));
    let c_launcher = MockLauncher::with(vec![script(|a| {
        codex_handshake(&a);
        let st = a.expect("thread/start");
        a.reply(
            &st,
            json!({"thread": {"id": "th-mu"}, "model": "gpt-5-primary"}),
        );
        let tu = a.expect("turn/start");
        a.reply(&tu, json!({"turn": {"id": "tu-mu"}}));
        a.notify(
            "thread/tokenUsage/updated",
            json!({
                "threadId": "th-mu", "turnId": "tu-mu",
                "tokenUsage": {"last": {"model": "gpt-5-primary", "inputTokens": 100, "outputTokens": 20}}
            }),
        );
        a.notify(
            "thread/tokenUsage/updated",
            json!({
                "threadId": "th-mu", "turnId": "tu-mu",
                "tokenUsage": {"last": {"model": "gpt-5-helper", "inputTokens": 50, "outputTokens": 10}}
            }),
        );
        a.notify(
            "turn/completed",
            json!({"threadId": "th-mu", "turnId": "tu-mu", "turn": {"id": "tu-mu", "status": "completed"}}),
        );
        a.wait_eof();
    })]);
    let c_driver = CodexDriver::new()
        .with_launcher(c_launcher.clone())
        .with_limits(limits())
        .with_windows(false);
    let (_s, exec) = collecting();
    let c_out = c_driver
        .run_turn_streaming(&f_codex.ctx, &turn("gpt-5-primary", "go"), &exec)
        .unwrap();
    assert_eq!(c_out.usage.input_tokens, 150);
    assert_eq!(c_out.usage.output_tokens, 30);
    assert_eq!(c_out.model_usage.len(), 2, "{:?}", c_out.model_usage);
    assert_eq!(
        c_out
            .model_usage
            .iter()
            .find(|e| e.model == "gpt-5-primary")
            .unwrap()
            .usage
            .input_tokens,
        100
    );
    assert_eq!(
        c_out
            .model_usage
            .iter()
            .find(|e| e.model == "gpt-5-helper")
            .unwrap()
            .usage
            .input_tokens,
        50
    );
    drop(c_driver);
    c_launcher.join();

    // 2. ACP: model-tagged `usage_update` notifications fill `model_usage` alongside aggregate.
    let f_acp = fixture("acpRegistry:kimi-code", json!({}));
    let bin = f_acp.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f_acp.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let a_launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-mu"}));
        let p = a.expect("session/prompt");
        a.notify(
            "session/update",
            json!({
                "sessionId": "s-mu",
                "update": {
                    "sessionUpdate": "usage_update",
                    "model": "kimi-primary",
                    "usage": {"inputTokens": 80, "outputTokens": 15}
                }
            }),
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "s-mu",
                "update": {
                    "sessionUpdate": "usage_update",
                    "model": "kimi-helper",
                    "usage": {"inputTokens": 40, "outputTokens": 5}
                }
            }),
        );
        a.reply(&p, json!({"stopReason": "end_turn", "text": "done"}));
        a.wait_eof();
    })]);
    let a_driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &a_launcher);
    let a_out = a_driver.run_turn(&ctx, &turn("", "hi")).unwrap();
    assert_eq!(a_out.usage.input_tokens, 120);
    assert_eq!(a_out.usage.output_tokens, 20);
    assert_eq!(a_out.model_usage.len(), 2, "{:?}", a_out.model_usage);
    assert_eq!(
        a_out
            .model_usage
            .iter()
            .find(|e| e.model == "kimi-primary")
            .unwrap()
            .usage
            .input_tokens,
        80
    );
    assert_eq!(
        a_out
            .model_usage
            .iter()
            .find(|e| e.model == "kimi-helper")
            .unwrap()
            .usage
            .input_tokens,
        40
    );
    drop(a_driver);
    a_launcher.join();
}

#[test]
fn acp_final_aggregate_prompt_usage_keeps_matching_streamed_model_splits() {
    let f = fixture("acpRegistry:kimi-code", json!({}));
    let bin = f.root.join("kimi-bin");
    std::fs::write(&bin, "").unwrap();
    let mut ctx = f.ctx.clone();
    ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    let launcher = MockLauncher::with(vec![script(|a| {
        acp_handshake(&a, json!({}));
        let new = a.expect("session/new");
        a.reply(&new, json!({"sessionId": "s-reconcile"}));
        let p = a.expect("session/prompt");
        a.notify(
            "session/update",
            json!({
                "sessionId": "s-reconcile",
                "update": {
                    "sessionUpdate": "usage_update",
                    "model": "kimi-primary",
                    "usage": {"inputTokens": 80, "outputTokens": 15}
                }
            }),
        );
        a.notify(
            "session/update",
            json!({
                "sessionId": "s-reconcile",
                "update": {
                    "sessionUpdate": "usage_update",
                    "model": "kimi-helper",
                    "usage": {"inputTokens": 40, "outputTokens": 5}
                }
            }),
        );
        a.reply(
            &p,
            json!({
                "stopReason": "end_turn",
                "text": "done",
                "model": "kimi-primary",
                "usage": {"inputTokens": 120, "outputTokens": 20}
            }),
        );
        a.wait_eof();
    })]);
    let driver = acp(DriverKind::AcpRegistry("kimi-code".into()), &launcher);
    let out = driver.run_turn(&ctx, &turn("", "hi")).unwrap();
    assert_eq!(out.usage.input_tokens, 120);
    assert_eq!(out.usage.output_tokens, 20);
    assert_eq!(out.usage.total(), 140);
    assert_eq!(out.model_usage.len(), 2, "{:?}", out.model_usage);
    let primary = out
        .model_usage
        .iter()
        .find(|e| e.model == "kimi-primary")
        .expect("kimi-primary split preserved");
    let helper = out
        .model_usage
        .iter()
        .find(|e| e.model == "kimi-helper")
        .expect("kimi-helper split preserved");
    assert_eq!(primary.usage.input_tokens, 80);
    assert_eq!(primary.usage.output_tokens, 15);
    assert_eq!(helper.usage.input_tokens, 40);
    assert_eq!(helper.usage.output_tokens, 5);
    drop(driver);
    launcher.join();
}
