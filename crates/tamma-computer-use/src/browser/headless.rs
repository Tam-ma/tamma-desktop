//! Dedicated headless Chromium / Chrome backend over local loopback CDP.
//!
//! Always launches with `--headless=new` and an ephemeral profile directory (never a visible
//! window, never a hidden visible browser tab, never the user's persistent profile). Child
//! browser processes are placed in their own process group and terminated as a whole group
//! on every error path, on `close_tab`, and on `Drop`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::backend::*;
use super::cdp::{CdpClient, CdpEvent};
use super::profile::ProfileKind;
use crate::audit::lock;
use crate::error::{CuError, Result};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const NAV_TIMEOUT: Duration = Duration::from_secs(25);
const SHUTDOWN_CDP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING_REQUEST_METHODS: usize = 1024;

/// Environment variable to override the Chromium / Chrome binary path.
pub const HEADLESS_BROWSER_ENV: &str = "TAMMA_HEADLESS_BROWSER";

/// Environment variable allowing a Linux container fallback to `--no-sandbox` ONLY if
/// sandboxed Chromium startup fails before opening CDP. Never enabled by default.
pub const HEADLESS_ALLOW_NO_SANDBOX_ENV: &str = "TAMMA_HEADLESS_ALLOW_NO_SANDBOX";

/// Default viewport for headless visual verification.
pub const DEFAULT_VIEWPORT: Viewport = Viewport {
    width: 1280,
    height: 800,
    scale_factor: 1,
    mobile: false,
};

/// Discovers an installed Chromium-based browser executable on this host.
pub fn find_chromium_binary() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(HEADLESS_BROWSER_ENV) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        for candidate in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    #[cfg(windows)]
    {
        let bases: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        let rels = [
            "Google\\Chrome\\Application\\chrome.exe",
            "Chromium\\Application\\chrome.exe",
            "Microsoft\\Edge\\Application\\msedge.exe",
            "BraveSoftware\\Brave-Browser\\Application\\brave.exe",
        ];
        for base in &bases {
            for rel in &rels {
                let p = base.join(rel);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["chrome.exe", "chromium.exe", "msedge.exe"]
        } else {
            &[
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "microsoft-edge",
            ]
        };
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Builds the strictly headless, sandboxed Chromium launch arguments.
///
/// Exposed for unit verification that `--headless=new`, loopback-only debugging, an isolated
/// ephemeral `--user-data-dir`, and no `--no-sandbox` are always present by default.
pub fn headless_launch_args(profile_dir: &Path, viewport: Viewport) -> Vec<String> {
    vec![
        "--headless=new".to_owned(),
        "--disable-gpu".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-extensions".to_owned(),
        "--disable-background-networking".to_owned(),
        "--disable-component-update".to_owned(),
        "--disable-sync".to_owned(),
        "--disable-background-timer-throttling".to_owned(),
        "--disable-renderer-backgrounding".to_owned(),
        "--disable-backgrounding-occluded-windows".to_owned(),
        "--password-store=basic".to_owned(),
        "--use-mock-keychain".to_owned(),
        "--metrics-recording-only".to_owned(),
        "--mute-audio".to_owned(),
        "--disable-dev-shm-usage".to_owned(),
        "--remote-debugging-port=0".to_owned(),
        "--remote-debugging-address=127.0.0.1".to_owned(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--window-size={},{}", viewport.width, viewport.height),
        "about:blank".to_owned(),
    ]
}

/// Returns true when Chromium's captured stderr indicates a sandbox initialization failure
/// (as opposed to a timeout or unrelated crash).
pub fn is_sandbox_launch_failure(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no usable sandbox")
        || lower.contains("failed to move to new namespace")
        || lower.contains("setuid sandbox")
        || lower.contains("suid sandbox")
        || lower.contains("running as root without --no-sandbox")
    {
        return true;
    }
    let mentions_sandbox =
        lower.contains("sandbox") || lower.contains("namespace") || lower.contains("zygote");
    let mentions_perm = lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("apparmor");
    mentions_sandbox && mentions_perm
}

static ACTIVE_CDP_PORTS: OnceLock<Mutex<BTreeMap<u16, usize>>> = OnceLock::new();

fn active_cdp_map() -> &'static Mutex<BTreeMap<u16, usize>> {
    ACTIVE_CDP_PORTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn register_cdp_port(port: u16) {
    let mut map = lock(active_cdp_map());
    *map.entry(port).or_insert(0) += 1;
}

fn unregister_cdp_port(port: u16) {
    let mut map = lock(active_cdp_map());
    if let Some(count) = map.get_mut(&port) {
        if *count <= 1 {
            map.remove(&port);
        } else {
            *count -= 1;
        }
    }
}

/// Returns the loopback TCP ports of all currently running Tamma headless browser CDP instances.
pub fn active_cdp_ports() -> Vec<u16> {
    lock(active_cdp_map()).keys().copied().collect()
}

/// RAII guard for a Chromium process spawned in its own process group.
///
/// Guarantees that the browser AND every helper/renderer/GPU subprocess it spawned are
/// terminated and reaped on every error path, on normal close, and on drop.
#[derive(Debug)]
struct ChromeProcessGuard {
    child: Child,
    pid: u32,
    stderr_buf: Arc<Mutex<String>>,
    cdp_port: Option<u16>,
    // Housed on the per-tab process guard so `HeadlessTab` keeps its exact struct fields
    // compatible with concurrent test fixtures while tying tracker lifetime 1:1 to the tab.
    request_methods: RequestMethodTracker,
}

impl ChromeProcessGuard {
    fn spawn(bin: &Path, args: &[String]) -> Result<Self> {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| {
            CuError::unavailable(format!("failed to launch headless browser: {e}"))
                .with_data(json!({"browser_launch_failed": true, "sandbox_failed": false}))
        })?;
        let pid = child.id();
        let stderr_buf = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = child.stderr.take() {
            let buf_clone = stderr_buf.clone();
            std::thread::spawn(move || {
                const MAX_STDERR_BYTES: usize = 16 * 1024;
                let mut chunk = [0u8; 1024];
                loop {
                    match stderr.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut guard = lock(&buf_clone);
                            if guard.len() < MAX_STDERR_BYTES {
                                let room = MAX_STDERR_BYTES - guard.len();
                                let text = String::from_utf8_lossy(&chunk[..n.min(room)]);
                                guard.push_str(&text);
                            }
                        }
                    }
                }
            });
        }
        Ok(ChromeProcessGuard {
            child,
            pid,
            stderr_buf,
            cdp_port: None,
            request_methods: RequestMethodTracker::default(),
        })
    }

    fn set_cdp_port(&mut self, port: u16) {
        if let Some(prev) = self.cdp_port.replace(port) {
            unregister_cdp_port(prev);
        }
        register_cdp_port(port);
    }

    fn stderr_text(&self) -> String {
        lock(&self.stderr_buf).clone()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    fn wait_briefly(&mut self, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        loop {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn terminate_group(&mut self) {
        #[cfg(unix)]
        {
            use nix::sys::signal::{killpg, Signal};
            use nix::unistd::Pid;
            if let Ok(pgid) = i32::try_from(self.pid) {
                if pgid > 0 {
                    let _ = killpg(Pid::from_raw(pgid), Signal::SIGTERM);
                    let _ = self.wait_briefly(Duration::from_millis(300));
                    let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        {
            let pid_s = self.pid.to_string();
            let _ = Command::new("taskkill")
                .args(["/PID", pid_s.as_str(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .output();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ChromeProcessGuard {
    fn drop(&mut self) {
        if let Some(port) = self.cdp_port.take() {
            unregister_cdp_port(port);
        }
        self.terminate_group();
    }
}

#[derive(Debug, Default)]
struct RequestMethodTracker {
    next_seq: u64,
    methods: HashMap<String, (u64, String)>,
    order: VecDeque<(u64, String)>,
}

impl RequestMethodTracker {
    fn record(&mut self, request_id: &str, method: &str) {
        let method = method.trim();
        if method.is_empty() {
            return;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.methods
            .insert(request_id.to_owned(), (seq, method.to_owned()));
        self.order.push_back((seq, request_id.to_owned()));
        while self.methods.len() > MAX_PENDING_REQUEST_METHODS {
            let Some((oldest_seq, oldest_id)) = self.order.pop_front() else {
                break;
            };
            if self
                .methods
                .get(&oldest_id)
                .is_some_and(|(current_seq, _)| *current_seq == oldest_seq)
            {
                self.methods.remove(&oldest_id);
            }
        }
        self.compact_order_if_needed();
    }

    fn get(&self, request_id: &str) -> Option<&str> {
        self.methods
            .get(request_id)
            .map(|(_, method)| method.as_str())
    }

    fn remove(&mut self, request_id: &str) -> Option<String> {
        let removed = self.methods.remove(request_id).map(|(_, method)| method);
        if self.methods.is_empty() {
            self.order.clear();
        } else {
            self.compact_order_if_needed();
        }
        removed
    }

    fn compact_order_if_needed(&mut self) {
        if self.order.len() > MAX_PENDING_REQUEST_METHODS * 2 {
            self.order.retain(|(seq, id)| {
                self.methods
                    .get(id)
                    .is_some_and(|(current_seq, _)| current_seq == seq)
            });
        }
    }
}

struct TabSessionRef<'a> {
    session_id: &'a str,
    url: &'a mut String,
    document_seq: &'a mut u64,
    console: &'a mut Vec<ConsoleEntry>,
    network: &'a mut Vec<NetworkEntry>,
    in_flight: &'a mut HashSet<String>,
    request_methods: &'a mut RequestMethodTracker,
}

impl TabSessionRef<'_> {
    fn push_response(&mut self, req_id: Option<&str>, rtype: Option<&str>, resp: &Value) {
        let url = resp["url"].as_str().unwrap_or_default().to_owned();
        let status = resp["status"].as_u64().unwrap_or(0) as u16;
        let resource_type = rtype
            .filter(|s| !s.is_empty())
            .unwrap_or("other")
            .to_ascii_lowercase();
        let method = req_id
            .and_then(|id| self.request_methods.get(id))
            .unwrap_or("GET")
            .to_owned();
        if !url.is_empty() {
            self.network.push(NetworkEntry {
                method,
                url,
                status,
                resource_type,
                request_headers: Vec::new(),
            });
        }
    }

    fn ingest(&mut self, events: Vec<CdpEvent>) {
        for ev in events {
            if ev.session_id.as_deref() != Some(self.session_id) {
                continue;
            }
            match ev.method.as_str() {
                "Runtime.consoleAPICalled" => {
                    let raw_level = ev.params["type"].as_str().unwrap_or("info");
                    let level = match raw_level {
                        "error" | "assert" => "error",
                        "warning" => "warning",
                        _ => "info",
                    };
                    let text = ev.params["args"]
                        .as_array()
                        .map(|args| {
                            args.iter()
                                .filter_map(|a| {
                                    a.get("value")
                                        .and_then(|v| {
                                            v.as_str().map(str::to_owned).or_else(|| {
                                                if v.is_null() {
                                                    None
                                                } else {
                                                    Some(v.to_string())
                                                }
                                            })
                                        })
                                        .or_else(|| {
                                            a.get("description")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned)
                                        })
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    if !text.is_empty() {
                        self.console.push(ConsoleEntry {
                            level: level.to_owned(),
                            text,
                        });
                    }
                }
                "Runtime.exceptionThrown" => {
                    let details = &ev.params["exceptionDetails"];
                    let text = details["exception"]["description"]
                        .as_str()
                        .or_else(|| details["text"].as_str())
                        .unwrap_or("uncaught exception")
                        .to_owned();
                    self.console.push(ConsoleEntry {
                        level: "error".to_owned(),
                        text,
                    });
                }
                "Log.entryAdded" => {
                    let entry = &ev.params["entry"];
                    let level = entry["level"].as_str().unwrap_or("info");
                    let text = entry["text"].as_str().unwrap_or_default();
                    let url = entry["url"].as_str().unwrap_or_default();
                    // Ignore automatic browser /favicon.ico 404 probes on local dev servers.
                    let is_favicon_probe = url.ends_with("/favicon.ico") && text.contains("404");
                    if !text.is_empty() && !is_favicon_probe {
                        self.console.push(ConsoleEntry {
                            level: if level == "error" {
                                "error".to_owned()
                            } else {
                                level.to_owned()
                            },
                            text: text.to_owned(),
                        });
                    }
                }
                "Network.requestWillBeSent" => {
                    let rtype = ev.params["type"].as_str();
                    let req_id = ev.params["requestId"].as_str();
                    if let Some(redirect) =
                        ev.params.get("redirectResponse").filter(|v| v.is_object())
                    {
                        self.push_response(req_id, rtype, redirect);
                    }
                    if let Some(req_id) = req_id {
                        if !matches!(rtype.unwrap_or_default(), "WebSocket" | "EventSource") {
                            self.in_flight.insert(req_id.to_owned());
                        }
                        if let Some(method) = ev.params["request"]["method"].as_str() {
                            self.request_methods.record(req_id, method);
                        }
                    }
                }
                "Network.loadingFinished" => {
                    if let Some(req_id) = ev.params["requestId"].as_str() {
                        self.in_flight.remove(req_id);
                        self.request_methods.remove(req_id);
                    }
                }
                "Network.responseReceived" => {
                    self.push_response(
                        ev.params["requestId"].as_str(),
                        ev.params["type"].as_str(),
                        &ev.params["response"],
                    );
                }
                "Network.loadingFailed" => {
                    let method = ev.params["requestId"]
                        .as_str()
                        .and_then(|req_id| {
                            self.in_flight.remove(req_id);
                            self.request_methods.remove(req_id)
                        })
                        .unwrap_or_else(|| "GET".to_owned());
                    let err = ev.params["errorText"].as_str().unwrap_or("load failed");
                    let rtype = ev.params["type"]
                        .as_str()
                        .unwrap_or("other")
                        .to_ascii_lowercase();
                    self.network.push(NetworkEntry {
                        method,
                        url: format!("failed:{err}"),
                        status: 0,
                        resource_type: rtype,
                        request_headers: Vec::new(),
                    });
                }
                "Page.frameNavigated" if ev.params["frame"]["parentId"].is_null() => {
                    if let Some(u) = ev.params["frame"]["url"].as_str() {
                        if u != *self.url {
                            *self.url = u.to_owned();
                            *self.document_seq += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[derive(Debug)]
struct HeadlessTab {
    process: ChromeProcessGuard,
    cdp: CdpClient,
    session_id: String,
    target_id: String,
    url: String,
    document_seq: u64,
    viewport: Viewport,
    console: Vec<ConsoleEntry>,
    network: Vec<NetworkEntry>,
    in_flight: HashSet<String>,
}

impl HeadlessTab {
    fn ingest(&mut self, events: Vec<CdpEvent>) {
        TabSessionRef {
            session_id: &self.session_id,
            url: &mut self.url,
            document_seq: &mut self.document_seq,
            console: &mut self.console,
            network: &mut self.network,
            in_flight: &mut self.in_flight,
            request_methods: &mut self.process.request_methods,
        }
        .ingest(events);
    }

    fn drain_cdp(&mut self) {
        let events = self.cdp.drain_events(Duration::from_millis(20));
        self.ingest(events);
    }

    fn shutdown(mut self) {
        let _ = self.cdp.send_with_timeout(
            None,
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
            SHUTDOWN_CDP_TIMEOUT,
        );
        let _ = self
            .cdp
            .send_with_timeout(None, "Browser.close", json!({}), SHUTDOWN_CDP_TIMEOUT);
        // Give Browser.close a brief window to shut down helpers cleanly before group kill.
        let _ = self.process.wait_briefly(Duration::from_millis(250));
        // Dropping `self.process` kills the entire process group and reaps the child.
        drop(self.process);
    }
}

#[derive(Debug, Default)]
struct HeadlessState {
    next_tab: u64,
    tabs: HashMap<String, HeadlessTab>,
}

/// Headless Chromium backend implementing [`BrowserBackend`].
#[derive(Debug, Clone)]
pub struct HeadlessChromiumBackend {
    binary: Option<PathBuf>,
    state: Arc<Mutex<HeadlessState>>,
}

impl HeadlessChromiumBackend {
    /// Auto-detects an installed Chromium/Chrome executable.
    pub fn auto() -> Self {
        Self::with_binary(find_chromium_binary())
    }

    /// Creates a backend pinned to a specific executable (or `None` when unavailable).
    pub fn with_binary(binary: Option<PathBuf>) -> Self {
        HeadlessChromiumBackend {
            binary,
            state: Arc::new(Mutex::new(HeadlessState::default())),
        }
    }

    /// The resolved Chromium/Chrome executable path, if present on this host.
    pub fn binary(&self) -> Option<&Path> {
        self.binary.as_deref()
    }

    fn with_tab<T>(&self, tab: &str, f: impl FnOnce(&mut HeadlessTab) -> Result<T>) -> Result<T> {
        let mut st = lock(&self.state);
        let t = st
            .tabs
            .get_mut(tab)
            .ok_or_else(|| CuError::not_found("headless tab is closed"))?;
        f(t)
    }

    fn eval_in_tab(t: &mut HeadlessTab, expression: &str, await_promise: bool) -> Result<Value> {
        let res = t.cdp.send(
            Some(&t.session_id),
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": await_promise,
            }),
        )?;
        t.drain_cdp();
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("page script threw an exception");
            return Err(CuError::internal(format!("headless eval error: {msg}")));
        }
        Ok(res["result"]["value"].clone())
    }

    /// Bounded settle wait after navigation or user interaction:
    /// 1. waits for in-flight HTTP/fetch requests to go quiet (bounded);
    /// 2. waits for `document.readyState === 'complete'`, `document.fonts.ready`,
    ///    non-infinite CSS animations/transitions, and two animation frames.
    fn wait_for_settle(t: &mut HeadlessTab, max_wait: Duration) {
        let deadline = Instant::now() + max_wait;
        let mut quiet_since: Option<Instant> = None;
        loop {
            t.drain_cdp();
            if t.in_flight.is_empty() {
                let start = *quiet_since.get_or_insert_with(Instant::now);
                if start.elapsed() >= Duration::from_millis(80) {
                    break;
                }
            } else {
                quiet_since = None;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = Self::eval_in_tab(t, SETTLE_JS, true);
        t.drain_cdp();
    }
}

impl Drop for HeadlessState {
    fn drop(&mut self) {
        for (_, tab) in self.tabs.drain() {
            tab.shutdown();
        }
    }
}

enum StartupFailure {
    Exited { status: ExitStatus, stderr: String },
    TimedOut { stderr: String },
}

impl StartupFailure {
    fn into_error(self) -> CuError {
        match self {
            StartupFailure::Exited { status, stderr } => {
                let sandbox_failed = is_sandbox_launch_failure(&stderr);
                CuError::unavailable(format!(
                    "headless browser exited before opening CDP ({status})"
                ))
                .with_data(json!({
                    "browser_launch_failed": true,
                    "sandbox_failed": sandbox_failed,
                }))
            }
            StartupFailure::TimedOut { stderr } => {
                let sandbox_failed = is_sandbox_launch_failure(&stderr);
                let stderr_tail = crate::redact::scrub_text(stderr.trim());
                let stderr_tail: String = stderr_tail
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                let mut data = json!({
                    "browser_launch_failed": true,
                    "sandbox_failed": sandbox_failed,
                });
                if !stderr_tail.is_empty() {
                    data["stderr_tail"] = Value::String(stderr_tail);
                }
                CuError::unavailable("timed out waiting for headless browser DevToolsActivePort")
                    .with_data(data)
            }
        }
    }
}

fn spawn_and_wait_cdp(
    bin: &Path,
    profile_dir: &Path,
    viewport: Viewport,
) -> Result<(ChromeProcessGuard, CdpClient)> {
    let args = headless_launch_args(profile_dir, viewport);
    let mut guard = ChromeProcessGuard::spawn(bin, &args)?;
    match wait_and_connect_cdp(profile_dir, &mut guard) {
        Ok(cdp) => Ok((guard, cdp)),
        Err(first_failure) => {
            drop(guard);
            #[cfg(target_os = "linux")]
            {
                let allow_fallback = std::env::var(HEADLESS_ALLOW_NO_SANDBOX_ENV)
                    .ok()
                    .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
                // Only retry with `--no-sandbox` when Chromium actually exited with a recognized
                // sandbox error (NEVER on a startup timeout or unrelated crash).
                let should_retry_no_sandbox = allow_fallback
                    && matches!(
                        &first_failure,
                        StartupFailure::Exited { stderr, .. } if is_sandbox_launch_failure(stderr)
                    );
                if should_retry_no_sandbox {
                    let _ = std::fs::remove_file(profile_dir.join("DevToolsActivePort"));
                    let mut fallback_args = headless_launch_args(profile_dir, viewport);
                    if let Some(last) = fallback_args.pop() {
                        fallback_args.push("--no-sandbox".to_owned());
                        fallback_args.push(last);
                    }
                    let mut retry_guard = ChromeProcessGuard::spawn(bin, &fallback_args)?;
                    let cdp = wait_and_connect_cdp(profile_dir, &mut retry_guard)
                        .map_err(StartupFailure::into_error)?;
                    return Ok((retry_guard, cdp));
                }
            }
            Err(first_failure.into_error())
        }
    }
}

fn wait_and_connect_cdp(
    profile_dir: &Path,
    process: &mut ChromeProcessGuard,
) -> std::result::Result<CdpClient, StartupFailure> {
    let port_file = profile_dir.join("DevToolsActivePort");
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        if let Ok(raw) = std::fs::read_to_string(&port_file) {
            let mut lines = raw.lines();
            if let (Some(port_s), Some(ws_path)) = (lines.next(), lines.next()) {
                if let Ok(port) = port_s.trim().parse::<u16>() {
                    let path = ws_path.trim();
                    if port >= 1024 && path.starts_with('/') {
                        let ws_url = format!("ws://127.0.0.1:{port}{path}");
                        let remaining = deadline
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_secs(5))
                            .max(Duration::from_millis(250));
                        if let Ok(cdp) = CdpClient::connect(&ws_url, remaining) {
                            process.set_cdp_port(port);
                            return Ok(cdp);
                        }
                    }
                }
            }
        }
        if let Ok(Some(status)) = process.try_wait() {
            // Brief grace for the stderr reader thread to flush Chromium's exit diagnostic.
            std::thread::sleep(Duration::from_millis(40));
            return Err(StartupFailure::Exited {
                status,
                stderr: process.stderr_text(),
            });
        }
        if Instant::now() >= deadline {
            return Err(StartupFailure::TimedOut {
                stderr: process.stderr_text(),
            });
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != PNG_SIG {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

const SETTLE_JS: &str = r##"(async () => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const deadline = Date.now() + 2000;
  // Wait briefly for document.readyState === 'complete'.
  while (document.readyState !== 'complete' && Date.now() < deadline) {
    await sleep(25);
  }
  // Wait for web fonts (bounded so slow/broken fonts never stall).
  if (document.fonts && document.fonts.ready) {
    await Promise.race([document.fonts.ready.catch(() => {}), sleep(350)]);
  }
  // Wait for finite CSS transitions/animations (skip infinite spinners).
  if (typeof document.getAnimations === 'function') {
    const animDeadline = Math.min(deadline, Date.now() + 500);
    while (Date.now() < animDeadline) {
      const running = document.getAnimations().filter((a) => {
        if (a.playState !== 'running') return false;
        const timing = a.effect && typeof a.effect.getComputedTiming === 'function'
          ? a.effect.getComputedTiming()
          : null;
        return !timing || timing.iterations !== Infinity;
      });
      if (running.length === 0) break;
      await sleep(30);
    }
  }
  // Two animation frames for final layout & paint settle.
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  return true;
})()"##;

const SNAPSHOT_JS: &str = r##"(() => {
  const sel = 'button, a[href], input:not([type="hidden"]), select, textarea, [role="button"], [role="link"], [role="textbox"], [role="combobox"], [role="checkbox"], [role="radio"]';
  const nodes = [];
  let idx = 0;
  for (const el of Array.from(document.querySelectorAll(sel)).slice(0, 200)) {
    const st = window.getComputedStyle(el);
    if (st.display === 'none') continue;
    idx += 1;
    const nodeId = 'n' + idx;
    el.setAttribute('data-tamma-node', nodeId);
    const tag = el.tagName.toLowerCase();
    const role = el.getAttribute('role') || (
      tag === 'a' ? 'link' :
      tag === 'button' ? 'button' :
      tag === 'select' ? 'combobox' :
      tag === 'textarea' ? 'textbox' :
      tag === 'input' ? (
        el.type === 'checkbox' ? 'checkbox' :
        el.type === 'radio' ? 'radio' :
        (el.type === 'submit' || el.type === 'button') ? 'button' : 'textbox'
      ) : tag
    );
    let labelText = '';
    if (el.id) {
      const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
      if (lbl) labelText = (lbl.innerText || lbl.textContent || '').trim();
    }
    const name = (
      el.getAttribute('aria-label') ||
      labelText ||
      el.innerText ||
      el.textContent ||
      el.getAttribute('placeholder') ||
      el.getAttribute('title') ||
      el.getAttribute('name') ||
      ''
    ).trim().slice(0, 160);
    const value = (tag === 'input' || tag === 'textarea' || tag === 'select')
      ? String(el.value ?? '')
      : null;
    nodes.push({
      node_id: nodeId,
      role,
      name,
      value,
      input_type: tag === 'input' ? (el.getAttribute('type') || 'text') : null,
      autocomplete: el.getAttribute('autocomplete') || null,
      field_name: (el.getAttribute('name') || el.id || name).toLowerCase(),
    });
  }
  return nodes;
})()"##;

fn attach_new_target(cdp: &mut CdpClient) -> Result<(String, String)> {
    let created = cdp.send(None, "Target.createTarget", json!({"url": "about:blank"}))?;
    let target_id = created["targetId"]
        .as_str()
        .ok_or_else(|| CuError::internal("CDP Target.createTarget missing targetId"))?
        .to_owned();
    let attached = cdp.send(
        None,
        "Target.attachToTarget",
        json!({"targetId": target_id, "flatten": true}),
    )?;
    let session_id = attached["sessionId"]
        .as_str()
        .ok_or_else(|| CuError::internal("CDP Target.attachToTarget missing sessionId"))?
        .to_owned();
    Ok((target_id, session_id))
}

impl BrowserBackend for HeadlessChromiumBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::HeadlessChromium
    }

    fn capabilities(&self) -> BackendCapabilities {
        let available = self.binary.as_ref().is_some_and(|p| p.is_file());
        BackendCapabilities {
            backend: BackendKind::HeadlessChromium,
            available,
            headless: true,
            reason: (!available).then(|| {
                "no Chromium-based browser binary was found for headless execution".to_owned()
            }),
            supported: if available {
                vec![
                    PreviewOp::Navigate,
                    PreviewOp::Snapshot,
                    PreviewOp::Click,
                    PreviewOp::Type,
                    PreviewOp::Select,
                    PreviewOp::Screenshot,
                    PreviewOp::Console,
                    PreviewOp::Network,
                    PreviewOp::Viewport,
                    PreviewOp::Appearance,
                ]
            } else {
                Vec::new()
            },
            persistent_profiles: false,
            passkeys: PasskeySupport::Unsupported,
        }
    }

    fn open_tab(&self, target: TabTarget<'_>) -> Result<String> {
        let bin = self
            .binary
            .as_ref()
            .filter(|p| p.is_file())
            .ok_or_else(|| {
                CuError::unavailable(
                    "no Chromium-based browser binary was found for headless execution",
                )
            })?;
        let profile = match target {
            TabTarget::Profile(h) => h,
            TabTarget::External { .. } => {
                return Err(CuError::invalid(
                    "headless browser sessions never attach to an external tab",
                ));
            }
        };
        if profile.kind != ProfileKind::Ephemeral {
            return Err(CuError::invalid(
                "headless browser sessions require an ephemeral profile",
            ));
        }

        let viewport = DEFAULT_VIEWPORT;
        // `process` is a Drop guard: any `?` below terminates the whole Chromium process group.
        let (process, mut cdp) = spawn_and_wait_cdp(bin, &profile.dir, viewport)?;

        let (target_id, session_id) = attach_new_target(&mut cdp)?;
        cdp.send(Some(&session_id), "Page.enable", json!({}))?;
        cdp.send(Some(&session_id), "Runtime.enable", json!({}))?;
        cdp.send(Some(&session_id), "Log.enable", json!({}))?;
        cdp.send(Some(&session_id), "Network.enable", json!({}))?;
        cdp.send(
            Some(&session_id),
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": viewport.width,
                "height": viewport.height,
                "deviceScaleFactor": viewport.scale_factor,
                "mobile": viewport.mobile,
            }),
        )?;

        let mut st = lock(&self.state);
        st.next_tab += 1;
        let tab_id = format!("headless-tab-{}", st.next_tab);
        st.tabs.insert(
            tab_id.clone(),
            HeadlessTab {
                process,
                cdp,
                session_id,
                target_id,
                url: "about:blank".to_owned(),
                document_seq: 1,
                viewport,
                console: Vec::new(),
                network: Vec::new(),
                in_flight: HashSet::new(),
            },
        );
        Ok(tab_id)
    }

    fn close_tab(&self, tab: &str) {
        if let Some(t) = lock(&self.state).tabs.remove(tab) {
            t.shutdown();
        }
    }

    fn document(&self, tab: &str) -> Result<DocumentInfo> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(DocumentInfo {
                url: t.url.clone(),
                document_id: format!("{tab}#doc{}", t.document_seq),
                origin: origin_of(&t.url),
            })
        })
    }

    fn navigate(&self, tab: &str, url: &str) -> Result<DocumentInfo> {
        self.with_tab(tab, |t| {
            t.console.clear();
            t.network.clear();
            t.in_flight.clear();
            // Do not clear `t.process.request_methods`: an in-flight request (e.g. a POST
            // spanning a same-document `#fragment` navigation) still needs its original method
            // when `Network.responseReceived` / `Network.loadingFailed` arrives afterwards.
            // Entries are retired on `Network.loadingFinished`, `Network.loadingFailed`, and
            // bounded FIFO eviction.
            let nav = t
                .cdp
                .send(Some(&t.session_id), "Page.navigate", json!({"url": url}))?;
            if let Some(err_text) = nav.get("errorText").and_then(Value::as_str) {
                return Err(CuError::unavailable(format!(
                    "navigation failed: {err_text}"
                )));
            }
            // Same-document navigations (e.g. `#hash` fragment changes) omit `loaderId` in CDP
            // and never emit `Page.loadEventFired`; skip the full load wait when it is absent.
            let has_loader_id = nav
                .get("loaderId")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if has_loader_id {
                let (loaded, events) =
                    t.cdp
                        .wait_for_event(&t.session_id, "Page.loadEventFired", NAV_TIMEOUT);
                t.ingest(events);
                if !loaded {
                    // Fallback: verify readyState in case load fired synchronously before wait.
                    let ready = Self::eval_in_tab(t, "document.readyState", false)?;
                    if ready.as_str() != Some("complete") && ready.as_str() != Some("interactive") {
                        return Err(CuError::unavailable(format!(
                            "page load timed out for {}",
                            crate::redact::strip_url_credentials(url)
                        )));
                    }
                }
            }
            Self::wait_for_settle(t, Duration::from_millis(1500));
            let current_url = Self::eval_in_tab(t, "window.location.href", false)?
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| url.to_owned());
            t.url = current_url;
            t.document_seq += 1;
            Ok(DocumentInfo {
                url: t.url.clone(),
                document_id: format!("{tab}#doc{}", t.document_seq),
                origin: origin_of(&t.url),
            })
        })
    }

    fn snapshot(&self, tab: &str) -> Result<Vec<DomNode>> {
        self.with_tab(tab, |t| {
            let val = Self::eval_in_tab(t, SNAPSHOT_JS, false)?;
            let arr = val.as_array().cloned().unwrap_or_default();
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(DomNode {
                    node_id: item["node_id"].as_str().unwrap_or_default().to_owned(),
                    role: item["role"].as_str().unwrap_or("generic").to_owned(),
                    name: item["name"].as_str().unwrap_or_default().to_owned(),
                    value: item["value"].as_str().map(str::to_owned),
                    input_type: item["input_type"].as_str().map(str::to_owned),
                    autocomplete: item["autocomplete"].as_str().map(str::to_owned),
                    field_name: item["field_name"].as_str().unwrap_or_default().to_owned(),
                });
            }
            Ok(out)
        })
    }

    fn click(&self, tab: &str, node: &str) -> Result<()> {
        let node_json =
            serde_json::to_string(node).map_err(|_| CuError::invalid("invalid node identifier"))?;
        let script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                el.scrollIntoView({{ block: 'center', inline: 'center' }});
                el.focus();
                el.click();
                return {{ ok: true }};
            }})()"#
        );
        self.with_tab(tab, |t| {
            let res = Self::eval_in_tab(t, &script, false)?;
            if res["ok"] != true {
                return Err(CuError::not_found(
                    res["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            Self::wait_for_settle(t, Duration::from_millis(1500));
            if let Ok(href_val) = Self::eval_in_tab(t, "window.location.href", false) {
                if let Some(href) = href_val.as_str() {
                    if href != t.url {
                        t.url = href.to_owned();
                        t.document_seq += 1;
                    }
                }
            }
            t.drain_cdp();
            Ok(())
        })
    }

    fn type_text(&self, tab: &str, node: &str, text: &str) -> Result<()> {
        let node_json =
            serde_json::to_string(node).map_err(|_| CuError::invalid("invalid node identifier"))?;
        let text_json =
            serde_json::to_string(text).map_err(|_| CuError::invalid("invalid input text"))?;
        // Step 1: focus & select existing text so CDP Input.insertText replaces it natively
        // (working transparently with React/Vue/Svelte controlled inputs and native inputs).
        let prep_script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                const tag = el.tagName.toLowerCase();
                if (tag === 'select') return {{ ok: true, is_select: true }};
                el.scrollIntoView({{ block: 'center', inline: 'center' }});
                el.focus();
                const isInput = tag === 'input' || tag === 'textarea';
                const hadValue = isInput ? String(el.value ?? '').length > 0 : (el.textContent || '').length > 0;
                if (isInput && typeof el.select === 'function') {{
                    try {{ el.select(); }} catch (_e) {{}}
                }} else if (el.isContentEditable) {{
                    const range = document.createRange();
                    range.selectNodeContents(el);
                    const sel = window.getSelection();
                    if (sel) {{ sel.removeAllRanges(); sel.addRange(range); }}
                }}
                const inputType = tag === 'input' ? (el.getAttribute('type') || 'text').toLowerCase() : '';
                const supportsInsertText = tag === 'textarea' || el.isContentEditable || (
                    tag === 'input' && !['date', 'datetime-local', 'month', 'week', 'time', 'color', 'range'].includes(inputType)
                );
                return {{ ok: true, is_select: false, supports_insert_text: supportsInsertText, had_value: hadValue }};
            }})()"#
        );

        let is_select = self.with_tab(tab, |t| {
            let prep = Self::eval_in_tab(t, &prep_script, false)?;
            if prep["ok"] != true {
                return Err(CuError::not_found(
                    prep["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            if prep["is_select"] == true {
                return Ok(true);
            }
            if prep["supports_insert_text"] == true {
                if text.is_empty() {
                    if prep["had_value"] == true {
                        let _ = t.cdp.send(
                            Some(&t.session_id),
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "rawKeyDown",
                                "key": "Backspace",
                                "code": "Backspace",
                                "windowsVirtualKeyCode": 8,
                            }),
                        );
                        let _ = t.cdp.send(
                            Some(&t.session_id),
                            "Input.dispatchKeyEvent",
                            json!({
                                "type": "keyUp",
                                "key": "Backspace",
                                "code": "Backspace",
                                "windowsVirtualKeyCode": 8,
                            }),
                        );
                    }
                } else {
                    t.cdp.send(
                        Some(&t.session_id),
                        "Input.insertText",
                        json!({"text": text}),
                    )?;
                }
            }

            // Step 2: verify value and fall back to the native prototype setter (bypassing
            // React's instance-level value tracker) if needed, then fire change.
            let finalize_script = format!(
                r#"(() => {{
                    const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                    if (!el) return {{ ok: false, reason: 'element not found' }};
                    const tag = el.tagName.toLowerCase();
                    const desired = {text_json};
                    if (tag === 'input' || tag === 'textarea') {{
                        if (el.value !== desired) {{
                            const prev = el.value;
                            const proto = tag === 'textarea'
                                ? window.HTMLTextAreaElement.prototype
                                : window.HTMLInputElement.prototype;
                            const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                            if (desc && typeof desc.set === 'function') {{
                                desc.set.call(el, desired);
                            }} else {{
                                el.value = desired;
                            }}
                            if (el._valueTracker && typeof el._valueTracker.setValue === 'function') {{
                                el._valueTracker.setValue(prev);
                            }}
                            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                        }}
                    }}
                    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    return {{ ok: true }};
                }})()"#
            );
            let fin = Self::eval_in_tab(t, &finalize_script, false)?;
            if fin["ok"] != true {
                return Err(CuError::not_found(
                    fin["reason"].as_str().unwrap_or("element not found"),
                ));
            }
            Self::wait_for_settle(t, Duration::from_millis(800));
            Ok(false)
        })?;

        if is_select {
            return self.select(tab, node, text);
        }
        Ok(())
    }

    fn select(&self, tab: &str, node: &str, value: &str) -> Result<()> {
        let node_json =
            serde_json::to_string(node).map_err(|_| CuError::invalid("invalid node identifier"))?;
        let value_json =
            serde_json::to_string(value).map_err(|_| CuError::invalid("invalid select value"))?;
        let script = format!(
            r#"(() => {{
                const el = document.querySelector('[data-tamma-node=' + JSON.stringify({node_json}) + ']');
                if (!el) return {{ ok: false, reason: 'element not found' }};
                if (el.tagName.toLowerCase() !== 'select') return {{ ok: false, not_select: true }};
                const target = {value_json};
                const lower = target.toLowerCase();
                const opts = Array.from(el.options || []);
                const match = opts.find((o) => o.value === target)
                    || opts.find((o) => (o.textContent || '').trim() === target)
                    || opts.find((o) => o.value.toLowerCase() === lower || (o.textContent || '').trim().toLowerCase() === lower);
                if (!match) return {{ ok: false, reason: 'option not found' }};
                const prev = el.value;
                el.focus();
                const desc = Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value');
                if (desc && typeof desc.set === 'function') {{
                    desc.set.call(el, match.value);
                }} else {{
                    el.value = match.value;
                }}
                if (el._valueTracker && typeof el._valueTracker.setValue === 'function') {{
                    el._valueTracker.setValue(prev);
                }}
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return {{ ok: true }};
            }})()"#
        );
        let fallback_to_type = self.with_tab(tab, |t| {
            let res = Self::eval_in_tab(t, &script, false)?;
            if res["not_select"] == true {
                return Ok(true);
            }
            if res["ok"] != true {
                return Err(CuError::not_found(
                    res["reason"].as_str().unwrap_or("option not found"),
                ));
            }
            Self::wait_for_settle(t, Duration::from_millis(800));
            Ok(false)
        })?;
        if fallback_to_type {
            return self.type_text(tab, node, value);
        }
        Ok(())
    }

    fn screenshot(&self, tab: &str) -> Result<ScreenshotInfo> {
        self.capture_screenshot_png(tab).map(|c| c.info)
    }

    fn capture_screenshot_png(&self, tab: &str) -> Result<ScreenshotCapture> {
        self.with_tab(tab, |t| {
            let res = t.cdp.send(
                Some(&t.session_id),
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                }),
            )?;
            let b64 = res["data"]
                .as_str()
                .ok_or_else(|| CuError::internal("CDP screenshot missing data"))?;
            let png_bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| CuError::internal(format!("invalid screenshot base64: {e}")))?;
            let (width, height) = png_dimensions(&png_bytes).unwrap_or((
                t.viewport.width * t.viewport.scale_factor,
                t.viewport.height * t.viewport.scale_factor,
            ));
            let digest = hex::encode(Sha256::digest(&png_bytes));
            let info = ScreenshotInfo {
                width,
                height,
                bytes: png_bytes.len(),
                digest,
            };
            Ok(ScreenshotCapture { info, png_bytes })
        })
    }

    fn evaluate_json(&self, tab: &str, script: &str) -> Result<Value> {
        self.with_tab(tab, |t| Self::eval_in_tab(t, script, true))
    }

    fn console(&self, tab: &str) -> Result<Vec<ConsoleEntry>> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(t.console.clone())
        })
    }

    fn network(&self, tab: &str) -> Result<Vec<NetworkEntry>> {
        self.with_tab(tab, |t| {
            t.drain_cdp();
            Ok(t.network.clone())
        })
    }

    fn set_viewport(&self, tab: &str, v: &Viewport) -> Result<()> {
        self.with_tab(tab, |t| {
            t.cdp.send(
                Some(&t.session_id),
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": v.width,
                    "height": v.height,
                    "deviceScaleFactor": v.scale_factor,
                    "mobile": v.mobile,
                }),
            )?;
            t.viewport = *v;
            Ok(())
        })
    }

    fn set_appearance(&self, tab: &str, a: Appearance) -> Result<()> {
        let value = match a {
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            Appearance::System => "",
        };
        self.with_tab(tab, |t| {
            t.cdp.send(
                Some(&t.session_id),
                "Emulation.setEmulatedMedia",
                json!({
                    "features": [{"name": "prefers-color-scheme", "value": value}]
                }),
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_are_strictly_headless_loopback_ephemeral_and_sandboxed() {
        let profile = Path::new("/tmp/tamma-ephemeral-test");
        let args = headless_launch_args(profile, DEFAULT_VIEWPORT);
        assert!(
            args.iter().any(|a| a == "--headless=new"),
            "must launch with --headless=new (no visible window): {args:?}"
        );
        assert!(
            args.iter()
                .any(|a| a == "--remote-debugging-address=127.0.0.1"),
            "must bind CDP to loopback only"
        );
        assert!(
            args.iter().any(|a| a == "--remote-debugging-port=0"),
            "must use ephemeral port"
        );
        assert!(
            args.iter()
                .any(|a| a == &format!("--user-data-dir={}", profile.display())),
            "must isolate profile directory"
        );
        assert!(
            !args.iter().any(|a| a == "--no-sandbox"),
            "sandbox must stay enabled by default: {args:?}"
        );
    }

    #[test]
    fn unavailable_backend_reports_honestly_and_stays_headless() {
        let backend = HeadlessChromiumBackend::with_binary(None);
        let caps = backend.capabilities();
        assert_eq!(caps.backend, BackendKind::HeadlessChromium);
        assert!(!caps.available);
        assert!(caps.headless);
        assert!(!caps.persistent_profiles);
        assert!(caps.reason.is_some());
    }

    #[test]
    fn network_log_preserves_request_method_across_responses_redirects_and_failures() {
        let mut url = "about:blank".to_owned();
        let mut document_seq = 0;
        let mut console = Vec::new();
        let mut network = Vec::new();
        let mut in_flight = HashSet::new();
        let mut request_methods = RequestMethodTracker::default();

        let event = |method: &str, params: Value| CdpEvent {
            session_id: Some("session".to_owned()),
            method: method.to_owned(),
            params,
        };

        TabSessionRef {
            session_id: "session",
            url: &mut url,
            document_seq: &mut document_seq,
            console: &mut console,
            network: &mut network,
            in_flight: &mut in_flight,
            request_methods: &mut request_methods,
        }
        .ingest(vec![
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "form", "type": "Fetch", "request": {"method": "POST", "url": "https://fixture.invalid/form"}}),
            ),
            event(
                "Network.responseReceived",
                json!({"requestId": "form", "type": "Fetch", "response": {"url": "https://fixture.invalid/form", "status": 201}}),
            ),
            event("Network.loadingFinished", json!({"requestId": "form"})),
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "patch", "type": "XHR", "request": {"method": "PATCH", "url": "https://fixture.invalid/item"}}),
            ),
            event(
                "Network.responseReceived",
                json!({"requestId": "patch", "type": "XHR", "response": {"url": "https://fixture.invalid/item", "status": 200}}),
            ),
            event("Network.loadingFinished", json!({"requestId": "patch"})),
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "redir", "type": "Document", "request": {"method": "POST", "url": "https://fixture.invalid/submit"}}),
            ),
            event(
                "Network.requestWillBeSent",
                json!({
                    "requestId": "redir",
                    "type": "Document",
                    "request": {"method": "GET", "url": "https://fixture.invalid/done"},
                    "redirectResponse": {"url": "https://fixture.invalid/submit", "status": 303}
                }),
            ),
            event(
                "Network.responseReceived",
                json!({"requestId": "redir", "type": "Document", "response": {"url": "https://fixture.invalid/done", "status": 200}}),
            ),
            event("Network.loadingFinished", json!({"requestId": "redir"})),
            event(
                "Network.requestWillBeSent",
                json!({"requestId": "del", "type": "Fetch", "request": {"method": "DELETE", "url": "https://fixture.invalid/item"}}),
            ),
            event(
                "Network.loadingFailed",
                json!({"requestId": "del", "type": "Fetch", "errorText": "net::ERR_FAILED"}),
            ),
            event(
                "Network.responseReceived",
                json!({"type": "Document", "response": {"url": "https://fixture.invalid/unknown", "status": 200}}),
            ),
        ]);

        let summary: Vec<(&str, &str, u16)> = network
            .iter()
            .map(|e| (e.method.as_str(), e.url.as_str(), e.status))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("POST", "https://fixture.invalid/form", 201),
                ("PATCH", "https://fixture.invalid/item", 200),
                ("POST", "https://fixture.invalid/submit", 303),
                ("GET", "https://fixture.invalid/done", 200),
                ("DELETE", "failed:net::ERR_FAILED", 0),
                ("GET", "https://fixture.invalid/unknown", 200),
            ]
        );
        assert!(in_flight.is_empty());
        assert!(request_methods.methods.is_empty());
        assert!(request_methods.order.is_empty());
    }

    #[test]
    fn in_flight_post_preserves_method_across_fragment_navigation() {
        use std::io::Write as _;
        use std::net::TcpListener;

        fn read_ws_command(sock: &mut std::net::TcpStream) -> Option<Value> {
            let mut header = [0u8; 2];
            if sock.read_exact(&mut header).is_err() {
                return None;
            }
            assert_eq!(header[0], 0x81);
            let len = match header[1] & 0x7f {
                126 => {
                    let mut b = [0u8; 2];
                    sock.read_exact(&mut b).ok()?;
                    usize::from(u16::from_be_bytes(b))
                }
                127 => panic!("unexpected 64-bit test frame"),
                n => usize::from(n),
            };
            let mut mask = [0u8; 4];
            sock.read_exact(&mut mask).ok()?;
            let mut body = vec![0u8; len];
            sock.read_exact(&mut body).ok()?;
            for (i, b) in body.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            serde_json::from_slice(&body).ok()
        }

        fn send_ws_json(sock: &mut std::net::TcpStream, msg: &Value) {
            let bytes = serde_json::to_vec(msg).unwrap();
            let mut frame = vec![0x81];
            if bytes.len() < 126 {
                frame.push(bytes.len() as u8);
            } else {
                frame.push(126);
                frame.extend_from_slice(&u16::try_from(bytes.len()).unwrap().to_be_bytes());
            }
            frame.extend_from_slice(&bytes);
            sock.write_all(&frame).unwrap();
            sock.flush().unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut handshake = Vec::new();
            let mut chunk = [0u8; 256];
            while !handshake.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut chunk).unwrap();
                assert!(n > 0);
                handshake.extend_from_slice(&chunk[..n]);
            }
            sock.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            )
            .unwrap();
            sock.flush().unwrap();

            while let Some(req) = read_ws_command(&mut sock) {
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap();
                match method {
                    "Page.navigate" => {
                        // Same-document `#fragment` navigation omits `loaderId`.
                        send_ws_json(&mut sock, &json!({"id": id, "result": {}}));
                        // In-flight POST started before `navigate` finishes afterwards.
                        send_ws_json(
                            &mut sock,
                            &json!({
                                "method": "Network.responseReceived",
                                "sessionId": "session",
                                "params": {
                                    "requestId": "inflight-save",
                                    "type": "Fetch",
                                    "response": {"url": "https://fixture.invalid/api/save", "status": 200}
                                }
                            }),
                        );
                        send_ws_json(
                            &mut sock,
                            &json!({
                                "method": "Network.loadingFinished",
                                "sessionId": "session",
                                "params": {"requestId": "inflight-save"}
                            }),
                        );
                    }
                    "Runtime.evaluate" => {
                        send_ws_json(
                            &mut sock,
                            &json!({
                                "id": id,
                                "result": {"result": {"value": "https://fixture.invalid/app#saved"}}
                            }),
                        );
                    }
                    "Browser.close" => {
                        send_ws_json(&mut sock, &json!({"id": id, "result": {}}));
                        break;
                    }
                    _ => {
                        send_ws_json(&mut sock, &json!({"id": id, "result": {}}));
                    }
                }
            }
        });

        let cdp = CdpClient::connect(
            &format!("ws://127.0.0.1:{port}/devtools"),
            Duration::from_secs(2),
        )
        .unwrap();
        let exe = std::env::current_exe().unwrap();
        let process = ChromeProcessGuard::spawn(&exe, &["--list".to_owned()]).unwrap();
        let backend = HeadlessChromiumBackend::with_binary(None);
        // Construct `HeadlessTab` with its exact 10 fields (matching protocol test fixtures).
        let mut tab = HeadlessTab {
            process,
            cdp,
            session_id: "session".to_owned(),
            target_id: "target".to_owned(),
            url: "https://fixture.invalid/app".to_owned(),
            document_seq: 1,
            viewport: DEFAULT_VIEWPORT,
            console: Vec::new(),
            network: Vec::new(),
            in_flight: HashSet::new(),
        };
        tab.ingest(vec![CdpEvent {
            session_id: Some("session".to_owned()),
            method: "Network.requestWillBeSent".to_owned(),
            params: json!({
                "requestId": "inflight-save",
                "type": "Fetch",
                "request": {"method": "POST", "url": "https://fixture.invalid/api/save"}
            }),
        }]);
        lock(&backend.state).tabs.insert("tab".to_owned(), tab);

        let doc = backend
            .navigate("tab", "https://fixture.invalid/app#saved")
            .unwrap();
        assert_eq!(doc.url, "https://fixture.invalid/app#saved");

        let log = backend.network("tab").unwrap();
        let summary: Vec<(&str, &str, u16)> = log
            .iter()
            .map(|e| (e.method.as_str(), e.url.as_str(), e.status))
            .collect();
        assert_eq!(
            summary,
            vec![("POST", "https://fixture.invalid/api/save", 200)]
        );
        backend
            .with_tab("tab", |t| {
                assert!(t.process.request_methods.methods.is_empty());
                assert!(t.process.request_methods.order.is_empty());
                Ok(())
            })
            .unwrap();

        backend.close_tab("tab");
        server.join().unwrap();
    }

    #[test]
    fn request_method_tracker_skips_stale_evictions_and_compacts_queue() {
        let mut tracker = RequestMethodTracker::default();
        tracker.record("ignored", "   ");
        assert_eq!(tracker.get("ignored"), None);

        // Fill tracker to exact capacity with `"live"` as the oldest entry at the front of `order`.
        tracker.record("live", "POST");
        for i in 0..(MAX_PENDING_REQUEST_METHODS - 1) {
            tracker.record(&format!("req-{i}"), "GET");
        }
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS);

        // Overwrite `"live"` at capacity: its old sequence stays at the front of `order` as a stale
        // entry while its new sequence sits at the back.
        tracker.record("live", "PUT");
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS + 1);

        // Inserting one more distinct ID triggers eviction: the stale front entry for `"live"` must
        // be skipped so `"live"` survives and `"req-0"` (the true oldest live ID) is evicted.
        tracker.record("evictor", "DELETE");
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.get("live"), Some("PUT"));
        assert_eq!(tracker.get("req-0"), None);
        assert_eq!(tracker.get("req-1"), Some("GET"));
        assert_eq!(tracker.get("evictor"), Some("DELETE"));

        // Churn `"live"` up to the compaction threshold (`MAX_PENDING_REQUEST_METHODS * 2`) and
        // then one step past it so queue compaction genuinely runs and strips all stale entries.
        let before_threshold = MAX_PENDING_REQUEST_METHODS * 2 - tracker.order.len();
        for i in 0..before_threshold {
            let method = if i % 2 == 0 { "PATCH" } else { "PUT" };
            tracker.record("live", method);
        }
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS * 2);

        tracker.record("live", "POST");
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.order.len(), MAX_PENDING_REQUEST_METHODS);
        assert_eq!(tracker.get("live"), Some("POST"));
        assert_eq!(tracker.get("evictor"), Some("DELETE"));
        assert_eq!(tracker.remove("live").as_deref(), Some("POST"));
        assert_eq!(tracker.methods.len(), MAX_PENDING_REQUEST_METHODS - 1);
    }

    #[test]
    fn sandbox_launch_failure_matcher_discriminates_sandbox_errors() {
        assert!(is_sandbox_launch_failure(
            "[0101/000000.000:FATAL:zygote_host_impl_linux.cc(127)] No usable sandbox!"
        ));
        assert!(is_sandbox_launch_failure(
            "Failed to move to new namespace: PID namespaces supported, Network namespace supported, but failed: errno = Operation not permitted"
        ));
        assert!(is_sandbox_launch_failure(
            "The SUID sandbox helper binary was found, but is not configured correctly."
        ));
        assert!(is_sandbox_launch_failure(
            "AppArmor denied user namespace creation"
        ));
        assert!(!is_sandbox_launch_failure(""));
        assert!(!is_sandbox_launch_failure(
            "ERROR:browser_main_loop.cc: segmentation fault"
        ));
        assert!(!is_sandbox_launch_failure("timed out waiting for DevTools"));
    }
}

#[cfg(all(test, unix))]
mod protocol_tests;

#[cfg(test)]
mod process_tests;
