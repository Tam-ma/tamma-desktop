use super::*;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn only_https_or_this_computer_is_allowed() {
    for ok in [
        "https://mcp.example.com/mcp",
        "https://10.0.0.5:8443/mcp",
        "http://127.0.0.1:9000/mcp",
        "http://localhost:9000/mcp",
        "http://[::1]:9000/mcp",
    ] {
        assert!(validate_url(ok).is_ok(), "{ok}");
    }
    for bad in [
        "http://mcp.example.com/mcp",
        "http://10.0.0.5/mcp",
        "ftp://example.com/",
        "file:///etc/passwd",
        "https://user:pw@example.com/mcp",
        "https://example.com/mcp#x",
        "https://169.254.169.254/latest",
        "https://[fe80::1]/x",
        "https://0.0.0.0/x",
        "https://[::ffff:169.254.169.254]/x",
        "https://224.0.0.1/x",
        "not a url",
    ] {
        assert!(validate_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn tamma_s_own_headers_and_broken_values_are_refused() {
    assert!(validate_header("Authorization", "Bearer x").is_ok());
    assert!(validate_header("x-api-key", "k").is_ok());
    assert!(validate_header("Mcp-Session-Id", "x").is_err());
    assert!(validate_header("Content-Type", "x").is_err());
    assert!(validate_header("bad name", "x").is_err());
    assert!(validate_header("X-A", "a\r\nInjected: 1").is_err());
}

#[test]
fn debug_never_shows_header_values() {
    let server = RemoteServer {
        url: "https://example.com".into(),
        kind: RemoteKind::Http,
        headers: vec![("x-api-key".into(), "sekrit-value".into())],
        bearer: None,
    };
    let shown = format!("{server:?}");
    assert!(shown.contains("x-api-key"));
    assert!(!shown.contains("sekrit-value"));
}

/// One request a fake server saw.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(Seen {
        method,
        path,
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    })
}

fn reply(stream: &mut TcpStream, status: u16, content_type: &str, extra: &str, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    );
}

fn answer(req: &Value) -> Value {
    let id = req["id"].clone();
    match req["method"].as_str().unwrap_or_default() {
        "initialize" => {
            json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":PROTOCOL_VERSION,"capabilities":{"tools":{}},"serverInfo":{"name":"stub","version":"1"}}})
        }
        "tools/list" => {
            json!({"jsonrpc":"2.0","id":id,"result":{"tools":[{"name":"echo","description":"Echoes","inputSchema":{"type":"object"}}]}})
        }
        "tools/call" => {
            json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":format!("echo:{}", req["params"]["arguments"]["text"].as_str().unwrap_or_default())}]}})
        }
        _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"nope"}}),
    }
}

/// A Streamable HTTP server: `stream` answers in an event stream; the first `deny` POSTs are
/// refused with 401.
fn streamable(stream_replies: bool, deny: usize) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/mcp",
        listener.local_addr().unwrap().port()
    );
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let log = seen.clone();
    let denied = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(req) = read_request(&mut stream) else {
                continue;
            };
            log.lock().unwrap().push(req.clone());
            if req.method == "DELETE" {
                reply(&mut stream, 200, "text/plain", "", "");
                continue;
            }
            if denied.load(Ordering::SeqCst) < deny {
                denied.fetch_add(1, Ordering::SeqCst);
                reply(&mut stream, 401, "text/plain", "", "");
                continue;
            }
            if req.body.get("id").is_none() {
                reply(&mut stream, 202, "text/plain", "", "");
                continue;
            }
            let msg = answer(&req.body);
            if stream_replies {
                let body = format!(
                    ": hi\n\nevent: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                    json!({"jsonrpc":"2.0","method":"notifications/progress","params":{}}),
                    msg
                );
                reply(
                    &mut stream,
                    200,
                    "text/event-stream",
                    "Mcp-Session-Id: s-1\r\n",
                    &body,
                );
            } else {
                reply(
                    &mut stream,
                    200,
                    "application/json",
                    "Mcp-Session-Id: s-1\r\n",
                    &msg.to_string(),
                );
            }
        }
    });
    (url, seen)
}

struct Token {
    current: Mutex<String>,
    refreshed: AtomicUsize,
}

impl BearerSource for Token {
    fn bearer(&self) -> Option<String> {
        Some(self.current.lock().unwrap().clone())
    }
    fn refresh(&self) -> bool {
        self.refreshed.fetch_add(1, Ordering::SeqCst);
        *self.current.lock().unwrap() = "fresh".into();
        true
    }
}

fn exercise(
    url: String,
    kind: RemoteKind,
    bearer: Option<Arc<dyn BearerSource>>,
) -> RemoteMcpClient {
    let mut client = RemoteMcpClient::connect(
        RemoteServer {
            url,
            kind,
            headers: vec![("x-api-key".into(), "k-123".into())],
            bearer,
        },
        RemoteLimits::default(),
    )
    .unwrap();
    let tools = client.list_tools(10).unwrap();
    assert_eq!(tools[0]["name"], "echo");
    let out = client.call_tool("echo", json!({"text": "hi"})).unwrap();
    assert_eq!(out["content"][0]["text"], "echo:hi");
    client
}

#[test]
fn streamable_http_lists_and_calls_with_json_and_event_stream_replies() {
    for stream_replies in [false, true] {
        let (url, seen) = streamable(stream_replies, 0);
        drop(exercise(url, RemoteKind::Http, None));
        let seen = seen.lock().unwrap();
        let methods: Vec<_> = seen.iter().map(|s| s.body["method"].clone()).collect();
        assert_eq!(
            methods,
            [
                json!("initialize"),
                json!("notifications/initialized"),
                json!("tools/list"),
                json!("tools/call"),
                Value::Null
            ]
        );
        assert!(seen.iter().all(|s| s.header("x-api-key") == Some("k-123")));
        assert_eq!(seen[2].header("mcp-session-id"), Some("s-1"));
        assert_eq!(
            seen[2].header("mcp-protocol-version"),
            Some(PROTOCOL_VERSION)
        );
        assert_eq!(seen[4].method, "DELETE");
    }
}

#[test]
fn a_refused_token_is_refreshed_once_and_the_request_sent_again() {
    let (url, seen) = streamable(false, 1);
    let token = Arc::new(Token {
        current: Mutex::new("old".into()),
        refreshed: AtomicUsize::new(0),
    });
    let client = exercise(url, RemoteKind::Http, Some(token.clone()));
    drop(client);
    assert_eq!(token.refreshed.load(Ordering::SeqCst), 1);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].header("authorization"), Some("Bearer old"));
    assert_eq!(seen[1].header("authorization"), Some("Bearer fresh"));

    // Refused again after the refresh: a sign-in is needed.
    let (url, _) = streamable(false, 5);
    let token = Arc::new(Token {
        current: Mutex::new("old".into()),
        refreshed: AtomicUsize::new(0),
    });
    let err = RemoteMcpClient::connect(
        RemoteServer {
            url,
            kind: RemoteKind::Http,
            headers: vec![],
            bearer: Some(token),
        },
        RemoteLimits::default(),
    )
    .unwrap_err();
    assert_eq!(err, RemoteError::Unauthorized);
}

/// A legacy HTTP+SSE server: `GET /sse` streams, `POST /messages` answers on the stream.
fn legacy(endpoint: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/sse",
        listener.local_addr().unwrap().port()
    );
    let stream_out: Arc<Mutex<Option<TcpStream>>> = Arc::default();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(req) = read_request(&mut stream) else {
                continue;
            };
            if req.method == "GET" && req.path == "/sse" {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nevent: endpoint\ndata: {endpoint}\n\n"
                );
                let _ = stream.flush();
                *stream_out.lock().unwrap() = Some(stream);
                continue;
            }
            reply(&mut stream, 202, "text/plain", "", "");
            if req.body.get("id").is_some() {
                if let Some(out) = stream_out.lock().unwrap().as_mut() {
                    let _ = write!(out, "event: message\ndata: {}\n\n", answer(&req.body));
                    let _ = out.flush();
                }
            }
        }
    });
    url
}

#[test]
fn the_older_sse_transport_lists_and_calls() {
    let url = legacy("/messages?session=1");
    let client = exercise(url, RemoteKind::Sse, None);
    assert!(!client.is_broken());
}

#[test]
fn an_sse_endpoint_on_another_origin_is_refused() {
    let url = legacy("https://elsewhere.example/messages");
    let err = RemoteMcpClient::connect(
        RemoteServer {
            url,
            kind: RemoteKind::Sse,
            headers: vec![],
            bearer: None,
        },
        RemoteLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::Protocol(_)), "{err:?}");
}

#[test]
fn events_are_read_and_bounded() {
    let mut budget = 1024;
    let mut input = BufReader::new(&b"event: a\ndata: 1\ndata: 2\n\n: c\n\ndata: x\n\n"[..]);
    assert_eq!(
        read_event(&mut input, &mut budget).unwrap(),
        Some(("a".into(), "1\n2".into()))
    );
    assert_eq!(
        read_event(&mut input, &mut budget).unwrap(),
        Some((String::new(), "x".into()))
    );
    assert_eq!(read_event(&mut input, &mut budget).unwrap(), None);
    let mut small = 4;
    let mut input = BufReader::new(&b"data: too long\n\n"[..]);
    assert_eq!(
        read_event(&mut input, &mut small),
        Err(RemoteError::TooLarge)
    );
}
