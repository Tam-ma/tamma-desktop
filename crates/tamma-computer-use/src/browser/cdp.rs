//! Minimal synchronous RFC 6455 WebSocket + Chrome DevTools Protocol (CDP) client.
//!
//! Strictly loopback-only (`127.0.0.1` / `[::1]` / `localhost`). Used exclusively by
//! [`super::headless::HeadlessChromiumBackend`] to drive a broker-managed headless browser
//! instance with an ephemeral profile.

use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::error::{CuError, Result};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// A buffered CDP event received while waiting for a command response.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub session_id: Option<String>,
    pub method: String,
    pub params: Value,
}

/// Synchronous CDP connection over a local loopback WebSocket.
#[derive(Debug)]
pub struct CdpClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
    events: VecDeque<CdpEvent>,
}

impl CdpClient {
    /// Connects to a local loopback `ws://127.0.0.1:<port><path>` CDP endpoint.
    pub fn connect(ws_url: &str, timeout: Duration) -> Result<Self> {
        let (host, port, path) = parse_loopback_ws_url(ws_url)?;
        let addr = resolve_loopback(&host, port)?;
        let stream = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|e| CuError::unavailable(format!("CDP connect failed: {e}")))?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| CuError::internal(format!("set_read_timeout: {e}")))?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|e| CuError::internal(format!("set_write_timeout: {e}")))?;
        let mut writer = stream
            .try_clone()
            .map_err(|e| CuError::internal(format!("clone tcp stream: {e}")))?;
        let mut reader = BufReader::new(stream);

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

        let header = read_http_headers(&mut reader)?;
        let status_line = header.lines().next().unwrap_or_default();
        if !status_line.contains(" 101 ") {
            return Err(CuError::unavailable(format!(
                "CDP WebSocket upgrade failed: {status_line}"
            )));
        }

        Ok(CdpClient {
            reader,
            writer,
            next_id: 1,
            events: VecDeque::new(),
        })
    }

    /// Sends one CDP command and returns its `result` payload.
    pub fn send(&mut self, session_id: Option<&str>, method: &str, params: Value) -> Result<Value> {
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

        let deadline = Instant::now() + DEFAULT_TIMEOUT;
        loop {
            if Instant::now() > deadline {
                return Err(CuError::unavailable(format!(
                    "CDP command `{method}` timed out"
                )));
            }
            let Some(msg) = self.read_json_message(Some(DEFAULT_TIMEOUT))? else {
                return Err(CuError::unavailable(format!(
                    "CDP connection closed while waiting for `{method}`"
                )));
            };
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
    }

    /// Drains any buffered or immediately available CDP events without blocking long.
    pub fn drain_events(&mut self, poll_timeout: Duration) -> Vec<CdpEvent> {
        let _ = self.reader.get_ref().set_read_timeout(Some(poll_timeout));
        for _ in 0..256 {
            match self.read_json_message(Some(poll_timeout)) {
                Ok(Some(msg)) => self.push_event(msg),
                _ => break,
            }
        }
        let _ = self
            .reader
            .get_ref()
            .set_read_timeout(Some(DEFAULT_TIMEOUT));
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
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let step = remaining.min(Duration::from_millis(200));
            let _ = self.reader.get_ref().set_read_timeout(Some(step));
            match self.read_json_message(Some(step)) {
                Ok(Some(msg)) => {
                    if let Some(ev) = to_event(msg) {
                        let matched =
                            ev.method == method && ev.session_id.as_deref() == Some(session_id);
                        collected.push(ev);
                        if matched {
                            let _ = self
                                .reader
                                .get_ref()
                                .set_read_timeout(Some(DEFAULT_TIMEOUT));
                            return (true, collected);
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => continue,
            }
        }
        let _ = self
            .reader
            .get_ref()
            .set_read_timeout(Some(DEFAULT_TIMEOUT));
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

    fn read_json_message(&mut self, timeout: Option<Duration>) -> Result<Option<Value>> {
        if let Some(t) = timeout {
            let _ = self.reader.get_ref().set_read_timeout(Some(t));
        }
        let mut assembled = Vec::new();
        loop {
            let mut hdr = [0u8; 2];
            match self.reader.read_exact(&mut hdr) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(CuError::unavailable("CDP read timed out"));
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(e) => {
                    return Err(CuError::unavailable(format!("CDP read failed: {e}")));
                }
            }
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0F;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = u64::from(hdr[1] & 0x7F);
            if len == 126 {
                let mut ext = [0u8; 2];
                self.reader
                    .read_exact(&mut ext)
                    .map_err(|e| CuError::unavailable(format!("CDP frame length: {e}")))?;
                len = u64::from(u16::from_be_bytes(ext));
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.reader
                    .read_exact(&mut ext)
                    .map_err(|e| CuError::unavailable(format!("CDP frame length: {e}")))?;
                len = u64::from_be_bytes(ext);
            }
            let len = usize::try_from(len)
                .ok()
                .filter(|&n| n <= MAX_FRAME_BYTES)
                .ok_or_else(|| CuError::internal("CDP frame exceeded size limit"))?;
            let mask = if masked {
                let mut m = [0u8; 4];
                self.reader
                    .read_exact(&mut m)
                    .map_err(|e| CuError::unavailable(format!("CDP frame mask: {e}")))?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len];
            if len > 0 {
                self.reader
                    .read_exact(&mut payload)
                    .map_err(|e| CuError::unavailable(format!("CDP frame body: {e}")))?;
            }
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            match opcode {
                0x8 => return Ok(None), // Close
                0x9 => {
                    // Ping -> Pong
                    let _ = self.write_frame(0x8A, &payload);
                    continue;
                }
                0xA => continue, // Pong
                0x0..=0x2 => {
                    if assembled.len() + payload.len() > MAX_FRAME_BYTES {
                        return Err(CuError::internal("CDP message exceeded size limit"));
                    }
                    assembled.extend_from_slice(&payload);
                    if fin {
                        let val: Value = serde_json::from_slice(&assembled)
                            .map_err(|e| CuError::internal(format!("CDP invalid JSON: {e}")))?;
                        return Ok(Some(val));
                    }
                }
                _ => continue,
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

fn read_http_headers(reader: &mut BufReader<TcpStream>) -> Result<String> {
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while buf.len() < 16 * 1024 {
        reader
            .read_exact(&mut byte)
            .map_err(|e| CuError::unavailable(format!("CDP handshake read failed: {e}")))?;
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            return Ok(String::from_utf8_lossy(&buf).into_owned());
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
    use super::*;

    #[test]
    fn refuses_non_loopback_cdp_urls() {
        assert!(parse_loopback_ws_url("ws://127.0.0.1:9222/devtools/browser/1").is_ok());
        assert!(parse_loopback_ws_url("ws://localhost:9222/devtools/browser/1").is_ok());
        assert!(parse_loopback_ws_url("ws://[::1]:9222/devtools/browser/1").is_ok());
        assert!(parse_loopback_ws_url("ws://10.0.0.5:9222/devtools/browser/1").is_err());
        assert!(parse_loopback_ws_url("wss://example.com:443/").is_err());
    }
}
