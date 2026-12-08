//! A small synchronous Model Context Protocol client over stdio (JSON-RPC 2.0, one message per
//! line).
//!
//! Tamma uses it in two places, both owned by Tamma and never by a harness:
//!
//! * `tammad` runs the person's added stdio MCP servers with it ([`StdioMcpClient`]); the
//!   server's command, arguments and environment (credential slots included) reach only that
//!   child process, never a harness.
//! * The direct HTTP API driver hosts the model's tool loop itself and reaches Tamma's own
//!   `tamma` MCP server through it ([`ToolHost`]).
//!
//! Every read is bounded: one line at most [`StdioLimits::max_line`] bytes, every request a
//! deadline, at most [`StdioLimits::max_tools`] tools. A line that is not JSON is skipped (some
//! servers log to stdout). The child runs in a process group of its own (Unix) and the whole
//! group is stopped and reaped when the client is dropped.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

/// The protocol revision this client asks for.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The action a server start is recorded as (`ACT.PROCESS.STARTED`).
pub const START_ACTION: &str = "mcp.server.start";

/// Environment variables a stdio server inherits from Tamma's own process: enough for a
/// launcher such as `npx` or `uvx` to find itself and a home folder, nothing else.
pub const INHERITED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "APPDATA",
    "LOCALAPPDATA",
    "USERPROFILE",
    "PROGRAMDATA",
    "ProgramFiles",
    "ProgramFiles(x86)",
];

/// Bounds on one stdio session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdioLimits {
    /// `initialize` and `tools/list`.
    pub start_timeout: Duration,
    /// One `tools/call`.
    pub call_timeout: Duration,
    /// The longest line read from the server.
    pub max_line: usize,
    /// The most tools kept from `tools/list`.
    pub max_tools: usize,
}

impl Default for StdioLimits {
    fn default() -> Self {
        StdioLimits {
            start_timeout: Duration::from_secs(30),
            call_timeout: Duration::from_secs(120),
            max_line: 4 * 1024 * 1024,
            max_tools: 512,
        }
    }
}

/// How to start one stdio server. `Debug` names the program and the environment's keys only.
#[derive(Clone, Default)]
pub struct StdioLaunch {
    pub command: String,
    pub args: Vec<String>,
    /// The server's own environment, values included. Passed to the child only.
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
}

impl std::fmt::Debug for StdioLaunch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioLaunch")
            .field("command", &self.command)
            .field("args", &self.args.len())
            .field("env_keys", &self.env.keys())
            .finish_non_exhaustive()
    }
}

/// One tool a server lists.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// `readOnlyHint`, `destructiveHint`, ... as the server gave them (untrusted).
    pub annotations: Value,
}

/// What `tools/call` returned.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolResult {
    /// The `content` array.
    pub content: Value,
    pub structured: Option<Value>,
    pub is_error: bool,
}

impl McpToolResult {
    /// The text items joined, with a short note for each item that is not text.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for item in self.content.as_array().into_iter().flatten() {
            if !out.is_empty() {
                out.push('\n');
            }
            match item.get("type").and_then(Value::as_str) {
                Some("text") => out.push_str(item["text"].as_str().unwrap_or_default()),
                Some(kind) => out.push_str(&format!("[{kind} content omitted]")),
                None => {}
            }
        }
        if out.is_empty() {
            if let Some(s) = &self.structured {
                out = s.to_string();
            }
        }
        out
    }

    /// A result made of one text item.
    pub fn from_text(text: impl Into<String>, is_error: bool) -> Self {
        McpToolResult {
            content: json!([{"type": "text", "text": text.into()}]),
            structured: None,
            is_error,
        }
    }
}

/// Why a call to a server failed. Never carries the server's command or environment.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpClientError {
    #[error("the MCP server could not be started ({0})")]
    Spawn(String),
    #[error("the MCP server did not answer in time")]
    Timeout,
    #[error("the call was cancelled")]
    Cancelled,
    #[error("the MCP server closed the connection")]
    Closed,
    #[error("the MCP server sent a message larger than the limit")]
    TooLarge,
    #[error("the MCP server answered with something that is not MCP ({0})")]
    Protocol(String),
    #[error("the MCP server refused the request ({code}: {message})")]
    Rpc { code: i64, message: String },
}

impl McpClientError {
    /// Whether the session can still be used after this error.
    pub fn session_usable(&self) -> bool {
        matches!(self, McpClientError::Rpc { .. })
    }
}

/// A source of tools: a live MCP session, or a test double.
pub trait ToolHost: Send {
    fn tools(&mut self) -> Result<Vec<McpTool>, McpClientError>;
    fn call(&mut self, name: &str, arguments: &Value) -> Result<McpToolResult, McpClientError>;
    /// [`ToolHost::call`] that gives up with [`McpClientError::Cancelled`] soon after
    /// `cancelled` turns true. The default only checks before the call.
    fn call_cancellable(
        &mut self,
        name: &str,
        arguments: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<McpToolResult, McpClientError> {
        if cancelled() {
            return Err(McpClientError::Cancelled);
        }
        self.call(name, arguments)
    }
}

/// How often a waiting request checks whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(50);

enum Incoming {
    Message(Value),
    TooLarge,
    Eof,
}

/// A running stdio MCP server and its session.
pub struct StdioMcpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Incoming>,
    next_id: u64,
    limits: StdioLimits,
    broken: bool,
    tools: Option<Vec<McpTool>>,
    /// `serverInfo` from `initialize` (untrusted).
    pub server_info: Value,
}

impl std::fmt::Debug for StdioMcpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioMcpClient")
            .field("pid", &self.child.id())
            .field("broken", &self.broken)
            .finish_non_exhaustive()
    }
}

/// Reads one line of at most `max` bytes. `Ok(None)` at EOF; `Err(())` for a longer line,
/// whose rest is skipped.
fn read_bounded_line(reader: &mut impl BufRead, max: usize) -> Result<Option<Vec<u8>>, ()> {
    let mut buf = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    let n = match reader.by_ref().take(limit).read_until(b'\n', &mut buf) {
        Ok(n) => n,
        Err(_) => return Ok(None),
    };
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > max && buf.last() != Some(&b'\n') {
        // Skip the rest of the oversized line.
        loop {
            let (done, used) = match reader.fill_buf() {
                Ok([]) | Err(_) => return Err(()),
                Ok(b) => match b.iter().position(|c| *c == b'\n') {
                    Some(i) => (true, i + 1),
                    None => (false, b.len()),
                },
            };
            reader.consume(used);
            if done {
                return Err(());
            }
        }
    }
    Ok(Some(buf))
}

impl StdioMcpClient {
    /// Starts the server, then runs `initialize` and `notifications/initialized`.
    pub fn start(launch: &StdioLaunch, limits: StdioLimits) -> Result<Self, McpClientError> {
        let mut cmd = tamma_core::process::Cmd::new(&launch.command);
        cmd.act_as("mcp.server.start")
            .args(&launch.args)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in INHERITED_ENV {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        cmd.envs(&launch.env);
        if let Some(dir) = &launch.cwd {
            cmd.current_dir(dir);
        }
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd
            .spawn()
            .map_err(|e| McpClientError::Spawn(format!("{:?}", e.kind())))?;
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(McpClientError::Spawn("no stdout".into()));
        };
        let (tx, rx) = mpsc::channel();
        let max_line = limits.max_line;
        std::thread::Builder::new()
            .name("tamma-mcp-stdio".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let msg = match read_bounded_line(&mut reader, max_line) {
                        Ok(None) => Incoming::Eof,
                        Err(()) => Incoming::TooLarge,
                        Ok(Some(line)) => match serde_json::from_slice::<Value>(&line) {
                            Ok(v) if v.is_object() => Incoming::Message(v),
                            // A log line, or a batch this client never asked for.
                            _ => continue,
                        },
                    };
                    let eof = matches!(msg, Incoming::Eof);
                    if tx.send(msg).is_err() || eof {
                        return;
                    }
                }
            })
            .map_err(|_| McpClientError::Spawn("no reader thread".into()))?;
        let mut client = StdioMcpClient {
            child,
            stdin,
            rx,
            next_id: 1,
            limits,
            broken: false,
            tools: None,
            server_info: Value::Null,
        };
        let hello = client.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "tamma", "version": env!("CARGO_PKG_VERSION")},
            }),
            limits.start_timeout,
        )?;
        client.server_info = hello.get("serverInfo").cloned().unwrap_or(Value::Null);
        client.notify("notifications/initialized", json!({}))?;
        Ok(client)
    }

    /// The child's process id.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether the session failed and must be started again.
    pub fn is_broken(&mut self) -> bool {
        if !self.broken {
            if let Ok(Some(_)) = self.child.try_wait() {
                self.broken = true;
            }
        }
        self.broken
    }

    fn write(&mut self, msg: &Value) -> Result<(), McpClientError> {
        let Some(stdin) = self.stdin.as_mut() else {
            self.broken = true;
            return Err(McpClientError::Closed);
        };
        let mut line =
            serde_json::to_vec(msg).map_err(|e| McpClientError::Protocol(e.to_string()))?;
        line.push(b'\n');
        if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
            self.broken = true;
            return Err(McpClientError::Closed);
        }
        Ok(())
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), McpClientError> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Sends one request and waits for its answer, answering the server's own requests
    /// (`ping` gets `{}`, anything else "method not found") meanwhile.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpClientError> {
        self.request_cancellable(method, params, timeout, &|| false)
    }

    /// [`StdioMcpClient::request`] that gives up within [`CANCEL_POLL`] of `cancelled`
    /// turning true: it tells the server (`notifications/cancelled`) and ends the session, as
    /// a late answer would be read as the next request's.
    pub fn request_cancellable(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Value, McpClientError> {
        if self.broken {
            return Err(McpClientError::Closed);
        }
        if cancelled() {
            return Err(McpClientError::Cancelled);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // A late answer would be read as the next request's: the session is over.
                self.broken = true;
                return Err(McpClientError::Timeout);
            }
            if cancelled() {
                let _ = self.notify(
                    "notifications/cancelled",
                    json!({"requestId": id, "reason": "cancelled"}),
                );
                self.broken = true;
                return Err(McpClientError::Cancelled);
            }
            let msg = match self.rx.recv_timeout(left.min(CANCEL_POLL)) {
                Ok(Incoming::Message(v)) => v,
                Ok(Incoming::TooLarge) => {
                    self.broken = true;
                    return Err(McpClientError::TooLarge);
                }
                Ok(Incoming::Eof) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.broken = true;
                    return Err(McpClientError::Closed);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            };
            let has_method = msg.get("method").and_then(Value::as_str);
            if let Some(m) = has_method {
                if let Some(rid) = msg.get("id").cloned() {
                    let reply = if m == "ping" {
                        json!({"jsonrpc": "2.0", "id": rid, "result": {}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "method not found"}})
                    };
                    self.write(&reply)?;
                }
                continue;
            }
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error") {
                return Err(McpClientError::Rpc {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: tamma_core::redact::sanitize(
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("error"),
                        512,
                    ),
                });
            }
            return msg
                .get("result")
                .cloned()
                .ok_or_else(|| McpClientError::Protocol("a response with no result".into()));
        }
    }

    /// `tools/list`, every page, cached for the session.
    pub fn list_tools(&mut self) -> Result<Vec<McpTool>, McpClientError> {
        if let Some(t) = &self.tools {
            return Ok(t.clone());
        }
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..32 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let page = self.request("tools/list", params, self.limits.start_timeout)?;
            for t in page["tools"].as_array().into_iter().flatten() {
                if tools.len() >= self.limits.max_tools {
                    break;
                }
                if let Some(tool) = parse_tool(t) {
                    tools.push(tool);
                }
            }
            cursor = page["nextCursor"]
                .as_str()
                .filter(|c| !c.is_empty() && c.len() <= 1024)
                .map(str::to_owned);
            if cursor.is_none() || tools.len() >= self.limits.max_tools {
                break;
            }
        }
        self.tools = Some(tools.clone());
        Ok(tools)
    }

    /// `tools/call`.
    pub fn call_tool(
        &mut self,
        name: &str,
        arguments: &Value,
        timeout: Option<Duration>,
    ) -> Result<McpToolResult, McpClientError> {
        self.call_tool_cancellable(name, arguments, timeout, &|| false)
    }

    /// `tools/call` that gives up soon after `cancelled` turns true (see
    /// [`StdioMcpClient::request_cancellable`]).
    pub fn call_tool_cancellable(
        &mut self,
        name: &str,
        arguments: &Value,
        timeout: Option<Duration>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<McpToolResult, McpClientError> {
        let args = if arguments.is_null() {
            json!({})
        } else {
            arguments.clone()
        };
        let result = self.request_cancellable(
            "tools/call",
            json!({"name": name, "arguments": args}),
            timeout.unwrap_or(self.limits.call_timeout),
            cancelled,
        )?;
        Ok(parse_tool_result(&result))
    }
}

/// A valid MCP tool name: 1-128 bytes of `[A-Za-z0-9_.-]`.
pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// One `tools/list` entry, or nothing when its name is not a plain tool name.
pub fn parse_tool(t: &Value) -> Option<McpTool> {
    let name = t.get("name")?.as_str()?;
    if !valid_tool_name(name) {
        return None;
    }
    let schema = t
        .get("inputSchema")
        .filter(|s| s.is_object())
        .cloned()
        .unwrap_or_else(|| json!({"type": "object"}));
    Some(McpTool {
        name: name.to_owned(),
        description: tamma_core::redact::truncate_to_budget(
            t.get("description").and_then(Value::as_str).unwrap_or(""),
            4096,
        )
        .into_owned(),
        input_schema: schema,
        annotations: t
            .get("annotations")
            .filter(|a| a.is_object())
            .cloned()
            .unwrap_or(Value::Null),
    })
}

/// A `tools/call` result.
pub fn parse_tool_result(result: &Value) -> McpToolResult {
    McpToolResult {
        content: result
            .get("content")
            .filter(|c| c.is_array())
            .cloned()
            .unwrap_or_else(|| json!([])),
        structured: result.get("structuredContent").cloned(),
        is_error: result.get("isError").and_then(Value::as_bool) == Some(true),
    }
}

impl ToolHost for StdioMcpClient {
    fn tools(&mut self) -> Result<Vec<McpTool>, McpClientError> {
        self.list_tools()
    }
    fn call(&mut self, name: &str, arguments: &Value) -> Result<McpToolResult, McpClientError> {
        self.call_tool(name, arguments, None)
    }
    fn call_cancellable(
        &mut self,
        name: &str,
        arguments: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<McpToolResult, McpClientError> {
        self.call_tool_cancellable(name, arguments, None, cancelled)
    }
}

impl Drop for StdioMcpClient {
    fn drop(&mut self) {
        // Closing stdin asks a well-behaved server to exit; the group is stopped either way.
        drop(self.stdin.take());
        #[cfg(unix)]
        {
            use nix::sys::signal::{killpg, Signal};
            use nix::unistd::Pid;
            if let Ok(pgid) = i32::try_from(self.child.id()) {
                let _ = killpg(Pid::from_raw(pgid), Signal::SIGTERM);
                let deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < deadline {
                    if let Ok(Some(_)) = self.child.try_wait() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = killpg(Pid::from_raw(pgid), Signal::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[doc(hidden)]
#[path = "mcp_client/stub_server.rs"]
pub mod stub_server;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_lines_skip_oversized_input() {
        let data = b"{\"a\":1}\nxxxxxxxxxxxxxxxxxxxx\n{\"b\":2}\n".to_vec();
        let mut r = BufReader::new(&data[..]);
        assert_eq!(
            read_bounded_line(&mut r, 10).unwrap().unwrap(),
            b"{\"a\":1}\n"
        );
        assert!(read_bounded_line(&mut r, 10).is_err());
        assert_eq!(
            read_bounded_line(&mut r, 10).unwrap().unwrap(),
            b"{\"b\":2}\n"
        );
        assert!(read_bounded_line(&mut r, 10).unwrap().is_none());
    }

    #[test]
    fn tools_and_results_parse_defensively() {
        assert!(parse_tool(&json!({"name": "bad name"})).is_none());
        let t = parse_tool(&json!({"name": "list_items", "description": "d"})).unwrap();
        assert_eq!(t.input_schema, json!({"type": "object"}));
        let r = parse_tool_result(
            &json!({"content": [{"type": "text", "text": "hi"}, {"type": "image"}], "isError": true}),
        );
        assert!(r.is_error);
        assert_eq!(r.text(), "hi\n[image content omitted]");
    }

    #[test]
    fn launch_debug_never_prints_values() {
        let mut l = StdioLaunch {
            command: "srv".into(),
            ..StdioLaunch::default()
        };
        l.env.insert("API_TOKEN".into(), "fixture-value".into());
        let d = format!("{l:?}");
        assert!(d.contains("API_TOKEN") && !d.contains("fixture-value"));
    }

    /// The entry test the stub server runs as (see [`stub_server`]).
    #[test]
    fn stub_mcp_server_entry() {
        stub_server::serve_if_asked();
    }

    #[test]
    fn a_stdio_server_is_listed_and_called_and_gets_only_its_own_environment() {
        let launch = stub_server::launch(
            "mcp_client::tests::stub_mcp_server_entry",
            &[("STUB_SECRET", "only-for-the-stub")],
        );
        let mut client = StdioMcpClient::start(&launch, StdioLimits::default()).unwrap();
        let tools = client.list_tools().unwrap();
        assert!(tools.iter().any(|t| t.name == "echo"));
        let out = client
            .call_tool("echo", &json!({"text": "hi"}), None)
            .unwrap();
        assert_eq!(out.text(), "echo:hi");
        let out = client.call_tool("read_secret", &json!({}), None).unwrap();
        assert_eq!(out.text(), "the secret is only-for-the-stub");
        assert!(client.call_tool("fail", &json!({}), None).unwrap().is_error);
        let pid = client.pid();
        drop(client);
        assert!(pid > 0);
    }

    /// A call the server never answers ends soon after the turn is cancelled, long before
    /// its own deadline, and the session is over (a late answer would be misread).
    #[test]
    fn a_cancelled_call_returns_promptly_and_ends_the_session() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let launch = stub_server::launch("mcp_client::tests::stub_mcp_server_entry", &[]);
        let mut client = StdioMcpClient::start(&launch, StdioLimits::default()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(true, Ordering::SeqCst);
            Instant::now()
        });
        let err = client
            .call_tool_cancellable("hang", &json!({}), Some(Duration::from_secs(600)), &|| {
                cancel.load(Ordering::SeqCst)
            })
            .unwrap_err();
        let returned = Instant::now();
        let cancelled_at = canceller.join().unwrap();
        assert_eq!(err, McpClientError::Cancelled);
        assert!(
            returned.duration_since(cancelled_at) < Duration::from_millis(500),
            "took {:?} after the cancel",
            returned.duration_since(cancelled_at)
        );
        assert!(client.is_broken());
        assert_eq!(
            client.call_tool("echo", &json!({"text": "x"}), None),
            Err(McpClientError::Closed)
        );
    }

    /// Already cancelled: nothing is sent and the session stays usable.
    #[test]
    fn a_call_cancelled_before_it_starts_sends_nothing() {
        let launch = stub_server::launch("mcp_client::tests::stub_mcp_server_entry", &[]);
        let mut client = StdioMcpClient::start(&launch, StdioLimits::default()).unwrap();
        let err = client
            .call_tool_cancellable("echo", &json!({"text": "x"}), None, &|| true)
            .unwrap_err();
        assert_eq!(err, McpClientError::Cancelled);
        let out = client
            .call_tool("echo", &json!({"text": "y"}), None)
            .unwrap();
        assert_eq!(out.text(), "echo:y");
    }
}
