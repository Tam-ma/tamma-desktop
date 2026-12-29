//! Direct HTTP streaming API adapters (Wave 13C).
//!
//! | Driver | Default endpoint | Wire |
//! |---|---|---|
//! | `anthropicApi` | `https://api.anthropic.com/v1/messages` | Messages API SSE (`anthropic-version: 2023-06-01`, `x-api-key`) |
//! | `openaiApi` | `https://api.openai.com/v1/responses` (or `/v1/chat/completions` with `config.api_mode = "chat_completions"`) | Responses / Chat Completions SSE (`Authorization: Bearer`) |
//! | `openrouter` | `https://openrouter.ai/api/v1/chat/completions` | OpenAI-compatible SSE with `usage.cost`; optional `HTTP-Referer` / `X-Title` from `config.referer` / `config.title` |
//! | `ollama` | `http://127.0.0.1:11434/api/chat` | NDJSON |
//! | `lmstudio` | `http://127.0.0.1:1234/v1/chat/completions` | OpenAI-compatible SSE |
//!
//! Security rules:
//!
//! * The credential is read only from the instance launch environment (`ctx.env`, populated from
//!   the instance's explicit `Vault` / `AmbientEnv` binding) — never from the daemon's process
//!   environment. It travels in a header marked sensitive and is scrubbed from every error text.
//! * Requests never follow redirects (auth headers cannot be replayed to another origin) and
//!   never use an ambient `HTTP(S)_PROXY`.
//! * `config.base_url` must be a plain `http://` / `https://` URL without control characters or
//!   embedded user info. Local engines default to loopback; health never probes the network
//!   unless the endpoint is loopback **and** `config.health_probe = true`.
//!
//! Tools: a direct API has no harness, so Tamma hosts the tool loop. When the session has
//! Tamma's own `tamma` MCP server, its tools are offered to the model as function tools in the
//! dialect's shape (Messages `tools`, Responses `function` tools, Chat Completions / Ollama
//! `function` tools); each call the model makes is first decided by the turn's approvals as
//! `mcp__tamma__<tool>`, exactly as a harness's call is, then run by the `tamma` server, and
//! its result goes back to the model. The person's added MCP servers are reached only through
//! `tamma`'s `tamma_mcp_*` tools. When the turn carries an explicit `max_turns`, the loop is
//! bounded by it (the last request offers no tools, so the model must answer); when `max_turns`
//! is unset, the loop runs without a hidden round cap until the model answers or the turn is
//! cancelled.
//!
//! The driver contract is blocking, so each call runs its own single-threaded Tokio runtime on a
//! scoped worker thread (safe to call from inside or outside an existing runtime).

use std::net::IpAddr;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};

use crate::driver::{
    Capabilities, CollectingSink, DriverContext, ErrorKind, HealthReport, HealthStatus,
    ModelOption, ModelOptionChoice, ModelOptionKind, Protocol, ProviderDriver, ProviderError,
    TokenUsage, TurnControl, TurnEvent, TurnEventSink, TurnExecutionContext, TurnOutcome,
    TurnRequest,
};
use crate::drivers::harness::classify_text;
use crate::ids::DriverKind;
use crate::mcp_client::{
    McpClientError, McpTool, McpToolResult, StdioLaunch, StdioLimits, StdioMcpClient, ToolHost,
};
use crate::mcp_config::{merge_servers, validate_servers};
use crate::usage::{UsageSnapshot, WindowKind};

/// Largest single SSE event / NDJSON line accepted from an endpoint.
const MAX_FRAME: usize = 8 * 1024 * 1024;
/// Error bodies kept for classification.
const ERROR_BODY_BUDGET: usize = 64 * 1024;
const CANCEL_POLL: Duration = Duration::from_millis(20);
const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u64 = 4096;

/// The five HTTP API flavours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpApi {
    Anthropic,
    OpenAi,
    OpenRouter,
    Ollama,
    LmStudio,
}

/// OpenAI Chat Completions: reasoning models take `max_completion_tokens` and reject
/// `max_tokens`, so the output limit moves to the field the model accepts.
fn openai_chat_token_limit(body: &mut Value, model: &str) {
    if is_openai_reasoning_model(model) {
        if let Some(n) = body.as_object_mut().and_then(|o| o.remove("max_tokens")) {
            body["max_completion_tokens"] = n;
        }
    }
}

/// `o1`, `o3`, `o4-mini`, `gpt-5*`, `gpt-6*`: the OpenAI models with a reasoning dial.
fn is_openai_reasoning_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.starts_with("gpt-5")
        || m.starts_with("gpt-6")
        || (m.starts_with('o') && m.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
}

impl HttpApi {
    pub fn from_driver(kind: &DriverKind) -> Option<Self> {
        Some(match kind {
            DriverKind::AnthropicApi => HttpApi::Anthropic,
            DriverKind::OpenAiApi => HttpApi::OpenAi,
            DriverKind::OpenRouter => HttpApi::OpenRouter,
            DriverKind::Ollama => HttpApi::Ollama,
            DriverKind::LmStudio => HttpApi::LmStudio,
            _ => return None,
        })
    }

    pub fn driver_kind(self) -> DriverKind {
        match self {
            HttpApi::Anthropic => DriverKind::AnthropicApi,
            HttpApi::OpenAi => DriverKind::OpenAiApi,
            HttpApi::OpenRouter => DriverKind::OpenRouter,
            HttpApi::Ollama => DriverKind::Ollama,
            HttpApi::LmStudio => DriverKind::LmStudio,
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            HttpApi::Anthropic => "https://api.anthropic.com",
            HttpApi::OpenAi => "https://api.openai.com",
            HttpApi::OpenRouter => "https://openrouter.ai/api",
            HttpApi::Ollama => "http://127.0.0.1:11434",
            HttpApi::LmStudio => "http://127.0.0.1:1234",
        }
    }

    /// Local inference engines run without a credential.
    pub fn is_local(self) -> bool {
        matches!(self, HttpApi::Ollama | HttpApi::LmStudio)
    }

    fn label(self) -> &'static str {
        match self {
            HttpApi::Anthropic => "Anthropic API",
            HttpApi::OpenAi => "OpenAI API",
            HttpApi::OpenRouter => "OpenRouter",
            HttpApi::Ollama => "Ollama",
            HttpApi::LmStudio => "LM Studio",
        }
    }
}

/// Which OpenAI endpoint an `openaiApi` instance streams from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiMode {
    Responses,
    ChatCompletions,
}

impl OpenAiMode {
    /// Reads `config.api_mode` (absent → `responses`).
    pub fn from_config(config: &Value) -> Result<Self, ProviderError> {
        match config.get("api_mode").and_then(Value::as_str) {
            None | Some("responses") => Ok(OpenAiMode::Responses),
            Some("chat_completions") => Ok(OpenAiMode::ChatCompletions),
            Some(_) => Err(ProviderError::unsupported(
                "config.api_mode must be `responses` or `chat_completions`",
            )),
        }
    }
}

/// Timing bounds for HTTP turns.
#[derive(Debug, Clone, Copy)]
pub struct HttpLimits {
    pub connect_timeout: Duration,
    /// Whole-turn bound (request + stream).
    pub turn_timeout: Duration,
    /// Longest silence tolerated between stream chunks.
    pub idle_timeout: Duration,
    /// Bound for explicit health / discovery requests.
    pub probe_timeout: Duration,
}

impl Default for HttpLimits {
    fn default() -> Self {
        HttpLimits {
            connect_timeout: Duration::from_secs(15),
            turn_timeout: Duration::from_secs(30 * 60),
            idle_timeout: Duration::from_secs(5 * 60),
            probe_timeout: Duration::from_secs(5),
        }
    }
}

/// Validates an endpoint base URL: `http(s)://`, no control characters, whitespace or user info.
/// Returns it without a trailing `/`.
pub fn validate_base_url(raw: &str) -> Result<String, ProviderError> {
    let bad = || {
        ProviderError::unsupported(
            "config.base_url must be a plain http:// or https:// URL without credentials",
        )
    };
    if raw.len() > 2048 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad());
    }
    let url = reqwest::Url::parse(raw).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad());
    }
    Ok(raw.trim_end_matches('/').to_owned())
}

/// Whether `base` targets the local machine.
pub fn is_loopback_url(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Wire dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Anthropic,
    Responses,
    Chat,
    Ollama,
}

/// A fully prepared request.
struct Plan {
    url: String,
    headers: HeaderMap,
    /// The credential value, kept only to scrub it from diagnostics.
    auth_value: Option<String>,
    body: Value,
    dialect: Dialect,
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("url", &self.url)
            .field("dialect", &self.dialect)
            .finish_non_exhaustive()
    }
}

/// Direct HTTP API driver for one [`HttpApi`] flavour.
#[derive(Debug, Clone)]
pub struct HttpApiDriver {
    api: HttpApi,
    limits: HttpLimits,
    tools: std::sync::Arc<dyn ToolHostFactory>,
}

impl HttpApiDriver {
    pub fn new(api: HttpApi) -> Self {
        HttpApiDriver {
            api,
            limits: HttpLimits::default(),
            tools: std::sync::Arc::new(TammaStdioTools),
        }
    }

    /// Where the turn's tools come from (tests use an in-process host).
    pub fn with_tool_host(mut self, tools: std::sync::Arc<dyn ToolHostFactory>) -> Self {
        self.tools = tools;
        self
    }

    /// The adapter for `kind`, when it is an HTTP driver.
    pub fn for_driver(kind: &DriverKind) -> Option<Self> {
        HttpApi::from_driver(kind).map(Self::new)
    }

    pub fn with_limits(mut self, limits: HttpLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn api(&self) -> HttpApi {
        self.api
    }

    /// The validated endpoint base for an instance.
    pub fn base_url(&self, ctx: &DriverContext) -> Result<String, ProviderError> {
        match ctx.instance.config.get("base_url") {
            None | Some(Value::Null) => Ok(self.api.default_base_url().to_owned()),
            Some(Value::String(s)) => validate_base_url(s),
            Some(_) => Err(ProviderError::unsupported(
                "config.base_url must be a string",
            )),
        }
    }

    /// The bound credential from the instance launch environment (never the process env).
    fn credential(&self, ctx: &DriverContext) -> Option<String> {
        let var = self.api.driver_kind().api_key_env_var()?;
        ctx.env
            .get(var)
            .filter(|v| !v.trim().is_empty())
            .map(str::to_owned)
    }

    fn auth_headers(&self, headers: &mut HeaderMap, auth_value: &str) -> Result<(), ProviderError> {
        let invalid = || {
            ProviderError::new(
                ErrorKind::AuthExpired,
                "the bound API credential is not a valid header value",
            )
        };
        let (name, value) = match self.api {
            HttpApi::Anthropic => (HeaderName::from_static("x-api-key"), auth_value.to_owned()),
            _ => (
                reqwest::header::AUTHORIZATION,
                format!("Bearer {auth_value}"),
            ),
        };
        let mut v = HeaderValue::from_str(&value).map_err(|_| invalid())?;
        v.set_sensitive(true);
        headers.insert(name, v);
        Ok(())
    }

    fn prompt(req: &TurnRequest) -> String {
        req.handoff
            .as_ref()
            .map_or_else(|| req.input.clone(), |h| h.framed_prompt(&req.input))
    }

    /// Turn restrictions on a direct API call. Tamma hosts the tool loop itself: an empty
    /// allowlist offers no tools (one completion), `max_turns` bounds the model requests (the
    /// last one is offered no tools, so the model must answer). A non-empty allowlist names
    /// harness tools this transport can neither run nor restrict, so it fails closed.
    fn check_restrictions(req: &TurnRequest) -> Result<(), ProviderError> {
        crate::driver::validate_restrictions(req.allowed_tools.as_deref(), req.max_turns)?;
        if req.allowed_tools.as_ref().is_some_and(|t| !t.is_empty()) {
            return Err(ProviderError::unsupported(
                "direct HTTP APIs run no harness tools; a non-empty tool allowlist cannot be honoured",
            ));
        }
        Ok(())
    }

    fn plan(&self, ctx: &DriverContext, req: &TurnRequest) -> Result<Plan, ProviderError> {
        Self::check_restrictions(req)?;
        validate_model(&req.model)?;
        let base = self.base_url(ctx)?;
        let auth_value = self.credential(ctx);
        if auth_value.is_none() && !self.api.is_local() {
            return Err(ProviderError::new(
                ErrorKind::AuthExpired,
                format!(
                    "no API credential is bound to this {} instance",
                    self.api.label()
                ),
            ));
        }
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("text/event-stream, application/x-ndjson"),
        );
        if let Some(v) = &auth_value {
            self.auth_headers(&mut headers, v)?;
        }
        let prompt = Self::prompt(req);
        let config = &ctx.instance.config;
        let max_tokens = req
            .max_output_tokens
            .or_else(|| config.get("max_tokens").and_then(Value::as_u64));
        let chat_body = |extra: Option<(&str, Value)>| {
            let mut b = json!({
                "model": req.model,
                "messages": [{"role": "user", "content": prompt}],
                "stream": true,
                "stream_options": {"include_usage": true},
            });
            if let Some(n) = max_tokens {
                b["max_tokens"] = json!(n);
            }
            if let Some((k, v)) = extra {
                b[k] = v;
            }
            b
        };
        let (path, mut body, dialect) = match self.api {
            HttpApi::Anthropic => {
                headers.insert(
                    HeaderName::from_static("anthropic-version"),
                    HeaderValue::from_static(ANTHROPIC_VERSION),
                );
                let body = json!({
                    "model": req.model,
                    "max_tokens": max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
                    "stream": true,
                    "messages": [{"role": "user", "content": prompt}],
                });
                ("/v1/messages", body, Dialect::Anthropic)
            }
            HttpApi::OpenAi => match OpenAiMode::from_config(config)? {
                OpenAiMode::Responses => {
                    let mut body = json!({
                        "model": req.model,
                        "input": prompt,
                        "stream": true,
                        "store": false,
                    });
                    if let Some(n) = max_tokens {
                        body["max_output_tokens"] = json!(n);
                    }
                    ("/v1/responses", body, Dialect::Responses)
                }
                OpenAiMode::ChatCompletions => {
                    let mut body = chat_body(None);
                    openai_chat_token_limit(&mut body, &req.model);
                    ("/v1/chat/completions", body, Dialect::Chat)
                }
            },
            HttpApi::OpenRouter => {
                for (field, header) in [("referer", "http-referer"), ("title", "x-title")] {
                    if let Some(v) = config.get(field).and_then(Value::as_str) {
                        let value = HeaderValue::from_str(v).map_err(|_| {
                            ProviderError::unsupported(format!(
                                "config.{field} is not a valid header value"
                            ))
                        })?;
                        headers.insert(HeaderName::from_static(header), value);
                    }
                }
                (
                    "/v1/chat/completions",
                    chat_body(Some(("usage", json!({"include": true})))),
                    Dialect::Chat,
                )
            }
            HttpApi::LmStudio => ("/v1/chat/completions", chat_body(None), Dialect::Chat),
            HttpApi::Ollama => {
                let mut body = json!({
                    "model": req.model,
                    "messages": [{"role": "user", "content": prompt}],
                    "stream": true,
                });
                if let Some(n) = max_tokens {
                    body["options"] = json!({"num_predict": n});
                }
                ("/api/chat", body, Dialect::Ollama)
            }
        };
        // The OpenAI reasoning dial: Responses take `reasoning.effort`, Chat Completions
        // `reasoning_effort`. Anthropic, OpenRouter, Ollama and LM Studio get none.
        if self.api == HttpApi::OpenAi {
            if let Some(effort) = req
                .options
                .as_ref()
                .and_then(|o| o.reasoning_effort.as_deref())
            {
                let effort = crate::drivers::harness::safe_token("effort", effort)?;
                match dialect {
                    Dialect::Responses => body["reasoning"] = json!({"effort": effort}),
                    Dialect::Chat => body["reasoning_effort"] = json!(effort),
                    _ => {}
                }
            }
        }
        Ok(Plan {
            url: format!("{base}{path}"),
            headers,
            auth_value,
            body,
            dialect,
        })
    }

    /// Headers for a read-only request (auth + Anthropic version). Fails when a non-local API
    /// has no bound credential.
    fn read_headers(
        &self,
        ctx: &DriverContext,
    ) -> Result<(HeaderMap, Option<String>), ProviderError> {
        let auth_value = self.credential(ctx);
        if auth_value.is_none() && !self.api.is_local() {
            return Err(ProviderError::new(
                ErrorKind::AuthExpired,
                "no API credential is bound to this instance",
            ));
        }
        let mut headers = HeaderMap::new();
        if let Some(v) = &auth_value {
            self.auth_headers(&mut headers, v)?;
        }
        if self.api == HttpApi::Anthropic {
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(ANTHROPIC_VERSION),
            );
        }
        Ok((headers, auth_value))
    }

    /// `GET {base}{path}` with the read-only headers; returns the JSON body and telemetry
    /// headers.
    fn read(
        &self,
        ctx: &DriverContext,
        path: &str,
    ) -> Result<(Value, Vec<(String, String)>), ProviderError> {
        let base = self.base_url(ctx)?;
        let (headers, auth_value) = self.read_headers(ctx)?;
        self.get_json(&format!("{base}{path}"), headers, auth_value.as_deref())
    }

    /// The model catalog path and list / id keys.
    fn catalog(&self) -> (&'static str, &'static str, &'static str) {
        if self.api == HttpApi::Ollama {
            ("/api/tags", "models", "name")
        } else {
            ("/v1/models", "data", "id")
        }
    }

    fn catalog_ids(&self, body: &Value) -> Vec<String> {
        let (_, list_key, id_key) = self.catalog();
        body.get(list_key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| m.get(id_key).and_then(Value::as_str))
                    .filter(|id| crate::probers::valid_model_id(id))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn get_json(
        &self,
        url: &str,
        headers: HeaderMap,
        auth_value: Option<&str>,
    ) -> Result<(Value, Vec<(String, String)>), ProviderError> {
        let limits = self.limits;
        let url = url.to_owned();
        let scrub = auth_value.map(str::to_owned);
        run_isolated(move || async move {
            let client = client(limits)?;
            let fut = async {
                let resp = client
                    .get(&url)
                    .headers(headers)
                    .send()
                    .await
                    .map_err(transport_error)?;
                let status = resp.status().as_u16();
                let telemetry = telemetry_headers(resp.headers());
                let text = resp.text().await.map_err(transport_error)?;
                if !(200..300).contains(&status) {
                    return Err(classify_http(status, &telemetry, &text));
                }
                serde_json::from_str::<Value>(&text)
                    .map(|v| (v, telemetry))
                    .map_err(|_| {
                        ProviderError::new(ErrorKind::Unknown, "the endpoint returned invalid JSON")
                    })
            };
            tokio::time::timeout(limits.probe_timeout, fut)
                .await
                .unwrap_or_else(|_| {
                    Err(ProviderError::new(
                        ErrorKind::Unavailable,
                        "the endpoint did not answer in time",
                    ))
                })
        })
        .map_err(|e| scrub_error(e, scrub.as_deref()))
    }
}

/// Rejects empty, oversized or control-character model ids before any request.
fn validate_model(model: &str) -> Result<(), ProviderError> {
    if model.is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
        return Err(ProviderError::unsupported("model is not a valid model id"));
    }
    Ok(())
}

fn client(limits: HttpLimits) -> Result<reqwest::Client, ProviderError> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(limits.connect_timeout)
        .build()
        .map_err(|_| ProviderError::new(ErrorKind::Unavailable, "cannot build the HTTP client"))
}

/// Runs `make()`'s future on a private current-thread runtime in a scoped worker thread.
fn run_isolated<F, Fut, T>(make: F) -> Result<T, ProviderError>
where
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future<Output = Result<T, ProviderError>>,
    T: Send,
{
    std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| {
                    ProviderError::new(ErrorKind::Unavailable, "cannot start the HTTP runtime")
                })?;
            rt.block_on(make())
        })
        .join()
        .unwrap_or_else(|_| {
            Err(ProviderError::new(ErrorKind::Unknown, "the HTTP worker panicked").uncertain())
        })
    })
}

fn transport_error(e: reqwest::Error) -> ProviderError {
    let what = if e.is_timeout() {
        "the endpoint timed out"
    } else if e.is_connect() {
        "could not connect to the endpoint"
    } else if e.is_body() || e.is_decode() {
        "the response stream broke"
    } else {
        "the HTTP request failed"
    };
    ProviderError::new(ErrorKind::Unavailable, what)
}

/// Replaces any occurrence of the credential in an error message.
fn scrub_error(mut e: ProviderError, auth_value: Option<&str>) -> ProviderError {
    if let Some(v) = auth_value.filter(|v| v.len() >= 4) {
        if e.message.contains(v) {
            e.message = e.message.replace(v, tamma_core::redact::REDACTED);
        }
    }
    e
}

async fn wait_cancelled(control: &TurnControl) {
    while !control.is_cancelled() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

fn cancelled_error(uncertain: bool) -> ProviderError {
    let e = ProviderError::new(ErrorKind::Cancelled, "turn cancelled by the operator");
    if uncertain {
        e.uncertain()
    } else {
        e
    }
}

// ---------------------------------------------------------------------------------------------
// Header telemetry (Tier 2).
// ---------------------------------------------------------------------------------------------

fn is_telemetry_header(name: &str) -> bool {
    name.starts_with("anthropic-ratelimit-")
        || name.starts_with("x-ratelimit-")
        || matches!(
            name,
            "retry-after" | "retry-after-ms" | "request-id" | "x-request-id"
        )
}

/// Rate-limit / retry headers worth keeping (lower-cased names, sanitized values).
fn telemetry_headers(map: &HeaderMap) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = map
        .iter()
        .filter(|(name, _)| is_telemetry_header(name.as_str()))
        .filter_map(|(name, value)| {
            value.to_str().ok().map(|v| {
                (
                    name.as_str().to_owned(),
                    tamma_core::redact::sanitize(v, 256),
                )
            })
        })
        .collect();
    out.sort();
    out
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Parses Go-style durations (`1s`, `6m0s`, `20ms`, `1h2m3.5s`) into milliseconds.
fn parse_go_duration_ms(s: &str) -> Option<i64> {
    let mut total = 0.0_f64;
    let mut rest = s.trim();
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_len == 0 {
            return None;
        }
        let n: f64 = rest[..num_len].parse().ok()?;
        rest = &rest[num_len..];
        let (mult, unit_len) = if rest.starts_with("ms") {
            (1.0, 2)
        } else if rest.starts_with('s') {
            (1000.0, 1)
        } else if rest.starts_with('m') {
            (60_000.0, 1)
        } else if rest.starts_with('h') {
            (3_600_000.0, 1)
        } else {
            return None;
        };
        total += n * mult;
        rest = &rest[unit_len..];
    }
    total.is_finite().then_some(total.round() as i64)
}

/// A reset value: epoch ms/s, relative seconds, a Go duration or an RFC 3339 instant.
fn parse_reset_ms(raw: &str, now: i64) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(n) = raw.parse::<i64>() {
        return Some(if n > 100_000_000_000 {
            n
        } else if n > 1_000_000_000 {
            n.saturating_mul(1000)
        } else {
            now.saturating_add(n.saturating_mul(1000))
        });
    }
    if let Ok(t) = time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
    {
        return i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok();
    }
    parse_go_duration_ms(raw).map(|d| now.saturating_add(d))
}

/// `Retry-After` / `retry-after-ms` → milliseconds.
fn retry_after_ms(headers: &[(String, String)]) -> Option<i64> {
    if let Some(ms) = header(headers, "retry-after-ms").and_then(|v| v.trim().parse::<f64>().ok()) {
        return Some(ms.max(0.0).round() as i64);
    }
    header(headers, "retry-after")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|s| (s.max(0.0) * 1000.0).round() as i64)
}

/// Derives `RateLimitObserved` events from Tier-2 headers.
fn rate_limit_events(api: HttpApi, headers: &[(String, String)], status: u16) -> Vec<TurnEvent> {
    let now = now_ms();
    let families: Vec<(String, String, String, String)> = match api {
        HttpApi::Anthropic => ["requests", "tokens", "input-tokens", "output-tokens"]
            .iter()
            .map(|f| {
                (
                    (*f).to_owned(),
                    format!("anthropic-ratelimit-{f}-limit"),
                    format!("anthropic-ratelimit-{f}-remaining"),
                    format!("anthropic-ratelimit-{f}-reset"),
                )
            })
            .collect(),
        _ => {
            let mut v: Vec<(String, String, String, String)> = ["requests", "tokens"]
                .iter()
                .map(|f| {
                    (
                        (*f).to_owned(),
                        format!("x-ratelimit-limit-{f}"),
                        format!("x-ratelimit-remaining-{f}"),
                        format!("x-ratelimit-reset-{f}"),
                    )
                })
                .collect();
            v.push((
                "requests".to_owned(),
                "x-ratelimit-limit".to_owned(),
                "x-ratelimit-remaining".to_owned(),
                "x-ratelimit-reset".to_owned(),
            ));
            v
        }
    };
    let mut out = Vec::new();
    for (window, limit_h, remaining_h, reset_h) in families {
        let limit = header(headers, &limit_h).and_then(|v| v.trim().parse::<f64>().ok());
        let remaining = header(headers, &remaining_h).and_then(|v| v.trim().parse::<f64>().ok());
        let reset = header(headers, &reset_h).and_then(|v| parse_reset_ms(v, now));
        if limit.is_none() && remaining.is_none() && reset.is_none() {
            continue;
        }
        let utilization = match (limit, remaining) {
            (Some(l), Some(r)) if l > 0.0 => Some((1.0 - r / l).clamp(0.0, 1.0)),
            _ => None,
        };
        let status = if status == 429 {
            "rejected"
        } else if utilization.is_some_and(|u| u >= 0.9) {
            "allowed_warning"
        } else {
            "allowed"
        };
        out.push(TurnEvent::RateLimitObserved {
            status: status.to_owned(),
            window_id: Some(window),
            resets_at_ms: reset,
            utilization,
        });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Error normalization.
// ---------------------------------------------------------------------------------------------

fn error_message(body: &str) -> String {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let from_json = parsed.as_ref().and_then(|v| {
        v.pointer("/error/message")
            .or_else(|| v.get("error").filter(|e| e.is_string()))
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let code = parsed.as_ref().and_then(|v| {
        v.pointer("/error/type")
            .or_else(|| v.pointer("/error/code"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let msg = from_json.unwrap_or_else(|| body.chars().take(512).collect());
    match code {
        Some(c) if !msg.contains(&c) => format!("{c}: {msg}"),
        _ => msg,
    }
}

fn mentions_context_overflow(lc: &str) -> bool {
    [
        "context_length_exceeded",
        "context length",
        "context window",
        "maximum context",
        "prompt is too long",
        "too many tokens",
        "request_too_large",
        "exceeds the context",
    ]
    .iter()
    .any(|m| lc.contains(m))
}

/// A key or token the provider refused, reported as a 400 (Gemini's `API_KEY_INVALID`).
fn mentions_bad_credentials(lc: &str) -> bool {
    [
        "api_key_invalid",
        "api key not valid",
        "invalid api key",
        "invalid_api_key",
        "invalid x-api-key",
        "incorrect api key",
    ]
    .iter()
    .any(|m| lc.contains(m))
}

/// Whether an error response says the requested `model` is one this endpoint or account
/// cannot use. Only the error's own fields count (its message, and its code or type), never
/// the rest of the body (which may echo the request), and the message must name that model:
/// a missing file or attachment is not a missing model.
fn names_unavailable_model(body: &str, model: Option<&str>) -> bool {
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let field = |paths: &[&str]| {
        paths
            .iter()
            .find_map(|p| v.pointer(p).and_then(Value::as_str))
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let message = field(&["/error/message", "/error", "/message"]);
    let code = field(&["/error/code", "/error/type", "/code", "/type"]);
    let named = message.contains(&model.to_ascii_lowercase());
    // `not_found` also covers OpenAI's `model_not_found` and Anthropic's `not_found_error`.
    let unavailable = code.contains("not_found")
        || crate::drivers::harness::mentions_model_unavailable(&message)
        || [
            "does not exist",
            "not found",
            "unknown model",
            "not available",
            "not supported",
            "do not have access",
            "no access",
            "invalid model",
        ]
        .iter()
        .any(|p| message.contains(p));
    named && unavailable
}

/// The model a request asked for: the body's `model`, or the `models/<id>` part of the URL.
fn requested_model(plan: &Plan) -> Option<String> {
    plan.body
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            let rest = plan.url.split("/models/").nth(1)?;
            let id = rest.split([':', '/', '?']).next()?;
            (!id.is_empty()).then(|| id.to_owned())
        })
}

fn quota_error(msg: &str) -> ProviderError {
    let mut e = ProviderError::new(ErrorKind::QuotaExhausted, msg);
    e.window_kind = Some(WindowKind::Other);
    e
}

/// Normalizes a non-2xx HTTP response that answered no particular model (a probe).
pub fn classify_http(status: u16, headers: &[(String, String)], body: &str) -> ProviderError {
    classify_http_for(status, headers, body, None)
}

/// Normalizes a non-2xx HTTP response to a request for `model`. Only this boundary looks at
/// status and body text.
fn classify_http_for(
    status: u16,
    headers: &[(String, String)],
    body: &str,
    model: Option<&str>,
) -> ProviderError {
    let detail = error_message(body);
    let lc = format!("{detail} {body}").to_ascii_lowercase();
    let msg = format!("HTTP {status}: {detail}");
    let mut e = match status {
        401 | 403 => ProviderError::new(ErrorKind::AuthExpired, &msg),
        402 => quota_error(&msg),
        429 if super::harness::limit_kind(&lc) == Some(ErrorKind::QuotaExhausted) => {
            quota_error(&msg)
        }
        429 => ProviderError::new(ErrorKind::RateLimited, &msg),
        413 => ProviderError::new(ErrorKind::ContextOverflow, &msg),
        400 | 422 if mentions_context_overflow(&lc) => {
            ProviderError::new(ErrorKind::ContextOverflow, &msg)
        }
        // A 400 about this account (credit, key, model), not the request itself.
        400 | 422 if super::harness::limit_kind(&lc) == Some(ErrorKind::QuotaExhausted) => {
            quota_error(&msg)
        }
        400 | 422 if mentions_bad_credentials(&lc) => {
            ProviderError::new(ErrorKind::AuthExpired, &msg)
        }
        // The endpoint serves no such model (or the account may not use it): another model or
        // account takes the work.
        400 | 404 | 422 if names_unavailable_model(body, model) => {
            ProviderError::new(ErrorKind::ModelUnavailable, &msg)
        }
        400 | 422 => ProviderError::new(ErrorKind::InvalidRequest, &msg),
        408 | 500..=599 => ProviderError::new(ErrorKind::Unavailable, &msg),
        _ => ProviderError::new(ErrorKind::Unknown, &msg),
    };
    if matches!(e.kind, ErrorKind::RateLimited | ErrorKind::QuotaExhausted) || status == 529 {
        e.retry_after_ms = retry_after_ms(headers);
    }
    let now = crate::clock::Clock::now_ms(&crate::clock::SystemClock);
    e.with_reset_from(&format!("{detail} {body}"), headers, now)
}

/// Normalizes an error reported inside an otherwise successful stream.
fn classify_stream_error(code: &str, message: &str) -> ProviderError {
    let c = code.to_ascii_lowercase();
    let lc = format!("{c} {}", message.to_ascii_lowercase());
    let text = if code.is_empty() {
        message.to_owned()
    } else {
        format!("{code}: {message}")
    };
    let e = if c.contains("authentication") || c.contains("permission") || c.contains("api_key") {
        ProviderError::new(ErrorKind::AuthExpired, &text)
    } else if mentions_context_overflow(&lc) {
        ProviderError::new(ErrorKind::ContextOverflow, &text)
    } else if c.contains("insufficient_quota") || c.contains("billing") {
        quota_error(&text)
    } else if c.contains("rate_limit") {
        ProviderError::new(ErrorKind::RateLimited, &text)
    } else if c.contains("overloaded") || c.contains("server_error") || c == "api_error" {
        ProviderError::new(ErrorKind::Unavailable, &text)
    } else {
        classify_text(&text)
    };
    e.uncertain()
}

// ---------------------------------------------------------------------------------------------
// Stream framing.
// ---------------------------------------------------------------------------------------------

/// One server-sent event.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SseEvent {
    event: Option<String>,
    data: String,
}

/// Incremental line splitter shared by the SSE and NDJSON framers.
#[derive(Debug, Default)]
struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    /// Appends bytes and returns every complete line (without `\r\n` / `\n`).
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, ProviderError> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            out.push(String::from_utf8_lossy(&line).into_owned());
        }
        if self.buf.len() > MAX_FRAME {
            return Err(ProviderError::new(
                ErrorKind::Unknown,
                "the endpoint sent an oversized stream frame",
            )
            .uncertain());
        }
        Ok(out)
    }

    fn finish(&mut self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        let rest = std::mem::take(&mut self.buf);
        Some(String::from_utf8_lossy(&rest).trim_end().to_owned())
    }
}

#[derive(Debug, Default)]
struct SseParser {
    lines: Lines,
    event: Option<String>,
    data: Vec<String>,
    data_len: usize,
}

impl SseParser {
    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) -> Result<(), ProviderError> {
        if line.is_empty() {
            if !self.data.is_empty() {
                out.push(SseEvent {
                    event: self.event.take(),
                    data: self.data.join("\n"),
                });
            }
            self.event = None;
            self.data.clear();
            self.data_len = 0;
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                self.data_len += value.len();
                if self.data_len > MAX_FRAME {
                    return Err(ProviderError::new(
                        ErrorKind::Unknown,
                        "the endpoint sent an oversized SSE event",
                    )
                    .uncertain());
                }
                self.data.push(value.to_owned());
            }
            _ => {}
        }
        Ok(())
    }

    fn push(&mut self, bytes: &[u8]) -> Result<Vec<SseEvent>, ProviderError> {
        let mut out = Vec::new();
        for line in self.lines.push(bytes)? {
            self.line(&line, &mut out)?;
        }
        Ok(out)
    }

    fn finish(&mut self) -> Result<Vec<SseEvent>, ProviderError> {
        let mut out = Vec::new();
        if let Some(rest) = self.lines.finish() {
            self.line(&rest, &mut out)?;
        }
        self.line("", &mut out)?;
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// Dialect decoders.
// ---------------------------------------------------------------------------------------------

fn u64_at(v: &Value, ptr: &str) -> Option<u64> {
    v.pointer(ptr).and_then(Value::as_u64)
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

fn usd_to_micros(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0)
        .map(|c| (c * 1_000_000.0).round() as i64)
}

/// Turn accumulator.
#[derive(Debug, Default)]
struct Acc {
    text: String,
    usage: TokenUsage,
    usage_id: Option<String>,
    cost: Option<i64>,
    done: bool,
    reported: crate::driver::UsageReported,
    models: crate::driver::TurnModelTracker,
    /// Tool calls the model asked for, by their place in the reply.
    calls: std::collections::BTreeMap<u64, ToolCall>,
}

/// One function call the model asked for: its id, the tool's name and its arguments as the
/// JSON text the model wrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ToolCall {
    id: String,
    name: String,
    arguments: String,
}

impl Acc {
    fn call_at(&mut self, index: u64) -> &mut ToolCall {
        self.calls.entry(index).or_default()
    }

    fn tool_calls(&self) -> Vec<ToolCall> {
        self.calls
            .values()
            .filter(|c| !c.name.is_empty())
            .cloned()
            .collect()
    }

    fn text(&mut self, sink: &dyn TurnEventSink, t: &str) {
        if t.is_empty() {
            return;
        }
        self.text.push_str(t);
        sink.on_event(TurnEvent::TextDelta { text: t.to_owned() });
    }

    fn thinking(sink: &dyn TurnEventSink, t: &str) {
        if !t.is_empty() {
            sink.on_event(TurnEvent::ThinkingDelta { text: t.to_owned() });
        }
    }

    fn id(&mut self, id: Option<&str>) {
        if self.usage_id.is_none() {
            self.usage_id = id.filter(|s| !s.is_empty()).map(str::to_owned);
        }
    }

    /// Anthropic usage objects: every field is disjoint; later frames carry cumulative values.
    fn anthropic_usage(&mut self, u: &Value) {
        self.reported = self
            .reported
            .union(crate::drivers::harness::claude_usage_reported(u));
        let set = |slot: &mut u64, key: &str| {
            if let Some(n) = u.get(key).and_then(Value::as_u64) {
                *slot = (*slot).max(n);
            }
        };
        set(&mut self.usage.input_tokens, "input_tokens");
        set(&mut self.usage.output_tokens, "output_tokens");
        set(
            &mut self.usage.cached_input_tokens,
            "cache_read_input_tokens",
        );
        set(
            &mut self.usage.cache_write_input_tokens,
            "cache_creation_input_tokens",
        );
    }

    /// OpenAI-style usage, normalized to disjoint buckets: cached prompt tokens are split out of
    /// `input_tokens` and reasoning tokens out of `output_tokens` (each is billed once). Only
    /// buckets present on the frame are updated so cost-only or partial frames never wipe
    /// previously reported tokens.
    fn openai_usage(
        &mut self,
        input: Option<u64>,
        cached: Option<u64>,
        output: Option<u64>,
        reasoning: Option<u64>,
    ) {
        if input.is_some() || cached.is_some() {
            let cached_val = cached.unwrap_or(self.usage.cached_input_tokens);
            let inclusive_in = input.unwrap_or_else(|| {
                self.usage
                    .input_tokens
                    .saturating_add(self.usage.cached_input_tokens)
            });
            let normalized = TokenUsage::from_inclusive(inclusive_in, cached_val, 0, 0, 0);
            self.usage.input_tokens = normalized.input_tokens;
            self.usage.cached_input_tokens = normalized.cached_input_tokens;
            self.reported.input = true;
            self.reported.cache_read = true;
        }
        if output.is_some() || reasoning.is_some() {
            let reasoning_val = reasoning.unwrap_or(self.usage.reasoning_tokens);
            let inclusive_out = output.unwrap_or_else(|| {
                self.usage
                    .output_tokens
                    .saturating_add(self.usage.reasoning_tokens)
            });
            let normalized = TokenUsage::from_inclusive(0, 0, inclusive_out, reasoning_val, 0);
            self.usage.output_tokens = normalized.output_tokens;
            self.usage.reasoning_tokens = normalized.reasoning_tokens;
            self.reported.output = true;
        }
    }
}

fn decode_anthropic(
    acc: &mut Acc,
    v: &Value,
    sink: &dyn TurnEventSink,
) -> Result<(), ProviderError> {
    match str_at(v, "/type").unwrap_or_default() {
        "message_start" => {
            acc.id(str_at(v, "/message/id"));
            if let Some(u) = v.pointer("/message/usage") {
                acc.anthropic_usage(u);
            }
        }
        "content_block_start" => {
            if str_at(v, "/content_block/type") == Some("tool_use") {
                let index = u64_at(v, "/index").unwrap_or(0);
                let call = acc.call_at(index);
                call.id = str_at(v, "/content_block/id")
                    .unwrap_or_default()
                    .to_owned();
                call.name = str_at(v, "/content_block/name")
                    .unwrap_or_default()
                    .to_owned();
            }
        }
        "content_block_delta" => match str_at(v, "/delta/type") {
            Some("text_delta") => acc.text(sink, str_at(v, "/delta/text").unwrap_or_default()),
            Some("thinking_delta") => {
                Acc::thinking(sink, str_at(v, "/delta/thinking").unwrap_or_default());
            }
            Some("input_json_delta") => {
                let index = u64_at(v, "/index").unwrap_or(0);
                let part = str_at(v, "/delta/partial_json")
                    .unwrap_or_default()
                    .to_owned();
                if acc.calls.contains_key(&index) {
                    acc.call_at(index).arguments.push_str(&part);
                }
            }
            _ => {}
        },
        "message_delta" => {
            if let Some(u) = v.get("usage") {
                acc.anthropic_usage(u);
            }
        }
        "message_stop" => acc.done = true,
        "error" => {
            return Err(classify_stream_error(
                str_at(v, "/error/type").unwrap_or_default(),
                str_at(v, "/error/message").unwrap_or("the stream reported an error"),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn responses_usage(acc: &mut Acc, response: &Value) {
    if let Some(u) = response.get("usage").filter(|u| u.is_object()) {
        acc.openai_usage(
            u64_at(u, "/input_tokens"),
            u64_at(u, "/input_tokens_details/cached_tokens"),
            u64_at(u, "/output_tokens"),
            u64_at(u, "/output_tokens_details/reasoning_tokens"),
        );
        if let Some(c) = usd_to_micros(u.get("cost")) {
            acc.cost = Some(c);
        }
    }
    if let Some(c) = usd_to_micros(response.get("cost")) {
        acc.cost = Some(c);
    }
}

fn chat_usage(acc: &mut Acc, v: &Value) {
    if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
        acc.openai_usage(
            u64_at(u, "/prompt_tokens"),
            u64_at(u, "/prompt_tokens_details/cached_tokens"),
            u64_at(u, "/completion_tokens"),
            u64_at(u, "/completion_tokens_details/reasoning_tokens"),
        );
        if let Some(c) = usd_to_micros(u.get("cost")) {
            acc.cost = Some(c);
        }
    }
    if let Some(c) = usd_to_micros(v.get("cost")) {
        acc.cost = Some(c);
    }
}

/// Final `output_text` from a completed response (used when no deltas streamed).
fn responses_output_text(response: &Value) -> String {
    response
        .get("output")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|i| str_at(i, "/type") == Some("message"))
                .flat_map(|i| {
                    i.get("content")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                })
                .filter(|c| str_at(c, "/type") == Some("output_text"))
                .filter_map(|c| c.get("text").and_then(Value::as_str).map(str::to_owned))
                .collect::<String>()
        })
        .unwrap_or_default()
}

fn decode_responses(
    acc: &mut Acc,
    v: &Value,
    sink: &dyn TurnEventSink,
) -> Result<(), ProviderError> {
    match str_at(v, "/type").unwrap_or_default() {
        "response.created" | "response.in_progress" => acc.id(str_at(v, "/response/id")),
        "response.output_text.delta" => acc.text(sink, str_at(v, "/delta").unwrap_or_default()),
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            Acc::thinking(sink, str_at(v, "/delta").unwrap_or_default());
        }
        "response.completed" | "response.incomplete" => {
            let response = v.get("response").unwrap_or(&Value::Null);
            acc.id(str_at(response, "/id"));
            responses_usage(acc, response);
            if acc.text.is_empty() {
                let text = responses_output_text(response);
                acc.text(sink, &text);
            }
            let calls = response
                .get("output")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|i| str_at(i, "/type") == Some("function_call"));
            for (n, item) in calls.enumerate() {
                let call = acc.call_at(n as u64);
                call.id = str_at(item, "/call_id").unwrap_or_default().to_owned();
                call.name = str_at(item, "/name").unwrap_or_default().to_owned();
                call.arguments = str_at(item, "/arguments").unwrap_or_default().to_owned();
            }
            acc.done = true;
        }
        "response.failed" => {
            let response = v.get("response").unwrap_or(&Value::Null);
            acc.id(str_at(response, "/id"));
            responses_usage(acc, response);
            responses_usage(acc, v);
            let err = response.get("error").unwrap_or(&Value::Null);
            return Err(classify_stream_error(
                str_at(err, "/code").unwrap_or_default(),
                str_at(err, "/message").unwrap_or("the response failed"),
            ));
        }
        "error" => {
            if let Some(response) = v.get("response") {
                responses_usage(acc, response);
            }
            responses_usage(acc, v);
            let err = v.get("error").filter(|e| e.is_object()).unwrap_or(v);
            return Err(classify_stream_error(
                str_at(err, "/code")
                    .or_else(|| str_at(err, "/type"))
                    .unwrap_or_default(),
                str_at(err, "/message").unwrap_or("the stream reported an error"),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn decode_chat(acc: &mut Acc, v: &Value, sink: &dyn TurnEventSink) -> Result<(), ProviderError> {
    acc.id(str_at(v, "/id"));
    chat_usage(acc, v);
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let code = err
            .get("code")
            .map(|c| match c {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .or_else(|| str_at(err, "/type").map(str::to_owned))
            .unwrap_or_default();
        return Err(classify_stream_error(
            &code,
            str_at(err, "/message")
                .or_else(|| err.as_str())
                .unwrap_or("the stream reported an error"),
        ));
    }
    if let Some(choice) = v.pointer("/choices/0") {
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        let reasoning = str_at(delta, "/reasoning").or_else(|| str_at(delta, "/reasoning_content"));
        if let Some(r) = reasoning {
            Acc::thinking(sink, r);
        }
        if let Some(t) = str_at(delta, "/content") {
            acc.text(sink, t);
        }
        for (n, tc) in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let index = u64_at(tc, "/index").unwrap_or(n as u64);
            let call = acc.call_at(index);
            if let Some(id) = str_at(tc, "/id").filter(|i| !i.is_empty()) {
                call.id = id.to_owned();
            }
            if let Some(name) = str_at(tc, "/function/name").filter(|n| !n.is_empty()) {
                call.name = name.to_owned();
            }
            call.arguments
                .push_str(str_at(tc, "/function/arguments").unwrap_or_default());
        }
        if choice.get("finish_reason").is_some_and(|f| !f.is_null()) {
            acc.done = true;
        }
    }
    Ok(())
}

fn decode_ollama(acc: &mut Acc, v: &Value, sink: &dyn TurnEventSink) -> Result<(), ProviderError> {
    if let Some(err) = v.get("error").and_then(Value::as_str) {
        return Err(classify_stream_error("", err));
    }
    if let Some(t) = str_at(v, "/message/thinking") {
        Acc::thinking(sink, t);
    }
    if let Some(t) = str_at(v, "/message/content") {
        acc.text(sink, t);
    }
    for tc in v
        .pointer("/message/tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let index = acc.calls.len() as u64;
        let call = acc.call_at(index);
        call.id = format!("call_{index}");
        call.name = str_at(tc, "/function/name").unwrap_or_default().to_owned();
        call.arguments = tc
            .pointer("/function/arguments")
            .map(|a| match a {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
    }
    if v.get("done").and_then(Value::as_bool) == Some(true) {
        acc.usage = TokenUsage {
            input_tokens: u64_at(v, "/prompt_eval_count").unwrap_or(0),
            output_tokens: u64_at(v, "/eval_count").unwrap_or(0),
            ..TokenUsage::default()
        };
        acc.reported = crate::driver::UsageReported {
            input: v.pointer("/prompt_eval_count").is_some(),
            output: v.pointer("/eval_count").is_some(),
            cache_read: false,
            cache_write: false,
        };
        acc.done = true;
    }
    Ok(())
}

/// Feeds one decoded payload to the dialect decoder. `[DONE]` ends a chat stream.
fn feed(
    dialect: Dialect,
    acc: &mut Acc,
    payload: &str,
    sink: &dyn TurnEventSink,
) -> Result<(), ProviderError> {
    let payload = payload.trim();
    if payload.is_empty() {
        return Ok(());
    }
    if payload == "[DONE]" {
        acc.done = true;
        return Ok(());
    }
    let Ok(v) = serde_json::from_str::<Value>(payload) else {
        return Ok(());
    };
    // The model that answered: chat chunks and Ollama carry `model`, Anthropic carries it
    // in `message_start`, the Responses API in `response`. Keep the first reported primary
    // model and collect any distinct secondary models in `aux_models`.
    if let Some(m) = ["/model", "/message/model", "/response/model"]
        .iter()
        .find_map(|p| str_at(&v, p))
        .and_then(|m| crate::drivers::harness::safe_token("model", m).ok())
    {
        acc.models.observe(Some(m));
    }
    match dialect {
        Dialect::Anthropic => decode_anthropic(acc, &v, sink),
        Dialect::Responses => decode_responses(acc, &v, sink),
        Dialect::Chat => decode_chat(acc, &v, sink),
        Dialect::Ollama => decode_ollama(acc, &v, sink),
    }
}

/// Splits raw stream bytes into payloads for the dialect.
#[derive(Debug)]
enum Framer {
    Sse(SseParser),
    Ndjson(Lines),
}

impl Framer {
    fn for_dialect(d: Dialect) -> Self {
        if d == Dialect::Ollama {
            Framer::Ndjson(Lines::default())
        } else {
            Framer::Sse(SseParser::default())
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, ProviderError> {
        match self {
            Framer::Sse(p) => Ok(p.push(bytes)?.into_iter().map(|e| e.data).collect()),
            Framer::Ndjson(l) => l.push(bytes),
        }
    }

    fn finish(&mut self) -> Result<Vec<String>, ProviderError> {
        match self {
            Framer::Sse(p) => Ok(p.finish()?.into_iter().map(|e| e.data).collect()),
            Framer::Ndjson(l) => Ok(l.finish().into_iter().collect()),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The turn.
// ---------------------------------------------------------------------------------------------

async fn read_error_body(
    resp: reqwest::Response,
    control: &TurnControl,
    deadline: tokio::time::Instant,
) -> Result<String, ProviderError> {
    let mut stream = resp.bytes_stream();
    let mut buf = Vec::new();
    let read_cap = (tokio::time::Instant::now() + Duration::from_secs(10)).min(deadline);
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
        }
        let next = tokio::select! {
            n = stream.next() => n,
            () = wait_cancelled(control) => return Err(cancelled_error(false)),
            () = tokio::time::sleep_until(read_cap) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
                }
                None
            }
        };
        match next {
            Some(Ok(chunk)) => {
                buf.extend_from_slice(&chunk);
                if buf.len() >= ERROR_BODY_BUDGET {
                    buf.truncate(ERROR_BODY_BUDGET);
                    break;
                }
            }
            _ => break,
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn stream_turn(
    api: HttpApi,
    plan: Plan,
    sink: &dyn TurnEventSink,
    control: &TurnControl,
    limits: HttpLimits,
    remaining: Duration,
) -> Result<(TurnOutcome, Vec<ToolCall>), ProviderError> {
    if remaining.is_zero() {
        return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
    }
    let deadline = tokio::time::Instant::now() + remaining;
    let bounded_limits = HttpLimits {
        connect_timeout: limits.connect_timeout.min(remaining),
        ..limits
    };
    let client = client(bounded_limits)?;
    let model = requested_model(&plan);
    let send = client
        .post(&plan.url)
        .headers(plan.headers)
        .json(&plan.body)
        .send();
    let resp = tokio::select! {
        r = send => r.map_err(transport_error)?,
        () = wait_cancelled(control) => return Err(cancelled_error(true)),
        () = tokio::time::sleep_until(deadline) => {
            return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
        }
    };
    let status = resp.status().as_u16();
    let headers = telemetry_headers(resp.headers());
    for e in rate_limit_events(api, &headers, status) {
        sink.on_event(e);
    }
    if !(200..300).contains(&status) {
        let body = read_error_body(resp, control, deadline).await?;
        if control.is_cancelled() {
            return Err(cancelled_error(false));
        }
        return Err(classify_http_for(status, &headers, &body, model.as_deref()));
    }
    let mut framer = Framer::for_dialect(plan.dialect);
    let mut acc = Acc::default();
    let mut stream = resp.bytes_stream();
    let attach_stream_partial = |mut err: ProviderError, acc: &Acc| -> ProviderError {
        if err.partial_outcome.is_some() || (acc.usage.total() == 0 && acc.cost.is_none()) {
            return err;
        }
        let (reported_model, aux_models) = acc.models.clone().finish();
        err = err.with_partial_outcome(TurnOutcome {
            output: acc.text.clone(),
            native_thread_id: None,
            usage: acc.usage,
            reported_cost_micros: acc.cost,
            reported_cost_is_incremental: acc.cost.is_some(),
            headers: headers.clone(),
            usage_id: acc.usage_id.clone(),
            model: reported_model,
            launched_model: model.clone(),
            aux_models,
            model_usage: Vec::new(),
            usage_reported: acc.reported.any().then_some(acc.reported),
            usage_from_session_log: false,
            single_request: true,
            tool_activity: false,
        });
        err
    };
    loop {
        let next = tokio::select! {
            n = tokio::time::timeout(limits.idle_timeout, stream.next()) => n,
            () = wait_cancelled(control) => return Err(attach_stream_partial(cancelled_error(true), &acc)),
            () = tokio::time::sleep_until(deadline) => {
                return Err(attach_stream_partial(
                    ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                    &acc,
                ));
            }
        };
        let payloads = match next {
            Err(_) => {
                return Err(attach_stream_partial(
                    ProviderError::new(ErrorKind::Unavailable, "the endpoint stopped streaming")
                        .uncertain(),
                    &acc,
                ));
            }
            Ok(None) => {
                let rest = framer
                    .finish()
                    .map_err(|e| attach_stream_partial(e, &acc))?;
                for p in rest {
                    feed(plan.dialect, &mut acc, &p, sink)
                        .map_err(|e| attach_stream_partial(e, &acc))?;
                }
                break;
            }
            Ok(Some(Err(e))) => {
                return Err(attach_stream_partial(transport_error(e).uncertain(), &acc))
            }
            Ok(Some(Ok(chunk))) => framer
                .push(&chunk)
                .map_err(|e| attach_stream_partial(e, &acc))?,
        };
        for p in payloads {
            feed(plan.dialect, &mut acc, &p, sink).map_err(|e| attach_stream_partial(e, &acc))?;
        }
    }
    if !acc.done {
        return Err(attach_stream_partial(
            ProviderError::new(
                ErrorKind::Unavailable,
                "the stream ended before the response completed",
            )
            .uncertain(),
            &acc,
        ));
    }
    let calls = acc.tool_calls();
    let (reported_model, aux_models) = acc.models.finish();
    let outcome = TurnOutcome {
        output: acc.text,
        native_thread_id: None,
        usage: acc.usage,
        reported_cost_micros: acc.cost,
        reported_cost_is_incremental: false,
        headers,
        usage_id: acc.usage_id,
        model: reported_model,
        launched_model: model,
        aux_models,
        model_usage: Vec::new(),
        usage_reported: Some(acc.reported),
        usage_from_session_log: false,
        // One HTTP completion; the tool loop counts its own.
        single_request: true,
        tool_activity: false,
    };
    Ok((outcome, calls))
}

// ---------------------------------------------------------------------------------------------
// Tamma's own tool loop.
// ---------------------------------------------------------------------------------------------

/// The most tool calls one model reply may ask for.
const MAX_CALLS_PER_REPLY: usize = 16;
/// The longest tool result handed back to the model.
const MAX_TOOL_RESULT: usize = 64 * 1024;
/// The prefix of a `tamma` tool's identity, as every harness names it.
pub const TAMMA_TOOL_PREFIX: &str = "mcp__tamma__";

/// Opens the tools a direct API turn may use: Tamma's own `tamma` MCP server, through which
/// the model lists and calls the person's added MCP servers.
pub trait ToolHostFactory: Send + Sync + std::fmt::Debug {
    /// `servers` are the turn's MCP servers (the context's and the turn's, merged). `None`
    /// when none of them is Tamma's.
    fn open(
        &self,
        ctx: &DriverContext,
        servers: &[crate::driver::McpServerSpec],
    ) -> Result<Option<Box<dyn ToolHost>>, ProviderError>;
}

/// Starts the turn's `tamma` MCP server (`tamma mcp`, attach-only) over stdio. Its agent and
/// turn credentials travel in an owner-only file in the account's private profile, never on
/// its command line.
#[derive(Debug, Default, Clone, Copy)]
pub struct TammaStdioTools;

/// How long Tamma's `tamma_mcp_call` may take, as Tamma's MCP server bounds it
/// (`tamma_mcp::MCP_CALL_TIMEOUT_MS`): the person's approval, starting the added server and
/// the tool itself.
pub const TAMMA_MCP_CALL_TIMEOUT: Duration = crate::mcp_config::TOOL_TIMEOUT;

/// A turn's time limit: how long it may work ([`TurnExecutionContext::turn_time`]).
#[derive(Debug, Clone, Copy)]
struct TurnLimit {
    started: std::time::Instant,
    most: Duration,
}

impl TurnLimit {
    fn left(self, exec: &TurnExecutionContext) -> Duration {
        self.most.saturating_sub(exec.turn_time(self.started))
    }
}

/// How long a direct API turn waits for one of Tamma's tools: `tamma_mcp_call` a little
/// longer than the server's own bound (so the server's answer, a timeout included, arrives),
/// every other tool [`StdioLimits::call_timeout`].
pub fn tamma_tool_timeout(tool: &str, limits: &StdioLimits) -> Duration {
    if tool == "tamma_mcp_call" {
        TAMMA_MCP_CALL_TIMEOUT + Duration::from_secs(15)
    } else {
        limits.call_timeout
    }
}

/// A live `tamma` session and the private file its credentials are in.
struct TammaSession {
    client: StdioMcpClient,
    limits: StdioLimits,
    _config: Option<crate::mcp_config::McpConfigFile>,
}

impl ToolHost for TammaSession {
    fn tools(&mut self) -> Result<Vec<McpTool>, McpClientError> {
        self.client.list_tools()
    }
    fn call(&mut self, name: &str, arguments: &Value) -> Result<McpToolResult, McpClientError> {
        self.call_cancellable(name, arguments, &|| false)
    }
    fn call_cancellable(
        &mut self,
        name: &str,
        arguments: &Value,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<McpToolResult, McpClientError> {
        let timeout = tamma_tool_timeout(name, &self.limits);
        self.client
            .call_tool_cancellable(name, arguments, Some(timeout), cancelled)
    }
}

impl ToolHostFactory for TammaStdioTools {
    fn open(
        &self,
        ctx: &DriverContext,
        servers: &[crate::driver::McpServerSpec],
    ) -> Result<Option<Box<dyn ToolHost>>, ProviderError> {
        let Some(spec) = servers.iter().find(|s| s.name == "tamma") else {
            return Ok(None);
        };
        let mut one = [spec.clone()];
        let config = crate::mcp_config::private_agent_config(&ctx.profile_root, &mut one)?;
        let [spec] = one;
        let launch = StdioLaunch {
            command: spec.command,
            args: spec.args,
            env: spec.env,
            cwd: ctx.cwd.clone(),
        };
        let limits = StdioLimits::default();
        let client = StdioMcpClient::start(&launch, limits).map_err(|e| {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("cannot reach Tamma's own tools: {e}"),
            )
        })?;
        Ok(Some(Box::new(TammaSession {
            client,
            limits,
            _config: config,
        })))
    }
}

/// The function tools offered to the model, in the dialect's shape.
fn tools_payload(dialect: Dialect, tools: &[McpTool]) -> Value {
    let one = |t: &McpTool| match dialect {
        Dialect::Anthropic => json!({
            "name": t.name, "description": t.description, "input_schema": t.input_schema,
        }),
        Dialect::Responses => json!({
            "type": "function", "name": t.name, "description": t.description,
            "parameters": t.input_schema,
        }),
        Dialect::Chat | Dialect::Ollama => json!({
            "type": "function",
            "function": {"name": t.name, "description": t.description, "parameters": t.input_schema},
        }),
    };
    Value::Array(tools.iter().map(one).collect())
}

/// The arguments the model wrote, as an object (`{}` for none). `Err` for text that is not a
/// JSON object.
fn call_arguments(raw: &str) -> Result<Value, ()> {
    if raw.trim().is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Object(_)) => Ok(v),
        _ => Err(()),
    }
}

/// The conversation so far, in the dialect's own shape: the person's prompt first, then each
/// round's assistant reply and tool results.
#[derive(Debug)]
struct Conversation {
    dialect: Dialect,
    items: Vec<Value>,
}

impl Conversation {
    fn new(dialect: Dialect, prompt: &str) -> Self {
        Conversation {
            dialect,
            items: vec![json!({"role": "user", "content": prompt})],
        }
    }

    /// Appends the model's reply that asked for `calls` and what each call returned.
    fn push_round(&mut self, text: &str, calls: &[ToolCall], results: &[(String, bool)]) {
        match self.dialect {
            Dialect::Anthropic => {
                let mut content = Vec::new();
                if !text.is_empty() {
                    content.push(json!({"type": "text", "text": text}));
                }
                for c in calls {
                    content.push(json!({
                        "type": "tool_use", "id": c.id, "name": c.name,
                        "input": call_arguments(&c.arguments).unwrap_or_else(|()| json!({})),
                    }));
                }
                self.items
                    .push(json!({"role": "assistant", "content": content}));
                let outputs = calls
                    .iter()
                    .zip(results)
                    .map(|(c, (out, err))| {
                        json!({"type": "tool_result", "tool_use_id": c.id, "content": out, "is_error": err})
                    })
                    .collect::<Vec<_>>();
                self.items.push(json!({"role": "user", "content": outputs}));
            }
            Dialect::Responses => {
                if !text.is_empty() {
                    self.items
                        .push(json!({"role": "assistant", "content": text}));
                }
                for (c, (out, _)) in calls.iter().zip(results) {
                    self.items.push(json!({
                        "type": "function_call", "call_id": c.id, "name": c.name,
                        "arguments": c.arguments,
                    }));
                    self.items.push(json!({
                        "type": "function_call_output", "call_id": c.id, "output": out,
                    }));
                }
            }
            Dialect::Chat => {
                let tool_calls = calls
                    .iter()
                    .map(|c| {
                        json!({"id": c.id, "type": "function",
                               "function": {"name": c.name, "arguments": c.arguments}})
                    })
                    .collect::<Vec<_>>();
                self.items.push(json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { json!(text) },
                    "tool_calls": tool_calls,
                }));
                for (c, (out, _)) in calls.iter().zip(results) {
                    self.items
                        .push(json!({"role": "tool", "tool_call_id": c.id, "content": out}));
                }
            }
            Dialect::Ollama => {
                let tool_calls = calls
                    .iter()
                    .map(|c| {
                        json!({"function": {"name": c.name,
                               "arguments": call_arguments(&c.arguments).unwrap_or_else(|()| json!({}))}})
                    })
                    .collect::<Vec<_>>();
                self.items
                    .push(json!({"role": "assistant", "content": text, "tool_calls": tool_calls}));
                for (c, (out, _)) in calls.iter().zip(results) {
                    self.items
                        .push(json!({"role": "tool", "tool_name": c.name, "content": out}));
                }
            }
        }
    }

    /// Puts the conversation, and the tools when offered, into a request body.
    fn apply(&self, body: &mut Value, tools: Option<&Value>) {
        let key = if self.dialect == Dialect::Responses {
            "input"
        } else {
            "messages"
        };
        if self.items.len() > 1 || self.dialect != Dialect::Responses {
            body[key] = Value::Array(self.items.clone());
        }
        if let Some(t) = tools.filter(|t| t.as_array().is_some_and(|a| !a.is_empty())) {
            body["tools"] = t.clone();
        }
    }
}

fn add_usage(total: &mut TokenUsage, more: &TokenUsage) {
    total.input_tokens += more.input_tokens;
    total.output_tokens += more.output_tokens;
    total.cached_input_tokens += more.cached_input_tokens;
    total.reasoning_tokens += more.reasoning_tokens;
    total.cache_write_input_tokens += more.cache_write_input_tokens;
}

impl HttpApiDriver {
    /// One turn: model requests, and between them the tools the model asked for, run by Tamma
    /// through the turn's own approvals and then the `tamma` MCP server, until the model
    /// answers or the turn's request budget ends.
    fn tool_loop(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        // Validates the request (credential, model, restrictions) before any effect.
        let first = self.plan(ctx, req)?;
        let servers = merge_servers(&ctx.mcp_servers, &req.mcp_servers);
        validate_servers(&servers)?;
        let budget = req.max_turns.map(|n| u64::from(n.max(1)));
        let tools_allowed = req.allowed_tools.is_none() && budget.is_none_or(|b| b > 1);
        // One limit across the entire turn, a person's time to answer left out (tool host
        // setup, all HTTP rounds, error body reads, approvals, and tool executions). Rounds inside this window are
        // unlimited when `max_turns` is `None`.
        let limit = TurnLimit {
            started: exec.now(),
            most: self.limits.turn_timeout,
        };
        let mut host = if tools_allowed {
            self.tools.open(ctx, &servers)?
        } else {
            None
        };
        let catalog = match host.as_mut().map(|h| h.tools()) {
            Some(Ok(t)) => t,
            Some(Err(e)) => {
                tracing::warn!(error = %e, "tamma tools unavailable for a direct API turn");
                host = None;
                Vec::new()
            }
            None => Vec::new(),
        };
        let offered = tools_payload(first.dialect, &catalog);
        let mut convo = Conversation::new(first.dialect, &Self::prompt(req));
        let mut usage = TokenUsage::default();
        let mut cost: Option<i64> = None;
        let mut cost_incomplete = false;
        let mut reported = crate::driver::UsageReported::default();
        let mut models = crate::driver::TurnModelTracker::default();
        let mut per_model_usage: Vec<crate::driver::ModelTokenUsage> = Vec::new();
        let launched_model = requested_model(&first);
        let mut tool_activity = false;
        let mut plan = Some(first);
        let build_partial = |usage: TokenUsage,
                             cost: Option<i64>,
                             cost_incomplete: bool,
                             reported: crate::driver::UsageReported,
                             models: &crate::driver::TurnModelTracker,
                             per_model_usage: &[crate::driver::ModelTokenUsage],
                             launched_model: &Option<String>,
                             tool_activity: bool|
         -> Option<TurnOutcome> {
            if usage.total() == 0 && cost.is_none() && per_model_usage.is_empty() {
                return None;
            }
            let (primary_model, aux_models) = models.clone().finish();
            let mut mu = per_model_usage.to_vec();
            mu.sort_by(|a, b| a.model.cmp(&b.model));
            Some(TurnOutcome {
                output: String::new(),
                native_thread_id: None,
                usage,
                reported_cost_micros: if cost_incomplete { None } else { cost },
                reported_cost_is_incremental: !cost_incomplete && cost.is_some(),
                headers: Vec::new(),
                usage_id: None,
                model: primary_model,
                launched_model: launched_model.clone(),
                aux_models,
                model_usage: mu,
                usage_reported: reported.any().then_some(reported),
                usage_from_session_log: false,
                single_request: false,
                tool_activity,
            })
        };
        let mut round: u64 = 0;
        loop {
            if exec.cancel.is_cancelled() {
                let mut e = cancelled_error(tool_activity);
                if let Some(partial) = build_partial(
                    usage,
                    cost,
                    cost_incomplete,
                    reported,
                    &models,
                    &per_model_usage,
                    &launched_model,
                    tool_activity,
                ) {
                    e = e.with_partial_outcome(partial);
                }
                return Err(e);
            }
            let remaining = limit.left(exec);
            if remaining.is_zero() {
                let mut e =
                    ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain();
                if let Some(partial) = build_partial(
                    usage,
                    cost,
                    cost_incomplete,
                    reported,
                    &models,
                    &per_model_usage,
                    &launched_model,
                    tool_activity,
                ) {
                    e = e.with_partial_outcome(partial);
                }
                return Err(e);
            }
            let mut this = match plan.take() {
                Some(p) => p,
                None => match self.plan(ctx, req) {
                    Ok(p) => p,
                    Err(mut e) => {
                        if let Some(partial) = build_partial(
                            usage,
                            cost,
                            cost_incomplete,
                            reported,
                            &models,
                            &per_model_usage,
                            &launched_model,
                            tool_activity,
                        ) {
                            e = e.with_partial_outcome(partial);
                        }
                        return Err(e);
                    }
                },
            };
            let last = budget.is_some_and(|b| round + 1 >= b);
            convo.apply(
                &mut this.body,
                (!catalog.is_empty() && !last).then_some(&offered),
            );
            let scrub = this.auth_value.clone();
            let sink = exec.sink.clone();
            let control = exec.cancel.clone();
            let limits = self.limits;
            let api = self.api;
            let (mut outcome, calls) = match run_isolated(move || async move {
                stream_turn(api, this, sink.as_ref(), &control, limits, remaining).await
            })
            .map_err(|e| scrub_error(e, scrub.as_deref()))
            {
                Ok(v) => v,
                Err(mut e) => {
                    // Merge any in-flight stream spend from this failed round ONCE with the
                    // completed rounds so nothing is dropped or double-counted.
                    if let Some(in_flight) = e.partial_outcome.take() {
                        add_usage(&mut usage, &in_flight.usage);
                        if let Some(c) = in_flight.reported_cost_micros {
                            cost = Some(cost.unwrap_or(0).saturating_add(c));
                        } else if in_flight.usage.total() > 0 {
                            cost_incomplete = true;
                        }
                        if let Some(r) = in_flight.usage_reported {
                            reported = reported.union(r);
                        }
                        let round_model = in_flight.model.as_deref().or_else(|| {
                            in_flight
                                .reported_cost_micros
                                .is_some()
                                .then_some("unknown")
                        });
                        if let Some(m) = round_model {
                            crate::driver::merge_model_usage_with_cost(
                                &mut per_model_usage,
                                m,
                                in_flight.usage,
                                in_flight.usage_reported,
                                in_flight.reported_cost_micros,
                            );
                        }
                        models.merge(in_flight.model.as_deref(), &in_flight.aux_models);
                        if usage.total() > 0 {
                            exec.sink.on_event(TurnEvent::UsageUpdated(usage));
                        }
                    }
                    if let Some(partial) = build_partial(
                        usage,
                        cost,
                        cost_incomplete,
                        reported,
                        &models,
                        &per_model_usage,
                        &launched_model,
                        tool_activity,
                    ) {
                        e = e.with_partial_outcome(partial);
                    }
                    return Err(e);
                }
            };
            add_usage(&mut usage, &outcome.usage);
            if let Some(c) = outcome.reported_cost_micros {
                cost = Some(cost.unwrap_or(0).saturating_add(c));
            } else if outcome.usage.total() > 0 {
                cost_incomplete = true;
            }
            if let Some(r) = outcome.usage_reported {
                reported = reported.union(r);
            }
            let round_model = outcome
                .model
                .as_deref()
                .or_else(|| outcome.reported_cost_micros.is_some().then_some("unknown"));
            if let Some(m) = round_model {
                crate::driver::merge_model_usage_with_cost(
                    &mut per_model_usage,
                    m,
                    outcome.usage,
                    outcome.usage_reported,
                    outcome.reported_cost_micros,
                );
            }
            models.merge(outcome.model.as_deref(), &outcome.aux_models);
            exec.sink.on_event(TurnEvent::UsageUpdated(usage));
            let Some(tools) = host.as_mut().filter(|_| !calls.is_empty() && !last) else {
                let (primary_model, aux_models) = models.finish();
                per_model_usage.sort_by(|a, b| a.model.cmp(&b.model));
                outcome.usage = usage;
                outcome.reported_cost_micros = if cost_incomplete { None } else { cost };
                outcome.reported_cost_is_incremental = false;
                outcome.usage_reported = Some(reported);
                outcome.model = primary_model;
                outcome.launched_model = launched_model.or(outcome.launched_model);
                outcome.aux_models = aux_models;
                outcome.model_usage = per_model_usage;
                outcome.single_request = round == 0;
                outcome.tool_activity = tool_activity;
                return Ok(outcome);
            };
            let attach_partial = |mut e: ProviderError,
                                  usage: TokenUsage,
                                  cost: Option<i64>,
                                  cost_incomplete: bool,
                                  reported: crate::driver::UsageReported,
                                  models: &crate::driver::TurnModelTracker,
                                  per_model_usage: &[crate::driver::ModelTokenUsage],
                                  launched_model: &Option<String>,
                                  tool_activity: bool|
             -> ProviderError {
                if let Some(partial) = build_partial(
                    usage,
                    cost,
                    cost_incomplete,
                    reported,
                    models,
                    per_model_usage,
                    launched_model,
                    tool_activity,
                ) {
                    e = e.with_partial_outcome(partial);
                }
                e
            };
            if exec.cancel.is_cancelled() {
                return Err(attach_partial(
                    cancelled_error(tool_activity),
                    usage,
                    cost,
                    cost_incomplete,
                    reported,
                    &models,
                    &per_model_usage,
                    &launched_model,
                    tool_activity,
                ));
            }
            if limit.left(exec).is_zero() {
                return Err(attach_partial(
                    ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                    usage,
                    cost,
                    cost_incomplete,
                    reported,
                    &models,
                    &per_model_usage,
                    &launched_model,
                    tool_activity,
                ));
            }
            let calls = calls
                .into_iter()
                .take(MAX_CALLS_PER_REPLY)
                .enumerate()
                .map(|(n, mut c)| {
                    if c.id.is_empty() {
                        c.id = format!("call_{round}_{n}");
                    }
                    c
                })
                .collect::<Vec<_>>();
            let mut results = Vec::with_capacity(calls.len());
            for call in &calls {
                if exec.cancel.is_cancelled() {
                    return Err(attach_partial(
                        cancelled_error(tool_activity),
                        usage,
                        cost,
                        cost_incomplete,
                        reported,
                        &models,
                        &per_model_usage,
                        &launched_model,
                        tool_activity,
                    ));
                }
                if limit.left(exec).is_zero() {
                    return Err(attach_partial(
                        ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain(),
                        usage,
                        cost,
                        cost_incomplete,
                        reported,
                        &models,
                        &per_model_usage,
                        &launched_model,
                        tool_activity,
                    ));
                }
                tool_activity = true;
                let res = match run_tool(exec, tools.as_mut(), &catalog, call, limit) {
                    Ok(r) => r,
                    Err(e) => {
                        return Err(attach_partial(
                            e,
                            usage,
                            cost,
                            cost_incomplete,
                            reported,
                            &models,
                            &per_model_usage,
                            &launched_model,
                            tool_activity,
                        ));
                    }
                };
                results.push(res);
            }
            convo.push_round(&outcome.output, &calls, &results);
            round += 1;
            if budget.is_some_and(|b| round >= b) {
                break;
            }
        }
        let mut e = ProviderError::new(
            ErrorKind::Unknown,
            "the turn ended its request budget without an answer",
        );
        if let Some(partial) = build_partial(
            usage,
            cost,
            cost_incomplete,
            reported,
            &models,
            &per_model_usage,
            &launched_model,
            tool_activity,
        ) {
            e = e.with_partial_outcome(partial);
        }
        Err(e)
    }
}

/// Runs one tool the model asked for: the turn's approvals decide it as
/// `mcp__tamma__<tool>` (as any harness would ask), then the `tamma` server runs it. Returns
/// the text handed back to the model and whether it is an error, or a timeout error if
/// `limit` is reached.
fn run_tool(
    exec: &TurnExecutionContext,
    host: &mut dyn ToolHost,
    catalog: &[McpTool],
    call: &ToolCall,
    limit: TurnLimit,
) -> Result<(String, bool), ProviderError> {
    if !catalog.iter().any(|t| t.name == call.name) {
        return Ok((format!("unknown tool `{}`", call.name), true));
    }
    let Ok(arguments) = call_arguments(&call.arguments) else {
        return Ok(("the tool arguments are not a JSON object".to_owned(), true));
    };
    let remaining = limit.left(exec);
    if remaining.is_zero() {
        return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
    }
    let name = format!("{TAMMA_TOOL_PREFIX}{}", call.name);
    let req = crate::driver::ApprovalRequest {
        request_id: format!("http-{}", uuid::Uuid::new_v4().simple()),
        tool_name: name.clone(),
        input: arguments.clone(),
        tool_use_id: Some(call.id.clone()),
        suggestions: None,
        tool_set: None,
    };
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let decision = if exec.cancel.is_cancelled() {
        crate::driver::ApprovalDecision::deny("the turn is being cancelled")
    } else {
        exec.decide_within(&req, remaining)
    };
    if limit.left(exec).is_zero() {
        return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
    }
    if let crate::driver::ApprovalDecision::Deny { reason } = decision {
        return Ok((format!("Tamma did not allow this call: {reason}"), true));
    }
    exec.sink.on_event(TurnEvent::ToolCallStarted {
        call_id: call.id.clone(),
        name,
        input: arguments.clone(),
        tool_set: None,
    });
    // A cancelled or timed-out turn stops waiting on the call within a moment.
    let cancel = &exec.cancel;
    let (text, is_error) = match host.call_cancellable(&call.name, &arguments, &|| {
        cancel.is_cancelled() || limit.left(exec).is_zero()
    }) {
        Ok(r) => (r.text(), r.is_error),
        Err(e) => (e.to_string(), true),
    };
    if limit.left(exec).is_zero() {
        return Err(ProviderError::new(ErrorKind::Unavailable, "turn timed out").uncertain());
    }
    let text = tamma_core::redact::truncate_to_budget(&text, MAX_TOOL_RESULT).into_owned();
    exec.sink.on_event(TurnEvent::ToolCallCompleted {
        call_id: call.id.clone(),
        output: text.clone(),
        is_error,
        exit_code: None,
    });
    Ok((text, is_error))
}

/// `reasoning_effort` for OpenAI's reasoning models (`o1`/`o3`/`o4`/`gpt-5` and later) on
/// both OpenAI wire dialects. The other APIs expose no reasoning dial here.
pub(crate) fn model_options(model: &str) -> Vec<ModelOption> {
    if !is_openai_reasoning_model(model) {
        return Vec::new();
    }
    vec![ModelOption {
        id: "reasoning_effort".into(),
        label: "Reasoning effort".into(),
        kind: ModelOptionKind::Select,
        choices: [("low", "Low"), ("medium", "Medium"), ("high", "High")]
            .iter()
            .map(|(id, label)| ModelOptionChoice {
                id: (*id).into(),
                label: (*label).into(),
                is_default: *id == "medium",
            })
            .collect(),
    }]
}

impl ProviderDriver for HttpApiDriver {
    fn mcp_access(&self) -> crate::driver::McpAccess {
        crate::driver::McpAccess::HostedToolLoop
    }

    fn capabilities(&self, ctx: &DriverContext) -> Capabilities {
        let mut c = Capabilities::none(Protocol::Http);
        c.structured_turns = true;
        c.streaming = true;
        c.handoff_injection = true;
        c.model_discovery = true;
        c.usage_probe = true;
        c.cancellation = true;
        c.native_resume = false;
        // One completion, no tools payload: restrictions hold by construction, but only an
        // empty allowlist can be honoured.
        c.enforces_tool_allowlist = true;
        c.tool_allowlist_empty_only = true;
        c.enforces_max_turns = true;
        c.disables_builtin_web_tools = true;
        match self.base_url(ctx) {
            Ok(base) => c.notes.push(format!("endpoint: {base}")),
            Err(e) => {
                c.structured_turns = false;
                c.streaming = false;
                c.notes.push(e.message);
            }
        }
        if self.api == HttpApi::OpenAi {
            match OpenAiMode::from_config(&ctx.instance.config) {
                Ok(OpenAiMode::Responses) => c.notes.push("api mode: responses".into()),
                Ok(OpenAiMode::ChatCompletions) => {
                    c.notes.push("api mode: chat_completions".into());
                }
                Err(e) => {
                    c.structured_turns = false;
                    c.notes.push(e.message);
                }
            }
        }
        c.notes
            .push("stateless HTTP: context continuity uses portable handoff".into());
        c
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        let base = match self.base_url(ctx) {
            Ok(b) => b,
            Err(e) => {
                return HealthReport {
                    status: HealthStatus::Degraded,
                    version: None,
                    detail: e.message,
                }
            }
        };
        if !self.api.is_local() {
            return if self.credential(ctx).is_none() {
                HealthReport {
                    status: HealthStatus::Degraded,
                    version: None,
                    detail: "no API credential is bound to this instance".into(),
                }
            } else {
                HealthReport {
                    status: HealthStatus::Unknown,
                    version: None,
                    detail: "credential bound; no implicit network probe".into(),
                }
            };
        }
        let opted_in = ctx
            .instance
            .config
            .get("health_probe")
            .and_then(Value::as_bool)
            == Some(true);
        if !(opted_in && is_loopback_url(&base)) {
            return HealthReport {
                status: HealthStatus::Unknown,
                version: None,
                detail: "no implicit network probe (set config.health_probe on a loopback endpoint to enable)".into(),
            };
        }
        match self.discover_models(ctx) {
            Ok(models) => HealthReport {
                status: HealthStatus::Healthy,
                version: None,
                detail: format!("{} answered with {} models", self.api.label(), models.len()),
            },
            Err(e) => HealthReport {
                status: HealthStatus::Unavailable,
                version: None,
                detail: e.message,
            },
        }
    }

    /// Explicit, user-requested catalog discovery (`/api/tags` for Ollama, `/v1/models`
    /// otherwise). Never called implicitly.
    fn discover_models(&self, ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        let (path, _, _) = self.catalog();
        let (body, _) = self.read(ctx, path)?;
        Ok(self.catalog_ids(&body))
    }

    /// Quiet, read-only Tier-1 probe (never spends):
    ///
    /// * OpenRouter — `GET /v1/auth/key` credit limits;
    /// * Ollama — `GET /api/version` + `/api/ps` runtime metadata (no quota);
    /// * LM Studio — `GET /v1/models` runtime metadata (no quota);
    /// * Anthropic / OpenAI — no quota endpoint exists: `GET /v1/models` and a Tier-2 rollup of
    ///   its rate-limit headers (`source: passive_telemetry`).
    fn probe_usage(&self, ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
        let now = now_ms();
        match self.api {
            HttpApi::OpenRouter => {
                let (body, _) = self.read(ctx, "/v1/auth/key")?;
                crate::probers::openrouter_key_snapshot(&body, now)
            }
            HttpApi::Ollama => {
                let (version, _) = self.read(ctx, "/api/version")?;
                let ps = self.read(ctx, "/api/ps").ok().map(|(v, _)| v);
                let runtime = crate::probers::ollama_runtime(Some(&version), ps.as_ref());
                Ok(crate::probers::local_runtime_snapshot(runtime, now))
            }
            HttpApi::LmStudio => {
                let (body, _) = self.read(ctx, "/v1/models")?;
                let models = self.catalog_ids(&body);
                let runtime = json!({"engine": "lmstudio", "models_available": models.len()});
                Ok(crate::probers::local_runtime_snapshot(runtime, now))
            }
            HttpApi::Anthropic | HttpApi::OpenAi => {
                let (_, headers) = self.read(ctx, "/v1/models")?;
                Ok(UsageSnapshot::passive(now, &headers))
            }
        }
    }

    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError> {
        let exec = TurnExecutionContext::new(std::sync::Arc::new(CollectingSink::new()));
        self.run_turn_streaming(ctx, req, &exec)
    }

    fn run_turn_streaming(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        let result = if exec.cancel.is_cancelled() {
            Err(ProviderError::new(
                ErrorKind::Cancelled,
                "turn cancelled before dispatch",
            ))
        } else if req.fork_session {
            Err(ProviderError::unsupported(
                "HTTP APIs have no native sessions to fork",
            ))
        } else {
            self.tool_loop(ctx, req, exec)
        };
        match &result {
            Ok(o) => exec.sink.on_event(TurnEvent::TurnCompleted(o.clone())),
            Err(e) => exec.sink.on_event(TurnEvent::TurnFailed(e.clone())),
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tamma_mcp_call` can wait for the person's approval: the driver waits a little longer
    /// than Tamma's server does, every other tool the ordinary call limit.
    #[test]
    fn tamma_mcp_call_waits_longer_than_the_servers_own_bound() {
        let limits = StdioLimits::default();
        assert_eq!(
            TAMMA_MCP_CALL_TIMEOUT,
            Duration::from_secs(24 * 24 * 60 * 60)
        );
        let call = tamma_tool_timeout("tamma_mcp_call", &limits);
        assert!(
            call > TAMMA_MCP_CALL_TIMEOUT
                && call <= TAMMA_MCP_CALL_TIMEOUT + Duration::from_secs(30)
        );
        for other in ["tamma_mcp_list_servers", "tamma_mcp_list_tools", "anything"] {
            assert_eq!(
                tamma_tool_timeout(other, &limits),
                limits.call_timeout,
                "{other}"
            );
        }
    }

    #[test]
    fn reasoning_models_get_max_completion_tokens() {
        for (model, field) in [
            ("gpt-5.2", "max_completion_tokens"),
            ("o3-mini", "max_completion_tokens"),
            ("gpt-4.1", "max_tokens"),
        ] {
            let mut body = json!({"model": model, "max_tokens": 16});
            openai_chat_token_limit(&mut body, model);
            assert_eq!(body[field], 16, "{model}");
            let other = if field == "max_tokens" {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            assert!(body.get(other).is_none(), "{model}");
        }
    }

    #[test]
    fn base_url_validation() {
        assert_eq!(
            validate_base_url("http://127.0.0.1:8080/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert!(validate_base_url("https://proxy.example/api").is_ok());
        for bad in [
            "ftp://x",
            "file:///etc/passwd",
            "http://user:pw@host",
            "http://host/\nx",
            "http://host /x",
            "http://host/?q=1",
            "not a url",
        ] {
            assert!(validate_base_url(bad).is_err(), "{bad}");
        }
        assert!(is_loopback_url("http://127.0.0.1:11434"));
        assert!(is_loopback_url("http://localhost:1234"));
        assert!(is_loopback_url("http://[::1]:1234"));
        assert!(!is_loopback_url("http://10.0.0.5:11434"));
    }

    #[test]
    fn sse_framing_handles_crlf_comments_and_split_chunks() {
        let mut p = SseParser::default();
        let mut events = p.push(b": ping\r\nevent: a\r\ndata: {\"x\"").unwrap();
        assert!(events.is_empty());
        events.extend(p.push(b":1}\r\n\r\ndata: one\ndata: two\n\n").unwrap());
        events.extend(p.finish().unwrap());
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: Some("a".into()),
                    data: "{\"x\":1}".into()
                },
                SseEvent {
                    event: None,
                    data: "one\ntwo".into()
                },
            ]
        );
    }

    #[test]
    fn durations_and_resets() {
        assert_eq!(parse_go_duration_ms("6m0s"), Some(360_000));
        assert_eq!(parse_go_duration_ms("20ms"), Some(20));
        assert_eq!(parse_go_duration_ms("1.5s"), Some(1500));
        assert_eq!(parse_go_duration_ms("x"), None);
        assert_eq!(parse_reset_ms("1700000000000", 0), Some(1_700_000_000_000));
        assert_eq!(parse_reset_ms("1700000000", 0), Some(1_700_000_000_000));
        assert_eq!(parse_reset_ms("30", 1000), Some(31_000));
        assert_eq!(
            parse_reset_ms("2023-11-14T22:13:20Z", 0),
            Some(1_700_000_000_000)
        );
    }

    #[test]
    fn http_status_classification() {
        let h = vec![("retry-after".to_owned(), "7".to_owned())];
        assert_eq!(classify_http(401, &[], "{}").kind, ErrorKind::AuthExpired);
        assert_eq!(classify_http(403, &[], "{}").kind, ErrorKind::AuthExpired);
        let rl = classify_http(
            429,
            &h,
            r#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#,
        );
        assert_eq!(
            (rl.kind, rl.retry_after_ms),
            (ErrorKind::RateLimited, Some(7000))
        );
        let q = classify_http(
            429,
            &h,
            r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#,
        );
        assert_eq!(q.kind, ErrorKind::QuotaExhausted);
        assert_eq!(
            classify_http(
                400,
                &[],
                r#"{"error":{"message":"prompt is too long: 300000 tokens"}}"#
            )
            .kind,
            ErrorKind::ContextOverflow
        );
        assert_eq!(
            classify_http(400, &[], "bad").kind,
            ErrorKind::InvalidRequest
        );
        assert_eq!(
            classify_http(422, &[], "bad").kind,
            ErrorKind::InvalidRequest
        );
        assert_eq!(classify_http(404, &[], "bad").kind, ErrorKind::Unknown);
        // A 400 about this account, not the request: it fails over or stops as quota or
        // sign-in, and a model this account lacks lets another model take the work.
        assert_eq!(
            classify_http(
                400,
                &[],
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#
            )
            .kind,
            ErrorKind::QuotaExhausted
        );
        assert_eq!(
            classify_http(
                400,
                &[],
                r#"{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","status":"INVALID_ARGUMENT","details":[{"reason":"API_KEY_INVALID"}]}}"#
            )
            .kind,
            ErrorKind::AuthExpired
        );
        assert_eq!(classify_http(503, &[], "").kind, ErrorKind::Unavailable);
        assert_eq!(classify_http(529, &[], "").kind, ErrorKind::Unavailable);
    }

    /// A 429 body is read by the same rule as a tool's error text: OpenAI's free-tier body
    /// (a retry in seconds, and a link to `/account/billing`) is a rate limit either way, and
    /// a per-day window with credits to add is used up either way.
    #[test]
    fn a_429_body_is_read_as_its_text_would_be() {
        for (text, kind) in super::super::harness::LIMIT_CASES {
            let body = serde_json::json!({"error": {"message": text}}).to_string();
            assert_eq!(classify_http(429, &[], &body).kind, *kind, "{text}");
            assert_eq!(classify_text(text).kind, *kind, "{text}");
        }
        // Gemini's per-minute body, in its JSON shape: a rate limit.
        let gemini = serde_json::json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED",
            "message": "You exceeded your current quota, please check your plan and billing details. For more information on this error, head to: https://ai.google.dev/gemini-api/docs/rate-limits. Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: 15, model: gemini-2.0-flash. Please retry in 36.5s.",
            "details": [
                {"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": [{
                    "quotaMetric": "generativelanguage.googleapis.com/generate_content_free_tier_requests",
                    "quotaId": "GenerateRequestsPerMinutePerProjectPerModel-FreeTier"}]},
                {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "36s"}]}});
        assert_eq!(
            classify_http(429, &[], &gemini.to_string()).kind,
            ErrorKind::RateLimited
        );
        // A 400 that names a limit word only inside an identifier is about the request.
        for text in super::super::harness::NOT_LIMITS {
            let body = serde_json::json!({"error": {"message": text}}).to_string();
            assert_eq!(
                classify_http(400, &[], &body).kind,
                ErrorKind::InvalidRequest,
                "{text}"
            );
        }
        // A 402 is used up whatever its body says.
        assert_eq!(
            classify_http(402, &[], "Insufficient credits").kind,
            ErrorKind::QuotaExhausted
        );
    }

    /// Only an error that names the requested model moves the work to another model (and keeps
    /// the account off that model for an hour); anything else stays the request's own error.
    #[test]
    fn only_an_error_naming_the_requested_model_makes_it_unavailable() {
        let kind = |status, body: &str, model| classify_http_for(status, &[], body, model).kind;
        // Real unknown-model errors (OpenAI, Anthropic).
        assert_eq!(
            kind(
                400,
                r#"{"error":{"message":"The model `gpt-9` does not exist or you do not have access to it.","code":"model_not_found"}}"#,
                Some("gpt-9"),
            ),
            ErrorKind::ModelUnavailable
        );
        assert_eq!(
            kind(
                404,
                r#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-x-9"}}"#,
                Some("claude-x-9"),
            ),
            ErrorKind::ModelUnavailable
        );
        // A missing attachment, in a body that echoes the request's `model` field.
        assert_eq!(
            kind(
                400,
                r#"{"error":{"message":"The attachment `notes.txt` does not exist."},"model":"gpt-9"}"#,
                Some("gpt-9"),
            ),
            ErrorKind::InvalidRequest
        );
        // A generic 404 (a wrong path), even one that mentions models.
        assert_eq!(
            kind(404, r#"{"error":{"message":"Not found"}}"#, Some("gpt-9")),
            ErrorKind::Unknown
        );
        assert_eq!(
            kind(404, "<html>404</html>", Some("gpt-9")),
            ErrorKind::Unknown
        );
        // Another model named: not this request's model.
        assert_eq!(
            kind(
                400,
                r#"{"error":{"message":"The model `gpt-8` does not exist","code":"model_not_found"}}"#,
                Some("gpt-9"),
            ),
            ErrorKind::InvalidRequest
        );
        // No model known (a probe): never.
        assert_eq!(
            kind(
                400,
                r#"{"error":{"message":"The model `gpt-9` does not exist","code":"model_not_found"}}"#,
                None,
            ),
            ErrorKind::InvalidRequest
        );
    }

    #[test]
    fn a_request_names_its_model_in_the_body_or_the_url() {
        let plan = |url: &str, body: Value| Plan {
            url: url.into(),
            headers: HeaderMap::new(),
            auth_value: None,
            body,
            dialect: Dialect::Chat,
        };
        assert_eq!(
            requested_model(&plan(
                "https://x/v1/chat",
                serde_json::json!({"model": "m-1"})
            )),
            Some("m-1".into())
        );
        assert_eq!(
            requested_model(&plan(
                "https://x/v1beta/models/gemini-9:streamGenerateContent?alt=sse",
                serde_json::json!({})
            )),
            Some("gemini-9".into())
        );
        assert_eq!(
            requested_model(&plan("https://x/v1/chat", serde_json::json!({}))),
            None
        );
    }
}
