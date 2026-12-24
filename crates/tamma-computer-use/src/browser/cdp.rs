//! Minimal synchronous Chrome DevTools Protocol (CDP) client over the browser's debugging pipe.
//!
//! Tamma starts the headless browser with `--remote-debugging-pipe`: the browser opens no
//! debugging port, and reads commands from one pipe and writes replies and events to another,
//! each message a JSON object ended by a NUL byte. Only Tamma holds the other ends of those
//! pipes, so no other program on this computer, the agent's commands included, can drive the
//! browser. Used by [`super::headless::HeadlessChromiumBackend`].
//!
//! A reader thread splits the browser's output into messages and hands them over a bounded
//! channel, so a wait that times out mid-message never loses or misaligns bytes.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::error::{CuError, Result};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
/// Messages read ahead of the client; a full channel holds the reader, which holds the browser.
const READ_AHEAD: usize = 256;

/// A buffered CDP event received while waiting for a command response.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub session_id: Option<String>,
    pub method: String,
    pub params: Value,
}

#[derive(Debug)]
enum FrameOutcome {
    Message(Value),
    Closed,
    Timeout,
}

/// What the reader thread hands over.
#[derive(Debug)]
enum Incoming {
    Message(Value),
    /// One message that was not JSON; the stream stays aligned at its NUL.
    Invalid(String),
    /// A message longer than the limit; the reader stops.
    TooLarge,
}

/// A header added to every request one target sends to one origin, through `Fetch`, where the
/// page can't see it: the screen check's preview server and its secret. No `Debug`, so nothing
/// can print its value.
struct OriginHeader {
    session_id: String,
    /// `http://host:port/`: a request whose URL starts with this gets the header.
    prefix: String,
    name: String,
    value: String,
}

/// Synchronous CDP connection over the browser's debugging pipe.
pub struct CdpClient {
    incoming: Receiver<Incoming>,
    writer: Box<dyn Write + Send>,
    next_id: u64,
    events: VecDeque<CdpEvent>,
    origin_headers: Vec<OriginHeader>,
}

impl std::fmt::Debug for CdpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CdpClient")
            .field("next_id", &self.next_id)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl CdpClient {
    /// Talks CDP over a pipe pair: `reader` carries the browser's messages, `writer` its commands.
    pub fn over_pipe(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> Self {
        Self::with_limit(reader, writer, MAX_MESSAGE_BYTES)
    }

    fn with_limit(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        limit: usize,
    ) -> Self {
        let (tx, incoming) = sync_channel(READ_AHEAD);
        std::thread::spawn(move || read_messages(reader, &tx, limit));
        CdpClient {
            incoming,
            writer: Box::new(writer),
            next_id: 1,
            events: VecDeque::new(),
            origin_headers: Vec::new(),
        }
    }

    /// From now on every request `session_id`'s page sends to `origin` (`http://host:port`)
    /// carries `name: value`, added on its way out. The page's own scripts never see it: it is
    /// not in a URL, a cookie, or anything the page can read, and no other origin gets it.
    pub fn add_origin_header(
        &mut self,
        session_id: &str,
        origin: &str,
        name: &str,
        value: &str,
    ) -> Result<()> {
        self.origin_headers.push(OriginHeader {
            session_id: session_id.to_owned(),
            prefix: format!("{}/", origin.trim_end_matches('/')),
            name: name.to_owned(),
            value: value.to_owned(),
        });
        let patterns: Vec<Value> = self
            .origin_headers
            .iter()
            .filter(|h| h.session_id == session_id)
            .map(|h| json!({"urlPattern": format!("{}*", h.prefix), "requestStage": "Request"}))
            .collect();
        self.send(
            Some(session_id),
            "Fetch.enable",
            json!({ "patterns": patterns }),
        )
        .map(|_| ())
    }

    /// Whether `session_id`'s requests to `url` get a header ([`Self::add_origin_header`]).
    pub fn adds_header(&self, session_id: &str, url: &str) -> bool {
        self.origin_headers
            .iter()
            .any(|h| h.session_id == session_id && url.starts_with(&h.prefix))
    }

    /// Lets a request `Fetch` paused go on, with its origin's header if it has one. Answered
    /// wherever the client reads, so a command waiting on the page never waits on this.
    fn continue_paused(&mut self, msg: &Value) -> Result<()> {
        let session_id = msg.get("sessionId").and_then(Value::as_str);
        let request = &msg["params"]["request"];
        let url = request["url"].as_str().unwrap_or_default();
        let mut params = json!({"requestId": msg["params"]["requestId"]});
        if let Some(h) = self
            .origin_headers
            .iter()
            .find(|h| Some(h.session_id.as_str()) == session_id && url.starts_with(&h.prefix))
        {
            let mut headers: Vec<Value> = request["headers"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(name, _)| !name.eq_ignore_ascii_case(&h.name))
                .map(|(name, value)| json!({"name": name, "value": value}))
                .collect();
            headers.push(json!({"name": h.name, "value": h.value}));
            params["headers"] = Value::Array(headers);
        }
        let id = self.next_id;
        self.next_id += 1;
        let body = json!({
            "id": id,
            "method": "Fetch.continueRequest",
            "params": params,
            "sessionId": msg["sessionId"],
        });
        self.write_text_frame(&body.to_string())
    }

    /// The next message that isn't a paused request (those are answered here).
    fn next_message(&mut self, deadline: Instant) -> Result<FrameOutcome> {
        loop {
            match self.read_json_message(deadline)? {
                FrameOutcome::Message(msg)
                    if msg.get("method").and_then(Value::as_str) == Some("Fetch.requestPaused") =>
                {
                    self.continue_paused(&msg)?;
                }
                other => return Ok(other),
            }
        }
    }

    /// Sends one CDP command and returns its `result` payload.
    pub fn send(&mut self, session_id: Option<&str>, method: &str, params: Value) -> Result<Value> {
        self.send_with_timeout(session_id, method, params, DEFAULT_TIMEOUT)
    }

    /// Sends one CDP command with an explicit deadline timeout.
    pub fn send_with_timeout(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut body = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            body["sessionId"] = Value::String(sid.to_owned());
        }
        let text = body.to_string();
        self.write_text_frame(&text)?;

        let deadline = Instant::now() + timeout;
        loop {
            match self.next_message(deadline)? {
                FrameOutcome::Message(msg) => {
                    if msg.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(err) = msg.get("error") {
                            let message = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("CDP command failed");
                            return Err(CuError::internal(format!(
                                "CDP `{method}` error: {message}"
                            )));
                        }
                        return Ok(msg.get("result").cloned().unwrap_or_else(|| json!({})));
                    }
                    self.push_event(msg);
                }
                FrameOutcome::Closed => {
                    return Err(CuError::unavailable(format!(
                        "CDP connection closed while waiting for `{method}`"
                    )));
                }
                FrameOutcome::Timeout => {
                    return Err(CuError::unavailable(format!(
                        "CDP command `{method}` timed out"
                    )));
                }
            }
        }
    }

    /// Drains any buffered or immediately available CDP events without blocking long.
    pub fn drain_events(&mut self, poll_timeout: Duration) -> Vec<CdpEvent> {
        let deadline = Instant::now() + poll_timeout;
        for _ in 0..256 {
            match self.next_message(deadline) {
                Ok(FrameOutcome::Message(msg)) => self.push_event(msg),
                _ => break,
            }
        }
        self.events.drain(..).collect()
    }

    /// Waits for a specific CDP event on `session_id` (or until `timeout` expires), returning
    /// all events observed along the way.
    pub fn wait_for_event(
        &mut self,
        session_id: &str,
        method: &str,
        timeout: Duration,
    ) -> (bool, Vec<CdpEvent>) {
        let mut collected = Vec::new();
        while let Some(ev) = self.events.pop_front() {
            let matched = ev.method == method && ev.session_id.as_deref() == Some(session_id);
            collected.push(ev);
            if matched {
                return (true, collected);
            }
        }
        let deadline = Instant::now() + timeout;
        while let Ok(FrameOutcome::Message(msg)) = self.next_message(deadline) {
            if let Some(ev) = to_event(msg) {
                let matched = ev.method == method && ev.session_id.as_deref() == Some(session_id);
                collected.push(ev);
                if matched {
                    return (true, collected);
                }
            }
        }
        (false, collected)
    }

    fn push_event(&mut self, msg: Value) {
        if let Some(ev) = to_event(msg) {
            if self.events.len() >= 2048 {
                self.events.pop_front();
            }
            self.events.push_back(ev);
        }
    }

    fn write_text_frame(&mut self, text: &str) -> Result<()> {
        self.writer
            .write_all(text.as_bytes())
            .and_then(|()| self.writer.write_all(b"\0"))
            .and_then(|()| self.writer.flush())
            .map_err(|e| CuError::unavailable(format!("CDP write failed: {e}")))
    }

    fn read_json_message(&mut self, deadline: Instant) -> Result<FrameOutcome> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match self.incoming.recv_timeout(remaining) {
            Ok(Incoming::Message(val)) => Ok(FrameOutcome::Message(val)),
            Ok(Incoming::Invalid(e)) => Err(CuError::internal(format!("CDP invalid JSON: {e}"))),
            Ok(Incoming::TooLarge) => Err(CuError::internal("CDP message exceeded size limit")),
            Err(RecvTimeoutError::Timeout) => Ok(FrameOutcome::Timeout),
            Err(RecvTimeoutError::Disconnected) => Ok(FrameOutcome::Closed),
        }
    }
}

/// The reader thread: splits `reader` at NUL bytes into messages until the pipe ends, a read
/// fails, a message passes `limit` bytes, or the client is gone.
fn read_messages(mut reader: impl Read, tx: &SyncSender<Incoming>, limit: usize) {
    let mut message = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        for part in chunk[..n].split_inclusive(|&b| b == 0) {
            let (body, ended) = match part.split_last() {
                Some((0, body)) => (body, true),
                _ => (part, false),
            };
            if message.len() + body.len() > limit {
                let _ = tx.send(Incoming::TooLarge);
                return;
            }
            message.extend_from_slice(body);
            if ended {
                let item = match serde_json::from_slice(&message) {
                    Ok(val) => Incoming::Message(val),
                    Err(e) => Incoming::Invalid(e.to_string()),
                };
                message.clear();
                if tx.send(item).is_err() {
                    return;
                }
            }
        }
    }
}

fn to_event(msg: Value) -> Option<CdpEvent> {
    let method = msg.get("method")?.as_str()?.to_owned();
    let session_id = msg
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    Some(CdpEvent {
        session_id,
        method,
        params,
    })
}

#[cfg(test)]
mod command_tests;

/// The browser's side of a debugging pipe pair, for tests: reads the client's commands and
/// writes replies and events.
#[cfg(test)]
pub(crate) struct TestPeer {
    reader: std::io::BufReader<std::io::PipeReader>,
    writer: std::io::PipeWriter,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
impl TestPeer {
    pub(crate) fn pair() -> (CdpClient, TestPeer) {
        let (from_browser, browser_writes) = std::io::pipe().unwrap();
        let (browser_reads, to_browser) = std::io::pipe().unwrap();
        let peer = TestPeer {
            reader: std::io::BufReader::new(browser_reads),
            writer: browser_writes,
        };
        (CdpClient::over_pipe(from_browser, to_browser), peer)
    }

    /// The next command the client sent; `None` once the client is gone.
    pub(crate) fn command(&mut self) -> Option<Value> {
        use std::io::BufRead as _;
        let mut bytes = Vec::new();
        match self.reader.read_until(0, &mut bytes) {
            Ok(n) if n > 0 && bytes.last() == Some(&0) => {
                bytes.pop();
                Some(serde_json::from_slice(&bytes).unwrap())
            }
            _ => None,
        }
    }

    pub(crate) fn send(&mut self, msg: &Value) {
        let mut bytes = serde_json::to_vec(msg).unwrap();
        bytes.push(0);
        self.raw(&bytes);
    }

    pub(crate) fn raw(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }
}
