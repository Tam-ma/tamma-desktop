//! Account-scoped HTTP access: the transport port, per-principal rate budgets and the typed
//! mapping from provider responses to [`ConnectorError`]s.
//!
//! Adapters build plain [`HttpRequest`]s and parse [`HttpResponse`]s; the daemon injects the
//! [`HttpTransport`]. Tests inject deterministic fakes (`crate::testing`) and replay fixtures on loopback TLS.
//! Credentials only ever travel in the `Authorization` header built
//! here: request `Debug` output redacts it and no URL or body carries a secret.

mod https;
pub use https::HttpsTransport;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use crate::error::{codes, ConnectorError, Result};
use crate::vault::Secret;

/// Largest response body an adapter will read (logs are sliced further by callers).
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// One outbound request.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body parsed as JSON (`Null` when absent or not JSON).
    pub fn json_body(&self) -> Value {
        self.body
            .as_deref()
            .and_then(|b| serde_json::from_slice(b).ok())
            .unwrap_or(Value::Null)
    }
}

const SENSITIVE_HEADERS: [&str; 3] = ["authorization", "private-token", "cookie"];

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                if SENSITIVE_HEADERS.iter().any(|s| k.eq_ignore_ascii_case(s)) {
                    (k.as_str(), "<redacted>")
                } else {
                    (k.as_str(), v.as_str())
                }
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body_bytes", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

/// One response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        HttpResponse {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(value).unwrap_or_default(),
        }
    }

    pub fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_owned(), v.to_owned()));
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn parse_json(&self) -> Result<Value> {
        if self.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&self.body).map_err(|_| {
            ConnectorError::coded(
                ErrorCode::Internal,
                codes::REMOTE,
                format!("provider returned a non-JSON body (status {})", self.status),
            )
        })
    }
}

/// Transport failures, split by whether the request may have reached the provider.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// Nothing was sent (DNS, connect, TLS, offline).
    #[error("offline: {0}")]
    Offline(String),
    /// The request was sent but no response arrived; the effect is unknown.
    #[error("connection lost after send: {0}")]
    LostAfterSend(String),
    #[error("provider response exceeds the size budget")]
    ResponseTooLarge,
}

pub fn retry_after_seconds(value: &str) -> Option<u64> {
    value.trim().parse().ok().or_else(|| {
        httpdate::parse_http_date(value).ok().map(|date| {
            date.duration_since(SystemTime::now())
                .unwrap_or_default()
                .as_secs_f64()
                .ceil() as u64
        })
    })
}

/// The network port.
pub trait HttpTransport: Send + Sync + std::fmt::Debug {
    fn send(&self, req: &HttpRequest) -> std::result::Result<HttpResponse, TransportError>;

    /// Single attempt with a caller-supplied I/O timeout. Blocking HTTPS overrides this.
    fn send_with_timeout(
        &self,
        req: &HttpRequest,
        _timeout: std::time::Duration,
    ) -> std::result::Result<HttpResponse, TransportError> {
        self.send(req)
    }

    /// Read-only operations, including GraphQL POST queries, may be replayed.
    fn send_read(&self, req: &HttpRequest) -> std::result::Result<HttpResponse, TransportError> {
        self.send(req)
    }
}

/// The default when no HTTPS client is wired into the daemon: every call reports offline,
/// so cached reads keep working and nothing is ever sent.
#[derive(Debug, Default)]
pub struct UnconfiguredTransport;

impl HttpTransport for UnconfiguredTransport {
    fn send(&self, _req: &HttpRequest) -> std::result::Result<HttpResponse, TransportError> {
        Err(TransportError::Offline(
            "no HTTPS transport is configured for this daemon".into(),
        ))
    }
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Rate-limit state for one quota principal.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Bucket {
    pub remaining: Option<i64>,
    pub limit: Option<i64>,
    pub reset_epoch: Option<u64>,
    pub retry_after_until: Option<u64>,
    /// Highest complexity reported/estimated for one GraphQL operation.
    pub max_complexity: u64,
    pub requests: u64,
}

/// Budgets keyed by effective quota principal (`kind|host|principal`), so local aliases of
/// one remote identity share one bucket.
#[derive(Debug, Default)]
pub struct Budgets {
    inner: Mutex<HashMap<String, Bucket>>,
}

impl Budgets {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<T>(&self, key: &str, f: impl FnOnce(&mut Bucket) -> T) -> T {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        f(map.entry(key.to_owned()).or_default())
    }

    /// Refuses before sending when the provider said the bucket is empty until a reset.
    pub fn admit(&self, key: &str) -> Result<()> {
        let now = now_epoch_secs();
        self.with(key, |b| {
            if let Some(until) = b.retry_after_until.filter(|u| *u > now) {
                return Err(throttled(until));
            }
            if b.remaining == Some(0) {
                if let Some(reset) = b.reset_epoch.filter(|r| *r > now) {
                    return Err(throttled(reset));
                }
            }
            b.requests += 1;
            Ok(())
        })
    }

    pub fn observe(&self, key: &str, resp: &HttpResponse) {
        let num = |names: &[&str]| -> Option<i64> {
            names
                .iter()
                .find_map(|n| resp.header(n))
                .and_then(|v| v.trim().parse::<i64>().ok())
        };
        let remaining = num(&[
            "x-ratelimit-remaining",
            "ratelimit-remaining",
            "x-ratelimit-requests-remaining",
        ]);
        let limit = num(&[
            "x-ratelimit-limit",
            "ratelimit-limit",
            "x-ratelimit-requests-limit",
        ]);
        let reset = num(&["x-ratelimit-reset", "ratelimit-reset"])
            .or_else(|| num(&["x-ratelimit-requests-reset"]).map(|ms| ms / 1000))
            .and_then(|r| u64::try_from(r).ok());
        let retry_after = resp.header("retry-after").and_then(retry_after_seconds);
        let complexity = num(&["x-complexity"]).and_then(|c| u64::try_from(c).ok());
        self.with(key, |b| {
            if remaining.is_some() {
                b.remaining = remaining;
            }
            if limit.is_some() {
                b.limit = limit;
            }
            if reset.is_some() {
                b.reset_epoch = reset;
            }
            if let Some(s) = retry_after {
                if resp.status == 429 || resp.status == 403 || (500..600).contains(&resp.status) {
                    b.retry_after_until = Some(now_epoch_secs().saturating_add(s));
                }
            }
            if let Some(c) = complexity {
                b.max_complexity = b.max_complexity.max(c);
            }
        });
    }

    pub fn note_complexity(&self, key: &str, estimate: u64) {
        self.with(key, |b| b.max_complexity = b.max_complexity.max(estimate));
    }

    pub fn snapshot(&self, key: &str) -> Bucket {
        self.with(key, |b| b.clone())
    }
}

fn throttled(until: u64) -> ConnectorError {
    ConnectorError::coded(
        ErrorCode::Overloaded,
        codes::THROTTLED,
        "provider rate limit reached; retry after the provider reset",
    )
    .with_detail(json!({ "retry_at_epoch": until }))
}

/// How the credential is presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auth {
    /// `Authorization: Bearer <secret>` (GitHub, GitLab, OAuth tokens).
    Bearer,
    /// `Authorization: token <secret>` (Gitea / Forgejo).
    Token,
    /// `Authorization: <secret>` (Linear personal API keys).
    Raw,
    /// `Authorization: Basic base64(username:secret)` (Jira Cloud API tokens).
    Basic { username: String },
}

/// One account's authenticated API handle.
#[derive(Debug)]
pub struct Api<'a> {
    pub transport: &'a dyn HttpTransport,
    pub base: String,
    pub auth: Auth,
    pub secret: &'a Secret,
    pub budgets: &'a Budgets,
    pub budget_key: String,
}

/// A decoded GraphQL response: data may coexist with errors (partial results).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphqlResponse {
    pub data: Value,
    pub errors: Vec<String>,
}

impl Api<'_> {
    fn url(&self, path: &str) -> String {
        if path.starts_with("https://") {
            path.to_owned()
        } else {
            format!("{}{}", self.base, path)
        }
    }

    fn authorization(&self) -> String {
        match &self.auth {
            Auth::Bearer => format!("Bearer {}", self.secret.expose()),
            Auth::Token => format!("token {}", self.secret.expose()),
            Auth::Raw => self.secret.expose().to_owned(),
            Auth::Basic { username } => format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD
                    .encode(format!("{username}:{}", self.secret.expose()))
            ),
        }
    }

    /// Sends one request and returns the raw response (any status).
    pub fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        mutation: bool,
    ) -> Result<HttpResponse> {
        self.send_payload(
            method,
            path,
            "application/json",
            body.map(|_| "application/json"),
            body.map(serde_json::to_vec).transpose()?,
            mutation,
        )
    }

    pub(crate) fn send_checked(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        mutation: bool,
    ) -> Result<HttpResponse> {
        self.checked(self.send(method, path, body, mutation)?, mutation)
    }

    fn checked(&self, response: HttpResponse, mutation: bool) -> Result<HttpResponse> {
        if response.is_success() {
            Ok(response)
        } else {
            Err(scrub_secret_error(
                status_error_with_secret(&response, mutation, Some(self.secret)),
                self.secret,
            ))
        }
    }

    pub(crate) fn send_bytes(
        &self,
        method: &str,
        path: &str,
        accept: &str,
        content_type: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> Result<HttpResponse> {
        let mutation = method != "GET";
        self.checked(
            self.send_payload(method, path, accept, content_type, body, mutation)?,
            mutation,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn send_payload(
        &self,
        method: &str,
        path: &str,
        accept: &str,
        content_type: Option<&str>,
        body: Option<Vec<u8>>,
        mutation: bool,
    ) -> Result<HttpResponse> {
        self.budgets.admit(&self.budget_key)?;
        let mut headers = vec![
            ("authorization".into(), self.authorization()),
            ("accept".into(), accept.into()),
        ];
        if let Some(kind) = content_type {
            headers.push(("content-type".into(), kind.into()));
        }
        let req = HttpRequest {
            method: method.to_owned(),
            url: self.url(path),
            headers,
            body,
        };
        let response = if mutation {
            self.transport.send(&req)
        } else {
            self.transport.send_read(&req)
        };
        let resp = response.map_err(|e| match e {
            TransportError::Offline(_) => ConnectorError::coded(
                ErrorCode::Internal,
                codes::OFFLINE,
                "provider is unreachable; serving cached data only",
            ),
            TransportError::ResponseTooLarge | TransportError::LostAfterSend(_) if mutation => {
                ConnectorError::coded(
                    ErrorCode::Internal,
                    codes::UNCERTAIN,
                    "could not read the provider response after sending the request; the outcome is unknown",
                )
            }
            TransportError::ResponseTooLarge => ConnectorError::coded(
                ErrorCode::Internal,
                codes::REMOTE,
                "provider response exceeds the size budget",
            ),
            TransportError::LostAfterSend(_) => ConnectorError::coded(
                ErrorCode::Internal,
                codes::OFFLINE,
                "the provider connection dropped",
            ),
        })?;
        if resp.body.len() > MAX_RESPONSE_BYTES {
            return Err(ConnectorError::coded(
                ErrorCode::Internal,
                codes::REMOTE,
                "provider response exceeds the size budget",
            ));
        }
        self.budgets.observe(&self.budget_key, &resp);
        Ok(resp)
    }

    /// JSON request with status mapping.
    pub fn json(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let mutation = method != "GET";
        let resp = self.send_checked(method, path, body, mutation)?;
        resp.parse_json()
    }

    /// Text GET (CI logs).
    pub fn text(&self, path: &str) -> Result<String> {
        let resp = self.send_checked("GET", path, None, false)?;
        Ok(resp.text())
    }

    /// One named GraphQL operation against `url`.
    pub fn graphql(
        &self,
        url: &str,
        operation: &str,
        query: &str,
        variables: Value,
        mutation: bool,
    ) -> Result<GraphqlResponse> {
        let body = json!({"operationName": operation, "query": query, "variables": variables});
        let resp = self.send_checked("POST", url, Some(&body), mutation)?;
        let v = resp.parse_json()?;
        let errors: Vec<String> = v["errors"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|e| {
                        sanitize_with_secret(
                            e["message"].as_str().unwrap_or("error"),
                            Some(self.secret),
                            300,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(GraphqlResponse {
            data: v.get("data").cloned().unwrap_or(Value::Null),
            errors,
        })
    }
}

fn scrub_text(text: &str, secret: &str) -> String {
    if secret.is_empty() || !text.contains(secret) {
        return text.to_owned();
    }
    text.replace(secret, "[redacted]")
}

/// Scrubs the exact outbound secret from the full raw message BEFORE regex redaction and byte-budget
/// truncation, so a secret straddling the truncation boundary can never leave a visible prefix.
fn sanitize_with_secret(raw: &str, secret: Option<&Secret>, budget: usize) -> String {
    let scrubbed = match secret {
        Some(s) => scrub_text(raw, s.expose()),
        None => raw.to_owned(),
    };
    tamma_core::redact::sanitize(&scrubbed, budget)
}

fn scrub_value(v: &mut Value, secret: &str) {
    if secret.is_empty() {
        return;
    }
    match v {
        Value::String(s) => {
            if s.contains(secret) {
                *s = s.replace(secret, "[redacted]");
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_value(item, secret);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                scrub_value(val, secret);
            }
        }
        _ => {}
    }
}

/// Ensures an outbound credential can never appear in any client-facing error message or detail.
pub fn scrub_secret_error(mut err: ConnectorError, secret: &Secret) -> ConnectorError {
    let raw = secret.expose();
    err.message = scrub_text(&err.message, raw);
    if let Some(data) = err.data.as_mut() {
        scrub_value(data, raw);
    }
    err
}

/// Maps a non-2xx provider response to a typed error (messages redacted and bounded).
pub fn status_error(resp: &HttpResponse, mutation: bool) -> ConnectorError {
    status_error_with_secret(resp, mutation, None)
}

/// Maps a non-2xx provider response to a typed error, scrubbing `secret` before truncating.
pub fn status_error_with_secret(
    resp: &HttpResponse,
    mutation: bool,
    secret: Option<&Secret>,
) -> ConnectorError {
    let remote_message = resp
        .parse_json()
        .ok()
        .and_then(|v| {
            v["message"]
                .as_str()
                .or_else(|| v["errorMessages"][0].as_str())
                .or_else(|| v["error"].as_str())
                .map(str::to_owned)
        })
        .map(|m| sanitize_with_secret(&m, secret, 300))
        .unwrap_or_default();
    let detail = json!({"status": resp.status, "remote_message": remote_message});
    let err = match resp.status {
        401 => ConnectorError::coded(
            ErrorCode::InvalidRequest,
            codes::AUTH_EXPIRED,
            "provider rejected the credential; reauthorize the account",
        ),
        403 if resp.header("x-ratelimit-remaining") == Some("0")
            || remote_message.to_ascii_lowercase().contains("rate limit") =>
        {
            ConnectorError::coded(
                ErrorCode::Overloaded,
                codes::THROTTLED,
                "provider rate limit",
            )
        }
        403 => ConnectorError::coded(
            ErrorCode::InvalidRequest,
            codes::SCOPE_DENIED,
            "the account lacks permission for this resource",
        ),
        404 => ConnectorError::not_found("resource not found or not visible to this account"),
        409 => ConnectorError::conflict(codes::REMOTE, "provider reported a conflict"),
        429 => ConnectorError::coded(
            ErrorCode::Overloaded,
            codes::THROTTLED,
            "provider rate limit",
        ),
        400 | 405 | 422 => ConnectorError::coded(
            ErrorCode::InvalidParams,
            codes::REMOTE,
            format!("provider refused the request ({})", resp.status),
        ),
        s if s >= 500 && mutation => ConnectorError::coded(
            ErrorCode::Internal,
            codes::UNCERTAIN,
            "provider failed after accepting the request; the outcome is unknown",
        ),
        _ => ConnectorError::coded(
            ErrorCode::Internal,
            codes::REMOTE,
            format!("provider error ({})", resp.status),
        ),
    };
    err.with_detail(detail)
}

/// Percent-encodes one path segment (GitLab project paths, Jira keys).
pub fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_authorization() {
        let req = HttpRequest {
            method: "GET".into(),
            url: "https://api.github.com/user".into(),
            headers: vec![("Authorization".into(), "Bearer canary-1".into())],
            body: None,
        };
        assert!(!format!("{req:?}").contains("canary"));
    }

    #[test]
    fn budget_honors_reset() {
        let b = Budgets::new();
        let future = now_epoch_secs() + 3600;
        b.observe(
            "k",
            &HttpResponse::new(200, "")
                .with_header("x-ratelimit-remaining", "0")
                .with_header("x-ratelimit-reset", &future.to_string()),
        );
        let e = b.admit("k").unwrap_err();
        assert_eq!(e.stable_code(), Some(codes::THROTTLED));
        // A reset in the past admits again.
        b.observe(
            "k",
            &HttpResponse::new(200, "").with_header("x-ratelimit-reset", "1"),
        );
        assert!(b.admit("k").is_ok());
    }

    #[test]
    fn encodes_segments() {
        assert_eq!(encode_segment("group/sub proj"), "group%2Fsub%20proj");
    }

    #[test]
    fn scrub_secret_error_removes_echoed_token() {
        let secret = Secret::new("fake-echoed-secret-7777").unwrap();
        let err = ConnectorError::coded(
            ErrorCode::InvalidRequest,
            codes::AUTH_EXPIRED,
            "rejected fake-echoed-secret-7777",
        )
        .with_detail(json!({"remote_message": "bad token fake-echoed-secret-7777"}));
        let cleaned = scrub_secret_error(err, &secret);
        assert!(!cleaned.message.contains("fake-echoed-secret-7777"));
        assert!(!cleaned
            .data
            .unwrap()
            .to_string()
            .contains("fake-echoed-secret-7777"));
    }

    fn check_rejected_request(method: &str, path: &str, git: bool, mutation: bool) {
        #[derive(Debug)]
        struct Echo;
        impl HttpTransport for Echo {
            fn send(&self, req: &HttpRequest) -> std::result::Result<HttpResponse, TransportError> {
                let value = &req.headers[0].1;
                Ok(HttpResponse::json(
                    400,
                    &json!({"message":format!("{} {value}", "x".repeat(260))}),
                ))
            }
        }
        let secret = Secret::new("fixture-opaque-prefix-extends-beyond-the-budget").unwrap();
        let api = Api {
            transport: &Echo,
            base: "https://example.invalid".into(),
            auth: Auth::Raw,
            secret: &secret,
            budgets: &Budgets::new(),
            budget_key: "fixture".into(),
        };
        let response = if git {
            api.send_bytes(method, path, "application/octet-stream", None, None)
        } else {
            api.send_checked(method, path, Some(&json!({})), mutation)
        };
        let error = response.unwrap_err();
        assert!(!error.data.unwrap().to_string().contains("fixture-opaque"));
    }

    #[test]
    fn jira_search_error_redacts_credentials() {
        check_rejected_request("POST", "/search", false, false);
    }

    #[test]
    fn jira_effect_error_redacts_credentials() {
        check_rejected_request("POST", "/transitions", false, true);
    }

    #[test]
    fn git_advertisement_error_redacts_credentials() {
        check_rejected_request("GET", "/info/refs", true, false);
    }

    #[test]
    fn git_receive_error_redacts_credentials() {
        check_rejected_request("POST", "/git-receive-pack", true, true);
    }

    #[test]
    fn redacts_opaque_secret_straddling_truncation_boundary() {
        #[derive(Debug)]
        struct FixedResp(HttpResponse);
        impl HttpTransport for FixedResp {
            fn send(
                &self,
                _req: &HttpRequest,
            ) -> std::result::Result<HttpResponse, TransportError> {
                Ok(self.0.clone())
            }
        }

        // Opaque credential that does not match standard token prefixes and straddles the 300-byte cut
        // (truncation keeps 286 bytes before `…[truncated]`, so bytes 261..283 hold the full prefix
        // while the suffix crosses byte 286).
        let secret_prefix = "opaque-straddle-prefix";
        let secret_val = format!("{secret_prefix}-tail-987654321");
        let secret = Secret::new(&secret_val).unwrap();
        let padding = "x".repeat(260);
        let msg = format!("{padding} {secret_val} trailing");
        let budgets = Budgets::new();

        // 1) Non-2xx REST JSON error path.
        let rest_transport = FixedResp(HttpResponse::json(400, &json!({ "message": msg })));
        let rest_api = Api {
            transport: &rest_transport,
            base: "https://api.example.invalid".into(),
            auth: Auth::Bearer,
            secret: &secret,
            budgets: &budgets,
            budget_key: "rest-test".into(),
        };
        let rest_err = rest_api.json("GET", "/user", None).unwrap_err();
        let rest_dump = format!("{:?} {}", rest_err.data, rest_err.message);
        assert!(
            !rest_dump.contains(secret_prefix),
            "REST error leaked truncated secret prefix: {rest_dump}"
        );

        // 2) 200 GraphQL error array path.
        let gql_transport = FixedResp(HttpResponse::json(
            200,
            &json!({ "data": null, "errors": [{ "message": msg }] }),
        ));
        let gql_api = Api {
            transport: &gql_transport,
            base: "https://api.example.invalid".into(),
            auth: Auth::Raw,
            secret: &secret,
            budgets: &budgets,
            budget_key: "gql-test".into(),
        };
        let gql_resp = gql_api
            .graphql(
                "https://api.example.invalid/graphql",
                "Viewer",
                "query Viewer { viewer { id } }",
                json!({}),
                false,
            )
            .unwrap();
        let gql_dump = gql_resp.errors.join("\n");
        assert!(
            !gql_dump.contains(secret_prefix),
            "GraphQL error leaked truncated secret prefix: {gql_dump}"
        );
    }
}
