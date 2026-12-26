//! Wave 13C: direct HTTP streaming API adapters against real loopback HTTP servers (no external
//! network), and mock-peer protocol tests for the OpenCode, Pi, Cursor CLI and Gemini CLI
//! adapters (in-process peers; no harness binaries required, so these run on every OS).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_providers::driver::{
    ApprovalDecision, ApprovalRequest, CollectingSink, DriverContext, DriverFactory, ErrorKind,
    FnApprovals, FnSink, HealthStatus, McpServerSpec, Protocol, ProviderDriver, ProviderError,
    TurnControl, TurnEvent, TurnEventSink, TurnExecutionContext, TurnOutcome, TurnRequest,
};
use tamma_providers::drivers::{
    ExtraHarness, ExtraHarnessDriver, HttpApi, HttpApiDriver, HttpLimits, OfficialDriverFactory,
    PeerConnector, PeerControl, PeerIo, PeerLaunch, SessionLimits,
};
use tamma_providers::launch_env::LaunchEnv;
use tamma_providers::profiles::ProfileLayout;
use tamma_providers::registry::{InstanceSpec, Registry};
use tamma_providers::tool_actions::ToolSet;

/// A fake bound credential; it must never appear in any error, event or debug output.
const CANARY: &str = "canary-bound-value-7f3a9c";
const WAIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// Shared fixtures.
// ---------------------------------------------------------------------------------------------

fn mk_ctx(driver: &str, config: Value, bound: Option<&str>) -> (tempfile::TempDir, DriverContext) {
    let tmp = tempfile::tempdir().unwrap();
    let layout = ProfileLayout::new(tmp.path().join("providers")).unwrap();
    let mut reg = Registry::default();
    let inst = reg
        .create(
            InstanceSpec {
                instance_id: "inst-13c".into(),
                driver: driver.into(),
                config: Some(config),
                ..InstanceSpec::default()
            },
            1,
        )
        .unwrap()
        .clone();
    let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
    let env = LaunchEnv::build(&inst, &profile, &[], bound);
    let ctx = DriverContext {
        instance: inst,
        env,
        profile_root: profile.root,
        cwd: None,
        mcp_servers: Vec::new(),
        agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
        sandbox_write_roots: Vec::new(),
        read_roots: Vec::new(),
        dial: None,
    };
    (tmp, ctx)
}

fn collecting() -> (Arc<CollectingSink>, TurnExecutionContext) {
    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone());
    (sink, exec)
}

fn req(model: &str, input: &str) -> TurnRequest {
    TurnRequest::new("wf-1", "a-1", model, input)
}

/// Nothing a turn reports may contain the bound credential.
fn assert_no_leak(sink: &CollectingSink, result: &Result<TurnOutcome, ProviderError>) {
    let events = serde_json::to_string(&sink.events()).unwrap();
    assert!(!events.contains(CANARY), "credential leaked into events");
    let shown = format!("{result:?}");
    assert!(!shown.contains(CANARY), "credential leaked into the result");
}

fn rate_limits(sink: &CollectingSink) -> Vec<(String, Option<String>, Option<f64>)> {
    sink.events()
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::RateLimitObserved {
                status,
                window_id,
                utilization,
                ..
            } => Some((status, window_id, utilization)),
            _ => None,
        })
        .collect()
}

fn thinking(sink: &CollectingSink) -> String {
    sink.events()
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::ThinkingDelta { text } => Some(text),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Loopback HTTP server.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Canned {
    status: u16,
    headers: Vec<(&'static str, String)>,
    content_type: &'static str,
    chunks: Vec<String>,
    chunk_delay: Duration,
    /// Keep the connection open (silent) after the last chunk.
    hang: bool,
}

impl Canned {
    fn sse(chunks: Vec<String>) -> Self {
        Canned {
            status: 200,
            headers: Vec::new(),
            content_type: "text/event-stream",
            chunks,
            chunk_delay: Duration::from_millis(5),
            hang: false,
        }
    }

    fn json(status: u16, body: &str) -> Self {
        Canned {
            status,
            headers: Vec::new(),
            content_type: "application/json",
            chunks: vec![body.to_owned()],
            chunk_delay: Duration::ZERO,
            hang: false,
        }
    }

    fn header(mut self, k: &'static str, v: &str) -> Self {
        self.headers.push((k, v.to_owned()));
        self
    }
}

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn sse_event(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

fn sse_data(data: &Value) -> String {
    format!("data: {data}\n\n")
}

/// Serves each canned response to one connection, in order, on a real loopback socket.
fn serve(responses: Vec<Canned>) -> (String, mpsc::Receiver<Recorded>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
            for canned in responses {
                let Ok(Ok((mut sock, _))) =
                    tokio::time::timeout(Duration::from_secs(20), listener.accept()).await
                else {
                    return;
                };
                let mut buf = Vec::new();
                let mut tmp = [0_u8; 4096];
                let head_end = loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(p);
                    }
                };
                let Some(head_end) = head_end else { continue };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let mut lines = head.split("\r\n");
                let mut start = lines.next().unwrap_or_default().split(' ');
                let method = start.next().unwrap_or_default().to_owned();
                let path = start.next().unwrap_or_default().to_owned();
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                    .collect();
                let len: usize = headers
                    .iter()
                    .find(|(k, _)| k == "content-length")
                    .and_then(|(_, v)| v.parse().ok())
                    .unwrap_or(0);
                let mut body = buf[head_end + 4..].to_vec();
                while body.len() < len {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                let _ = tx.send(Recorded {
                    method,
                    path,
                    headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                let mut head = format!(
                    "HTTP/1.1 {} Mock\r\ncontent-type: {}\r\nconnection: close\r\n",
                    canned.status, canned.content_type
                );
                for (name, value) in &canned.headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                if sock.write_all(head.as_bytes()).await.is_err() {
                    continue;
                }
                for chunk in &canned.chunks {
                    if sock.write_all(chunk.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = sock.flush().await;
                    tokio::time::sleep(canned.chunk_delay).await;
                }
                if canned.hang {
                    // Stay silent until the client aborts (a write then fails) or 20 s pass.
                    for _ in 0..200 {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        if sock.write_all(b": keep\n").await.is_err() {
                            break;
                        }
                    }
                }
                let _ = sock.shutdown().await;
            }
        });
    });
    (format!("http://{addr}"), rx)
}

fn recorded(rx: &mpsc::Receiver<Recorded>) -> Recorded {
    rx.recv_timeout(WAIT).expect("the server saw a request")
}

fn quick_limits() -> HttpLimits {
    HttpLimits {
        connect_timeout: Duration::from_secs(5),
        turn_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(20),
        probe_timeout: Duration::from_secs(5),
    }
}

fn http_driver(api: HttpApi) -> HttpApiDriver {
    HttpApiDriver::new(api).with_limits(quick_limits())
}

// ---------------------------------------------------------------------------------------------
// HTTP: happy paths.
// ---------------------------------------------------------------------------------------------

#[test]
fn anthropic_streams_text_thinking_cache_usage_and_ratelimit_headers() {
    let chunks = vec![
        sse_event(
            "message_start",
            &json!({"type": "message_start", "message": {"id": "msg_01", "usage": {
                "input_tokens": 10, "output_tokens": 1,
                "cache_read_input_tokens": 7, "cache_creation_input_tokens": 3}}}),
        ),
        ": keep-alive comment\n\n".to_owned(),
        sse_event(
            "content_block_delta",
            &json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": "pondering"}}),
        ),
        sse_event(
            "content_block_delta",
            &json!({"type": "content_block_delta", "index": 1,
                    "delta": {"type": "text_delta", "text": "Hello "}}),
        ),
        // A frame split across TCP writes.
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,"
            .to_owned(),
        "\"delta\":{\"type\":\"text_delta\",\"text\":\"world\"}}\n\n".to_owned(),
        sse_event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 25}}),
        ),
        sse_event("message_stop", &json!({"type": "message_stop"})),
    ];
    let canned = Canned::sse(chunks)
        .header("anthropic-ratelimit-requests-limit", "100")
        .header("anthropic-ratelimit-requests-remaining", "5")
        .header("anthropic-ratelimit-requests-reset", "2030-01-01T00:00:00Z")
        .header("anthropic-ratelimit-tokens-limit", "1000")
        .header("anthropic-ratelimit-tokens-remaining", "900")
        .header("request-id", "req_123")
        .header("set-cookie", "tracking=1");
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx("anthropicApi", json!({"base_url": base}), Some(CANARY));
    let (sink, exec) = collecting();
    let result = http_driver(HttpApi::Anthropic).run_turn_streaming(
        &ctx,
        &req("claude-opus-5-5", "hi"),
        &exec,
    );
    assert_no_leak(&sink, &result);
    let out = result.unwrap();

    let r = recorded(&rx);
    assert_eq!(
        (r.method.as_str(), r.path.as_str()),
        ("POST", "/v1/messages")
    );
    assert_eq!(r.header("x-api-key"), Some(CANARY));
    assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
    assert!(r.header("authorization").is_none());
    assert_eq!(r.body["stream"], true);
    assert_eq!(r.body["model"], "claude-opus-5-5");
    assert_eq!(r.body["messages"][0]["content"], "hi");

    assert_eq!(out.output, "Hello world");
    assert_eq!(sink.text(), "Hello world");
    assert_eq!(thinking(&sink), "pondering");
    assert_eq!(out.usage.input_tokens, 10);
    assert_eq!(out.usage.output_tokens, 25);
    assert_eq!(out.usage.cached_input_tokens, 7);
    assert_eq!(out.usage.cache_write_input_tokens, 3);
    assert_eq!(out.usage_id.as_deref(), Some("msg_01"));
    assert_eq!(out.native_thread_id, None);
    let names: Vec<&str> = out.headers.iter().map(|(k, _)| k.as_str()).collect();
    assert!(names.contains(&"anthropic-ratelimit-requests-remaining"));
    assert!(names.contains(&"request-id"));
    assert!(
        !names.contains(&"set-cookie"),
        "only telemetry headers are kept"
    );

    let rl = rate_limits(&sink);
    let requests = rl
        .iter()
        .find(|(_, w, _)| w.as_deref() == Some("requests"))
        .unwrap();
    assert_eq!(requests.0, "allowed_warning");
    assert!((requests.2.unwrap() - 0.95).abs() < 1e-9);
    let tokens = rl
        .iter()
        .find(|(_, w, _)| w.as_deref() == Some("tokens"))
        .unwrap();
    assert_eq!(tokens.0, "allowed");
    let resets = sink.events().into_iter().find_map(|e| match e {
        TurnEvent::RateLimitObserved {
            window_id: Some(w),
            resets_at_ms,
            ..
        } if w == "requests" => resets_at_ms,
        _ => None,
    });
    assert_eq!(resets, Some(1_893_456_000_000));
    assert!(matches!(
        sink.events().last(),
        Some(TurnEvent::TurnCompleted(_))
    ));
}

#[test]
fn openai_responses_streams_with_cached_and_reasoning_tokens() {
    let chunks = vec![
        sse_event(
            "response.created",
            &json!({"type": "response.created", "response": {"id": "resp_1"}}),
        ),
        sse_event(
            "response.reasoning_summary_text.delta",
            &json!({"type": "response.reasoning_summary_text.delta", "delta": "thinking"}),
        ),
        sse_event(
            "response.output_text.delta",
            &json!({"type": "response.output_text.delta", "delta": "Hi"}),
        ),
        sse_event(
            "response.output_text.delta",
            &json!({"type": "response.output_text.delta", "delta": " there"}),
        ),
        sse_event(
            "response.completed",
            &json!({"type": "response.completed", "response": {"id": "resp_1", "usage": {
                "input_tokens": 100, "input_tokens_details": {"cached_tokens": 40},
                "output_tokens": 50, "output_tokens_details": {"reasoning_tokens": 20}}}}),
        ),
    ];
    let canned = Canned::sse(chunks)
        .header("x-ratelimit-limit-requests", "500")
        .header("x-ratelimit-remaining-requests", "499")
        .header("x-ratelimit-reset-requests", "120ms")
        .header("x-ratelimit-limit-tokens", "10000")
        .header("x-ratelimit-remaining-tokens", "500")
        .header("x-ratelimit-reset-tokens", "6m0s");
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx("openaiApi", json!({"base_url": base}), Some(CANARY));
    let (sink, exec) = collecting();
    let mut r = req("gpt-5", "hello");
    r.max_output_tokens = Some(64);
    let result = http_driver(HttpApi::OpenAi).run_turn_streaming(&ctx, &r, &exec);
    assert_no_leak(&sink, &result);
    let out = result.unwrap();

    let rec = recorded(&rx);
    assert_eq!(rec.path, "/v1/responses");
    assert_eq!(
        rec.header("authorization"),
        Some(format!("Bearer {CANARY}").as_str())
    );
    assert_eq!(rec.body["input"], "hello");
    assert_eq!(rec.body["stream"], true);
    assert_eq!(rec.body["max_output_tokens"], 64);

    assert_eq!(out.output, "Hi there");
    assert_eq!(thinking(&sink), "thinking");
    // Disjoint buckets: cached split out of input, reasoning out of output.
    assert_eq!(out.usage.input_tokens, 60);
    assert_eq!(out.usage.cached_input_tokens, 40);
    assert_eq!(out.usage.output_tokens, 30);
    assert_eq!(out.usage.reasoning_tokens, 20);
    assert_eq!(out.usage_id.as_deref(), Some("resp_1"));
    assert!(out
        .headers
        .iter()
        .any(|(k, v)| k == "x-ratelimit-reset-tokens" && v == "6m0s"));
    let rl = rate_limits(&sink);
    assert!(rl
        .iter()
        .any(|(s, w, _)| s == "allowed" && w.as_deref() == Some("requests")));
    assert!(rl
        .iter()
        .any(|(s, w, _)| s == "allowed_warning" && w.as_deref() == Some("tokens")));
}

#[test]
fn openai_chat_completions_mode_streams_usage() {
    let chunks = vec![
        sse_data(
            &json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]}),
        ),
        sse_data(
            &json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": {"content": "Hey"}}]}),
        ),
        sse_data(
            &json!({"id": "chatcmpl-1", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        ),
        sse_data(&json!({"id": "chatcmpl-1", "choices": [], "usage": {
            "prompt_tokens": 12, "completion_tokens": 9,
            "prompt_tokens_details": {"cached_tokens": 2},
            "completion_tokens_details": {"reasoning_tokens": 4}}})),
        "data: [DONE]\n\n".to_owned(),
    ];
    let (base, rx) = serve(vec![Canned::sse(chunks)]);
    let (_t, ctx) = mk_ctx(
        "openaiApi",
        json!({"base_url": base, "api_mode": "chat_completions"}),
        Some(CANARY),
    );
    let (sink, exec) = collecting();
    let result = http_driver(HttpApi::OpenAi).run_turn_streaming(&ctx, &req("gpt-5", "yo"), &exec);
    assert_no_leak(&sink, &result);
    let out = result.unwrap();
    let rec = recorded(&rx);
    assert_eq!(rec.path, "/v1/chat/completions");
    assert_eq!(rec.body["stream_options"]["include_usage"], true);
    assert_eq!(rec.body["messages"][0]["content"], "yo");
    assert_eq!(out.output, "Hey");
    assert_eq!(out.usage.input_tokens, 10);
    assert_eq!(out.usage.cached_input_tokens, 2);
    assert_eq!(out.usage.output_tokens, 5);
    assert_eq!(out.usage.reasoning_tokens, 4);
    assert_eq!(out.usage_id.as_deref(), Some("chatcmpl-1"));
}

#[test]
fn openrouter_sends_attribution_headers_and_reports_cost() {
    let chunks = vec![
        sse_data(&json!({"id": "gen-1", "choices": [{"delta": {"reasoning": "hmm"}}]})),
        sse_data(
            &json!({"id": "gen-1", "choices": [{"delta": {"content": "routed"}, "finish_reason": "stop"}]}),
        ),
        sse_data(&json!({"id": "gen-1", "choices": [], "usage": {
            "prompt_tokens": 5, "completion_tokens": 3, "cost": 0.0042}})),
        "data: [DONE]\n\n".to_owned(),
    ];
    let canned = Canned::sse(chunks)
        .header("X-RateLimit-Limit", "200")
        .header("X-RateLimit-Remaining", "199")
        .header("X-RateLimit-Reset", "1893456000000");
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx(
        "openrouter",
        json!({"base_url": format!("{base}/api"), "referer": "https://tamma.example", "title": "Tamma"}),
        Some(CANARY),
    );
    let (sink, exec) = collecting();
    let result = http_driver(HttpApi::OpenRouter).run_turn_streaming(
        &ctx,
        &req("anthropic/claude-opus-5-5", "go"),
        &exec,
    );
    assert_no_leak(&sink, &result);
    let out = result.unwrap();
    let rec = recorded(&rx);
    assert_eq!(rec.path, "/api/v1/chat/completions");
    assert_eq!(rec.header("http-referer"), Some("https://tamma.example"));
    assert_eq!(rec.header("x-title"), Some("Tamma"));
    assert_eq!(
        rec.header("authorization"),
        Some(format!("Bearer {CANARY}").as_str())
    );
    assert_eq!(rec.body["usage"]["include"], true);
    assert_eq!(out.output, "routed");
    assert_eq!(thinking(&sink), "hmm");
    assert_eq!(out.reported_cost_micros, Some(4200));
    assert_eq!(out.usage.input_tokens, 5);
    assert!(out
        .headers
        .iter()
        .any(|(k, _)| k == "x-ratelimit-remaining"));
    let rl = rate_limits(&sink);
    assert!(rl
        .iter()
        .any(|(s, w, _)| s == "allowed" && w.as_deref() == Some("requests")));
}

#[test]
fn ollama_streams_ndjson_without_credentials() {
    let chunks = vec![
        format!(
            "{}\n",
            json!({"model": "llama3", "message": {"role": "assistant", "content": "", "thinking": "local thought"}, "done": false})
        ),
        format!(
            "{}\n",
            json!({"model": "llama3", "message": {"role": "assistant", "content": "Local"}, "done": false})
        ),
        format!(
            "{}\n",
            json!({"model": "llama3", "message": {"role": "assistant", "content": " reply"}, "done": false})
        ),
        // Final line without a trailing newline.
        json!({"model": "llama3", "message": {"role": "assistant", "content": ""}, "done": true,
               "prompt_eval_count": 26, "eval_count": 8})
        .to_string(),
    ];
    let mut canned = Canned::sse(chunks);
    canned.content_type = "application/x-ndjson";
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx("ollama", json!({"base_url": base}), None);
    let (sink, exec) = collecting();
    let mut r = req("llama3", "local?");
    r.max_output_tokens = Some(32);
    let out = http_driver(HttpApi::Ollama)
        .run_turn_streaming(&ctx, &r, &exec)
        .unwrap();
    let rec = recorded(&rx);
    assert_eq!(rec.path, "/api/chat");
    assert!(rec.header("authorization").is_none());
    assert_eq!(rec.body["options"]["num_predict"], 32);
    assert_eq!(out.output, "Local reply");
    assert_eq!(thinking(&sink), "local thought");
    assert_eq!((out.usage.input_tokens, out.usage.output_tokens), (26, 8));
}

#[test]
fn lmstudio_streams_and_discovers_models_explicitly() {
    let chunks = vec![
        sse_data(&json!({"id": "lms-1", "choices": [{"delta": {"reasoning_content": "r"}}]})),
        sse_data(
            &json!({"id": "lms-1", "choices": [{"delta": {"content": "studio"}, "finish_reason": "stop"}],
                         "usage": {"prompt_tokens": 3, "completion_tokens": 1}}),
        ),
        "data: [DONE]\n\n".to_owned(),
    ];
    let models = Canned::json(200, r#"{"data":[{"id":"qwen3-8b"},{"id":"gemma-3"}]}"#);
    let (base, rx) = serve(vec![Canned::sse(chunks), models]);
    let (_t, ctx) = mk_ctx("lmstudio", json!({"base_url": base}), None);
    let (sink, exec) = collecting();
    let driver = http_driver(HttpApi::LmStudio);
    let out = driver
        .run_turn_streaming(&ctx, &req("qwen3-8b", "q"), &exec)
        .unwrap();
    assert_eq!(recorded(&rx).path, "/v1/chat/completions");
    assert_eq!(out.output, "studio");
    assert_eq!(thinking(&sink), "r");
    let ids = driver.discover_models(&ctx).unwrap();
    let rec = recorded(&rx);
    assert_eq!(
        (rec.method.as_str(), rec.path.as_str()),
        ("GET", "/v1/models")
    );
    assert_eq!(ids, vec!["qwen3-8b", "gemma-3"]);
}

#[test]
fn ollama_discovery_and_opt_in_loopback_health() {
    let tags = r#"{"models":[{"name":"llama3:8b"},{"name":"qwen3:4b"}]}"#;
    let (base, rx) = serve(vec![Canned::json(200, tags), Canned::json(200, tags)]);
    let (_t, quiet) = mk_ctx("ollama", json!({"base_url": base}), None);
    let driver = http_driver(HttpApi::Ollama);
    // Without the opt-in, health never touches the network.
    assert_eq!(driver.health(&quiet).status, HealthStatus::Unknown);
    assert!(rx.try_recv().is_err());
    assert_eq!(
        driver.discover_models(&quiet).unwrap(),
        vec!["llama3:8b", "qwen3:4b"]
    );
    assert_eq!(recorded(&rx).path, "/api/tags");
    let (_t2, opted) = mk_ctx(
        "ollama",
        json!({"base_url": base, "health_probe": true}),
        None,
    );
    let h = driver.health(&opted);
    assert_eq!(h.status, HealthStatus::Healthy, "{h:?}");
    assert_eq!(recorded(&rx).path, "/api/tags");
    // A non-loopback endpoint is never probed implicitly, even with the opt-in.
    let (_t3, remote) = mk_ctx(
        "ollama",
        json!({"base_url": "http://192.0.2.10:11434", "health_probe": true}),
        None,
    );
    assert_eq!(driver.health(&remote).status, HealthStatus::Unknown);
}

// ---------------------------------------------------------------------------------------------
// HTTP: errors, credentials and cancellation.
// ---------------------------------------------------------------------------------------------

fn run_error(driver: &str, api: HttpApi, canned: Canned) -> (ProviderError, Arc<CollectingSink>) {
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx(driver, json!({"base_url": base}), Some(CANARY));
    let (sink, exec) = collecting();
    let result = http_driver(api).run_turn_streaming(&ctx, &req("m-1", "x"), &exec);
    let _ = recorded(&rx);
    assert_no_leak(&sink, &result);
    assert!(matches!(
        sink.events().last(),
        Some(TurnEvent::TurnFailed(_))
    ));
    (result.unwrap_err(), sink)
}

#[test]
fn http_errors_are_normalized_without_leaking_the_credential() {
    // The endpoint echoes the credential back; it must be scrubbed.
    let echo = format!(
        r#"{{"type":"error","error":{{"type":"authentication_error","message":"invalid x-api-key {CANARY}"}}}}"#
    );
    let (e, _) = run_error("anthropicApi", HttpApi::Anthropic, Canned::json(401, &echo));
    assert_eq!(e.kind, ErrorKind::AuthExpired);
    assert!(!e.message.contains(CANARY));
    assert!(e.message.contains("401"));

    let (e, _) = run_error(
        "openaiApi",
        HttpApi::OpenAi,
        Canned::json(403, r#"{"error":{"message":"forbidden"}}"#),
    );
    assert_eq!(e.kind, ErrorKind::AuthExpired);

    let (e, sink) = run_error(
        "openaiApi",
        HttpApi::OpenAi,
        Canned::json(
            429,
            r#"{"error":{"code":"rate_limit_exceeded","message":"Rate limit reached"}}"#,
        )
        .header("retry-after", "3")
        .header("x-ratelimit-limit-requests", "60")
        .header("x-ratelimit-remaining-requests", "0"),
    );
    assert_eq!(e.kind, ErrorKind::RateLimited);
    assert_eq!(e.retry_after_ms, Some(3000));
    assert!(rate_limits(&sink)
        .iter()
        .any(|(s, w, u)| s == "rejected" && w.as_deref() == Some("requests") && *u == Some(1.0)));

    let (e, _) = run_error(
        "openaiApi",
        HttpApi::OpenAi,
        Canned::json(
            429,
            r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#,
        ),
    );
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);

    let (e, _) = run_error(
        "anthropicApi",
        HttpApi::Anthropic,
        Canned::json(
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
        ),
    );
    assert_eq!(e.kind, ErrorKind::ContextOverflow);

    let (e, _) = run_error(
        "openrouter",
        HttpApi::OpenRouter,
        Canned::json(
            400,
            r#"{"error":{"code":400,"message":"This endpoint's maximum context length is 8192 tokens"}}"#,
        ),
    );
    assert_eq!(e.kind, ErrorKind::ContextOverflow);

    let (e, _) = run_error(
        "anthropicApi",
        HttpApi::Anthropic,
        Canned::json(
            529,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        ),
    );
    assert_eq!(e.kind, ErrorKind::Unavailable);
    assert!(e.kind.is_transient());
}

#[test]
fn mid_stream_errors_are_classified_and_uncertain() {
    let chunks = vec![
        sse_event(
            "message_start",
            &json!({"type": "message_start", "message": {"id": "m", "usage": {"input_tokens": 1}}}),
        ),
        sse_event(
            "content_block_delta",
            &json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "par"}}),
        ),
        sse_event(
            "error",
            &json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ),
    ];
    let (e, sink) = run_error("anthropicApi", HttpApi::Anthropic, Canned::sse(chunks));
    assert_eq!(e.kind, ErrorKind::Unavailable);
    assert!(e.outcome_uncertain);
    assert_eq!(sink.text(), "par");

    let truncated = vec![sse_data(
        &json!({"choices": [{"delta": {"content": "half"}}]}),
    )];
    let (e, _) = run_error("lmstudio", HttpApi::LmStudio, Canned::sse(truncated));
    assert_eq!(e.kind, ErrorKind::Unavailable);
    assert!(
        e.outcome_uncertain,
        "a stream cut before completion is uncertain"
    );
}

#[test]
fn missing_credential_fails_before_any_network_effect() {
    // Unroutable on purpose: a request would hang or fail differently.
    let (_t, ctx) = mk_ctx(
        "anthropicApi",
        json!({"base_url": "http://192.0.2.1:9"}),
        None,
    );
    let (sink, exec) = collecting();
    let started = Instant::now();
    let e = http_driver(HttpApi::Anthropic)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AuthExpired);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        sink.events().last(),
        Some(TurnEvent::TurnFailed(_))
    ));
    let blocking = http_driver(HttpApi::Anthropic)
        .run_turn(&ctx, &req("m", "x"))
        .unwrap_err();
    assert_eq!(blocking.kind, e.kind);
    let h = http_driver(HttpApi::Anthropic).health(&ctx);
    assert_eq!(h.status, HealthStatus::Degraded);
    let (_t2, bound) = mk_ctx("openrouter", json!({}), Some(CANARY));
    let h = http_driver(HttpApi::OpenRouter).health(&bound);
    assert_eq!(h.status, HealthStatus::Unknown, "no implicit network probe");
    assert!(
        !format!("{bound:?}").contains(CANARY),
        "launch env debug is redacted"
    );
}

#[test]
fn invalid_base_urls_and_modes_are_rejected_before_dispatch() {
    for bad in [
        "ftp://example.com",
        "http://user:pw@127.0.0.1:1",
        "http://127.0.0.1:1/\u{7}",
    ] {
        let (_t, ctx) = mk_ctx("openaiApi", json!({"base_url": bad}), Some(CANARY));
        let (_sink, exec) = collecting();
        let e = http_driver(HttpApi::OpenAi)
            .run_turn_streaming(&ctx, &req("m", "x"), &exec)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported, "{bad}");
        assert!(
            !http_driver(HttpApi::OpenAi)
                .capabilities(&ctx)
                .structured_turns
        );
    }
    let (_t, ctx) = mk_ctx("openaiApi", json!({"api_mode": "assistants"}), Some(CANARY));
    let (_sink, exec) = collecting();
    let e = http_driver(HttpApi::OpenAi)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unsupported);
    let mut fork = req("m", "x");
    fork.fork_session = true;
    let (_t, ctx) = mk_ctx("openaiApi", json!({}), Some(CANARY));
    assert_eq!(
        http_driver(HttpApi::OpenAi)
            .run_turn_streaming(&ctx, &fork, &exec)
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
}

#[test]
fn cancellation_aborts_the_in_flight_stream() {
    let mut canned = Canned::sse(vec![sse_data(
        &json!({"id": "c", "choices": [{"delta": {"content": "first"}}]}),
    )]);
    canned.hang = true;
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx("openrouter", json!({"base_url": base}), Some(CANARY));
    let control = TurnControl::new();
    let trigger = control.clone();
    let seen: Arc<Mutex<Vec<TurnEvent>>> = Arc::default();
    let log = seen.clone();
    let sink = Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            trigger.cancel();
        }
        log.lock().unwrap().push(e);
    }));
    let exec = TurnExecutionContext::new(sink).with_control(control);
    let started = Instant::now();
    let e = http_driver(HttpApi::OpenRouter)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    let _ = recorded(&rx);
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(e.outcome_uncertain);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel is prompt"
    );
    let events = seen.lock().unwrap();
    assert!(events
        .iter()
        .any(|e| matches!(e, TurnEvent::TextDelta { text } if text == "first")));
    assert!(matches!(events.last(), Some(TurnEvent::TurnFailed(_))));

    // Cancelled before dispatch: no request at all.
    let (_t2, ctx2) = mk_ctx(
        "openrouter",
        json!({"base_url": "http://192.0.2.1:9"}),
        Some(CANARY),
    );
    let control = TurnControl::new();
    control.cancel();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_control(control);
    assert_eq!(
        http_driver(HttpApi::OpenRouter)
            .run_turn_streaming(&ctx2, &req("m", "x"), &exec)
            .unwrap_err()
            .kind,
        ErrorKind::Cancelled
    );
}

#[test]
fn official_factory_routes_http_and_extra_harness_kinds() {
    for (driver, protocol) in [
        ("anthropicApi", Protocol::Http),
        ("openaiApi", Protocol::Http),
        ("openrouter", Protocol::Http),
        ("ollama", Protocol::Http),
        ("lmstudio", Protocol::Http),
        ("opencode", Protocol::AppServerRpc),
        ("pi", Protocol::AppServerRpc),
        ("cursor", Protocol::CliStructured),
        ("gemini", Protocol::CliStructured),
    ] {
        let (_t, ctx) = mk_ctx(driver, json!({}), None);
        let d = OfficialDriverFactory.driver(&ctx.instance);
        let caps = d.capabilities(&ctx);
        assert_eq!(caps.protocol, protocol, "{driver}");
        assert!(
            caps.structured_turns && caps.streaming && caps.cancellation,
            "{driver}"
        );
        assert!(caps.handoff_injection, "{driver}");
        if protocol == Protocol::Http {
            assert!(caps.model_discovery && !caps.native_resume, "{driver}");
        } else {
            assert!(caps.native_resume, "{driver}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Mock peers for the extra harnesses.
// ---------------------------------------------------------------------------------------------

/// Forwards complete JSON lines from the driver to the mock.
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

struct MockControl {
    handle: Option<std::thread::JoinHandle<()>>,
    killed: Arc<AtomicBool>,
}

impl PeerControl for MockControl {
    fn kill(&mut self) {
        self.killed.store(true, Ordering::SeqCst);
    }

    fn wait_for(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while let Some(h) = &self.handle {
            if h.is_finished() {
                if let Some(h) = self.handle.take() {
                    h.join().expect("mock peer panicked");
                }
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
}

/// The harness side of the conversation.
struct MockPeer {
    rx: mpsc::Receiver<Value>,
    tx: mpsc::Sender<String>,
    killed: Arc<AtomicBool>,
}

impl MockPeer {
    fn recv(&self) -> Value {
        self.rx.recv_timeout(WAIT).expect("driver frame")
    }

    fn emit(&self, v: Value) {
        let _ = self.tx.send(format!("{v}\n"));
    }

    /// Waits until the driver closes stdin (or it never opened it).
    fn wait_eof(&self) {
        while self.rx.recv_timeout(WAIT).is_ok() {}
    }

    fn wait_killed(&self) {
        let deadline = Instant::now() + WAIT;
        while !self.killed.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

type Script = Box<dyn FnOnce(MockPeer) + Send>;

#[derive(Default)]
struct MockConnector {
    script: Mutex<Option<Script>>,
    launches: Mutex<Vec<PeerLaunch>>,
    killed: Arc<AtomicBool>,
}

impl std::fmt::Debug for MockConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MockConnector")
    }
}

impl MockConnector {
    fn new(script: impl FnOnce(MockPeer) + Send + 'static) -> Arc<Self> {
        Arc::new(MockConnector {
            script: Mutex::new(Some(Box::new(script))),
            ..MockConnector::default()
        })
    }

    fn launch(&self) -> PeerLaunch {
        self.launches.lock().unwrap()[0].clone()
    }
}

impl PeerConnector for MockConnector {
    fn connect(&self, launch: &PeerLaunch, _ctx: &DriverContext) -> Result<PeerIo, ProviderError> {
        self.launches.lock().unwrap().push(launch.clone());
        let script = self
            .script
            .lock()
            .unwrap()
            .take()
            .expect("one session per mock");
        let (to_mock, from_driver) = mpsc::channel();
        let (to_driver, lines) = mpsc::channel();
        let killed = self.killed.clone();
        let k = killed.clone();
        let handle = std::thread::spawn(move || {
            script(MockPeer {
                rx: from_driver,
                tx: to_driver,
                killed: k,
            })
        });
        Ok(PeerIo {
            stdin: Some(Box::new(LineWriter {
                buf: Vec::new(),
                tx: to_mock,
            })),
            lines,
            control: Box::new(MockControl {
                handle: Some(handle),
                killed,
            }),
            stderr: None,
        })
    }
}

fn limits() -> SessionLimits {
    SessionLimits {
        turn_timeout: Duration::from_secs(30),
        cancel_grace: Duration::from_millis(300),
        exit_grace: Duration::from_secs(5),
    }
}

fn harness(h: ExtraHarness, connector: Arc<MockConnector>) -> ExtraHarnessDriver {
    ExtraHarnessDriver::new(h)
        .with_connector(connector)
        .with_limits(limits())
}

/// (started: call id + name, completed: call id + is_error).
type ToolLog = (Vec<(String, String)>, Vec<(String, bool)>);

fn tools(sink: &CollectingSink) -> ToolLog {
    let mut started = Vec::new();
    let mut done = Vec::new();
    for e in sink.events() {
        match e {
            TurnEvent::ToolCallStarted { call_id, name, .. } => started.push((call_id, name)),
            TurnEvent::ToolCallCompleted {
                call_id, is_error, ..
            } => done.push((call_id, is_error)),
            _ => {}
        }
    }
    (started, done)
}

/// Every started call names the harness's tool set, the one its approval requests carry.
fn assert_tool_set(sink: &CollectingSink, want: Option<ToolSet>) {
    let mut seen = 0;
    for e in sink.events() {
        if let TurnEvent::ToolCallStarted { tool_set, .. } = e {
            assert_eq!(tool_set, want);
            seen += 1;
        }
    }
    assert!(seen > 0, "no tool call started");
}

const HOSTILE: &str = "--dangerously-skip-permissions rm -rf";

// --- OpenCode --------------------------------------------------------------------------------

#[test]
fn opencode_run_streams_parts_tools_usage_and_scopes_mcp_per_thread() {
    let connector = MockConnector::new(|p| {
        p.wait_eof(); // `opencode run` gets no stdin.
        p.emit(
            json!({"type": "step_start", "sessionID": "ses_42", "part": {"type": "step-start"}}),
        );
        p.emit(json!({"type": "message.part.delta", "properties": {"sessionID": "ses_42", "partID": "p1", "field": "text", "delta": "Work"}}));
        p.emit(json!({"type": "text", "sessionID": "ses_42", "part": {"id": "p1", "type": "text", "text": "Working"}}));
        p.emit(json!({"type": "reasoning", "sessionID": "ses_42", "part": {"id": "r1", "type": "reasoning", "text": "plan"}}));
        p.emit(json!({"type": "tool_use", "sessionID": "ses_42", "part": {"callID": "call_1", "tool": "bash",
            "state": {"status": "completed", "input": {"command": "ls"}, "output": "a\nb"}}}));
        p.emit(json!({"type": "step_finish", "sessionID": "ses_42", "part": {"type": "step-finish",
            "tokens": {"input": 100, "output": 20, "reasoning": 5, "cache": {"read": 30, "write": 2}}, "cost": 0.0015}}));
        p.emit(json!({"type": "text", "sessionID": "ses_42", "part": {"id": "p2", "type": "text", "text": " done"}}));
        p.emit(json!({"type": "step_finish", "sessionID": "ses_42", "part": {"type": "step-finish",
            "tokens": {"input": 10, "output": 2, "reasoning": 0, "cache": {"read": 0, "write": 0}}, "cost": 0.0005}}));
    });
    let (_t, mut ctx) = mk_ctx("opencode", json!({}), None);
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let (sink, exec) = collecting();
    let mut r = req("anthropic/claude-opus-5-5", HOSTILE);
    r.native_thread_id = Some("ses_41".into());
    let out = harness(ExtraHarness::OpenCode, connector.clone())
        .run_turn_streaming(&ctx, &r, &exec)
        .unwrap();
    let launch = connector.launch();
    assert_eq!(launch.program, "opencode");
    assert_eq!(
        &launch.args[..3],
        ["run", "--format=json", "--model=anthropic/claude-opus-5-5"]
    );
    assert!(launch.args.contains(&"--session=ses_41".to_owned()));
    let dd = launch.args.iter().position(|a| a == "--").unwrap();
    assert_eq!(
        dd,
        launch.args.len() - 2,
        "prompt is the only positional after `--`"
    );
    assert_eq!(launch.args[dd + 1], HOSTILE);
    let overlay: Value = serde_json::from_str(
        &launch
            .env
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(
        overlay["mcp"]["tamma-mcp-wf-1"]["command"],
        json!(["tamma", "mcp"])
    );
    assert_eq!(overlay["mcp"]["tamma-mcp-wf-1"]["type"], "local");

    assert_eq!(out.output, "Working done");
    assert_eq!(thinking(&sink), "plan");
    assert_eq!(out.native_thread_id.as_deref(), Some("ses_42"));
    assert_eq!(out.usage.input_tokens, 110);
    assert_eq!(out.usage.output_tokens, 22);
    assert_eq!(out.usage.cached_input_tokens, 30);
    assert_eq!(out.usage.reasoning_tokens, 5);
    assert_eq!(out.usage.cache_write_input_tokens, 2);
    assert_eq!(out.reported_cost_micros, Some(2000));
    let (started, done) = tools(&sink);
    assert_tool_set(&sink, Some(ToolSet::OpenCode));
    assert_eq!(started, vec![("call_1".to_owned(), "bash".to_owned())]);
    assert_eq!(done, vec![("call_1".to_owned(), false)]);
}

#[test]
fn opencode_serve_bridge_replies_once_and_asks_for_each_request() {
    let tmp_bridge = std::env::temp_dir().join("tamma-opencode-bridge");
    let calls = Arc::new(AtomicUsize::new(0));
    let connector = MockConnector::new(|p| {
        let start = p.recv();
        assert_eq!(start["type"], "start");
        assert_eq!(start["text"], "fix it");
        assert_eq!(start["model"], "openai/gpt-5");
        p.emit(json!({"type": "session.status", "properties": {"sessionID": "ses_9"}}));
        p.emit(json!({"type": "permission.asked", "properties": {"id": "per_1", "sessionID": "ses_9", "permission": "bash", "patterns": ["ls"]}}));
        let reply = p.recv();
        assert_eq!(
            reply,
            json!({"type": "permission.reply", "requestID": "per_1", "reply": "once"})
        );
        p.emit(json!({"type": "permission.asked", "properties": {"id": "per_2", "sessionID": "ses_9", "permission": "bash", "patterns": ["pwd"]}}));
        let reply = p.recv();
        assert_eq!(
            reply["reply"], "once",
            "Tamma never widens OpenCode's rules"
        );
        p.emit(json!({"type": "permission.asked", "properties": {"id": "per_3", "sessionID": "ses_9", "permission": "edit"}}));
        let reply = p.recv();
        assert_eq!(reply["reply"], "reject");
        p.emit(json!({"type": "message.part.updated", "properties": {"part": {"id": "t", "type": "text", "sessionID": "ses_9"}, "delta": "ok"}}));
        p.emit(json!({"type": "session.idle", "properties": {"sessionID": "ses_9"}}));
        p.wait_eof();
    });
    let (_t, ctx) = mk_ctx(
        "opencode",
        json!({"transport": "serve_bridge", "bridge_command": tmp_bridge.to_string_lossy()}),
        None,
    );
    let sink = Arc::new(CollectingSink::new());
    let counter = calls.clone();
    let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
        move |r: &ApprovalRequest| {
            counter.fetch_add(1, Ordering::SeqCst);
            if r.tool_name == "bash" {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::deny("no edits")
            }
        },
    )));
    let out = harness(ExtraHarness::OpenCode, connector.clone())
        .run_turn_streaming(&ctx, &req("openai/gpt-5", "fix it"), &exec)
        .unwrap();
    assert_eq!(connector.launch().program, tmp_bridge.to_string_lossy());
    assert_eq!(out.output, "ok");
    assert_eq!(out.native_thread_id.as_deref(), Some("ses_9"));
    // Every request reaches Tamma's gate: `ls`, `pwd`, then the edit.
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let asked = sink
        .events()
        .iter()
        .filter(|e| matches!(e, TurnEvent::ApprovalRequested(_)))
        .count();
    assert_eq!(asked, 3);
}

#[test]
fn opencode_errors_are_classified() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "error", "sessionID": "ses_1", "error": {"name": "APIError", "data": {"message": "Rate limit exceeded (429)"}}}));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (sink, exec) = collecting();
    let e = harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::RateLimited);
    assert!(matches!(
        sink.events().last(),
        Some(TurnEvent::TurnFailed(_))
    ));
}

/// OpenCode's missing-model error has no message: only its name and the provider and model.
#[test]
fn r9_opencode_provider_model_not_found_is_a_model_error() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type":"error","sessionID":"ses_1","error":{"name":"ProviderModelNotFoundError","data":{"providerID":"openai","modelID":"gpt-9","suggestions":[]}}}));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (_sink, exec) = collecting();
    let e = harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::ModelUnavailable, "{e:?}");
}

/// The missing-model error is one by its name, whatever ids it carries and whatever they say.
#[test]
fn r10_opencode_provider_model_not_found_is_a_model_error_by_its_name() {
    let name = "ProviderModelNotFoundError";
    for (data, message) in [
        (json!({}), name.to_owned()),
        (Value::Null, name.to_owned()),
        (json!({"providerID": "openai"}), format!("{name}: openai")),
        (json!({"modelID": "gpt-9"}), format!("{name}: gpt-9")),
        (
            json!({"providerID": 1, "modelID": ["gpt-9"]}),
            name.to_owned(),
        ),
        (
            json!({"providerID": "openai", "modelID": "gpt-9-quota"}),
            format!("{name}: openai/gpt-9-quota"),
        ),
        (
            json!({"providerID": "openai", "modelID": "gpt-9\nusage limit"}),
            format!("{name}: openai/gpt-9usage limit"),
        ),
    ] {
        let mut error = json!({"name": "ProviderModelNotFoundError"});
        if !data.is_null() {
            error["data"] = data.clone();
        }
        let connector = MockConnector::new(move |p| {
            p.wait_eof();
            p.emit(json!({"type": "error", "sessionID": "ses_1", "error": error.clone()}));
        });
        let (_t, ctx) = mk_ctx("opencode", json!({}), None);
        let (_sink, exec) = collecting();
        let e = harness(ExtraHarness::OpenCode, connector)
            .run_turn_streaming(&ctx, &req("m", "x"), &exec)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ModelUnavailable, "{data}: {e:?}");
        assert_eq!(e.message, message, "{data}");
    }
}

/// Each finished step reports the turn's running total, so a turn that fails after its steps
/// still has their tokens to record.
#[test]
fn opencode_reports_each_steps_running_total_before_a_failure() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(
            json!({"type": "step_finish", "sessionID": "ses_1", "part": {"type": "step-finish",
            "tokens": {"input": 5, "output": 1}}}),
        );
        p.emit(
            json!({"type": "step_finish", "sessionID": "ses_1", "part": {"type": "step-finish",
            "tokens": {"input": 4, "output": 2}}}),
        );
        p.emit(json!({"type": "error", "sessionID": "ses_1", "error": {"name": "APIError", "data": {"message": "Rate limit exceeded (429)"}}}));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (sink, exec) = collecting();
    harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    let totals: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            TurnEvent::UsageUpdated(u) => Some((u.input_tokens, u.output_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(totals, [(5, 1), (9, 3)]);
    let spent = exec.take_usage().unwrap();
    assert_eq!((spent.input_tokens, spent.output_tokens), (9, 3));
}

// --- Pi --------------------------------------------------------------------------------------

#[test]
fn pi_rpc_streams_tools_approvals_steering_and_reports_the_session_file() {
    let session_file = std::env::temp_dir().join("pi-sessions").join("s1.jsonl");
    let file = session_file.to_string_lossy().into_owned();
    let file_for_mock = file.clone();
    let connector = MockConnector::new(move |p| {
        let prompt = p.recv();
        assert_eq!(prompt["type"], "prompt");
        assert_eq!(prompt["message"], HOSTILE);
        let steer = p.recv();
        assert_eq!(
            (steer["type"].as_str(), steer["message"].as_str()),
            (Some("steer"), Some("also add tests"))
        );
        p.emit(
            json!({"type": "response", "id": "tamma-prompt", "command": "prompt", "success": true}),
        );
        p.emit(json!({"type": "agent_start"}));
        p.emit(json!({"type": "message_update", "assistantMessageEvent": {"type": "thinking_delta", "delta": "hm"}}));
        p.emit(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "Pi "}}));
        p.emit(json!({"type": "extension_ui_request", "id": "ui-1", "method": "confirm", "title": "Allow bash?", "message": "rm tmp"}));
        let answer = p.recv();
        assert_eq!(
            answer,
            json!({"type": "extension_ui_response", "id": "ui-1", "confirmed": true})
        );
        p.emit(json!({"type": "extension_ui_request", "id": "ui-2", "method": "input", "title": "Name?"}));
        let answer = p.recv();
        assert_eq!(answer["cancelled"], true);
        p.emit(json!({"type": "tool_execution_start", "toolCallId": "tc1", "toolName": "bash", "args": {"command": "rm tmp"}}));
        p.emit(json!({"type": "tool_execution_end", "toolCallId": "tc1", "toolName": "bash", "result": {"content": [{"type": "text", "text": "removed"}]}, "isError": false}));
        p.emit(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "done"}}));
        p.emit(json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "stop",
            "usage": {"input": 40, "output": 9, "cacheRead": 11, "cacheWrite": 4, "cost": {"total": 0.002}}}}));
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        assert_eq!(state["type"], "get_state");
        p.emit(
            json!({"type": "response", "id": state["id"], "command": "get_state", "success": true,
            "data": {"sessionFile": file_for_mock}}),
        );
        p.wait_eof();
    });
    let (_t, ctx) = mk_ctx("pi", json!({}), None);
    let sink = Arc::new(CollectingSink::new());
    let mut exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
        |_: &ApprovalRequest| ApprovalDecision::AllowOnce,
    )));
    exec.steer_channel().send("also add tests".into()).unwrap();
    let out = harness(ExtraHarness::Pi, connector.clone())
        .run_turn_streaming(&ctx, &req("anthropic/claude-opus-5-5", HOSTILE), &exec)
        .unwrap();
    let launch = connector.launch();
    assert_eq!(launch.program, "pi");
    assert_eq!(
        &launch.args[..4],
        ["--mode", "rpc", "--model", "anthropic/claude-opus-5-5"]
    );
    assert!(
        !launch.args.iter().any(|a| a == HOSTILE),
        "the prompt travels as JSON"
    );
    assert_eq!(out.output, "Pi done");
    assert_eq!(thinking(&sink), "hm");
    assert_eq!(out.native_thread_id.as_deref(), Some(file.as_str()));
    assert_eq!(out.usage.input_tokens, 40);
    assert_eq!(out.usage.cached_input_tokens, 11);
    assert_eq!(out.usage.cache_write_input_tokens, 4);
    assert_eq!(out.reported_cost_micros, Some(2000));
    let (started, done) = tools(&sink);
    assert_tool_set(&sink, Some(ToolSet::Pi));
    assert_eq!(started, vec![("tc1".to_owned(), "bash".to_owned())]);
    assert_eq!(done, vec![("tc1".to_owned(), false)]);
    let approval = sink.events().into_iter().find_map(|e| match e {
        TurnEvent::ApprovalRequested(r) => Some(r),
        _ => None,
    });
    assert_eq!(approval.unwrap().tool_name, "bash");
}

#[test]
fn pi_resume_fork_and_mcp_bridge_injection() {
    let file = std::env::temp_dir().join("pi").join("src.jsonl");
    let file = file.to_string_lossy().into_owned();
    let ext = std::env::temp_dir().join("tamma-pi-mcp.js");
    let run = |fork: bool| {
        let connector = MockConnector::new(|p| {
            let _prompt = p.recv();
            p.emit(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "x"}}));
            p.emit(json!({"type": "agent_end"}));
            let state = p.recv();
            p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {"sessionFile": "/tmp/new.jsonl"}}));
            p.wait_eof();
        });
        let (_t, mut ctx) = mk_ctx("pi", json!({"mcp_extension": ext.to_string_lossy()}), None);
        ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
        let mut r = req("m", "x");
        r.native_thread_id = Some(file.clone());
        let (_sink, exec) = collecting();
        let d = harness(ExtraHarness::Pi, connector.clone());
        let out = if fork {
            d.fork_session(&ctx, &r, &exec).unwrap()
        } else {
            d.run_turn_streaming(&ctx, &r, &exec).unwrap()
        };
        let launch = connector.launch();
        let flag = if fork { "--fork" } else { "--session" };
        let i = launch.args.iter().position(|a| a == flag).unwrap();
        assert_eq!(launch.args[i + 1], file);
        let e = launch.args.iter().position(|a| a == "--extension").unwrap();
        assert_eq!(launch.args[e + 1], ext.to_string_lossy());
        let cfg = &launch
            .env
            .iter()
            .find(|(k, _)| k == "TAMMA_MCP_CONFIG")
            .unwrap()
            .1;
        assert!(
            !std::path::Path::new(cfg).exists(),
            "MCP config removed after the session"
        );
        assert_eq!(out.native_thread_id.as_deref(), Some("/tmp/new.jsonl"));
    };
    run(false);
    run(true);

    // Relative or option-shaped session handles are rejected before launch.
    for bad in ["relative.jsonl", "--help"] {
        let connector = MockConnector::new(|_| {});
        let (_t, ctx) = mk_ctx("pi", json!({}), None);
        let mut r = req("m", "x");
        r.native_thread_id = Some(bad.into());
        let (_sink, exec) = collecting();
        let e = harness(ExtraHarness::Pi, connector.clone())
            .run_turn_streaming(&ctx, &r, &exec)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported);
        assert!(connector.launches.lock().unwrap().is_empty());
    }
}

#[test]
fn pi_cancellation_sends_abort_then_stops() {
    let connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        p.emit(json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "long"}}));
        let abort = p.recv();
        assert_eq!(abort["type"], "abort");
        p.emit(json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "aborted", "usage": {}}}));
        p.wait_eof();
    });
    let (_t, ctx) = mk_ctx("pi", json!({}), None);
    let control = TurnControl::new();
    let trigger = control.clone();
    let sink = Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            trigger.cancel();
        }
    }));
    let exec = TurnExecutionContext::new(sink).with_control(control);
    let e = harness(ExtraHarness::Pi, connector.clone())
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(
        connector.killed.load(Ordering::SeqCst),
        "killed after the grace"
    );
}

// --- Cursor CLI ------------------------------------------------------------------------------

#[test]
fn cursor_stream_json_parses_deltas_tools_and_resume() {
    let connector = MockConnector::new(|p| {
        p.wait_eof(); // print mode: stdin is closed immediately.
        p.emit(
            json!({"type": "system", "subtype": "init", "session_id": "cur-1", "model": "gpt-5"}),
        );
        p.emit(json!({"type": "assistant", "session_id": "cur-1", "message": {"role": "assistant", "content": [{"type": "text", "text": "Reading. "}]}}));
        p.emit(json!({"type": "tool_call", "subtype": "started", "call_id": "t1", "session_id": "cur-1",
            "tool_call": {"readToolCall": {"args": {"path": "README.md"}}}}));
        p.emit(json!({"type": "tool_call", "subtype": "completed", "call_id": "t1", "session_id": "cur-1",
            "tool_call": {"readToolCall": {"args": {"path": "README.md"}, "result": {"success": {"content": "# hi"}}}}}));
        p.emit(json!({"type": "tool_call", "subtype": "completed", "call_id": "t2", "session_id": "cur-1",
            "tool_call": {"shellToolCall": {"args": {"command": "false"}, "result": {"error": {"message": "exit 1"}}}}}));
        p.emit(json!({"type": "assistant", "session_id": "cur-1", "message": {"role": "assistant", "content": [{"type": "text", "text": "Done."}]}}));
        p.emit(json!({"type": "result", "subtype": "success", "is_error": false, "result": "Reading. Done.", "session_id": "cur-1",
            "usage": {"inputTokens": 50, "outputTokens": 7, "cacheReadTokens": 20, "cacheWriteTokens": 1}}));
    });
    let (_t, ctx) = mk_ctx("cursor", json!({}), None);
    let (sink, exec) = collecting();
    let mut r = req("gpt-5", HOSTILE);
    r.native_thread_id = Some("cur-0".into());
    let out = harness(ExtraHarness::Cursor, connector.clone())
        .run_turn_streaming(&ctx, &r, &exec)
        .unwrap();
    let launch = connector.launch();
    assert_eq!(launch.program, "cursor-agent");
    assert_eq!(
        &launch.args[..3],
        ["--print", "--output-format=stream-json", "--model=gpt-5"]
    );
    assert!(launch.args.contains(&"--resume=cur-0".to_owned()));
    assert_eq!(
        launch.args[launch.args.len() - 2..],
        ["--".to_owned(), HOSTILE.to_owned()]
    );
    assert_eq!(out.output, "Reading. Done.");
    assert_eq!(out.native_thread_id.as_deref(), Some("cur-1"));
    assert_eq!(out.usage.input_tokens, 50);
    assert_eq!(out.usage.cached_input_tokens, 20);
    let (started, done) = tools(&sink);
    assert_tool_set(&sink, None);
    assert_eq!(
        started,
        vec![
            ("t1".to_owned(), "read".to_owned()),
            ("t2".to_owned(), "shell".to_owned())
        ]
    );
    assert_eq!(
        done,
        vec![("t1".to_owned(), false), ("t2".to_owned(), true)]
    );
}

#[test]
fn cursor_errors_are_classified_and_cancellation_kills() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "result", "subtype": "error", "is_error": true, "result": "You've hit your monthly usage limit"}));
    });
    let (_t, ctx) = mk_ctx("cursor", json!({}), None);
    let (_sink, exec) = collecting();
    let e = harness(ExtraHarness::Cursor, connector)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::QuotaExhausted);
    assert_eq!(e.window_id.as_deref(), Some("monthly"));

    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "slow"}]}}));
        p.wait_killed();
    });
    let control = TurnControl::new();
    let trigger = control.clone();
    let sink = Arc::new(FnSink(move |e: TurnEvent| {
        if matches!(e, TurnEvent::TextDelta { .. }) {
            trigger.cancel();
        }
    }));
    let exec = TurnExecutionContext::new(sink).with_control(control);
    let e = harness(ExtraHarness::Cursor, connector.clone())
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(connector.killed.load(Ordering::SeqCst));
}

// --- Gemini CLI ------------------------------------------------------------------------------

#[test]
fn gemini_stream_json_parses_deltas_tools_usage_and_resume() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "init", "session_id": "gem-7", "model": "gemini-3-pro"}));
        p.emit(json!({"type": "message", "role": "user", "content": "ignored"}));
        p.emit(json!({"type": "message", "role": "assistant", "content": "Look", "delta": true}));
        p.emit(json!({"type": "tool_use", "tool_name": "read_file", "tool_id": "g1", "parameters": {"path": "a.rs"}}));
        p.emit(json!({"type": "tool_result", "tool_id": "g1", "status": "success", "output": "fn main() {}"}));
        p.emit(json!({"type": "tool_use", "tool_name": "run_shell_command", "tool_id": "g2", "parameters": {}}));
        p.emit(json!({"type": "tool_result", "tool_id": "g2", "status": "error", "error": {"type": "denied", "message": "not allowed"}}));
        p.emit(json!({"type": "error", "severity": "warning", "message": "loop detected"}));
        p.emit(
            json!({"type": "message", "role": "assistant", "content": "ing good", "delta": true}),
        );
        p.emit(json!({"type": "result", "status": "success", "stats": {"total_tokens": 130, "input_tokens": 100, "output_tokens": 30, "cached": 25, "input": 75, "duration_ms": 900, "tool_calls": 2}}));
    });
    let (_t, ctx) = mk_ctx("gemini", json!({}), None);
    let (sink, exec) = collecting();
    let mut r = req("gemini-3-pro", HOSTILE);
    r.native_thread_id = Some("gem-6".into());
    let out = harness(ExtraHarness::Gemini, connector.clone())
        .run_turn_streaming(&ctx, &r, &exec)
        .unwrap();
    let launch = connector.launch();
    assert_eq!(launch.program, "gemini");
    assert_eq!(
        &launch.args[..2],
        ["--output-format=stream-json", "--model=gemini-3-pro"]
    );
    assert!(launch.args.contains(&"--resume=gem-6".to_owned()));
    assert_eq!(launch.args.last().unwrap(), &format!("--prompt={HOSTILE}"));
    assert_eq!(out.output, "Looking good");
    assert_eq!(out.native_thread_id.as_deref(), Some("gem-7"));
    assert_eq!(out.usage.input_tokens, 75);
    assert_eq!(out.usage.cached_input_tokens, 25);
    assert_eq!(out.usage.output_tokens, 30);
    let (started, done) = tools(&sink);
    assert_tool_set(&sink, None);
    assert_eq!(started.len(), 2);
    assert_eq!(
        done,
        vec![("g1".to_owned(), false), ("g2".to_owned(), true)]
    );
}

#[test]
fn gemini_errors_and_untrusted_identifiers() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "init", "session_id": "gem-1"}));
        p.emit(json!({"type": "result", "status": "error", "error": {"type": "api", "message": "[API Error: 429 Too Many Requests]"}}));
    });
    let (_t, ctx) = mk_ctx("gemini", json!({}), None);
    let (_sink, exec) = collecting();
    let e = harness(ExtraHarness::Gemini, connector)
        .run_turn_streaming(&ctx, &req("gemini-3-pro", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::RateLimited);

    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "result", "status": "error", "error": {"message": "Please login: authentication required"}}));
    });
    let e = harness(ExtraHarness::Gemini, connector)
        .run_turn_streaming(&ctx, &req("gemini-3-pro", "x"), &exec)
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::AuthExpired);

    // Option-shaped identifiers never reach the harness.
    for h in [
        ExtraHarness::OpenCode,
        ExtraHarness::Pi,
        ExtraHarness::Cursor,
        ExtraHarness::Gemini,
    ] {
        let connector = MockConnector::new(|_| {});
        let d = harness(h, connector.clone());
        let e = d
            .run_turn_streaming(&ctx, &req("--yolo", "x"), &exec)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported);
        let mut r = req("m", "x");
        r.native_thread_id = Some("--continue".into());
        assert_eq!(
            d.run_turn_streaming(&ctx, &r, &exec).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        assert!(connector.launches.lock().unwrap().is_empty(), "{h:?}");
    }
    // Only Pi supports native fork.
    let mut fork = req("m", "x");
    fork.native_thread_id = Some("s".into());
    let connector = MockConnector::new(|_| {});
    assert_eq!(
        harness(ExtraHarness::Cursor, connector)
            .fork_session(&ctx, &fork, &exec)
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
}

#[test]
fn unanswerable_transports_deny_approvals_fail_closed() {
    // `opencode run` has no stdin channel: an ask is reported, then denied without calling the
    // handler (OpenCode's own non-interactive policy applies).
    let called = Arc::new(AtomicBool::new(false));
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "permission.asked", "properties": {"id": "per_1", "sessionID": "s", "permission": "bash"}}));
        p.emit(json!({"type": "step_finish", "part": {"tokens": {"input": 1, "output": 1}}}));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let flag = called.clone();
    let sink = Arc::new(CollectingSink::new());
    let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
        move |_: &ApprovalRequest| {
            flag.store(true, Ordering::SeqCst);
            ApprovalDecision::AllowOnce
        },
    )));
    harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap();
    assert!(!called.load(Ordering::SeqCst));
    assert!(sink
        .events()
        .iter()
        .any(|e| matches!(e, TurnEvent::ApprovalRequested(_))));
    let _: &dyn TurnEventSink = sink.as_ref();
}

#[test]
fn pi_asks_tamma_for_every_dialog() {
    let connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        let ask = |id: &str, title: &str| {
            p.emit(json!({"type": "extension_ui_request", "id": id, "method": "confirm", "title": title}));
            p.recv()
        };
        // Free-text dialogs and named tools alike: each one is answered by Tamma's gate.
        assert_eq!(ask("u1", "Proceed with deployment?")["confirmed"], true);
        assert_eq!(
            ask("u2", "Delete the production database?")["confirmed"],
            false
        );
        assert_eq!(ask("r1", "Allow read?")["confirmed"], true);
        assert_eq!(ask("r2", "Allow read?")["confirmed"], true);
        assert_eq!(ask("b1", "Allow bash?")["confirmed"], true);
        assert_eq!(ask("b2", "Allow bash?")["confirmed"], true);
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {}}));
        p.wait_eof();
    });
    let (_t, ctx) = mk_ctx("pi", json!({}), None);
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_approvals(Arc::new(
        FnApprovals(move |r: &ApprovalRequest| {
            log.lock().unwrap().push(r.request_id.clone());
            match r.request_id.as_str() {
                "u2" => ApprovalDecision::deny("not that"),
                _ => ApprovalDecision::AllowOnce,
            }
        }),
    ));
    harness(ExtraHarness::Pi, connector)
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["u1", "u2", "r1", "r2", "b1", "b2"]
    );
}

// ---------------------------------------------------------------------------------------------
// Turn restrictions (Wave 14D).
// ---------------------------------------------------------------------------------------------

fn restricted(model: &str, tools: Option<&[&str]>, max_turns: Option<u16>) -> TurnRequest {
    let mut r = req(model, "summarize");
    r.allowed_tools = tools.map(|t| t.iter().map(|s| (*s).to_owned()).collect());
    r.max_turns = max_turns;
    r
}

#[test]
fn http_enforces_no_tools_and_one_turn_and_fails_closed_on_named_tools() {
    let chunks = vec![
        format!(
            "{}\n",
            json!({"model": "llama3", "message": {"role": "assistant", "content": "ok"}, "done": false})
        ),
        json!({"model": "llama3", "message": {"role": "assistant", "content": ""}, "done": true,
               "prompt_eval_count": 3, "eval_count": 1})
        .to_string(),
    ];
    let mut canned = Canned::sse(chunks);
    canned.content_type = "application/x-ndjson";
    let (base, rx) = serve(vec![canned]);
    let (_t, ctx) = mk_ctx("ollama", json!({"base_url": base}), None);
    let caps = http_driver(HttpApi::Ollama).capabilities(&ctx);
    assert!(caps.enforces_tool_allowlist && caps.tool_allowlist_empty_only);
    assert!(caps.enforces_max_turns);
    assert!(caps.satisfies(Some(&[])));
    assert!(!caps.satisfies(Some(&["read".to_owned()])));

    // `Some([])` + `max_turns`: one completion, no tools payload.
    let (_s, exec) = collecting();
    let out = http_driver(HttpApi::Ollama)
        .run_turn_streaming(&ctx, &restricted("llama3", Some(&[]), Some(1)), &exec)
        .unwrap();
    assert_eq!(out.output, "ok");
    let rec = recorded(&rx);
    assert!(rec.body.get("tools").is_none(), "no tools payload");

    // A non-empty allowlist names harness tools HTTP cannot run: fail closed, no request.
    for api in [
        HttpApi::Anthropic,
        HttpApi::OpenAi,
        HttpApi::OpenRouter,
        HttpApi::Ollama,
        HttpApi::LmStudio,
    ] {
        let driver = match api {
            HttpApi::Anthropic => "anthropicApi",
            HttpApi::OpenAi => "openaiApi",
            HttpApi::OpenRouter => "openrouter",
            HttpApi::Ollama => "ollama",
            HttpApi::LmStudio => "lmstudio",
        };
        let (_t, ctx) = mk_ctx(driver, json!({"base_url": base}), Some(CANARY));
        let (sink, exec) = collecting();
        let e = http_driver(api)
            .run_turn_streaming(&ctx, &restricted("m", Some(&["read"]), Some(3)), &exec)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported, "{api:?}");
        assert!(matches!(
            sink.events().last(),
            Some(TurnEvent::TurnFailed(_))
        ));
        let e = http_driver(api)
            .run_turn_streaming(&ctx, &restricted("m", None, Some(0)), &exec)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unsupported, "{api:?}: max_turns 0");
    }
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "no HTTP request was made for a rejected restricted turn"
    );
}

#[test]
fn extra_harnesses_fail_closed_on_restricted_turns_before_connecting() {
    for (h, driver) in [
        (ExtraHarness::OpenCode, "opencode"),
        (ExtraHarness::Pi, "pi"),
        (ExtraHarness::Cursor, "cursor"),
        (ExtraHarness::Gemini, "gemini"),
    ] {
        let (_t, ctx) = mk_ctx(driver, json!({}), None);
        let connector = MockConnector::new(|_| panic!("a restricted turn must never connect"));
        let d = harness(h, connector.clone());
        let caps = d.capabilities(&ctx);
        assert!(
            !caps.enforces_tool_allowlist && !caps.enforces_max_turns,
            "{h:?}"
        );
        for r in [
            restricted("m", Some(&["read"]), Some(3)),
            restricted("m", Some(&[]), None),
        ] {
            let (sink, exec) = collecting();
            let e = d.run_turn_streaming(&ctx, &r, &exec).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Unsupported, "{h:?}");
            assert!(matches!(
                sink.events().last(),
                Some(TurnEvent::TurnFailed(_))
            ));
            assert_eq!(
                d.run_turn(&ctx, &r).unwrap_err().kind,
                ErrorKind::Unsupported
            );
        }
        assert!(connector.launches.lock().unwrap().is_empty(), "{h:?}");
    }
}

#[cfg(unix)]
#[path = "http_and_extra_harnesses/local_catalog_tests.rs"]
mod local_catalog_tests;

#[path = "http_and_extra_harnesses/completed_responses.rs"]
mod completed_responses;

#[path = "http_and_extra_harnesses/driver_matrix.rs"]
mod driver_matrix;

#[test]
fn invalid_credentials_and_openrouter_labels_are_refused_before_dispatch() {
    for name in ["anthropicApi", "openaiApi", "openrouter"] {
        let (_dir, ctx) = mk_ctx(
            name,
            json!({"base_url":"http://127.0.0.1:1"}),
            Some("fixture\nline"),
        );
        let driver = OfficialDriverFactory.driver(&ctx.instance);
        let e = driver.run_turn(&ctx, &req("fixture", "test")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::AuthExpired);
        assert!(e.message.contains("valid header value"));
        assert!(!e.message.contains("fixture"));
        assert_eq!(
            driver.auth_status(&ctx).state,
            tamma_providers::setup::AuthState::Required
        );
    }
    for name in ["referer", "title"] {
        let (_dir, ctx) = mk_ctx(
            "openrouter",
            json!({"base_url":"http://127.0.0.1:1",name:"two\nlines"}),
            Some(CANARY),
        );
        let err = OfficialDriverFactory
            .driver(&ctx.instance)
            .run_turn(&ctx, &req("fixture", "test"))
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(err.message.contains(&format!("config.{name}")));
    }
}

#[test]
fn probe_timeouts_have_a_retryable_error_for_the_consumer() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (_dir, ctx) = mk_ctx("lmstudio", json!({"base_url":base}), None);
    let driver = HttpApiDriver::new(HttpApi::LmStudio).with_limits(HttpLimits {
        probe_timeout: Duration::from_millis(100),
        ..quick_limits()
    });
    // The socket is listening but the fixture never sends a response.
    let err = driver.discover_models(&ctx).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert!(err.kind.is_transient());
    assert!(err.message.contains("did not answer in time"));
}

// ---------------------------------------------------------------------------------------------
// The person's added MCP servers, reached through Tamma's own `tamma` server by every driver.
// ---------------------------------------------------------------------------------------------

use tamma_providers::driver::McpAccess;
use tamma_providers::drivers::http_api::ToolHostFactory;
use tamma_providers::ids::DriverKind;
use tamma_providers::mcp_client::{
    stub_server, McpClientError, McpTool, McpToolResult, StdioLimits, StdioMcpClient, ToolHost,
};

/// The entry test the stub MCP server runs as (see [`stub_server`]).
#[test]
fn stub_mcp_server_entry() {
    stub_server::serve_if_asked();
}

/// Tamma's own server as a test sees it: the three proxy tools, with the person's added
/// server `notes` (the stub) behind them, run by "the daemon" (this host), never the harness.
struct InProcessTamma {
    notes: StdioMcpClient,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ToolHost for InProcessTamma {
    fn tools(&mut self) -> Result<Vec<McpTool>, McpClientError> {
        let tool = |name: &str, description: &str| McpTool {
            name: name.into(),
            description: description.into(),
            input_schema: json!({"type": "object"}),
            annotations: Value::Null,
        };
        Ok(vec![
            tool(
                "tamma_mcp_list_servers",
                "List the MCP servers the person added.",
            ),
            tool("tamma_mcp_list_tools", "List one added server's tools."),
            tool("tamma_mcp_call", "Call one added server's tool."),
        ])
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Result<McpToolResult, McpClientError> {
        self.calls
            .lock()
            .unwrap()
            .push((name.to_owned(), arguments.clone()));
        match name {
            "tamma_mcp_list_servers" => Ok(McpToolResult::from_text(
                json!({"servers": [{"name": "notes", "kind": "stdio", "connected": true}]})
                    .to_string(),
                false,
            )),
            "tamma_mcp_list_tools" => {
                let tools = self.notes.list_tools()?;
                let names: Vec<_> = tools.iter().map(|t| t.name.clone()).collect();
                Ok(McpToolResult::from_text(
                    json!({"tools": names}).to_string(),
                    false,
                ))
            }
            "tamma_mcp_call" => {
                assert_eq!(arguments["server"], "notes");
                let tool = arguments["tool"].as_str().unwrap_or_default();
                self.notes.call_tool(tool, &arguments["arguments"], None)
            }
            other => Ok(McpToolResult::from_text(format!("unknown {other}"), true)),
        }
    }
}

#[derive(Debug, Default)]
struct InProcessTammaFactory {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl ToolHostFactory for InProcessTammaFactory {
    fn open(
        &self,
        _ctx: &DriverContext,
        servers: &[McpServerSpec],
    ) -> Result<Option<Box<dyn ToolHost>>, ProviderError> {
        if !servers.iter().any(|s| s.name == "tamma") {
            return Ok(None);
        }
        let launch = stub_server::launch("stub_mcp_server_entry", &[]);
        let notes = StdioMcpClient::start(&launch, StdioLimits::default()).unwrap();
        Ok(Some(Box::new(InProcessTamma {
            notes,
            calls: self.calls.clone(),
        })))
    }
}

/// The model's first reply asks for `tamma_mcp_call` on `notes.echo`; its second answers.
fn tool_round(api: HttpApi) -> (Canned, Canned) {
    let args = json!({"server": "notes", "tool": "echo", "arguments": {"text": "hi"}}).to_string();
    match api {
        HttpApi::Anthropic => (
            Canned::sse(vec![
                sse_event(
                    "message_start",
                    &json!({"type": "message_start", "message": {"id": "m1", "usage": {"input_tokens": 5, "output_tokens": 1}}}),
                ),
                sse_event(
                    "content_block_start",
                    &json!({"type": "content_block_start", "index": 0,
                    "content_block": {"type": "tool_use", "id": "toolu_1", "name": "tamma_mcp_call", "input": {}}}),
                ),
                sse_event(
                    "content_block_delta",
                    &json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "input_json_delta", "partial_json": args}}),
                ),
                sse_event(
                    "content_block_stop",
                    &json!({"type": "content_block_stop", "index": 0}),
                ),
                sse_event(
                    "message_delta",
                    &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 3}}),
                ),
                sse_event("message_stop", &json!({"type": "message_stop"})),
            ]),
            Canned::sse(vec![
                sse_event(
                    "message_start",
                    &json!({"type": "message_start", "message": {"id": "m2", "usage": {"input_tokens": 9, "output_tokens": 1}}}),
                ),
                sse_event(
                    "content_block_delta",
                    &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "done"}}),
                ),
                sse_event(
                    "message_delta",
                    &json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
                ),
                sse_event("message_stop", &json!({"type": "message_stop"})),
            ]),
        ),
        HttpApi::OpenAi => (
            Canned::sse(vec![
                sse_event(
                    "response.created",
                    &json!({"type": "response.created", "response": {"id": "r1"}}),
                ),
                sse_event(
                    "response.completed",
                    &json!({"type": "response.completed", "response": {"id": "r1",
                    "output": [{"type": "function_call", "call_id": "call_1", "name": "tamma_mcp_call", "arguments": args}],
                    "usage": {"input_tokens": 5, "output_tokens": 3}}}),
                ),
            ]),
            Canned::sse(vec![
                sse_event(
                    "response.output_text.delta",
                    &json!({"type": "response.output_text.delta", "delta": "done"}),
                ),
                sse_event(
                    "response.completed",
                    &json!({"type": "response.completed", "response": {"id": "r2",
                    "usage": {"input_tokens": 9, "output_tokens": 2}}}),
                ),
            ]),
        ),
        _ => (
            Canned::sse(vec![
                sse_data(
                    &json!({"id": "c1", "choices": [{"index": 0, "delta": {"role": "assistant",
                    "tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                        "function": {"name": "tamma_mcp_call", "arguments": args}}]}}]}),
                ),
                sse_data(
                    &json!({"id": "c1", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
                ),
                "data: [DONE]\n\n".to_owned(),
            ]),
            Canned::sse(vec![
                sse_data(
                    &json!({"id": "c2", "choices": [{"index": 0, "delta": {"content": "done"}}]}),
                ),
                sse_data(
                    &json!({"id": "c2", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                ),
                "data: [DONE]\n\n".to_owned(),
            ]),
        ),
    }
}

/// A direct API turn (Tamma hosts the tool loop) offers `tamma`'s tools as function tools,
/// asks the turn's approvals before each call (as `mcp__tamma__<tool>`, the same identity a
/// harness asks with), and reaches the person's added server only through `tamma`.
#[test]
fn http_turns_reach_an_added_server_through_tamma_and_the_turns_approvals() {
    for (driver, api, config, path) in [
        (
            "anthropicApi",
            HttpApi::Anthropic,
            json!({}),
            "/v1/messages",
        ),
        ("openaiApi", HttpApi::OpenAi, json!({}), "/v1/responses"),
        (
            "openaiApi",
            HttpApi::OpenAi,
            json!({"api_mode": "chat_completions"}),
            "/v1/chat/completions",
        ),
    ] {
        let (first, second) = if path == "/v1/chat/completions" {
            tool_round(HttpApi::OpenRouter)
        } else {
            tool_round(api)
        };
        let (base, rx) = serve(vec![first, second]);
        let mut config = config.clone();
        config["base_url"] = json!(base);
        let (_t, mut ctx) = mk_ctx(driver, config, Some(CANARY));
        ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
        let factory = Arc::new(InProcessTammaFactory::default());
        let asked: Arc<Mutex<Vec<ApprovalRequest>>> = Arc::default();
        let log = asked.clone();
        let sink = Arc::new(CollectingSink::new());
        let exec = TurnExecutionContext::new(sink.clone()).with_approvals(Arc::new(FnApprovals(
            move |r: &ApprovalRequest| {
                log.lock().unwrap().push(r.clone());
                ApprovalDecision::AllowOnce
            },
        )));
        let out = http_driver(api)
            .with_tool_host(factory.clone())
            .run_turn_streaming(&ctx, &req("m", "use my notes"), &exec)
            .unwrap();
        assert_eq!(out.output, "done", "{driver} {path}");
        assert!(out.tool_activity);

        // The first request offered `tamma`'s tools; the harness-less model never sees the
        // added server's command or environment.
        let one = recorded(&rx);
        assert_eq!(one.path, path);
        let offered = one.body["tools"].to_string();
        for name in [
            "tamma_mcp_list_servers",
            "tamma_mcp_list_tools",
            "tamma_mcp_call",
        ] {
            assert!(offered.contains(name), "{path}: {offered}");
        }
        assert!(!one.body.to_string().contains("STUB_MCP_SERVER"));
        // The second carries the added server's answer back to the model.
        let two = recorded(&rx);
        assert!(
            two.body.to_string().contains("echo:hi"),
            "{path}: {}",
            two.body
        );

        // Asked of the turn's approvals first, as `mcp__tamma__tamma_mcp_call`.
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].tool_name, "mcp__tamma__tamma_mcp_call");
        assert_eq!(asked[0].input["server"], "notes");
        let calls = factory.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "tamma_mcp_call");
        let (started, done) = tools(&sink);
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].1, "mcp__tamma__tamma_mcp_call");
        assert_eq!(done, vec![(started[0].0.clone(), false)]);
    }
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

/// A direct API turn goes on with the person's answer, however late it comes.
#[cfg(feature = "test-fixtures")]
#[test]
fn an_http_turn_goes_on_with_an_answer_days_later() {
    for (decision, calls) in [
        (ApprovalDecision::AllowOnce, 1),
        (ApprovalDecision::deny("no"), 0),
    ] {
        let (first, second) = tool_round(HttpApi::Anthropic);
        let (base, _rx) = serve(vec![first, second]);
        let (_t, mut ctx) = mk_ctx("anthropicApi", json!({"base_url": base}), Some(CANARY));
        ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
        let factory = Arc::new(InProcessTammaFactory::default());
        let out = http_driver(HttpApi::Anthropic)
            .with_tool_host(factory.clone())
            .run_turn_streaming(
                &ctx,
                &req("m", "use my notes"),
                &answered_days_later(decision),
            )
            .unwrap();
        assert_eq!(out.output, "done");
        assert_eq!(factory.calls.lock().unwrap().len(), calls);
    }
}

/// Across multi-round HTTP tool loops (Anthropic, OpenAI Responses, Chat Completions), a model
/// reported in round 0 is preserved when round 1 omits it, a distinct round-1 model is recorded
/// in `aux_models` rather than overwriting primary, and missing models stay `None`.
#[test]
fn http_tool_loops_preserve_primary_model_and_collect_aux_models() {
    let args = json!({"server": "notes", "tool": "echo", "arguments": {"text": "hi"}}).to_string();
    let round_pair = |kind: &str, m1: Option<&str>, m2: Option<&str>| -> (Canned, Canned) {
        match kind {
            "anthropic" => {
                let mut msg1 =
                    json!({"id": "m1", "usage": {"input_tokens": 5, "output_tokens": 1}});
                if let Some(m) = m1 {
                    msg1["model"] = json!(m);
                }
                let mut msg2 =
                    json!({"id": "m2", "usage": {"input_tokens": 9, "output_tokens": 1}});
                if let Some(m) = m2 {
                    msg2["model"] = json!(m);
                }
                (
                    Canned::sse(vec![
                        sse_event(
                            "message_start",
                            &json!({"type": "message_start", "message": msg1}),
                        ),
                        sse_event(
                            "content_block_start",
                            &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "tamma_mcp_call", "input": {}}}),
                        ),
                        sse_event(
                            "content_block_delta",
                            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": args}}),
                        ),
                        sse_event(
                            "content_block_stop",
                            &json!({"type": "content_block_stop", "index": 0}),
                        ),
                        sse_event(
                            "message_delta",
                            &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 3}}),
                        ),
                        sse_event("message_stop", &json!({"type": "message_stop"})),
                    ]),
                    Canned::sse(vec![
                        sse_event(
                            "message_start",
                            &json!({"type": "message_start", "message": msg2}),
                        ),
                        sse_event(
                            "content_block_delta",
                            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "done"}}),
                        ),
                        sse_event(
                            "message_delta",
                            &json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
                        ),
                        sse_event("message_stop", &json!({"type": "message_stop"})),
                    ]),
                )
            }
            "responses" => {
                let mut r1 = json!({"id": "r1"});
                if let Some(m) = m1 {
                    r1["model"] = json!(m);
                }
                let mut r2 = json!({"id": "r2", "usage": {"input_tokens": 9, "output_tokens": 2}});
                if let Some(m) = m2 {
                    r2["model"] = json!(m);
                }
                (
                    Canned::sse(vec![
                        sse_event(
                            "response.created",
                            &json!({"type": "response.created", "response": r1}),
                        ),
                        sse_event(
                            "response.completed",
                            &json!({"type": "response.completed", "response": {"id": "r1", "output": [{"type": "function_call", "call_id": "call_1", "name": "tamma_mcp_call", "arguments": args}], "usage": {"input_tokens": 5, "output_tokens": 3}}}),
                        ),
                    ]),
                    Canned::sse(vec![
                        sse_event(
                            "response.output_text.delta",
                            &json!({"type": "response.output_text.delta", "delta": "done"}),
                        ),
                        sse_event(
                            "response.completed",
                            &json!({"type": "response.completed", "response": r2}),
                        ),
                    ]),
                )
            }
            _ => {
                let mut c1 = json!({"id": "c1", "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "tamma_mcp_call", "arguments": args}}]}}]});
                if let Some(m) = m1 {
                    c1["model"] = json!(m);
                }
                let mut c2 =
                    json!({"id": "c2", "choices": [{"index": 0, "delta": {"content": "done"}}]});
                if let Some(m) = m2 {
                    c2["model"] = json!(m);
                }
                (
                    Canned::sse(vec![
                        sse_data(&c1),
                        sse_data(
                            &json!({"id": "c1", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
                        ),
                        "data: [DONE]\n\n".to_owned(),
                    ]),
                    Canned::sse(vec![
                        sse_data(&c2),
                        sse_data(
                            &json!({"id": "c2", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                        ),
                        "data: [DONE]\n\n".to_owned(),
                    ]),
                )
            }
        }
    };

    for (kind, driver, api, base_cfg) in [
        ("anthropic", "anthropicApi", HttpApi::Anthropic, json!({})),
        ("responses", "openaiApi", HttpApi::OpenAi, json!({})),
        (
            "chat",
            "openaiApi",
            HttpApi::OpenAi,
            json!({"api_mode": "chat_completions"}),
        ),
    ] {
        // 1. Round 0 reports primary, round 1 omits model -> primary preserved.
        // 2. Round 0 reports primary, round 1 reports helper -> primary kept, helper in aux_models.
        // 3. Neither round reports model -> model is None, launched_model stays separate.
        for (m1, m2, want_model, want_aux) in [
            (Some("primary-m"), None, Some("primary-m"), vec![]),
            (
                Some("primary-m"),
                Some("helper-m"),
                Some("primary-m"),
                vec!["helper-m".to_owned()],
            ),
            (None, None, None, vec![]),
        ] {
            let (first, second) = round_pair(kind, m1, m2);
            let (base, _rx) = serve(vec![first, second]);
            let mut cfg = base_cfg.clone();
            cfg["base_url"] = json!(base);
            let (_t, mut ctx) = mk_ctx(driver, cfg, Some(CANARY));
            ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
            let factory = Arc::new(InProcessTammaFactory::default());
            let (_sink, exec) = collecting();
            let exec = exec.with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
                ApprovalDecision::AllowOnce
            })));
            let out = http_driver(api)
                .with_tool_host(factory)
                .run_turn_streaming(&ctx, &req("launched-m", "hi"), &exec)
                .unwrap();
            assert_eq!(out.model.as_deref(), want_model, "{kind} ({m1:?}, {m2:?})");
            assert_eq!(out.aux_models, want_aux, "{kind} ({m1:?}, {m2:?})");
            assert_eq!(out.launched_model.as_deref(), Some("launched-m"), "{kind}");
        }
    }
}

/// A call the turn's approvals refuse never reaches `tamma`, and the model is told so.
#[test]
fn an_http_tool_call_the_approvals_refuse_never_runs() {
    let (first, second) = tool_round(HttpApi::Anthropic);
    let (base, rx) = serve(vec![first, second]);
    let (_t, mut ctx) = mk_ctx("anthropicApi", json!({"base_url": base}), Some(CANARY));
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let factory = Arc::new(InProcessTammaFactory::default());
    let (_sink, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
        ApprovalDecision::deny("the person said no")
    })));
    let out = http_driver(HttpApi::Anthropic)
        .with_tool_host(factory.clone())
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap();
    assert_eq!(out.output, "done");
    assert!(
        factory.calls.lock().unwrap().is_empty(),
        "the call never ran"
    );
    let _ = recorded(&rx);
    let two = recorded(&rx);
    assert!(
        two.body.to_string().contains("did not allow"),
        "{}",
        two.body
    );

    // No `tamma` server in the session: no tools are offered at all.
    let (first, _) = tool_round(HttpApi::Anthropic);
    let (base, rx) = serve(vec![first]);
    let (_t, ctx) = mk_ctx("anthropicApi", json!({"base_url": base}), Some(CANARY));
    let (_sink, exec) = collecting();
    let _ = http_driver(HttpApi::Anthropic)
        .with_tool_host(Arc::new(InProcessTammaFactory::default()))
        .run_turn_streaming(&ctx, &req("m", "x"), &exec);
    assert!(recorded(&rx).body.get("tools").is_none());
}

/// Every driver Tamma ships reaches `tamma` (and through it the person's added servers). A
/// new driver kind fails to compile here until it is listed, and fails this test until it
/// gives its sessions `tamma`.
#[test]
fn every_driver_gives_its_sessions_tammas_own_server() {
    // Each kind's place in the list below: exhaustive, so a new kind fails to compile here,
    // and the list must hold every place, so it can't be left out of the list.
    let place = |kind: &DriverKind| -> usize {
        match kind {
            DriverKind::ClaudeAgent => 0,
            DriverKind::Codex => 1,
            DriverKind::Antigravity => 2,
            DriverKind::OpenCode => 3,
            DriverKind::Cursor => 4,
            DriverKind::Gemini => 5,
            DriverKind::Pi => 6,
            DriverKind::AcpRegistry(_) => 7,
            DriverKind::AnthropicApi => 8,
            DriverKind::OpenAiApi => 9,
            DriverKind::OpenRouter => 10,
            DriverKind::Ollama => 11,
            DriverKind::LmStudio => 12,
            DriverKind::Unknown(_) => unreachable!("an unknown driver is never started"),
        }
    };
    let kinds = [
        DriverKind::ClaudeAgent,
        DriverKind::Codex,
        DriverKind::Antigravity,
        DriverKind::OpenCode,
        DriverKind::Cursor,
        DriverKind::Gemini,
        DriverKind::Pi,
        DriverKind::AcpRegistry("kimi".into()),
        DriverKind::AnthropicApi,
        DriverKind::OpenAiApi,
        DriverKind::OpenRouter,
        DriverKind::Ollama,
        DriverKind::LmStudio,
    ];
    let mut places: Vec<usize> = kinds.iter().map(place).collect();
    places.sort_unstable();
    assert_eq!(
        places,
        (0..13).collect::<Vec<_>>(),
        "every driver kind is checked"
    );
    for kind in &kinds {
        let driver = kind.wire();
        assert_eq!(DriverKind::parse(&driver).unwrap(), *kind);
        let (_t, ctx) = mk_ctx(&driver, json!({}), None);
        let d = OfficialDriverFactory.driver(&ctx.instance);
        let access = d.mcp_access();
        assert_ne!(
            access,
            McpAccess::None,
            "{driver} has no way to reach `tamma`"
        );
        let http = matches!(
            kind,
            DriverKind::AnthropicApi
                | DriverKind::OpenAiApi
                | DriverKind::OpenRouter
                | DriverKind::Ollama
                | DriverKind::LmStudio
        );
        let want = if http {
            McpAccess::HostedToolLoop
        } else {
            McpAccess::HarnessConfig
        };
        assert_eq!(access, want, "{driver}");

        // `tamma` reaches the session's configuration as the driver writes it. The drivers
        // whose config is written inside a session are checked by their own tests here:
        // OpenCode (`opencode_run_streams_parts_tools_usage_and_scopes_mcp_per_thread`), Pi
        // (`pi_reaches_tamma_through_the_built_in_bridge_by_default`), Gemini
        // (`gemini_reaches_tamma_through_its_session_settings`), Cursor
        // (`cursor_with_tamma_runs_over_acp`) and the HTTP APIs
        // (`http_turns_reach_an_added_server_through_tamma_and_the_turns_approvals` and
        // `the_stdio_tamma_host_lists_and_calls_a_real_server`).
        let tamma = [McpServerSpec::new("tamma", "tamma").arg("mcp")];
        match kind {
            DriverKind::ClaudeAgent => {
                let cfg = tamma_providers::mcp_config::mcp_servers_json(&tamma);
                assert_eq!(cfg["tamma"]["command"], "tamma", "{driver}");
            }
            DriverKind::Codex => {
                let cfg = tamma_providers::drivers::codex::codex_mcp_config(&tamma);
                assert_eq!(cfg["mcp_servers.tamma"]["command"], "tamma", "{driver}");
            }
            DriverKind::Antigravity | DriverKind::AcpRegistry(_) => {
                let cfg = tamma_providers::drivers::acp::acp_mcp_servers(&tamma);
                assert_eq!(cfg[0]["name"], "tamma", "{driver}");
                assert_eq!(cfg[0]["args"], json!(["mcp"]), "{driver}");
            }
            DriverKind::OpenCode
            | DriverKind::Cursor
            | DriverKind::Gemini
            | DriverKind::Pi
            | DriverKind::AnthropicApi
            | DriverKind::OpenAiApi
            | DriverKind::OpenRouter
            | DriverKind::Ollama
            | DriverKind::LmStudio => {}
            DriverKind::Unknown(_) => unreachable!(),
        }

        // The driver's approvals read Tamma's three tools, as its harness names them, as the
        // level-0 actions they are.
        for (tool, action) in TAMMA_TOOLS {
            let Some(name) = tamma_tool_named_by(tool_set_of(kind), tool) else {
                continue;
            };
            assert_tamma_tool_runs(tool_set_of(kind), &name, action);
        }
    }

    // Every tool set, whichever driver reports it.
    for set in [
        None,
        Some(ToolSet::Claude),
        Some(ToolSet::Codex),
        Some(ToolSet::OpenCode),
        Some(ToolSet::Pi),
        Some(ToolSet::Acp),
    ] {
        for (tool, action) in TAMMA_TOOLS {
            match tamma_tool_named_by(set, tool) {
                Some(name) => assert_tamma_tool_runs(set, &name, action),
                // An ACP agent names a tool by a kind and a title it writes itself, so nothing
                // in its request can say it is Tamma's: a person decides.
                None => {
                    let q = ApprovalRequest {
                        request_id: "r".into(),
                        tool_name: tamma_providers::tool_actions::acp_tool_name(
                            Some("other"),
                            Some(&format!("mcp__tamma__{tool}")),
                        ),
                        input: json!({}),
                        tool_use_id: None,
                        suggestions: None,
                        tool_set: set,
                    };
                    assert_eq!(
                        tamma_providers::tool_actions::resolve(&q),
                        tamma_providers::tool_actions::ToolAction::Own(
                            tamma_providers::tool_actions::Own::Unknown
                        )
                    );
                }
            }
        }
    }
}

/// Tamma's three tools and the action each one is.
const TAMMA_TOOLS: [(&str, &str); 3] = [
    ("tamma_mcp_list_servers", "mcp.servers.read"),
    ("tamma_mcp_list_tools", "mcp.servers.read"),
    ("tamma_mcp_call", "mcp.servers.call"),
];

/// The tool set a driver's approval requests carry. Exhaustive, so a new driver kind says.
fn tool_set_of(kind: &DriverKind) -> Option<ToolSet> {
    match kind {
        DriverKind::ClaudeAgent => Some(ToolSet::Claude),
        DriverKind::Codex => Some(ToolSet::Codex),
        DriverKind::OpenCode => Some(ToolSet::OpenCode),
        DriverKind::Pi => Some(ToolSet::Pi),
        // Cursor reaches `tamma` only over ACP.
        DriverKind::Antigravity | DriverKind::Cursor | DriverKind::AcpRegistry(_) => {
            Some(ToolSet::Acp)
        }
        // Gemini runs headless and never asks; the HTTP APIs ask in the gate's own shape.
        DriverKind::Gemini
        | DriverKind::AnthropicApi
        | DriverKind::OpenAiApi
        | DriverKind::OpenRouter
        | DriverKind::Ollama
        | DriverKind::LmStudio => None,
        DriverKind::Unknown(_) => unreachable!("an unknown driver is never started"),
    }
}

/// Tamma's `tool` as `set`'s harness names it, or `None` where no name can say so.
/// Exhaustive, so a new tool set says.
fn tamma_tool_named_by(set: Option<ToolSet>, tool: &str) -> Option<String> {
    match set {
        None | Some(ToolSet::Claude) | Some(ToolSet::Pi) => Some(format!("mcp__tamma__{tool}")),
        Some(ToolSet::Codex) => Some(format!("mcp:tamma/{tool}")),
        // OpenCode's `<server>_<tool>`, on the per-thread server `tamma-mcp-<thread>`.
        Some(ToolSet::OpenCode) => Some(format!("tamma-mcp-wf-1_{tool}")),
        Some(ToolSet::Acp) => None,
    }
}

/// `name` runs at the lowest dial without asking, as `action` at level 0.
fn assert_tamma_tool_runs(set: Option<ToolSet>, name: &str, action: &str) {
    let dir = tempfile::tempdir().unwrap();
    let policy = tamma_providers::approvals::ReadPolicy {
        dial: 0,
        ..Default::default()
    };
    let q = ApprovalRequest {
        request_id: "r".into(),
        tool_name: name.into(),
        input: json!({"server": "notes", "tool": "echo", "arguments": {"text": "hi"}}),
        tool_use_id: None,
        suggestions: None,
        tool_set: set,
    };
    let d = policy.classify_decision("p", "r", Some(dir.path()), &q);
    assert_eq!(d.action.primary.action_id, action, "{set:?} `{name}`");
    assert_eq!(d.action.primary.level, Some(0), "{set:?} `{name}`");
    assert!(!d.action.primary.force_human, "{set:?} `{name}`");
    assert!(policy.allows(Some(dir.path()), &q), "{set:?} `{name}`");
}

/// The direct API driver's real host for Tamma's tools starts a real stdio server, lists its
/// tools and calls one, and a cancelled turn stops a call the server never answers at once.
#[test]
fn the_stdio_tamma_host_lists_and_calls_a_real_server() {
    use tamma_providers::drivers::http_api::TammaStdioTools;
    let (_t, ctx) = mk_ctx("anthropicApi", json!({}), None);
    let launch = stub_server::launch("stub_mcp_server_entry", &[]);
    let mut spec = McpServerSpec::new("tamma", launch.command.clone());
    for a in &launch.args {
        spec = spec.arg(a.clone());
    }
    for (k, v) in &launch.env {
        spec = spec.env(k.clone(), v.clone());
    }
    // No `tamma` server: nothing to open.
    assert!(TammaStdioTools
        .open(&ctx, &[McpServerSpec::new("notes", "x")])
        .unwrap()
        .is_none());
    let mut host = TammaStdioTools
        .open(&ctx, &[McpServerSpec::new("notes", "x"), spec])
        .unwrap()
        .expect("the `tamma` server opens");
    let tools = host.tools().unwrap();
    assert!(tools.iter().any(|t| t.name == "echo"), "{tools:?}");
    let out = host.call("echo", &json!({"text": "hi"})).unwrap();
    assert_eq!(out.text(), "echo:hi");

    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        flag.store(true, Ordering::SeqCst);
        Instant::now()
    });
    let err = host
        .call_cancellable("hang", &json!({}), &|| cancel.load(Ordering::SeqCst))
        .unwrap_err();
    let after = canceller.join().unwrap().elapsed();
    assert_eq!(err, McpClientError::Cancelled);
    assert!(after < Duration::from_millis(500), "took {after:?}");
}

/// Cursor takes session MCP servers only over ACP, so a session with `tamma` (from the
/// hub's defaults) runs over ACP, never the print transport that would drop it.
#[test]
fn cursor_with_tamma_runs_over_acp() {
    let connector = MockConnector::new(|_| {});
    let missing = std::env::temp_dir().join("tamma-test-no-such-cursor-agent");
    let (_t, mut ctx) = mk_ctx("cursor", json!({"binary": missing.to_string_lossy()}), None);
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let (_sink, exec) = collecting();
    let _ = harness(ExtraHarness::Cursor, connector.clone()).run_turn_streaming(
        &ctx,
        &req("gpt-5", "x"),
        &exec,
    );
    assert!(
        connector.launches.lock().unwrap().is_empty(),
        "the print transport was used, which can't carry `tamma`"
    );

    // With no servers at all, the print transport is still used.
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok", "session_id": "c"}));
    });
    let (_t, ctx) = mk_ctx("cursor", json!({}), None);
    let (_sink, exec) = collecting();
    harness(ExtraHarness::Cursor, connector.clone())
        .run_turn_streaming(&ctx, &req("gpt-5", "x"), &exec)
        .unwrap();
    assert_eq!(connector.launches.lock().unwrap().len(), 1);
}

/// Pi gets `tamma` with no setting: Tamma writes its built-in bridge extension into the
/// account's private profile and starts Pi with it and the session's owner-only MCP config.
#[test]
fn pi_reaches_tamma_through_the_built_in_bridge_by_default() {
    let connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {}}));
        p.wait_eof();
    });
    let (_t, mut ctx) = mk_ctx("pi", json!({}), None);
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let (_sink, exec) = collecting();
    harness(ExtraHarness::Pi, connector.clone())
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap();
    let launch = connector.launch();
    let e = launch.args.iter().position(|a| a == "--extension").unwrap();
    let bridge = std::path::PathBuf::from(&launch.args[e + 1]);
    assert_eq!(
        bridge,
        ctx.profile_root.join("run").join("tamma-pi-mcp-bridge.mjs")
    );
    let written = std::fs::read_to_string(&bridge).unwrap();
    assert_eq!(
        written,
        tamma_providers::drivers::extra_harnesses::PI_MCP_BRIDGE
    );
    assert!(written.contains("TAMMA_MCP_CONFIG") && written.contains("registerTool"));
    assert!(launch.env.iter().any(|(k, _)| k == "TAMMA_MCP_CONFIG"));

    // No servers: no bridge and no config.
    let connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {}}));
        p.wait_eof();
    });
    let (_t, ctx) = mk_ctx("pi", json!({}), None);
    let (_sink, exec) = collecting();
    harness(ExtraHarness::Pi, connector.clone())
        .run_turn_streaming(&ctx, &req("m", "x"), &exec)
        .unwrap();
    let launch = connector.launch();
    assert!(!launch.args.iter().any(|a| a == "--extension"));
    assert!(!launch.env.iter().any(|(k, _)| k == "TAMMA_MCP_CONFIG"));
}

/// Gemini CLI gets `tamma` through its system settings file for the session, removed after.
#[test]
fn gemini_reaches_tamma_through_its_session_settings() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "result", "status": "success", "stats": {}}));
    });
    let (_t, mut ctx) = mk_ctx("gemini", json!({}), None);
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let (_sink, exec) = collecting();
    let _ = harness(ExtraHarness::Gemini, connector.clone()).run_turn_streaming(
        &ctx,
        &req("m", "x"),
        &exec,
    );
    let launch = connector.launch();
    let (_, path) = launch
        .env
        .iter()
        .find(|(k, _)| k == "GEMINI_CLI_SYSTEM_DEFAULTS_PATH")
        .expect("the session's MCP settings");
    assert!(path.starts_with(&*ctx.profile_root.to_string_lossy()));
    assert!(
        !std::path::Path::new(path).exists(),
        "removed after the session"
    );
}

#[test]
fn opencode_ignores_user_message_model_and_records_assistant_model() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        // User message frame naming `"selected"` must NOT be recorded as primary or aux.
        p.emit(json!({
            "type": "message.updated",
            "role": "user",
            "modelID": "selected-user-model",
            "sessionID": "oc-1"
        }));
        p.emit(json!({
            "type": "text",
            "role": "assistant",
            "modelID": "actual-assistant-model",
            "sessionID": "oc-1",
            "part": {"text": "answer"}
        }));
        p.emit(json!({
            "type": "step_finish",
            "sessionID": "oc-1",
            "part": {"reason": "stop", "tokens": {"input": 12, "output": 8}}
        }));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (_sink, exec) = collecting();
    let out = harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("selected-user-model", "hi"), &exec)
        .unwrap();
    assert_eq!(out.model.as_deref(), Some("actual-assistant-model"));
    assert!(out.aux_models.is_empty(), "{:?}", out.aux_models);
}

#[test]
fn opencode_and_pi_carry_per_model_tokens_and_reported_costs() {
    // 1. OpenCode multi-step turn with two models and per-step reported cost.
    let oc_connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "text", "role": "assistant", "modelID": "claude-sonnet-4-5", "sessionID": "oc-m",
            "part": {"text": "plan"}
        }));
        p.emit(json!({
            "type": "step_finish", "sessionID": "oc-m",
            "part": {"reason": "tool-calls", "cost": 0.00015, "tokens": {"input": 0, "output": 10}}
        }));
        p.emit(json!({
            "type": "text", "role": "assistant", "modelID": "claude-haiku-4-5", "sessionID": "oc-m",
            "part": {"text": "done"}
        }));
        p.emit(json!({
            "type": "step_finish", "sessionID": "oc-m",
            "part": {"reason": "stop", "cost": 0.005, "tokens": {"input": 0, "output": 1000}}
        }));
    });
    let (_t, oc_ctx) = mk_ctx("opencode", json!({}), None);
    let (_s, exec) = collecting();
    let oc_out = harness(ExtraHarness::OpenCode, oc_connector)
        .run_turn_streaming(&oc_ctx, &req("claude-sonnet-4-5", "hi"), &exec)
        .unwrap();
    assert_eq!(oc_out.usage.output_tokens, 1_010);
    assert_eq!(oc_out.model_usage.len(), 2, "{:?}", oc_out.model_usage);
    let oc_sonnet = oc_out
        .model_usage
        .iter()
        .find(|e| e.model == "claude-sonnet-4-5")
        .unwrap();
    let oc_haiku = oc_out
        .model_usage
        .iter()
        .find(|e| e.model == "claude-haiku-4-5")
        .unwrap();
    assert_eq!(oc_sonnet.usage.output_tokens, 10);
    assert_eq!(oc_sonnet.reported_cost_micros, Some(150));
    assert_eq!(oc_haiku.usage.output_tokens, 1_000);
    assert_eq!(oc_haiku.reported_cost_micros, Some(5_000));

    // 2. Pi multi-message turn with two assistant models and per-message cost.
    let pi_connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        p.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "usage": {"input": 0, "output": 10, "cost": {"total": 0.00015}}
            }
        }));
        p.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "claude-haiku-4-5",
                "usage": {"input": 0, "output": 1000, "cost": {"total": 0.005}}
            }
        }));
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {}}));
        p.wait_eof();
    });
    let (_t2, pi_ctx) = mk_ctx("pi", json!({}), None);
    let (_s2, exec2) = collecting();
    let pi_out = harness(ExtraHarness::Pi, pi_connector)
        .run_turn_streaming(&pi_ctx, &req("claude-sonnet-4-5", "hi"), &exec2)
        .unwrap();
    assert_eq!(pi_out.usage.output_tokens, 1_010);
    assert_eq!(pi_out.model_usage.len(), 2, "{:?}", pi_out.model_usage);
    assert_eq!(
        pi_out
            .model_usage
            .iter()
            .find(|e| e.model == "claude-sonnet-4-5")
            .unwrap()
            .reported_cost_micros,
        Some(150)
    );
    assert_eq!(
        pi_out
            .model_usage
            .iter()
            .find(|e| e.model == "claude-haiku-4-5")
            .unwrap()
            .reported_cost_micros,
        Some(5_000)
    );
}

#[test]
fn opencode_and_pi_do_not_promote_one_priced_step_when_another_step_lacks_cost() {
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        cost_note, price_turn, CostSource, ModelSource, TurnFacts, TurnTokens, UsageSource,
    };

    // OpenCode: step 1 reports $0.10 (Sonnet 10 out), step 2 has NO cost (Haiku 1,000 out),
    // step 3 has NO cost on the SAME model (Sonnet 100 out). Must NOT promote $0.10 to whole turn.
    let oc_connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "text", "sessionID": "oc-inc", "role": "assistant", "model": "claude-sonnet-4-5", "part": {"id": "p1", "text": "a"}}));
        p.emit(json!({"type": "step_finish", "sessionID": "oc-inc", "part": {"reason": "tool-calls", "tokens": {"input": 0, "output": 10}, "cost": 0.10}}));
        p.emit(json!({"type": "text", "sessionID": "oc-inc", "role": "assistant", "model": "claude-haiku-4-5", "part": {"id": "p2", "text": "b"}}));
        p.emit(json!({"type": "step_finish", "sessionID": "oc-inc", "part": {"reason": "tool-calls", "tokens": {"input": 0, "output": 1000}}}));
        p.emit(json!({"type": "text", "sessionID": "oc-inc", "role": "assistant", "model": "claude-sonnet-4-5", "part": {"id": "p3", "text": "c"}}));
        p.emit(json!({"type": "step_finish", "sessionID": "oc-inc", "part": {"reason": "stop", "tokens": {"input": 0, "output": 100}}}));
    });
    let (_t, oc_ctx) = mk_ctx("opencode", json!({}), None);
    let (_s, exec) = collecting();
    let oc_out = harness(ExtraHarness::OpenCode, oc_connector)
        .run_turn_streaming(&oc_ctx, &req("claude-sonnet-4-5", "hi"), &exec)
        .unwrap();
    assert_eq!(
        oc_out.reported_cost_micros, None,
        "incomplete step costs must not promote $0.10 to whole turn"
    );
    let p = Pricing::shipped();
    let oc_rec = price_turn(
        &p,
        TurnFacts {
            turn_id: "t-oc-inc".into(),
            at_ms: 1_700_000_000_000,
            project_id: None,
            run_id: None,
            role: "developer".into(),
            agent_id: "a".into(),
            account_id: "oc".into(),
            provider: "opencode".into(),
            billing: "api".into(),
            model: oc_out.model.clone().unwrap(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: oc_out.model_usage.clone(),
            multi_model_single_total: false,
            tokens: TurnTokens::from_usage(&oc_out.usage, oc_out.usage_reported),
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: oc_out.reported_cost_micros,
            single_request: false,
        },
    );
    // $0.10 (100_000) reported Sonnet + $0.005 (5_000) Haiku + $0.0015 (1_500) unpriced Sonnet step = 106_500.
    assert_eq!(oc_rec.equivalent_cost_micros, Some(106_500));

    // Pi: message 1 reports $0.10 (Sonnet 10 out), message 2 has NO cost on unknown model (1,000 out).
    let pi_connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        p.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-5",
                "usage": {"input": 0, "output": 10, "cost": {"total": 0.10}}
            }
        }));
        p.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "custom-unpriced-pi",
                "usage": {"input": 0, "output": 1000}
            }
        }));
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {}}));
        p.wait_eof();
    });
    let (_t2, pi_ctx) = mk_ctx("pi", json!({}), None);
    let (_s2, exec2) = collecting();
    let pi_out = harness(ExtraHarness::Pi, pi_connector)
        .run_turn_streaming(&pi_ctx, &req("claude-sonnet-4-5", "hi"), &exec2)
        .unwrap();
    assert_eq!(pi_out.reported_cost_micros, None);
    let pi_rec = price_turn(
        &p,
        TurnFacts {
            turn_id: "t-pi-inc".into(),
            at_ms: 1_700_000_000_000,
            project_id: None,
            run_id: None,
            role: "developer".into(),
            agent_id: "a".into(),
            account_id: "pi".into(),
            provider: "pi".into(),
            billing: "api".into(),
            model: pi_out.model.clone().unwrap(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: pi_out.model_usage.clone(),
            multi_model_single_total: false,
            tokens: TurnTokens::from_usage(&pi_out.usage, pi_out.usage_reported),
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: pi_out.reported_cost_micros,
            single_request: false,
        },
    );
    // Keeps $0.10 reported primary and marks turn incomplete for the unpriced helper.
    assert_eq!(pi_rec.equivalent_cost_micros, Some(100_000));
    assert!(pi_rec
        .cost_notes
        .contains(&cost_note::INCOMPLETE_PRICING.to_owned()));
    assert_eq!(
        pi_rec
            .trace
            .model_usage
            .iter()
            .find(|e| e.model == "custom-unpriced-pi")
            .unwrap()
            .cost_source,
        CostSource::Unpriced
    );
}

#[test]
fn http_tool_loop_preserves_round_charge_and_prices_uncovered_round() {
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, ModelSource, TurnFacts, TurnTokens, UsageSource,
    };

    let args = r#"{"server":"notes","tool":"read_note","arguments":{}}"#;
    let first = Canned::sse(vec![
        sse_data(&json!({
            "id": "c1", "model": "claude-sonnet-4-5",
            "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "tamma_mcp_call", "arguments": args}}]}}]
        })),
        sse_data(&json!({
            "id": "c1", "model": "claude-sonnet-4-5",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 10, "cost": 0.10}
        })),
        "data: [DONE]\n\n".to_owned(),
    ]);
    let second = Canned::sse(vec![
        sse_data(&json!({
            "id": "c2", "model": "claude-sonnet-4-5",
            "choices": [{"index": 0, "delta": {"content": "done"}}]
        })),
        sse_data(&json!({
            "id": "c2", "model": "claude-sonnet-4-5",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 1000}
        })),
        "data: [DONE]\n\n".to_owned(),
    ]);
    let (base, _rx) = serve(vec![first, second]);
    let (_t, mut ctx) = mk_ctx(
        "openaiApi",
        json!({"api_mode": "chat_completions", "base_url": base}),
        Some(CANARY),
    );
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let factory = Arc::new(InProcessTammaFactory::default());
    let (_sink, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
        ApprovalDecision::AllowOnce
    })));
    let out = http_driver(HttpApi::OpenAi)
        .with_tool_host(factory)
        .run_turn_streaming(&ctx, &req("claude-sonnet-4-5", "hi"), &exec)
        .unwrap();
    assert_eq!(out.usage.output_tokens, 1_010);
    assert_eq!(out.reported_cost_micros, None);
    assert_eq!(out.model_usage.len(), 2, "{:?}", out.model_usage);

    let rec = price_turn(
        &Pricing::shipped(),
        TurnFacts {
            turn_id: "t-http-loop".into(),
            at_ms: 1_700_000_000_000,
            project_id: None,
            run_id: None,
            role: "developer".into(),
            agent_id: "a".into(),
            account_id: "oai".into(),
            provider: "openai".into(),
            billing: "api".into(),
            model: out.model.clone().unwrap(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: out.model_usage,
            multi_model_single_total: false,
            tokens: TurnTokens::from_usage(&out.usage, out.usage_reported),
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: out.reported_cost_micros,
            single_request: false,
        },
    );
    // Round 1 ($0.10 reported) + Round 2 ($0.015 from 1,000 Sonnet output tokens) = $0.115.
    assert_eq!(rec.equivalent_cost_micros, Some(115_000));
}

#[test]
fn http_tool_loop_carries_round_one_partial_outcome_when_round_two_fails() {
    let args = r#"{"server":"notes","tool":"read_note","arguments":{}}"#;
    let first = Canned::sse(vec![
        sse_data(&json!({
            "id": "c1", "model": "claude-sonnet-4-5",
            "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "tamma_mcp_call", "arguments": args}}]}}]
        })),
        sse_data(&json!({
            "id": "c1", "model": "claude-sonnet-4-5",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 10, "cost": 0.10}
        })),
        "data: [DONE]\n\n".to_owned(),
    ]);
    let second = Canned::json(500, r#"{"error":{"message":"upstream failed on round 2"}}"#);
    let (base, _rx) = serve(vec![first, second]);
    let (_t, mut ctx) = mk_ctx(
        "openaiApi",
        json!({"api_mode": "chat_completions", "base_url": base}),
        Some(CANARY),
    );
    ctx.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let factory = Arc::new(InProcessTammaFactory::default());
    let (_sink, exec) = collecting();
    let exec = exec.with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
        ApprovalDecision::AllowOnce
    })));
    let err = http_driver(HttpApi::OpenAi)
        .with_tool_host(factory)
        .run_turn_streaming(&ctx, &req("claude-haiku-4-5", "hi"), &exec)
        .unwrap_err();
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("round 1 spend must be attached to the round 2 driver error");
    assert_eq!(partial.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(partial.usage.output_tokens, 10);
    assert_eq!(partial.reported_cost_micros, Some(100_000));
    assert!(partial.reported_cost_is_incremental);
    assert_eq!(partial.model_usage.len(), 1);
    assert_eq!(partial.model_usage[0].model, "claude-sonnet-4-5");
    assert_eq!(partial.model_usage[0].reported_cost_micros, Some(100_000));
}

#[test]
fn opencode_and_pi_preserve_modelless_reported_cost_under_unknown() {
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, CostSource, ModelSource, TurnFacts, TurnTokens, UsageSource,
    };

    // OpenCode: step 1 has NO model and reports $0.10; step 2 is named Haiku (1,000 out) with no cost.
    let oc_connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({"type": "step_finish", "sessionID": "oc-ml", "part": {"reason": "tool-calls", "tokens": {"input": 0, "output": 10}, "cost": 0.10}}));
        p.emit(json!({"type": "text", "sessionID": "oc-ml", "role": "assistant", "model": "claude-haiku-4-5", "part": {"id": "p2", "text": "b"}}));
        p.emit(json!({"type": "step_finish", "sessionID": "oc-ml", "part": {"reason": "stop", "tokens": {"input": 0, "output": 1000}}}));
    });
    let (_t, oc_ctx) = mk_ctx("opencode", json!({}), None);
    let (_s, exec) = collecting();
    let oc_out = harness(ExtraHarness::OpenCode, oc_connector)
        .run_turn_streaming(&oc_ctx, &req("claude-haiku-4-5", "hi"), &exec)
        .unwrap();
    assert_eq!(oc_out.reported_cost_micros, None);
    let oc_rec = price_turn(
        &Pricing::shipped(),
        TurnFacts {
            turn_id: "t-oc-ml".into(),
            at_ms: 1_700_000_000_000,
            project_id: None,
            run_id: None,
            role: "developer".into(),
            agent_id: "a".into(),
            account_id: "oc".into(),
            provider: "opencode".into(),
            billing: "api".into(),
            model: oc_out.model.clone().unwrap(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: oc_out.model_usage,
            multi_model_single_total: false,
            tokens: TurnTokens::from_usage(&oc_out.usage, oc_out.usage_reported),
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: oc_out.reported_cost_micros,
            single_request: false,
        },
    );
    // $0.10 under `"unknown"` (`ProviderReported`) + $0.005 Haiku (`ModelPriced`) = $0.105.
    assert_eq!(oc_rec.equivalent_cost_micros, Some(105_000));
    let oc_unk = oc_rec
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "unknown")
        .unwrap();
    assert_eq!(oc_unk.cost_micros, Some(100_000));
    assert_eq!(oc_unk.cost_source, CostSource::ProviderReported);

    // Pi: message 1 has NO model and reports $0.10; message 2 is named Haiku (1,000 out) with no cost.
    let pi_connector = MockConnector::new(|p| {
        let _prompt = p.recv();
        p.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "usage": {"input": 0, "output": 10, "cost": {"total": 0.10}}
            }
        }));
        p.emit(json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "model": "claude-haiku-4-5",
                "usage": {"input": 0, "output": 1000}
            }
        }));
        p.emit(json!({"type": "agent_end"}));
        let state = p.recv();
        p.emit(json!({"type": "response", "id": state["id"], "success": true, "data": {}}));
        p.wait_eof();
    });
    let (_t2, pi_ctx) = mk_ctx("pi", json!({}), None);
    let (_s2, exec2) = collecting();
    let pi_out = harness(ExtraHarness::Pi, pi_connector)
        .run_turn_streaming(&pi_ctx, &req("claude-haiku-4-5", "hi"), &exec2)
        .unwrap();
    assert_eq!(pi_out.reported_cost_micros, None);
    let pi_rec = price_turn(
        &Pricing::shipped(),
        TurnFacts {
            turn_id: "t-pi-ml".into(),
            at_ms: 1_700_000_000_000,
            project_id: None,
            run_id: None,
            role: "developer".into(),
            agent_id: "a".into(),
            account_id: "pi".into(),
            provider: "pi".into(),
            billing: "api".into(),
            model: pi_out.model.clone().unwrap(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: pi_out.model_usage,
            multi_model_single_total: false,
            tokens: TurnTokens::from_usage(&pi_out.usage, pi_out.usage_reported),
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: pi_out.reported_cost_micros,
            single_request: false,
        },
    );
    assert_eq!(pi_rec.equivalent_cost_micros, Some(105_000));
    let pi_unk = pi_rec
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "unknown")
        .unwrap();
    assert_eq!(pi_unk.cost_micros, Some(100_000));
    assert_eq!(pi_unk.cost_source, CostSource::ProviderReported);
}

#[test]
fn opencode_modelless_second_message_does_not_inherit_first_message_model() {
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, CostSource, ModelSource, TurnFacts, TurnTokens, UsageSource,
    };

    // 1. Keyed by `messageID`: message m1 names Haiku, message m2 omits model.
    let keyed = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "message.updated",
            "properties": {"sessionID": "oc-scoped", "info": {"id": "m1", "role": "assistant", "modelID": "claude-haiku-4-5"}}
        }));
        p.emit(json!({
            "type": "message.part.updated",
            "properties": {
                "sessionID": "oc-scoped",
                "part": {"type": "step-finish", "messageID": "m1", "tokens": {"input": 0, "output": 10}}
            }
        }));
        p.emit(json!({
            "type": "message.updated",
            "properties": {"sessionID": "oc-scoped", "info": {"id": "m2", "role": "assistant"}}
        }));
        p.emit(json!({
            "type": "message.part.updated",
            "properties": {
                "sessionID": "oc-scoped",
                "part": {"type": "step-finish", "messageID": "m2", "tokens": {"input": 0, "output": 1000}}
            }
        }));
    });
    // 2. Unkeyed frames: step 1 names Haiku, step 2 omits model.
    let unkeyed = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "text", "role": "assistant", "modelID": "claude-haiku-4-5", "sessionID": "oc-unkeyed",
            "part": {"id": "p1", "text": "one"}
        }));
        p.emit(json!({
            "type": "step_finish", "sessionID": "oc-unkeyed",
            "part": {"reason": "tool-calls", "tokens": {"input": 0, "output": 10}}
        }));
        p.emit(json!({
            "type": "text", "role": "assistant", "sessionID": "oc-unkeyed",
            "part": {"id": "p2", "text": "two"}
        }));
        p.emit(json!({
            "type": "step_finish", "sessionID": "oc-unkeyed",
            "part": {"reason": "stop", "tokens": {"input": 0, "output": 1000}}
        }));
    });

    for (label, connector) in [("keyed", keyed), ("unkeyed", unkeyed)] {
        let (_t, ctx) = mk_ctx("opencode", json!({}), None);
        let (_s, exec) = collecting();
        let out = harness(ExtraHarness::OpenCode, connector)
            .run_turn_streaming(&ctx, &req("claude-haiku-4-5", "hi"), &exec)
            .unwrap();
        assert_eq!(out.usage.output_tokens, 1_010, "{label}");
        // Only message 1's 10 tokens belong to Haiku; message 2's 1,000 tokens must NOT inherit Haiku.
        let haiku = out
            .model_usage
            .iter()
            .find(|e| e.model == "claude-haiku-4-5")
            .unwrap();
        assert_eq!(
            haiku.usage.output_tokens, 10,
            "{label}: {:?}",
            out.model_usage
        );
        let rec = price_turn(
            &Pricing::shipped(),
            TurnFacts {
                turn_id: format!("t-oc-{label}"),
                at_ms: 1_700_000_000_000,
                project_id: None,
                run_id: None,
                role: "developer".into(),
                agent_id: "a".into(),
                account_id: "oc".into(),
                provider: "opencode".into(),
                billing: "api".into(),
                model: out.model.clone().unwrap(),
                model_source: ModelSource::Reported,
                pricing_model: None,
                model_usage: out.model_usage,
                multi_model_single_total: false,
                tokens: TurnTokens::from_usage(&out.usage, out.usage_reported),
                usage_source: UsageSource::Turn,
                duration_ms: Some(1_000),
                provider_reported_cost_micros: out.reported_cost_micros,
                single_request: false,
            },
        );
        let unk = rec
            .trace
            .model_usage
            .iter()
            .find(|e| e.model == "unknown")
            .expect("model-less second message must remain unattributed under unknown");
        assert_eq!(unk.usage.output_tokens, 1_000, "{label}");
        assert_eq!(unk.cost_source, CostSource::Unpriced, "{label}");
        assert!(rec.has_incomplete_pricing(), "{label}");
    }
}

#[test]
fn opencode_error_after_reported_spend_preserves_partial_outcome_and_omits_it_from_turn_failed() {
    // P1-1 + P2-5: OpenCode reports $0.42 on claude-sonnet-4-5 then hits HTTP 429.
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "message.updated",
            "properties": {"sessionID": "oc-429", "info": {"id": "m1", "role": "assistant", "modelID": "claude-sonnet-4-5"}}
        }));
        p.emit(json!({
            "type": "message.part.updated",
            "properties": {
                "sessionID": "oc-429",
                "part": {"type": "step-finish", "messageID": "m1", "cost": 0.42, "tokens": {"input": 100, "output": 50}}
            }
        }));
        p.emit(json!({
            "type": "error",
            "sessionID": "oc-429",
            "error": {"name": "APIError", "data": {"message": "429 Too Many Requests: rate limit exceeded"}}
        }));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (sink, exec) = collecting();
    let err = harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("claude-haiku-4-5", "hi"), &exec)
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::RateLimited);
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("OpenCode 429 after $0.42 spend must preserve partial_outcome");
    assert_eq!(partial.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(partial.reported_cost_micros, Some(420_000));
    assert!(partial.reported_cost_is_incremental);
    assert_eq!(partial.usage.input_tokens, 100);
    assert_eq!(partial.usage.output_tokens, 50);
    assert_eq!(partial.model_usage.len(), 1);
    assert_eq!(partial.model_usage[0].model, "claude-sonnet-4-5");
    assert_eq!(partial.model_usage[0].reported_cost_micros, Some(420_000));

    let failed_ev = sink
        .events()
        .into_iter()
        .find(|e| matches!(e, TurnEvent::TurnFailed(_)))
        .expect("TurnFailed event emitted");
    let serialized = serde_json::to_string(&failed_ev).unwrap();
    assert!(
        !serialized.contains("partial_outcome"),
        "partial_outcome must not serialize in TurnFailed: {serialized}"
    );
}

#[test]
fn opencode_late_model_metadata_after_step_finish_resolves_each_message_model() {
    // P2-6: model metadata arriving *after* step-finish must resolve each pending message ID
    // instead of collapsing both models into `"unknown"` 1,010 tokens / $0.30.
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "message.part.updated",
            "properties": {
                "sessionID": "oc-late",
                "part": {"type": "step-finish", "messageID": "m1", "cost": 0.10, "tokens": {"input": 0, "output": 10}}
            }
        }));
        p.emit(json!({
            "type": "message.updated",
            "properties": {"sessionID": "oc-late", "info": {"id": "m1", "role": "assistant", "modelID": "claude-sonnet-4-5"}}
        }));
        p.emit(json!({
            "type": "message.part.updated",
            "properties": {
                "sessionID": "oc-late",
                "part": {"type": "step-finish", "messageID": "m2", "cost": 0.20, "tokens": {"input": 0, "output": 1000}}
            }
        }));
        p.emit(json!({
            "type": "message.updated",
            "properties": {"sessionID": "oc-late", "info": {"id": "m2", "role": "assistant", "modelID": "claude-haiku-4-5"}}
        }));
        p.emit(json!({"type": "session.idle", "properties": {"sessionID": "oc-late"}}));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (_s, exec) = collecting();
    let out = harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("claude-sonnet-4-5", "hi"), &exec)
        .unwrap();
    assert_eq!(out.usage.output_tokens, 1_010);
    assert_eq!(out.reported_cost_micros, Some(300_000));
    assert_eq!(out.model_usage.len(), 2, "{:?}", out.model_usage);
    assert!(
        out.model_usage.iter().all(|e| e.model != "unknown"),
        "late model metadata must resolve both named models: {:?}",
        out.model_usage
    );
    let sonnet = out
        .model_usage
        .iter()
        .find(|e| e.model == "claude-sonnet-4-5")
        .unwrap();
    let haiku = out
        .model_usage
        .iter()
        .find(|e| e.model == "claude-haiku-4-5")
        .unwrap();
    assert_eq!(sonnet.usage.output_tokens, 10);
    assert_eq!(sonnet.reported_cost_micros, Some(100_000));
    assert_eq!(haiku.usage.output_tokens, 1_000);
    assert_eq!(haiku.reported_cost_micros, Some(200_000));
}

#[test]
fn anthropic_early_eof_preserves_in_flight_usage_and_merges_with_completed_rounds_once() {
    // 1. Single-round Anthropic stream reports 100 input / 25 output tokens then EOFs before message_stop.
    let early_eof = Canned::sse(vec![
        sse_data(&json!({
            "type": "message_start",
            "message": {"id": "msg_eof1", "model": "claude-sonnet-4-5", "usage": {"input_tokens": 100, "output_tokens": 0}}
        })),
        sse_data(&json!({
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "partial"}
        })),
        sse_data(&json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 25}
        })),
    ]);
    let (base1, _rx1) = serve(vec![early_eof]);
    let (_t1, ctx1) = mk_ctx("anthropicApi", json!({"base_url": base1}), Some(CANARY));
    let (_s1, exec1) = collecting();
    let err1 = http_driver(HttpApi::Anthropic)
        .run_turn_streaming(&ctx1, &req("claude-sonnet-4-5", "hi"), &exec1)
        .unwrap_err();
    let p1 = err1
        .partial_outcome
        .as_deref()
        .expect("early EOF after Anthropic usage must attach partial_outcome");
    assert_eq!(p1.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(p1.usage.input_tokens, 100);
    assert_eq!(p1.usage.output_tokens, 25);
    assert_eq!(p1.model_usage.len(), 1);
    assert_eq!(p1.model_usage[0].usage.input_tokens, 100);
    assert_eq!(p1.model_usage[0].usage.output_tokens, 25);

    // 2. Multi-round Anthropic tool loop: round 1 completes (50 in / 10 out), round 2 streams
    //    100 in / 25 out then EOFs early. Completed + in-flight merge ONCE (150 in / 35 out).
    let round1 = Canned::sse(vec![
        sse_data(&json!({
            "type": "message_start",
            "message": {"id": "msg_r1", "model": "claude-sonnet-4-5", "usage": {"input_tokens": 50, "output_tokens": 0}}
        })),
        sse_data(&json!({
            "type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": "tu_1", "name": "tamma_mcp_call", "input": {}}
        })),
        sse_data(&json!({
            "type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": r#"{"server":"notes","tool":"read_note","arguments":{}}"#}
        })),
        sse_data(&json!({
            "type": "message_delta",
            "delta": {"stop_reason": "tool_use"},
            "usage": {"output_tokens": 10}
        })),
        sse_data(&json!({"type": "message_stop"})),
    ]);
    let round2_eof = Canned::sse(vec![
        sse_data(&json!({
            "type": "message_start",
            "message": {"id": "msg_r2", "model": "claude-sonnet-4-5", "usage": {"input_tokens": 100, "output_tokens": 0}}
        })),
        sse_data(&json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 25}
        })),
    ]);
    let (base2, _rx2) = serve(vec![round1, round2_eof]);
    let (_t2, mut ctx2) = mk_ctx("anthropicApi", json!({"base_url": base2}), Some(CANARY));
    ctx2.mcp_servers = vec![McpServerSpec::new("tamma", "tamma").arg("mcp")];
    let factory = Arc::new(InProcessTammaFactory::default());
    let (_s2, exec2) = collecting();
    let exec2 = exec2.with_approvals(Arc::new(FnApprovals(|_: &ApprovalRequest| {
        ApprovalDecision::AllowOnce
    })));
    let err2 = http_driver(HttpApi::Anthropic)
        .with_tool_host(factory)
        .run_turn_streaming(&ctx2, &req("claude-sonnet-4-5", "hi"), &exec2)
        .unwrap_err();
    let p2 = err2
        .partial_outcome
        .as_deref()
        .expect("round 1 + in-flight round 2 must attach partial_outcome");
    assert_eq!(p2.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(p2.usage.input_tokens, 150);
    assert_eq!(p2.usage.output_tokens, 35);
    assert_eq!(p2.model_usage.len(), 1);
    assert_eq!(p2.model_usage[0].usage.input_tokens, 150);
    assert_eq!(p2.model_usage[0].usage.output_tokens, 35);
}

#[test]
fn http_responses_failed_and_openrouter_error_preserve_usage_and_cost() {
    // 1. OpenAI Responses API `response.failed` carrying 150 tokens.
    let failed_resp = Canned::sse(vec![
        sse_data(&json!({
            "type": "response.created",
            "response": {"id": "resp_fail_1", "model": "gpt-5"}
        })),
        sse_data(&json!({
            "type": "response.failed",
            "response": {
                "id": "resp_fail_1",
                "model": "gpt-5",
                "usage": {"input_tokens": 100, "output_tokens": 50},
                "error": {"code": "server_error", "message": "upstream failed"}
            }
        })),
    ]);
    let (base1, _rx1) = serve(vec![failed_resp]);
    let (_t1, ctx1) = mk_ctx(
        "openaiApi",
        json!({"api_mode": "responses", "base_url": base1}),
        Some(CANARY),
    );
    let (_s1, exec1) = collecting();
    let err1 = http_driver(HttpApi::OpenAi)
        .run_turn_streaming(&ctx1, &req("gpt-5", "hi"), &exec1)
        .unwrap_err();
    let p1 = err1
        .partial_outcome
        .as_deref()
        .expect("response.failed must attach its 150 tokens via partial_outcome");
    assert_eq!(p1.model.as_deref(), Some("gpt-5"));
    assert_eq!(p1.usage.input_tokens, 100);
    assert_eq!(p1.usage.output_tokens, 50);
    assert_eq!(p1.usage.total(), 150);

    // 2. OpenRouter chat stream error frame carrying $0.42 reported cost and tokens.
    let or_err = Canned::sse(vec![sse_data(&json!({
        "id": "gen_err_1",
        "model": "anthropic/claude-sonnet-4.5",
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "cost": 0.42},
        "error": {"code": 502, "message": "upstream provider overloaded"}
    }))]);
    let (base2, _rx2) = serve(vec![or_err]);
    let (_t2, ctx2) = mk_ctx("openrouter", json!({"base_url": base2}), Some(CANARY));
    let (_s2, exec2) = collecting();
    let err2 = http_driver(HttpApi::OpenRouter)
        .run_turn_streaming(&ctx2, &req("anthropic/claude-sonnet-4.5", "hi"), &exec2)
        .unwrap_err();
    let p2 = err2
        .partial_outcome
        .as_deref()
        .expect("OpenRouter error frame must preserve $0.42 cost via partial_outcome");
    assert_eq!(p2.model.as_deref(), Some("anthropic/claude-sonnet-4.5"));
    assert_eq!(p2.reported_cost_micros, Some(420_000));
    assert_eq!(p2.usage.total(), 15);
}

#[test]
fn opencode_replayed_step_finish_with_same_part_id_does_not_double_count() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "message.updated",
            "properties": {"sessionID": "oc-dup", "info": {"id": "m1", "role": "assistant", "modelID": "claude-sonnet-4-5"}}
        }));
        // Same `step-finish` part replayed twice with identical `part.id`.
        for _ in 0..2 {
            p.emit(json!({
                "type": "message.part.updated",
                "properties": {
                    "sessionID": "oc-dup",
                    "part": {
                        "id": "part_sf_1",
                        "type": "step-finish",
                        "messageID": "m1",
                        "cost": 0.10,
                        "tokens": {"input": 100, "output": 10}
                    }
                }
            }));
        }
        p.emit(json!({"type": "session.idle", "properties": {"sessionID": "oc-dup"}}));
    });
    let (_t, ctx) = mk_ctx("opencode", json!({}), None);
    let (_s, exec) = collecting();
    let out = harness(ExtraHarness::OpenCode, connector)
        .run_turn_streaming(&ctx, &req("claude-sonnet-4-5", "hi"), &exec)
        .unwrap();
    assert_eq!(out.usage.input_tokens, 100);
    assert_eq!(out.usage.output_tokens, 10);
    assert_eq!(out.usage.total(), 110);
    assert_eq!(out.reported_cost_micros, Some(100_000));
    assert_eq!(out.model_usage.len(), 1);
    assert_eq!(out.model_usage[0].usage.total(), 110);
    assert_eq!(out.model_usage[0].reported_cost_micros, Some(100_000));
}

#[test]
fn gemini_error_with_only_stats_models_derives_aggregate_usage() {
    let connector = MockConnector::new(|p| {
        p.wait_eof();
        p.emit(json!({
            "type": "result",
            "session_id": "gem-err-stats",
            "status": "error",
            "error": {"message": "429 quota exceeded"},
            "stats": {
                "models": {
                    "gemini-4-neon": {
                        "tokens": {"input": 100, "candidates": 30}
                    }
                }
            }
        }));
    });
    let (_t, ctx) = mk_ctx("gemini", json!({}), None);
    let (_s, exec) = collecting();
    let err = harness(ExtraHarness::Gemini, connector)
        .run_turn_streaming(&ctx, &req("gemini-4-neon", "hi"), &exec)
        .unwrap_err();
    let partial = err
        .partial_outcome
        .as_deref()
        .expect("Gemini error with stats.models must preserve derived aggregate usage");
    assert_eq!(partial.usage.input_tokens, 100);
    assert_eq!(partial.usage.output_tokens, 30);
    assert_eq!(partial.usage.total(), 130);
    assert_eq!(partial.model_usage.len(), 1);
    assert_eq!(partial.model_usage[0].model, "gemini-4-neon");
    assert_eq!(partial.model_usage[0].usage.total(), 130);
}

#[test]
fn http_cost_only_error_frames_preserve_previously_reported_tokens() {
    // 1. OpenRouter chat error frame carrying only `usage.cost` must not wipe 150 previously
    //    reported tokens.
    let chat_canned = Canned::sse(vec![
        sse_data(&json!({
            "id": "gen1",
            "model": "gpt-5",
            "usage": {"prompt_tokens": 100, "completion_tokens": 50},
            "choices": []
        })),
        sse_data(&json!({
            "id": "gen1",
            "model": "gpt-5",
            "usage": {"cost": 0.42},
            "error": {"code": 502, "message": "upstream provider overloaded"}
        })),
    ]);
    let (chat_base, _chat_rx) = serve(vec![chat_canned]);
    let (_t1, chat_ctx) = mk_ctx("openrouter", json!({"base_url": chat_base}), Some(CANARY));
    let (_s1, chat_exec) = collecting();
    let chat_partial = http_driver(HttpApi::OpenRouter)
        .run_turn_streaming(&chat_ctx, &req("gpt-5", "hi"), &chat_exec)
        .unwrap_err()
        .partial_outcome
        .expect("chat error with prior usage + cost must attach partial_outcome");
    assert_eq!(chat_partial.usage.input_tokens, 100);
    assert_eq!(chat_partial.usage.output_tokens, 50);
    assert_eq!(chat_partial.usage.total(), 150);
    assert_eq!(chat_partial.reported_cost_micros, Some(420_000));

    // 2. Responses `response.failed` with nested token counts + outer `usage.cost` must preserve
    //    both the 150 tokens and $0.42 cost.
    let resp_canned = Canned::sse(vec![sse_data(&json!({
        "type": "response.failed",
        "usage": {"cost": 0.42},
        "response": {
            "id": "resp1",
            "model": "gpt-5",
            "usage": {"input_tokens": 100, "output_tokens": 50},
            "error": {"code": "server_error", "message": "upstream failed"}
        }
    }))]);
    let (resp_base, _resp_rx) = serve(vec![resp_canned]);
    let (_t2, resp_ctx) = mk_ctx(
        "openaiApi",
        json!({"api_mode": "responses", "base_url": resp_base}),
        Some(CANARY),
    );
    let (_s2, resp_exec) = collecting();
    let resp_partial = http_driver(HttpApi::OpenAi)
        .run_turn_streaming(&resp_ctx, &req("gpt-5", "hi"), &resp_exec)
        .unwrap_err()
        .partial_outcome
        .expect("response.failed with nested tokens + outer cost must attach partial_outcome");
    assert_eq!(resp_partial.usage.input_tokens, 100);
    assert_eq!(resp_partial.usage.output_tokens, 50);
    assert_eq!(resp_partial.usage.total(), 150);
    assert_eq!(resp_partial.reported_cost_micros, Some(420_000));
}
