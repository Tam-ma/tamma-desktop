//! Minimal synchronous RFC 6455 WebSocket + Chrome DevTools Protocol (CDP) client.
//!
//! Strictly loopback-only (`127.0.0.1` / `[::1]` / `localhost`). Used exclusively by
//! [`super::headless::HeadlessChromiumBackend`] to drive a broker-managed headless browser
//! instance with an ephemeral profile.
//!
//! Incoming bytes and partial/fragmented WebSocket frames are buffered on the client so a
//! socket read timeout mid-frame never desynchronizes the stream.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::error::{CuError, Result};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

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

/// Synchronous CDP connection over a local loopback WebSocket.
#[derive(Debug)]
pub struct CdpClient {
    reader: TcpStream,
    writer: TcpStream,
    next_id: u64,
    events: VecDeque<CdpEvent>,
    /// Unparsed raw bytes read from the TCP stream; preserved across timeouts so a mid-frame
    /// timeout can never misalign subsequent reads.
    read_buf: Vec<u8>,
    /// Assembled payload across fragmented WebSocket frames (`fin == false`).
    assembled: Vec<u8>,
}

impl CdpClient {
    #[cfg(all(test, unix))]
    pub(super) fn from_test_socket(
        socket: std::os::unix::net::UnixStream,
    ) -> std::io::Result<Self> {
        let reader = TcpStream::from(std::os::fd::OwnedFd::from(socket));
        Ok(Self {
            writer: reader.try_clone()?,
            reader,
            next_id: 1,
            events: VecDeque::new(),
            read_buf: Vec::new(),
            assembled: Vec::new(),
        })
    }

    /// Connects to a local loopback `ws://127.0.0.1:<port><path>` CDP endpoint.
    pub fn connect(ws_url: &str, timeout: Duration) -> Result<Self> {
        let (host, port, path) = parse_loopback_ws_url(ws_url)?;
        let addr = resolve_loopback(&host, port)?;
        let mut stream = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|e| CuError::unavailable(format!("CDP connect failed: {e}")))?;
        let mut writer = prepare_socket(
            || stream.set_read_timeout(Some(timeout)),
            || stream.set_write_timeout(Some(timeout)),
            || stream.try_clone(),
        )?;

        write_upgrade_request(&mut writer, &host, port, &path)?;
        let (header, leftover) = read_http_headers(&mut stream)?;
        let status_line = header.lines().next().unwrap_or_default();
        if !status_line.contains(" 101 ") {
            return Err(CuError::unavailable(format!(
                "CDP WebSocket upgrade failed: {status_line}"
            )));
        }

        Ok(CdpClient {
            reader: stream,
            writer,
            next_id: 1,
            events: VecDeque::new(),
            read_buf: leftover,
            assembled: Vec::new(),
        })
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
        let text = serde_json::to_string(&body)
            .map_err(|e| CuError::internal(format!("CDP encode error: {e}")))?;
        self.write_text_frame(&text)?;

        let deadline = Instant::now() + timeout;
        loop {
            match self.read_json_message(deadline)? {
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
            match self.read_json_message(deadline) {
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
        while let Ok(FrameOutcome::Message(msg)) = self.read_json_message(deadline) {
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
        self.write_frame(0x81, text.as_bytes())
    }

    fn write_frame(&mut self, first_byte: u8, payload: &[u8]) -> Result<()> {
        let mask_bytes = uuid::Uuid::new_v4();
        let mask = &mask_bytes.as_bytes()[..4];
        let mut header = Vec::with_capacity(14);
        header.push(first_byte);
        let len = payload.len();
        if len <= 125 {
            header.push(0x80 | (len as u8));
        } else if len <= 65_535 {
            header.push(0x80 | 126);
            header.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            header.push(0x80 | 127);
            header.extend_from_slice(&(len as u64).to_be_bytes());
        }
        header.extend_from_slice(mask);

        let mut masked = Vec::with_capacity(len);
        for (i, b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i % 4]);
        }
        self.writer
            .write_all(&header)
            .and_then(|()| self.writer.write_all(&masked))
            .and_then(|()| self.writer.flush())
            .map_err(|e| CuError::unavailable(format!("CDP write failed: {e}")))
    }

    /// Attempts to decode one complete WebSocket frame from `self.read_buf` without losing bytes
    /// if the frame is still incomplete.
    fn try_pop_frame(&mut self) -> Result<Option<(bool, u8, Vec<u8>)>> {
        if self.read_buf.len() < 2 {
            return Ok(None);
        }
        let b0 = self.read_buf[0];
        let b1 = self.read_buf[1];
        let fin = (b0 & 0x80) != 0;
        let opcode = b0 & 0x0F;
        let masked = (b1 & 0x80) != 0;
        let short_len = b1 & 0x7F;

        let mut offset = 2usize;
        let len: u64 = if short_len == 126 {
            if self.read_buf.len() < offset + 2 {
                return Ok(None);
            }
            let v = u16::from_be_bytes([self.read_buf[offset], self.read_buf[offset + 1]]);
            offset += 2;
            u64::from(v)
        } else if short_len == 127 {
            if self.read_buf.len() < offset + 8 {
                return Ok(None);
            }
            let mut ext = [0u8; 8];
            ext.copy_from_slice(&self.read_buf[offset..offset + 8]);
            offset += 8;
            u64::from_be_bytes(ext)
        } else {
            u64::from(short_len)
        };

        let len = usize::try_from(len)
            .ok()
            .filter(|&n| n <= MAX_FRAME_BYTES)
            .ok_or_else(|| CuError::internal("CDP frame exceeded size limit"))?;

        let mask = if masked {
            if self.read_buf.len() < offset + 4 {
                return Ok(None);
            }
            let mut m = [0u8; 4];
            m.copy_from_slice(&self.read_buf[offset..offset + 4]);
            offset += 4;
            Some(m)
        } else {
            None
        };

        let total = offset
            .checked_add(len)
            .ok_or_else(|| CuError::internal("CDP frame size overflow"))?;
        if self.read_buf.len() < total {
            return Ok(None);
        }

        let mut payload = self.read_buf[offset..total].to_vec();
        self.read_buf.drain(..total);
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        Ok(Some((fin, opcode, payload)))
    }

    fn read_json_message(&mut self, deadline: Instant) -> Result<FrameOutcome> {
        loop {
            while let Some((fin, opcode, payload)) = self.try_pop_frame()? {
                match opcode {
                    0x8 => return Ok(FrameOutcome::Closed),
                    0x9 => {
                        let _ = self.write_frame(0x8A, &payload);
                        continue;
                    }
                    0xA => continue,
                    0x0..=0x2 => {
                        if self.assembled.len() + payload.len() > MAX_FRAME_BYTES {
                            self.assembled.clear();
                            return Err(CuError::internal("CDP message exceeded size limit"));
                        }
                        self.assembled.extend_from_slice(&payload);
                        if fin {
                            let bytes = std::mem::take(&mut self.assembled);
                            let val: Value = serde_json::from_slice(&bytes)
                                .map_err(|e| CuError::internal(format!("CDP invalid JSON: {e}")))?;
                            return Ok(FrameOutcome::Message(val));
                        }
                    }
                    _ => continue,
                }
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(FrameOutcome::Timeout);
            }
            let _ = self
                .reader
                .set_read_timeout(Some(remaining.max(Duration::from_millis(1))));
            let mut tmp = [0u8; 8192];
            match self.reader.read(&mut tmp) {
                Ok(0) => return Ok(FrameOutcome::Closed),
                Ok(n) => {
                    if self.read_buf.len() + n > MAX_FRAME_BYTES + 16 {
                        return Err(CuError::internal("CDP read buffer exceeded size limit"));
                    }
                    self.read_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(FrameOutcome::Timeout);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(CuError::unavailable(format!("CDP read failed: {e}"))),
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

fn prepare_socket<T>(
    set_read_timeout: impl FnOnce() -> std::io::Result<()>,
    set_write_timeout: impl FnOnce() -> std::io::Result<()>,
    clone_stream: impl FnOnce() -> std::io::Result<T>,
) -> Result<T> {
    set_read_timeout().map_err(|e| CuError::internal(format!("set_read_timeout: {e}")))?;
    set_write_timeout().map_err(|e| CuError::internal(format!("set_write_timeout: {e}")))?;
    clone_stream().map_err(|e| CuError::internal(format!("clone tcp stream: {e}")))
}

fn write_upgrade_request(writer: &mut impl Write, host: &str, port: u16, path: &str) -> Result<()> {
    let nonce = *uuid::Uuid::new_v4().as_bytes();
    let ws_key = base64::engine::general_purpose::STANDARD.encode(nonce);
    let req = format!(
        "GET {path} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
    );
    writer
        .write_all(req.as_bytes())
        .map_err(|e| CuError::unavailable(format!("CDP handshake write failed: {e}")))?;
    writer
        .flush()
        .map_err(|e| CuError::unavailable(format!("CDP handshake flush failed: {e}")))?;
    Ok(())
}

fn read_http_headers(stream: &mut impl Read) -> Result<(String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 512];
    while buf.len() < 16 * 1024 {
        let n = stream
            .read(&mut tmp)
            .map_err(|e| CuError::unavailable(format!("CDP handshake read failed: {e}")))?;
        if n == 0 {
            return Err(CuError::unavailable(
                "CDP connection closed during handshake",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let end = pos + 4;
            let header = String::from_utf8_lossy(&buf[..end]).into_owned();
            let leftover = buf[end..].to_vec();
            return Ok((header, leftover));
        }
    }
    Err(CuError::unavailable("CDP handshake headers too large"))
}

fn parse_loopback_ws_url(url: &str) -> Result<(String, u16, String)> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| CuError::invalid("CDP endpoint must use ws:// on loopback"))?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port_s) = if let Some(v6) = authority.strip_prefix('[') {
        let close = v6
            .find(']')
            .ok_or_else(|| CuError::invalid("invalid IPv6 CDP host"))?;
        let host = format!("[{}]", &v6[..close]);
        let port = v6[close + 1..]
            .strip_prefix(':')
            .ok_or_else(|| CuError::invalid("CDP port missing"))?;
        (host, port)
    } else {
        let (h, p) = authority
            .rsplit_once(':')
            .ok_or_else(|| CuError::invalid("CDP port missing"))?;
        (h.to_owned(), p)
    };
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
        return Err(CuError::forbidden(
            crate::error::codes::CONSENT_REQUIRED,
            "headless CDP client connects to loopback addresses only",
        ));
    }
    let port: u16 = port_s
        .parse()
        .map_err(|_| CuError::invalid("invalid CDP port"))?;
    Ok((host, port, path.to_owned()))
}

fn resolve_loopback(host: &str, port: u16) -> Result<SocketAddr> {
    let target = format!("{host}:{port}");
    target
        .to_socket_addrs()
        .map_err(|e| CuError::unavailable(format!("resolve {target}: {e}")))?
        .find(|a| a.ip().is_loopback())
        .ok_or_else(|| CuError::invalid("CDP endpoint did not resolve to loopback"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn refuses_non_loopback_cdp_urls() {
        assert!(parse_loopback_ws_url("ws://127.0.0.1:9222/devtools/browser/1").is_ok());
        assert!(parse_loopback_ws_url("ws://localhost:9222/devtools/browser/1").is_ok());
        assert!(parse_loopback_ws_url("ws://[::1]:9222/devtools/browser/1").is_ok());
        assert!(parse_loopback_ws_url("ws://10.0.0.5:9222/devtools/browser/1").is_err());
        assert!(parse_loopback_ws_url("wss://example.com:443/").is_err());
    }

    #[test]
    fn mid_frame_timeout_preserves_partial_bytes_without_desync() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req);
            sock.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            )
            .unwrap();
            // Send an unmasked text frame split across two writes with a pause between halves.
            let payload = br#"{"method":"Page.loadEventFired","sessionId":"s1","params":{}}"#;
            let mut frame = vec![0x81, payload.len() as u8];
            frame.extend_from_slice(payload);
            let split = 10;
            sock.write_all(&frame[..split]).unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_millis(80));
            sock.write_all(&frame[split..]).unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });

        let mut client = CdpClient::connect(
            &format!("ws://127.0.0.1:{}/devtools", addr.port()),
            Duration::from_secs(2),
        )
        .unwrap();
        // First drain times out mid-frame (20ms < 80ms); must buffer partial bytes cleanly.
        let first = client.drain_events(Duration::from_millis(20));
        assert!(first.is_empty());
        // Next wait receives the remaining bytes and decodes the full event without desync.
        let (matched, events) =
            client.wait_for_event("s1", "Page.loadEventFired", Duration::from_secs(1));
        assert!(
            matched,
            "expected complete event after mid-frame timeout; got {events:?}"
        );
        server.join().unwrap();
    }
}

#[cfg(all(test, unix))]
mod command_tests;
