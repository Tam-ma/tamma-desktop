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

#[test]
fn cloud_metadata_and_nat64_link_local_addresses_are_refused() {
    for bad in [
        "100.100.100.200",
        "fd00:ec2::254",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b::ffff:ffff",
        "::ffff:100.100.100.200",
    ] {
        assert!(forbidden_ip(bad.parse().unwrap()), "{bad}");
    }
    for ok in [
        "8.8.8.8",
        "64:ff9b::808:808",
        "100.64.0.1",
        "fd12::1",
        "10.0.0.5",
    ] {
        assert!(!forbidden_ip(ok.parse().unwrap()), "{ok}");
    }
    for bad in [
        "https://100.100.100.200/latest/meta-data",
        "https://[fd00:ec2::254]/latest/meta-data",
        "https://[64:ff9b::a9fe:a9fe]/x",
    ] {
        assert!(validate_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn sign_in_addresses_are_https_and_off_this_computer() {
    assert!(oauth_url_ok("https://auth.example.com/token", false));
    for bad in [
        "http://auth.example.com/token",
        "https://127.0.0.1:8443/token",
        "https://localhost/token",
        "https://a.localhost/token",
        "https://[::1]/token",
        "https://localhost./authorize",
        "https://a.localhost./authorize",
        "https://169.254.169.254/token",
        "https://user@auth.example.com/token",
    ] {
        assert!(!oauth_url_ok(bad, false), "{bad}");
    }
    assert!(oauth_url_ok("https://127.0.0.1:8443/token", true));
}

fn oauth_url_ok(raw: &str, loopback_ok: bool) -> bool {
    sign_in_url_ok(
        raw,
        SignInReach {
            loopback_ok,
            private_ok: loopback_ok,
        },
    )
}

#[test]
fn an_ipv4_address_inside_ipv6_is_checked_as_ipv4() {
    for (v6, v4) in [
        ("::ffff:127.0.0.1", "127.0.0.1"),
        ("64:ff9b::127.0.0.1", "127.0.0.1"),
        ("::169.254.169.254", "169.254.169.254"),
        ("::ffff:0:169.254.169.254", "169.254.169.254"),
        ("::10.0.0.1", "10.0.0.1"),
    ] {
        assert_eq!(
            unwrap_v4(v6.parse().unwrap()),
            v4.parse::<IpAddr>().unwrap(),
            "{v6}"
        );
    }
    for itself in ["::", "::1", "2001:db8::1", "fd12::1"] {
        let ip: IpAddr = itself.parse().unwrap();
        assert_eq!(unwrap_v4(ip), ip, "{itself}");
    }
    assert!(forbidden_ip("::169.254.169.254".parse().unwrap()));
    // NAT64 local-use is refused whole, at every prefix length its IPv4 address may sit at.
    for local_use in [
        "64:ff9b:1:a9fe:a9:fe00::",
        "64:ff9b:1:101::a9fe:a9fe",
        "64:ff9b:1:101::7f00:1",
        "64:ff9b:1:101::a00:1",
        "64:ff9b:1::",
    ] {
        assert!(forbidden_ip(local_use.parse().unwrap()), "{local_use}");
    }
    assert!(forbidden_ip("::ffff:0:169.254.169.254".parse().unwrap()));
    assert!(is_loopback_ip("::ffff:0:127.0.0.1".parse().unwrap()));
    assert!(validate_url("https://[64:ff9b:1:101::7f00:1]/token").is_err());
    // NAT64's loopback is this computer: not for an internet server's sign-in.
    assert!(!oauth_url_ok("https://[64:ff9b::7f00:1]/token", false));
    assert!(!oauth_url_ok("https://[::127.0.0.1]/token", false));
}

#[test]
fn an_internet_servers_sign_in_never_goes_to_a_private_network() {
    let public = SignInReach::default();
    for bad in [
        "https://192.168.1.1/token",
        "https://10.0.0.1/token",
        "https://172.16.4.2/token",
        "https://100.64.0.1/token",
        "https://[fd12::1]/token",
        "https://[::ffff:192.168.1.1]/token",
        "https://[64:ff9b::a00:1]/token",
    ] {
        assert!(!sign_in_url_ok(bad, public), "{bad}");
    }
    assert!(sign_in_url_ok("https://auth.example.com/token", public));
    // A server on a private network may sign in there, but not on this computer.
    let lan = SignInReach::of_server("https://192.168.1.20/mcp");
    assert_eq!(
        lan,
        SignInReach {
            loopback_ok: false,
            private_ok: true
        }
    );
    assert!(sign_in_url_ok("https://10.0.0.1/token", lan));
    assert!(!sign_in_url_ok("https://127.0.0.1/token", lan));
    assert_eq!(
        SignInReach::of_server("https://localhost:8443/mcp"),
        SignInReach {
            loopback_ok: true,
            private_ok: true
        }
    );
    assert_eq!(SignInReach::of_server("https://8.8.8.8/mcp"), public);
}

#[test]
fn a_servers_reach_is_read_from_its_address_never_a_lookup() {
    let reach = |loopback_ok, private_ok| SignInReach {
        loopback_ok,
        private_ok,
    };
    // A name on the internet reaches only the internet, whatever it resolves to now (a name
    // that answers 127.0.0.1 once can answer elsewhere next). `localhost.test` resolves
    // nowhere real; `*.example.com` names are never looked up either.
    for (server, want) in [
        ("https://evil.example.com/mcp", reach(false, false)),
        ("https://127.0.0.1.nip.io/mcp", reach(false, false)),
        ("https://192.168.1.10/mcp", reach(false, true)),
        ("https://[fd12::1]/mcp", reach(false, true)),
        ("https://100.64.0.9/mcp", reach(false, true)),
        ("https://mcp.local/mcp", reach(false, true)),
        ("https://tools.corp.internal/mcp", reach(false, true)),
        ("https://nas/mcp", reach(false, true)),
        ("https://localhost:8443/mcp", reach(true, true)),
        ("https://localhost.:8443/mcp", reach(true, true)),
        ("https://127.0.0.1:8443/mcp", reach(true, true)),
        ("https://[::1]/mcp", reach(true, true)),
    ] {
        assert_eq!(SignInReach::of_server(server), want, "{server}");
    }
}

#[test]
fn the_sign_in_client_refuses_addresses_before_connecting() {
    use crate::http::{HttpRequest, HttpTransport};
    // A listener on this computer that must never be reached.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let pinned = PinnedHttps::default();
    for url in [
        format!("https://127.0.0.1:{port}/token"),
        format!("https://localhost:{port}/token"),
        format!("http://127.0.0.1:{port}/token"),
        "https://169.254.169.254/latest".to_owned(),
        "https://[fd00:ec2::254]/latest".to_owned(),
        "http://example.com/token".to_owned(),
        format!("https://[64:ff9b::7f00:1]:{port}/token"),
        "https://192.168.1.1/token".to_owned(),
        "https://10.0.0.1/token".to_owned(),
        "https://[fd12::1]/token".to_owned(),
    ] {
        let req = HttpRequest {
            method: "GET".into(),
            url: url.clone(),
            headers: vec![],
            body: None,
        };
        assert!(pinned.send(&req).is_err(), "{url}");
    }
    assert!(
        listener.accept().is_err(),
        "a refused address was connected to"
    );
}

#[test]
fn a_server_error_message_never_carries_a_secret() {
    let token = ["sk", "ant", "api03", "abcdefghijklmnopqrstuvwxyz0123456789"].join("-");
    let err = rpc_result(json!({
        "jsonrpc": "2.0", "id": 1,
        "error": {"code": -32000, "message": format!("bad key {token}")},
    }))
    .unwrap_err();
    let RemoteError::Rpc { message, .. } = &err else {
        panic!("{err:?}");
    };
    assert!(!message.contains(&token), "{message}");
    assert!(!err.to_string().contains(&token));
}

/// A server that accepts the connection and reads the request but never answers.
fn silent() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/sse",
        listener.local_addr().unwrap().port()
    );
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = read_request(&mut stream);
            held.push(stream);
        }
    });
    url
}

fn quick() -> RemoteLimits {
    RemoteLimits {
        connect: Duration::from_secs(2),
        request: Duration::from_millis(400),
        call: Duration::from_secs(2),
    }
}

#[test]
fn an_sse_server_that_never_answers_times_out() {
    let started = Instant::now();
    let err = RemoteMcpClient::connect(
        RemoteServer {
            url: silent(),
            kind: RemoteKind::Sse,
            headers: vec![],
            bearer: None,
        },
        quick(),
    )
    .unwrap_err();
    assert_eq!(err, RemoteError::Timeout);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

/// A legacy server like [`legacy`] that refuses the first `deny` stream requests with `401`
/// and reports when the client closes its stream.
fn legacy_watched(
    endpoint: &'static str,
    deny: usize,
) -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/sse",
        listener.local_addr().unwrap().port()
    );
    let closed = Arc::new(AtomicUsize::new(0));
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let (closed2, log) = (closed.clone(), seen.clone());
    std::thread::spawn(move || {
        let stream_out: Arc<Mutex<Option<TcpStream>>> = Arc::default();
        let mut denied = 0;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Some(req) = read_request(&mut stream) else {
                continue;
            };
            log.lock().unwrap().push(req.clone());
            if req.method == "GET" && req.path == "/sse" {
                if denied < deny {
                    denied += 1;
                    reply(&mut stream, 401, "text/plain", "", "");
                    continue;
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nevent: endpoint\ndata: {endpoint}\n\n"
                );
                let _ = stream.flush();
                let mut watch = stream.try_clone().unwrap();
                let c = closed2.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 64];
                    loop {
                        match watch.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    c.fetch_add(1, Ordering::SeqCst);
                });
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
    (url, closed, seen)
}

#[test]
fn dropping_an_sse_client_closes_its_stream_and_stops_its_reader() {
    let (url, closed, _) = legacy_watched("/messages?session=1", 0);
    let mut client = RemoteMcpClient::connect(
        RemoteServer {
            url,
            kind: RemoteKind::Sse,
            headers: vec![],
            bearer: None,
        },
        quick(),
    )
    .unwrap();
    // An idle stream outlives the read timeout: the reader keeps waiting.
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(client.list_tools(10).unwrap()[0]["name"], "echo");
    assert_eq!(closed.load(Ordering::SeqCst), 0);
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    while closed.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(closed.load(Ordering::SeqCst), 1, "the stream was left open");
}

#[test]
fn an_sse_stream_refused_with_401_refreshes_the_sign_in_once() {
    let (url, _, seen) = legacy_watched("/messages?session=1", 1);
    let token = Arc::new(Token {
        current: Mutex::new("old".into()),
        refreshed: AtomicUsize::new(0),
    });
    let client = exercise(url, RemoteKind::Sse, Some(token.clone()));
    assert_eq!(token.refreshed.load(Ordering::SeqCst), 1);
    drop(client);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].header("authorization"), Some("Bearer old"));
    assert_eq!(seen[1].header("authorization"), Some("Bearer fresh"));
}

#[test]
fn an_sse_endpoint_with_a_fragment_is_refused() {
    let url = legacy("/messages#elsewhere");
    let err = RemoteMcpClient::connect(
        RemoteServer {
            url,
            kind: RemoteKind::Sse,
            headers: vec![],
            bearer: None,
        },
        quick(),
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::Address(_)), "{err:?}");
}
