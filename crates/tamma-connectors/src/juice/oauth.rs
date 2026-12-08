//! OAuth 2.1 sign-in for a remote MCP server, as the MCP authorization rules describe it:
//! find the authorization server from the resource's metadata (RFC 9728, RFC 8414), register
//! this app as a public client (RFC 7591), send the person to the browser with a PKCE
//! challenge, take the code back on a loopback address, and exchange it for tokens.
//!
//! Nothing here stores or logs a token. Every endpoint must be HTTPS; the only plain-HTTP
//! address is the loopback redirect on `127.0.0.1`, which never carries a token.

use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use reqwest::Url;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::outcome::is_juice_https;
use crate::http::{HttpRequest, HttpTransport};
use tamma_core::loopback_requests::{RefusalLog, RequestHead, RequestHeads};

/// Why a sign-in, or saving a key, did not finish. Closed codes only: never a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInError {
    /// Juice's sign-in service could not be reached.
    Unreachable,
    /// The server does not offer browser sign-in this app can use.
    NotSupported,
    /// The person said no in the browser.
    Denied,
    /// The browser came back with an answer that does not belong to this sign-in.
    BadCallback,
    /// Nobody finished the sign-in in time.
    TimedOut,
    /// The person cancelled, or started another sign-in.
    Cancelled,
    /// Juice refused to turn the code into a sign-in.
    Exchange,
    /// The OS credential store could not be used.
    Store,
    /// The text is not a Juice API key.
    InvalidKey,
    /// Juice did not accept the key.
    KeyRefused,
    /// Juice gave no answer that proves the key (it timed out, or the reply was lost or said
    /// nothing about the account), so the key was not saved.
    KeyUnchecked,
}

impl SignInError {
    pub const ALL: [SignInError; 11] = [
        SignInError::Unreachable,
        SignInError::NotSupported,
        SignInError::Denied,
        SignInError::BadCallback,
        SignInError::TimedOut,
        SignInError::Cancelled,
        SignInError::Exchange,
        SignInError::Store,
        SignInError::InvalidKey,
        SignInError::KeyRefused,
        SignInError::KeyUnchecked,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            SignInError::Unreachable => "unreachable",
            SignInError::NotSupported => "not_supported",
            SignInError::Denied => "denied",
            SignInError::BadCallback => "bad_callback",
            SignInError::TimedOut => "timed_out",
            SignInError::Cancelled => "cancelled",
            SignInError::Exchange => "exchange",
            SignInError::Store => "store",
            SignInError::InvalidKey => "invalid_key",
            SignInError::KeyRefused => "key_refused",
            SignInError::KeyUnchecked => "key_unchecked",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            SignInError::Unreachable => {
                "Juice could not be reached. Check your connection and try again."
            }
            SignInError::NotSupported => {
                "Juice did not offer a browser sign-in this app can use. Use an API key instead."
            }
            SignInError::Denied => "The sign-in was not approved in the browser.",
            SignInError::BadCallback => {
                "The browser's answer did not match this sign-in. Try again."
            }
            SignInError::TimedOut => "The sign-in was not finished in time. Try again.",
            SignInError::Cancelled => "The sign-in was cancelled.",
            SignInError::Exchange => "Juice did not complete the sign-in. Try again.",
            SignInError::Store => "The operating system's credential store could not be used.",
            SignInError::InvalidKey => "That is not a Juice API key. Keys start with ms_live_.",
            SignInError::KeyRefused => {
                "Juice did not accept that key. Check that it has not expired or been revoked."
            }
            SignInError::KeyUnchecked => {
                "Tamma couldn't check the key with Juice, so it was not saved. Try again."
            }
        }
    }
}

impl std::fmt::Display for SignInError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SignInError {}

/// The authorization server's endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthServer {
    /// The hosts this sign-in's endpoints may be on: a token is only ever sent there.
    pub hosts: EndpointHosts,
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    /// The server says it sends `iss` with the code (RFC 9207), so its absence is an error.
    pub iss_required: bool,
}

/// Tokens from the token endpoint. `Debug` never prints them.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<u64>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("refresh", &self.refresh_token.is_some())
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

/// Which hosts a sign-in's endpoints (authorization, token, registration) may be on. A refresh
/// token later goes to the token endpoint, so an endpoint elsewhere is never taken from the
/// server's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointHosts {
    /// `tryjuice.ai` and its subdomains.
    Juice,
    /// These hosts exactly (an added MCP server's own host and the issuer it names).
    Exact(Vec<String>),
}

impl EndpointHosts {
    /// Whether `raw` is an HTTPS address with no user info on one of these hosts.
    pub fn allows(&self, raw: &str) -> bool {
        match self {
            EndpointHosts::Juice => is_juice_https(raw),
            EndpointHosts::Exact(hosts) => https_url(raw).is_some_and(|url| {
                url.host_str()
                    .is_some_and(|h| hosts.iter().any(|a| a.eq_ignore_ascii_case(h)))
            }),
        }
    }
}

/// `raw` as an HTTPS address with no user info, or nothing.
pub(crate) fn https_url(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// A `.well-known` address with the resource's own path after the suffix, as RFC 8414 and
/// RFC 9728 place it.
fn well_known(url: &Url, suffix: &str) -> String {
    let path = url.path().trim_end_matches('/');
    format!("{}/.well-known/{suffix}{path}", origin(url))
}

fn get_json(transport: &dyn HttpTransport, url: &str) -> Result<Option<Value>, SignInError> {
    let request = HttpRequest {
        method: "GET".into(),
        url: url.to_owned(),
        headers: vec![("Accept".into(), "application/json".into())],
        body: None,
    };
    let response = transport
        .send_read(&request)
        .map_err(|_| SignInError::Unreachable)?;
    if !response.is_success() {
        return Ok(None);
    }
    Ok(serde_json::from_slice::<Value>(&response.body)
        .ok()
        .filter(Value::is_object))
}

/// Finds the authorization server that protects `mcp_url` (Juice's own hosts only).
pub(crate) fn discover(
    transport: &dyn HttpTransport,
    mcp_url: &str,
) -> Result<AuthServer, SignInError> {
    discover_for(transport, mcp_url, false)
}

/// [`discover`] for any server: with `any_server` false the endpoints must be Juice's;
/// otherwise they must be on the MCP server's own host or the issuer's (the one the server
/// names in its resource metadata).
pub(crate) fn discover_for(
    transport: &dyn HttpTransport,
    mcp_url: &str,
    any_server: bool,
) -> Result<AuthServer, SignInError> {
    let resource = https_url(mcp_url).ok_or(SignInError::NotSupported)?;
    if any_server && crate::mcp_remote::validate_url(mcp_url).is_err() {
        return Err(SignInError::NotSupported);
    }
    // The resource says who protects it; a server that publishes nothing is its own.
    let mut issuer = origin(&resource);
    for url in [
        well_known(&resource, "oauth-protected-resource"),
        format!("{}/.well-known/oauth-protected-resource", origin(&resource)),
    ] {
        if let Some(meta) = get_json(transport, &url)? {
            if let Some(first) = meta["authorization_servers"][0].as_str() {
                issuer = first.trim_end_matches('/').to_owned();
            }
            break;
        }
    }
    let issuer_url = https_url(&issuer).ok_or(SignInError::NotSupported)?;
    // Any server's sign-in only goes to addresses an added server may reach: never a
    // link-local or metadata address, never this computer unless the server is on it, and
    // never a private network unless the server is on one.
    let reach = if any_server {
        crate::mcp_remote::SignInReach::of_server(resource.as_str())
    } else {
        crate::mcp_remote::SignInReach::default()
    };
    if any_server && !crate::mcp_remote::sign_in_url_ok(issuer_url.as_str(), reach) {
        return Err(SignInError::NotSupported);
    }
    let hosts = match any_server {
        false => EndpointHosts::Juice,
        true => {
            let mut hosts = Vec::new();
            for url in [&resource, &issuer_url] {
                if let Some(h) = url.host_str() {
                    if !hosts.iter().any(|x: &String| x.eq_ignore_ascii_case(h)) {
                        hosts.push(h.to_owned());
                    }
                }
            }
            EndpointHosts::Exact(hosts)
        }
    };
    let candidates = [
        well_known(&issuer_url, "oauth-authorization-server"),
        well_known(&issuer_url, "openid-configuration"),
        format!("{issuer}/.well-known/openid-configuration"),
    ];
    let mut meta = None;
    for url in candidates {
        meta = get_json(transport, &url)?;
        if meta.is_some() {
            break;
        }
    }
    let meta = meta.ok_or(SignInError::NotSupported)?;
    // The metadata must be the issuer's own (RFC 8414 §3.3).
    if meta["issuer"]
        .as_str()
        .is_some_and(|i| i.trim_end_matches('/') != issuer)
    {
        return Err(SignInError::NotSupported);
    }
    // Only the allowed hosts get the sign-in: the refresh token later goes to the token
    // endpoint, so an endpoint elsewhere is never taken from the metadata.
    let endpoint = |key: &str| {
        meta[key]
            .as_str()
            .filter(|raw| hosts.allows(raw))
            .filter(|raw| !any_server || crate::mcp_remote::sign_in_url_ok(raw, reach))
            .map(str::to_owned)
    };
    let pkce = meta["code_challenge_methods_supported"]
        .as_array()
        .is_some_and(|m| m.iter().any(|v| v == "S256"));
    if !pkce {
        return Err(SignInError::NotSupported);
    }
    Ok(AuthServer {
        hosts: hosts.clone(),
        issuer,
        authorization_endpoint: endpoint("authorization_endpoint")
            .ok_or(SignInError::NotSupported)?,
        token_endpoint: endpoint("token_endpoint").ok_or(SignInError::NotSupported)?,
        registration_endpoint: endpoint("registration_endpoint"),
        iss_required: meta["authorization_response_iss_parameter_supported"] == true,
    })
}

/// Registers this app as a public client and returns its client id.
pub(crate) fn register(
    transport: &dyn HttpTransport,
    server: &AuthServer,
    redirect_uri: &str,
) -> Result<String, SignInError> {
    let endpoint = server
        .registration_endpoint
        .as_deref()
        .ok_or(SignInError::NotSupported)?;
    let body = json!({
        "client_name": "Tamma Desktop",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "application_type": "native",
    });
    let request = HttpRequest {
        method: "POST".into(),
        url: endpoint.to_owned(),
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Accept".into(), "application/json".into()),
        ],
        body: Some(serde_json::to_vec(&body).unwrap_or_default()),
    };
    let response = transport
        .send(&request)
        .map_err(|_| SignInError::Unreachable)?;
    if !response.is_success() {
        return Err(SignInError::NotSupported);
    }
    serde_json::from_slice::<Value>(&response.body)
        .ok()
        .and_then(|v| v["client_id"].as_str().map(str::to_owned))
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .ok_or(SignInError::NotSupported)
}

/// A random URL-safe string of 64 characters.
pub(crate) fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// The S256 challenge for a PKCE verifier.
pub(crate) fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// The address the person's browser opens.
pub(crate) fn authorize_url(
    server: &AuthServer,
    client_id: &str,
    redirect_uri: &str,
    verifier: &str,
    state: &str,
    resource: &str,
) -> Result<String, SignInError> {
    let mut url = https_url(&server.authorization_endpoint).ok_or(SignInError::NotSupported)?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("code_challenge", &challenge(verifier))
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", state)
        .append_pair("resource", resource);
    Ok(url.into())
}

fn form(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut encoded = reqwest::Url::parse("https://form.invalid/")
        .map(|mut url| {
            url.query_pairs_mut().extend_pairs(pairs);
            url.query().unwrap_or_default().to_owned()
        })
        .unwrap_or_default();
    encoded.shrink_to_fit();
    encoded.into_bytes()
}

/// What a token request came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokenReply {
    Tokens(Tokens),
    /// The server refused the grant: the code or refresh token is no longer good.
    Refused,
    /// No usable answer (network, server error, unreadable body).
    Failed,
}

fn token_request(
    transport: &dyn HttpTransport,
    token_endpoint: &str,
    hosts: &EndpointHosts,
    pairs: &[(&str, &str)],
) -> TokenReply {
    if !hosts.allows(token_endpoint) {
        return TokenReply::Failed;
    }
    let request = HttpRequest {
        method: "POST".into(),
        url: token_endpoint.to_owned(),
        headers: vec![
            (
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ),
            ("Accept".into(), "application/json".into()),
        ],
        body: Some(form(pairs)),
    };
    let Ok(response) = transport.send(&request) else {
        return TokenReply::Failed;
    };
    if matches!(response.status, 400 | 401 | 403) {
        return TokenReply::Refused;
    }
    if !response.is_success() {
        return TokenReply::Failed;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&response.body) else {
        return TokenReply::Failed;
    };
    let bearer = body["token_type"]
        .as_str()
        .is_none_or(|t| t.eq_ignore_ascii_case("bearer"));
    match body["access_token"].as_str().filter(|t| !t.is_empty()) {
        Some(access) if bearer => TokenReply::Tokens(Tokens {
            access_token: access.to_owned(),
            refresh_token: body["refresh_token"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
            expires_in: body["expires_in"].as_u64(),
        }),
        _ => TokenReply::Failed,
    }
}

/// Exchanges the authorization code for tokens.
pub(crate) fn exchange(
    transport: &dyn HttpTransport,
    server: &AuthServer,
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
    resource: &str,
) -> TokenReply {
    token_request(
        transport,
        &server.token_endpoint,
        &server.hosts,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("code_verifier", verifier),
            ("resource", resource),
        ],
    )
}

/// Trades a refresh token for new tokens (Juice's token endpoint only).
pub(crate) fn refresh(
    transport: &dyn HttpTransport,
    token_endpoint: &str,
    client_id: &str,
    refresh_token: &str,
    resource: &str,
) -> TokenReply {
    refresh_for(
        transport,
        &EndpointHosts::Juice,
        token_endpoint,
        client_id,
        refresh_token,
        resource,
    )
}

/// [`refresh`] at a token endpoint on one of `hosts`.
pub(crate) fn refresh_for(
    transport: &dyn HttpTransport,
    hosts: &EndpointHosts,
    token_endpoint: &str,
    client_id: &str,
    refresh_token: &str,
    resource: &str,
) -> TokenReply {
    token_request(
        transport,
        token_endpoint,
        hosts,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
            ("resource", resource),
        ],
    )
}

/// What a request to the loopback address means for the waiting sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Callback {
    /// Not the redirect, or not this sign-in's: answer and keep waiting.
    Ignore(u16),
    Code(String),
    Failed(SignInError),
}

/// Whether `got` is `want`, taking the same time for every wrong value of `want`'s length.
fn same_secret(got: &str, want: &str) -> bool {
    got.len() == want.len()
        && got
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Reads the redirect's request target (`/callback?code=…&state=…`).
pub(crate) fn callback(target: &str, state: &str, server: &AuthServer) -> Callback {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Callback::Ignore(400);
    };
    if url.path() != "/callback" {
        return Callback::Ignore(404);
    }
    let param = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    // A request without this sign-in's state is someone else's: it can neither finish nor
    // fail the sign-in.
    if !param("state").is_some_and(|got| same_secret(&got, state)) {
        return Callback::Ignore(400);
    }
    if param("error").is_some() {
        return Callback::Failed(SignInError::Denied);
    }
    match param("iss") {
        Some(iss) if iss.trim_end_matches('/') != server.issuer => {
            return Callback::Failed(SignInError::BadCallback)
        }
        None if server.iss_required => return Callback::Failed(SignInError::BadCallback),
        _ => {}
    }
    match param("code").filter(|c| !c.is_empty() && c.len() <= 4096) {
        Some(code) => Callback::Code(code),
        None => Callback::Failed(SignInError::BadCallback),
    }
}

/// The loopback redirect's listener, registered as Tamma's own port while it listens, so a turn
/// that starts meanwhile denies it to the agent's commands.
pub(crate) struct Loopback {
    heads: RequestHeads,
    _registered: tamma_core::tamma_ports::TammaPortGuard,
}

/// Binds the loopback redirect on a free port.
pub(crate) fn bind_loopback() -> std::io::Result<(Loopback, String)> {
    let listener = tamma_core::loopback_requests::bind_loopback()?;
    let port = listener.local_addr()?.port();
    let loopback = Loopback {
        // Read without blocking, so a connection that says nothing (or a byte at a time) never
        // holds up the browser's, and a flood of them never drops a request that has arrived.
        heads: RequestHeads::new(listener, REQUEST_WINDOW, MAX_PENDING)?,
        _registered: tamma_core::tamma_ports::register_tamma_port(port),
    };
    Ok((loopback, format!("http://127.0.0.1:{port}/callback")))
}

/// How long a connection may take to send its request line and headers.
const REQUEST_WINDOW: Duration = Duration::from_secs(2);
/// Connections held while their heads arrive; past this the oldest are closed first
/// ([`RequestHeads`]).
const MAX_PENDING: usize = 64;
/// At most one log line per this long for requests the callback refused.
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(10);

fn get_target(head: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(head);
    let mut parts = head.lines().next()?.split(' ');
    match (parts.next(), parts.next()) {
        (Some("GET"), Some(target)) => Some(target.to_owned()),
        _ => None,
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Bad Request",
    }
}

fn respond(stream: &mut TcpStream, status: u16, message: &str) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(REQUEST_WINDOW));
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Tamma</title></head>\
         <body style=\"font-family:system-ui;margin:3rem\"><p>{message}</p></body></html>"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        reason(status),
        body.len()
    );
    let _ = stream.flush();
}

/// Waits for the browser to come back with the code, until `deadline` or `cancel`. The listener
/// closes (and its port is no longer Tamma's) as soon as this returns.
pub(crate) fn wait_for_code(
    loopback: Loopback,
    deadline: Instant,
    cancel: &AtomicBool,
    state: &str,
    server: &AuthServer,
) -> Result<String, SignInError> {
    let Loopback {
        heads: mut pending,
        _registered,
    } = loopback;
    let refusals = RefusalLog::new(REFUSAL_LOG_INTERVAL);
    let outcome = loop {
        if cancel.load(Ordering::SeqCst) {
            break Err(SignInError::Cancelled);
        }
        if Instant::now() >= deadline {
            break Err(SignInError::TimedOut);
        }
        let pass = pending.pass();
        let mut done = None;
        for RequestHead { mut stream, head } in pass.heads {
            let outcome = match get_target(&head) {
                Some(target) => callback(&target, state, server),
                None => Callback::Ignore(400),
            };
            match outcome {
                // Anything without this sign-in's state: answered with nothing, recorded, and the
                // sign-in keeps waiting. Never the target, which may hold someone's code.
                Callback::Ignore(status) => {
                    if let Some(refused) = refusals.refused(Instant::now()) {
                        log_refusals(refused);
                    }
                    respond(&mut stream, status, "Nothing to see here.");
                }
                Callback::Code(code) => {
                    let connected = match server.hosts {
                        EndpointHosts::Juice => {
                            "Juice is connected. You can close this tab and go back to Tamma."
                        }
                        EndpointHosts::Exact(_) => {
                            "The MCP server is connected. You can close this tab and go back to Tamma."
                        }
                    };
                    respond(&mut stream, 200, connected);
                    done = Some(Ok(code));
                    break;
                }
                Callback::Failed(error) => {
                    respond(
                        &mut stream,
                        200,
                        "The sign-in did not finish. Go back to Tamma and try again.",
                    );
                    done = Some(Err(error));
                    break;
                }
            }
        }
        if let Some(done) = done {
            break done;
        }
        if !pass.busy {
            pending.wait(Duration::from_millis(10));
        }
    };
    log_refusals(refusals.take_unlogged());
    outcome
}

/// One line for many refusals, so a flood of them can't grow the log without bound.
fn log_refusals(refused: u64) {
    if refused > 0 {
        tracing::warn!(refused, "sign-in callback refused requests");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpResponse, TransportError};
    use std::collections::HashMap;
    use std::io::Read;
    use std::sync::{Arc, Mutex};

    /// Replies by `METHOD url`; anything else is 404.
    #[derive(Debug, Default)]
    struct Routes {
        routes: HashMap<String, Result<HttpResponse, TransportError>>,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl Routes {
        fn with(mut self, key: &str, reply: Result<HttpResponse, TransportError>) -> Self {
            self.routes.insert(key.to_owned(), reply);
            self
        }
        fn json(self, key: &str, body: Value) -> Self {
            self.with(key, Ok(HttpResponse::json(200, &body)))
        }
    }

    impl HttpTransport for Routes {
        fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.seen.lock().unwrap().push(req.clone());
            self.routes
                .get(&format!("{} {}", req.method, req.url))
                .cloned()
                .unwrap_or_else(|| Ok(HttpResponse::new(404, "")))
        }
    }

    const MCP: &str = "https://api.tryjuice.ai/mcp";

    fn metadata() -> Value {
        json!({
            "issuer": "https://auth.tryjuice.ai",
            "authorization_endpoint": "https://auth.tryjuice.ai/authorize",
            "token_endpoint": "https://auth.tryjuice.ai/token",
            "registration_endpoint": "https://auth.tryjuice.ai/register",
            "code_challenge_methods_supported": ["plain", "S256"],
            "authorization_response_iss_parameter_supported": true,
        })
    }

    fn server() -> AuthServer {
        AuthServer {
            hosts: EndpointHosts::Juice,
            issuer: "https://auth.tryjuice.ai".into(),
            authorization_endpoint: "https://auth.tryjuice.ai/authorize".into(),
            token_endpoint: "https://auth.tryjuice.ai/token".into(),
            registration_endpoint: Some("https://auth.tryjuice.ai/register".into()),
            iss_required: true,
        }
    }

    #[test]
    fn every_sign_in_error_has_a_distinct_id_and_message() {
        let mut ids = std::collections::BTreeSet::new();
        for e in SignInError::ALL {
            assert!(ids.insert(e.as_str()));
            assert_eq!(serde_json::to_value(e).unwrap(), json!(e.as_str()));
            assert_eq!(e.to_string(), e.message());
            assert!(!e.message().is_empty());
        }
        assert_eq!(ids.len(), SignInError::ALL.len());
    }

    #[test]
    fn discovery_follows_the_resource_metadata_to_the_authorization_server() {
        let routes = Routes::default()
            .json(
                "GET https://api.tryjuice.ai/.well-known/oauth-protected-resource/mcp",
                json!({"resource": MCP, "authorization_servers": ["https://auth.tryjuice.ai/"]}),
            )
            .json(
                "GET https://auth.tryjuice.ai/.well-known/oauth-authorization-server",
                metadata(),
            );
        assert_eq!(discover(&routes, MCP).unwrap(), server());
    }

    #[test]
    fn any_server_sign_in_never_goes_to_a_metadata_local_or_private_address() {
        let mcp = "https://mcp.example.com/mcp";
        for issuer in [
            "https://169.254.169.254",
            "https://[fd00:ec2::254]",
            "https://100.100.100.200",
            "https://[64:ff9b::a9fe:a9fe]",
            "https://127.0.0.1:8443",
            "https://localhost",
            "https://[::1]",
            // IPv4 inside IPv6: NAT64's loopback, IPv4-compatible metadata.
            "https://[64:ff9b::7f00:1]",
            "https://[::a9fe:a9fe]",
            // A private network, from a server on the internet.
            "https://192.168.1.1",
            "https://10.0.0.1",
            "https://[fd12::1]",
            "https://100.64.0.1",
        ] {
            let meta = json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{issuer}/authorize"),
                "token_endpoint": format!("{issuer}/token"),
                "code_challenge_methods_supported": ["S256"],
            });
            let routes = Routes::default()
                .json(
                    "GET https://mcp.example.com/.well-known/oauth-protected-resource/mcp",
                    json!({"resource": mcp, "authorization_servers": [issuer]}),
                )
                .json(
                    &format!("GET {issuer}/.well-known/oauth-authorization-server"),
                    meta,
                );
            assert_eq!(
                discover_for(&routes, mcp, true),
                Err(SignInError::NotSupported),
                "{issuer}"
            );
            // Nothing was asked of the refused address.
            let seen = routes.seen.lock().unwrap();
            assert!(
                seen.iter().all(|r| !r.url.starts_with(issuer)),
                "{issuer}: {seen:?}"
            );
        }
        // An MCP server address itself on a metadata address is refused before anything is sent.
        let routes = Routes::default();
        assert_eq!(
            discover_for(&routes, "https://169.254.169.254/mcp", true),
            Err(SignInError::NotSupported)
        );
        assert!(routes.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn any_server_sign_in_keeps_its_endpoints_on_the_server_and_issuer_hosts() {
        let mcp = "https://mcp.example.com/mcp";
        let meta = json!({
            "issuer": "https://login.example.org",
            "authorization_endpoint": "https://login.example.org/authorize",
            "token_endpoint": "https://login.example.org/token",
            "registration_endpoint": "https://evil.example.net/register",
            "code_challenge_methods_supported": ["S256"],
        });
        let routes = Routes::default()
            .json(
                "GET https://mcp.example.com/.well-known/oauth-protected-resource/mcp",
                json!({"resource": mcp, "authorization_servers": ["https://login.example.org"]}),
            )
            .json(
                "GET https://login.example.org/.well-known/oauth-authorization-server",
                meta,
            );
        let found = discover_for(&routes, mcp, true).unwrap();
        assert_eq!(
            found.hosts,
            EndpointHosts::Exact(vec!["mcp.example.com".into(), "login.example.org".into()])
        );
        assert_eq!(found.token_endpoint, "https://login.example.org/token");
        // A registration endpoint elsewhere is never used.
        assert_eq!(found.registration_endpoint, None);
        // Juice's own discovery refuses these endpoints outright.
        assert_eq!(discover(&routes, mcp), Err(SignInError::NotSupported));
        // A refresh goes only to an allowed host.
        assert_eq!(
            refresh_for(
                &routes,
                &found.hosts,
                "https://evil.example.net/token",
                "c",
                "rt",
                mcp
            ),
            TokenReply::Failed
        );
        assert!(found.hosts.allows("https://login.example.org/x"));
        assert!(!found.hosts.allows("http://login.example.org/x"));
        assert!(!EndpointHosts::Juice.allows("https://login.example.org/x"));
    }

    #[test]
    fn discovery_tries_the_root_metadata_then_the_resource_origin_and_openid() {
        // Root-level resource metadata, and an issuer with a path served as OpenID configuration.
        let mut meta = metadata();
        meta["issuer"] = json!("https://id.example.com/t1");
        meta["authorization_response_iss_parameter_supported"] = json!(false);
        let routes = Routes::default()
            .json(
                "GET https://api.tryjuice.ai/.well-known/oauth-protected-resource",
                json!({"authorization_servers": ["https://id.example.com/t1"]}),
            )
            .json(
                "GET https://id.example.com/t1/.well-known/openid-configuration",
                meta,
            );
        let found = discover(&routes, MCP).unwrap();
        assert_eq!(found.issuer, "https://id.example.com/t1");
        assert!(!found.iss_required);
        let asked: Vec<String> = routes
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.url.clone())
            .collect();
        assert_eq!(
            asked,
            [
                "https://api.tryjuice.ai/.well-known/oauth-protected-resource/mcp",
                "https://api.tryjuice.ai/.well-known/oauth-protected-resource",
                "https://id.example.com/.well-known/oauth-authorization-server/t1",
                "https://id.example.com/.well-known/openid-configuration/t1",
                "https://id.example.com/t1/.well-known/openid-configuration",
            ]
        );

        // No resource metadata at all: the server is its own authorization server.
        let mut own = metadata();
        own["issuer"] = json!("https://api.tryjuice.ai");
        own.as_object_mut().unwrap().remove("registration_endpoint");
        let routes = Routes::default().json(
            "GET https://api.tryjuice.ai/.well-known/oauth-authorization-server",
            own,
        );
        let found = discover(&routes, MCP).unwrap();
        assert_eq!(found.issuer, "https://api.tryjuice.ai");
        assert_eq!(found.registration_endpoint, None);

        // Resource metadata that names no server keeps the resource's own origin.
        let mut own = metadata();
        own.as_object_mut().unwrap().remove("issuer");
        let routes = Routes::default()
            .json(
                "GET https://api.tryjuice.ai/.well-known/oauth-protected-resource/mcp",
                json!({"resource": MCP}),
            )
            .json(
                "GET https://api.tryjuice.ai/.well-known/oauth-authorization-server",
                own,
            );
        assert_eq!(
            discover(&routes, MCP).unwrap().issuer,
            "https://api.tryjuice.ai"
        );
    }

    #[test]
    fn discovery_refuses_what_it_cannot_trust() {
        let prm = "GET https://api.tryjuice.ai/.well-known/oauth-protected-resource/mcp";
        let asm = "GET https://auth.tryjuice.ai/.well-known/oauth-authorization-server";
        let servers = json!({"authorization_servers": ["https://auth.tryjuice.ai"]});
        let broken = |edit: &dyn Fn(&mut Value)| {
            let mut meta = metadata();
            edit(&mut meta);
            discover(
                &Routes::default().json(prm, servers.clone()).json(asm, meta),
                MCP,
            )
        };
        for (name, result) in [
            (
                "not https",
                discover(&Routes::default(), "http://api.tryjuice.ai/mcp"),
            ),
            (
                "no metadata",
                discover(&Routes::default().json(prm, servers.clone()), MCP),
            ),
            (
                "plain-http issuer",
                discover(
                    &Routes::default().json(
                        prm,
                        json!({"authorization_servers": ["http://auth.tryjuice.ai"]}),
                    ),
                    MCP,
                ),
            ),
            (
                "issuer mismatch",
                broken(&|m| m["issuer"] = json!("https://other.example")),
            ),
            (
                "no pkce",
                broken(&|m| m["code_challenge_methods_supported"] = json!(["plain"])),
            ),
            (
                "pkce not listed",
                broken(&|m| {
                    m.as_object_mut()
                        .unwrap()
                        .remove("code_challenge_methods_supported");
                }),
            ),
            (
                "http authorize",
                broken(&|m| m["authorization_endpoint"] = json!("http://a/authorize")),
            ),
            (
                "no token endpoint",
                broken(&|m| {
                    m.as_object_mut().unwrap().remove("token_endpoint");
                }),
            ),
        ] {
            assert_eq!(result, Err(SignInError::NotSupported), "{name}");
        }
        // A non-JSON 200 is no metadata; a dead network is unreachable.
        let text = Routes::default()
            .json(prm, servers.clone())
            .with(asm, Ok(HttpResponse::new(200, "<html>")));
        assert_eq!(discover(&text, MCP), Err(SignInError::NotSupported));
        let down = Routes::default().with(prm, Err(TransportError::Offline("x".into())));
        assert_eq!(discover(&down, MCP), Err(SignInError::Unreachable));
        // A plain-http registration endpoint is dropped, not used.
        let found = broken(&|m| m["registration_endpoint"] = json!("http://a/register")).unwrap();
        assert_eq!(found.registration_endpoint, None);
    }

    #[test]
    fn every_endpoint_must_be_on_juices_own_host() {
        let prm = "GET https://api.tryjuice.ai/.well-known/oauth-protected-resource/mcp";
        let asm = "GET https://auth.tryjuice.ai/.well-known/oauth-authorization-server";
        let servers = json!({"authorization_servers": ["https://auth.tryjuice.ai"]});
        let with = |key: &str, url: &str| {
            let mut meta = metadata();
            meta[key] = json!(url);
            discover(
                &Routes::default().json(prm, servers.clone()).json(asm, meta),
                MCP,
            )
        };
        // Juice itself and any of its subdomains are accepted.
        for url in [
            "https://tryjuice.ai/oauth",
            "https://auth.tryjuice.ai/oauth",
            "https://a.b.tryjuice.ai/oauth",
            "https://AUTH.TRYJUICE.AI/oauth",
        ] {
            for key in ["authorization_endpoint", "token_endpoint"] {
                let found = with(key, url).unwrap_or_else(|e| panic!("{key} {url}: {e:?}"));
                let kept = match key {
                    "authorization_endpoint" => found.authorization_endpoint,
                    _ => found.token_endpoint,
                };
                assert_eq!(kept, url);
            }
            let found = with("registration_endpoint", url).unwrap();
            assert!(found.registration_endpoint.is_some(), "{url}");
        }
        // Any other host is refused, including look-alikes a suffix match would let through.
        for url in [
            "https://id.example.com/token",
            "https://eviltryjuice.ai/token",
            "https://tryjuice.ai.evil.com/token",
            "https://tryjuice.ai@evil.com/token",
            "https://evil.com/tryjuice.ai",
            "https://evil.com/?h=.tryjuice.ai",
            "https://xn--tryjuice-ai.com/token",
        ] {
            for key in ["authorization_endpoint", "token_endpoint"] {
                assert_eq!(
                    with(key, url),
                    Err(SignInError::NotSupported),
                    "{key} {url}"
                );
            }
            // A registration endpoint elsewhere is never used.
            assert_eq!(
                with("registration_endpoint", url)
                    .unwrap()
                    .registration_endpoint,
                None,
                "{url}"
            );
        }
    }

    #[test]
    fn a_stored_token_endpoint_off_juice_is_never_sent_the_refresh_token() {
        let routes = Routes::default().json(
            "POST https://evil.example/token",
            json!({"access_token": "a", "token_type": "Bearer"}),
        );
        assert_eq!(
            refresh(
                &routes,
                "https://evil.example/token",
                "client-1",
                "secret-refresh",
                MCP
            ),
            TokenReply::Failed
        );
        assert!(routes.seen.lock().unwrap().is_empty(), "nothing was sent");
    }

    #[test]
    fn registration_asks_for_a_public_native_client() {
        let key = "POST https://auth.tryjuice.ai/register";
        let redirect = "http://127.0.0.1:5000/callback";
        let ok = Routes::default().with(
            key,
            Ok(HttpResponse::json(201, &json!({"client_id": "client-1"}))),
        );
        assert_eq!(register(&ok, &server(), redirect).unwrap(), "client-1");
        let sent = ok.seen.lock().unwrap()[0].json_body();
        assert_eq!(sent["redirect_uris"], json!([redirect]));
        assert_eq!(sent["token_endpoint_auth_method"], "none");
        assert_eq!(
            sent["grant_types"],
            json!(["authorization_code", "refresh_token"])
        );

        let cases = [
            Routes::default().with(key, Ok(HttpResponse::new(403, ""))),
            Routes::default().with(key, Ok(HttpResponse::json(201, &json!({"client_id": ""})))),
            Routes::default().with(key, Ok(HttpResponse::new(201, "nope"))),
        ];
        for routes in cases {
            assert_eq!(
                register(&routes, &server(), redirect),
                Err(SignInError::NotSupported)
            );
        }
        let down = Routes::default().with(key, Err(TransportError::Offline("x".into())));
        assert_eq!(
            register(&down, &server(), redirect),
            Err(SignInError::Unreachable)
        );
        let mut none = server();
        none.registration_endpoint = None;
        assert_eq!(
            register(&Routes::default(), &none, redirect),
            Err(SignInError::NotSupported)
        );
    }

    #[test]
    fn the_browser_address_carries_the_challenge_never_the_verifier() {
        // RFC 7636 appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let url = authorize_url(
            &server(),
            "client 1",
            "http://127.0.0.1:5000/callback",
            verifier,
            "state-1",
            MCP,
        )
        .unwrap();
        assert!(!url.contains(verifier));
        let parsed = Url::parse(&url).unwrap();
        let query: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(parsed.path(), "/authorize");
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], "client 1");
        assert_eq!(query["redirect_uri"], "http://127.0.0.1:5000/callback");
        assert_eq!(query["code_challenge"], challenge(verifier));
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["state"], "state-1");
        assert_eq!(query["resource"], MCP);

        let mut bad = server();
        bad.authorization_endpoint = "http://auth/authorize".into();
        assert_eq!(
            authorize_url(&bad, "c", "r", verifier, "s", MCP),
            Err(SignInError::NotSupported)
        );
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn token_replies_are_tokens_refused_or_failed() {
        let key = "POST https://auth.tryjuice.ai/token";
        let reply = |response: Result<HttpResponse, TransportError>| {
            let routes = Routes::default().with(key, response);
            let out = exchange(
                &routes,
                &server(),
                "client-1",
                "code/1",
                "verifier",
                "http://127.0.0.1:1/callback",
                MCP,
            );
            let body = routes.seen.lock().unwrap()[0].body.clone().unwrap();
            (out, String::from_utf8(body).unwrap())
        };
        let (out, sent) = reply(Ok(HttpResponse::json(
            200,
            &json!({"access_token": "at", "token_type": "Bearer", "refresh_token": "rt", "expires_in": 3600}),
        )));
        let TokenReply::Tokens(tokens) = out else {
            panic!("expected tokens")
        };
        assert_eq!(tokens.access_token, "at");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt"));
        assert_eq!(tokens.expires_in, Some(3600));
        let shown = format!("{tokens:?}");
        assert!(!shown.contains("at\"") && !shown.contains("rt"), "{shown}");
        assert!(sent.contains("grant_type=authorization_code"));
        assert!(sent.contains("code=code%2F1"));
        assert!(sent.contains("code_verifier=verifier"));
        assert!(sent.contains("resource=https%3A%2F%2Fapi.tryjuice.ai%2Fmcp"));

        // No refresh token, no expiry and no token type is still a sign-in.
        let (out, _) = reply(Ok(HttpResponse::json(
            200,
            &json!({"access_token": "at", "refresh_token": ""}),
        )));
        assert_eq!(
            out,
            TokenReply::Tokens(Tokens {
                access_token: "at".into(),
                refresh_token: None,
                expires_in: None
            })
        );
        for status in [400, 401, 403] {
            assert_eq!(
                reply(Ok(HttpResponse::new(status, "{}"))).0,
                TokenReply::Refused
            );
        }
        for failed in [
            Ok(HttpResponse::new(500, "")),
            Ok(HttpResponse::new(200, "not json")),
            Ok(HttpResponse::json(200, &json!({"access_token": ""}))),
            Ok(HttpResponse::json(
                200,
                &json!({"access_token": "at", "token_type": "mac"}),
            )),
            Err(TransportError::Offline("x".into())),
        ] {
            assert_eq!(reply(failed).0, TokenReply::Failed);
        }

        let routes = Routes::default().json(key, json!({"access_token": "at2"}));
        let out = refresh(
            &routes,
            "https://auth.tryjuice.ai/token",
            "client-1",
            "rt",
            MCP,
        );
        assert!(matches!(out, TokenReply::Tokens(_)));
        let sent = String::from_utf8(routes.seen.lock().unwrap()[0].body.clone().unwrap()).unwrap();
        assert!(sent.contains("grant_type=refresh_token") && sent.contains("refresh_token=rt"));
        // A token endpoint that is not HTTPS is never called.
        let routes = Routes::default();
        assert_eq!(
            refresh(&routes, "http://auth.tryjuice.ai/token", "c", "rt", MCP),
            TokenReply::Failed
        );
        assert!(routes.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_state_of_the_same_length_or_another_length_is_not_this_sign_ins() {
        let iss = "iss=https%3A%2F%2Fauth.tryjuice.ai";
        for wrong in ["sx", "ts", "s", "stt", ""] {
            assert_eq!(
                callback(
                    &format!("/callback?code=abc&state={wrong}&{iss}"),
                    "st",
                    &server()
                ),
                Callback::Ignore(400),
                "{wrong}"
            );
        }
        assert!(same_secret("st", "st") && !same_secret("sT", "st"));
    }

    #[test]
    fn only_this_sign_ins_redirect_counts() {
        let s = server();
        let iss = "iss=https%3A%2F%2Fauth.tryjuice.ai";
        let cases = [
            (
                format!("/callback?code=abc&state=st&{iss}"),
                Callback::Code("abc".into()),
            ),
            ("/favicon.ico".to_owned(), Callback::Ignore(404)),
            ("/callback".to_owned(), Callback::Ignore(400)),
            (
                format!("/callback?code=abc&state=other&{iss}"),
                Callback::Ignore(400),
            ),
            (
                "/callback?error=access_denied&state=st".to_owned(),
                Callback::Failed(SignInError::Denied),
            ),
            (
                "/callback?code=abc&state=st&iss=https%3A%2F%2Fevil.example".to_owned(),
                Callback::Failed(SignInError::BadCallback),
            ),
            (
                "/callback?code=abc&state=st".to_owned(),
                Callback::Failed(SignInError::BadCallback),
            ),
            (
                format!("/callback?state=st&{iss}"),
                Callback::Failed(SignInError::BadCallback),
            ),
            (
                format!("/callback?code=&state=st&{iss}"),
                Callback::Failed(SignInError::BadCallback),
            ),
            (":x".to_owned(), Callback::Ignore(400)),
        ];
        for (target, expected) in cases {
            assert_eq!(callback(&target, "st", &s), expected, "{target}");
        }
        // A server that does not promise `iss` may leave it out.
        let mut lax = server();
        lax.iss_required = false;
        assert_eq!(
            callback("/callback?code=abc&state=st", "st", &lax),
            Callback::Code("abc".into())
        );
    }

    fn get(port: u16, target: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = stream.read_to_string(&mut out);
        out
    }

    /// A connection from the test that resets when dropped, so a flood leaves no port of this
    /// computer waiting out TIME_WAIT for the tests that run after it.
    fn burst_connect<A: std::net::ToSocketAddrs>(addr: A) -> std::io::Result<TcpStream> {
        let s = TcpStream::connect(addr)?;
        socket2::SockRef::from(&s).set_linger(Some(Duration::ZERO))?;
        Ok(s)
    }

    /// One flood or burst at a time: two at once run the computer out of ports for the client.
    fn flooding() -> std::sync::MutexGuard<'static, ()> {
        static FLOODING: Mutex<()> = Mutex::new(());
        FLOODING.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waiting(
        timeout: Duration,
    ) -> (
        u16,
        Arc<AtomicBool>,
        std::thread::JoinHandle<Result<String, SignInError>>,
    ) {
        let (loopback, redirect) = bind_loopback().unwrap();
        let port = Url::parse(&redirect).unwrap().port().unwrap();
        assert_eq!(redirect, format!("http://127.0.0.1:{port}/callback"));
        // Tamma's own port while it listens: a turn starting now keeps commands off it.
        assert!(tamma_core::tamma_ports::registered_tamma_ports().contains(&port));
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let handle = std::thread::spawn(move || {
            wait_for_code(loopback, Instant::now() + timeout, &flag, "st", &server())
        });
        (port, cancel, handle)
    }

    #[test]
    fn the_loopback_listener_hands_back_the_code_and_ignores_strangers() {
        let (port, _cancel, handle) = waiting(Duration::from_secs(20));
        assert!(get(port, "/favicon.ico").starts_with("HTTP/1.1 404 Not Found\r\n"));
        let stranger = get(port, "/callback?code=stolen&state=wrong");
        assert!(
            stranger.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{stranger}"
        );
        assert!(!stranger.contains("stolen"));
        // Not an HTTP GET at all.
        let mut raw = TcpStream::connect(("127.0.0.1", port)).unwrap();
        raw.write_all(b"POST /callback HTTP/1.1\r\n\r\n").unwrap();
        let mut answer = String::new();
        let _ = raw.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
        let page = get(
            port,
            "/callback?code=the-code&state=st&iss=https%3A%2F%2Fauth.tryjuice.ai",
        );
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(page.contains("Juice is connected"));
        // The page never shows the code.
        assert!(!page.contains("the-code"));
        assert_eq!(handle.join().unwrap().unwrap(), "the-code");
        // Closed and no longer Tamma's once the callback arrived.
        assert!(!tamma_core::tamma_ports::registered_tamma_ports().contains(&port));
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn the_loopback_listener_reports_denial_timeout_and_cancel() {
        let (port, _cancel, handle) = waiting(Duration::from_secs(20));
        let page = get(port, "/callback?error=access_denied&state=st");
        assert!(page.contains("did not finish"));
        assert_eq!(handle.join().unwrap(), Err(SignInError::Denied));

        let (port, _cancel, handle) = waiting(Duration::from_millis(60));
        assert_eq!(handle.join().unwrap(), Err(SignInError::TimedOut));
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());

        let (_port, cancel, handle) = waiting(Duration::from_secs(20));
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(handle.join().unwrap(), Err(SignInError::Cancelled));
    }

    /// Review of #580 (round 4): a command already running when the sign-in opens its listener
    /// may connect and say nothing. The listener answers one connection at a time, each held
    /// until its read times out, so a few of them keep the real callback waiting past the
    /// sign-in's window.
    #[test]
    fn rev580r4_idle_connections_do_not_hold_up_the_real_callback() {
        let (port, _cancel, handle) = waiting(Duration::from_secs(4));
        let idle: Vec<TcpStream> = (0..5)
            .map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        let page = get(
            port,
            "/callback?code=the-code&state=st&iss=https%3A%2F%2Fauth.tryjuice.ai",
        );
        drop(idle);
        let result = handle.join().unwrap();
        assert_eq!(
            result,
            Ok("the-code".to_owned()),
            "five idle connections kept the real callback waiting: {page:?}"
        );
    }

    /// Past `MAX_PENDING` idle connections the oldest is dropped, so a flood of them still
    /// can't keep the browser's callback out.
    #[test]
    fn a_flood_of_idle_connections_does_not_keep_the_real_callback_out() {
        let _one = flooding();
        let (port, _cancel, handle) = waiting(Duration::from_secs(10));
        let idle: Vec<TcpStream> = (0..MAX_PENDING + 40)
            .map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        let page = get(
            port,
            "/callback?code=the-code&state=st&iss=https%3A%2F%2Fauth.tryjuice.ai",
        );
        drop(idle);
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        assert_eq!(handle.join().unwrap(), Ok("the-code".to_owned()));
    }

    /// Review of #580 (round 6): 64 connections that each sent a byte and stalled fill the
    /// sign-in's held connections; the browser's is silent between connecting and sending, so
    /// "silent ones go first" closes it. It sends its redirect whole 30 ms after connecting.
    #[test]
    fn rev580r6_slow_connections_do_not_close_the_browsers_before_it_sends() {
        let _one = flooding();
        let (port, cancel, handle) = waiting(Duration::from_secs(20));
        let slow: Vec<TcpStream> = (0..MAX_PENDING)
            .map(|_| {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                s.write_all(b"G").unwrap();
                s
            })
            .collect();
        std::thread::sleep(Duration::from_millis(100));
        let mut real = TcpStream::connect(("127.0.0.1", port)).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let _ = write!(
            real,
            "GET /callback?code=the-code&state=st&iss=https%3A%2F%2Fauth.tryjuice.ai HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
        );
        real.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut answer = String::new();
        let _ = real.read_to_string(&mut answer);
        cancel.store(true, Ordering::SeqCst);
        let outcome = handle.join().unwrap();
        drop(slow);
        assert!(
            answer.starts_with("HTTP/1.1 200"),
            "the browser's connection was closed before it sent its redirect: {} bytes back",
            answer.len()
        );
        assert_eq!(outcome, Ok("the-code".to_owned()));
    }

    /// The round-5 flood tests end their flood before their requests start and pass on round 4's
    /// code in most runs. The case they were written for: a stranger's request (answered 400
    /// once read), then a burst of connections behind it in the same moment.
    #[cfg(unix)]
    #[test]
    fn rev580r6_a_burst_after_a_request_does_not_drop_it() {
        let _one = flooding();
        let (port, cancel, handle) = waiting(Duration::from_secs(60));
        let mut unanswered = 0;
        for _ in 0..30 {
            // The last round's burst may still fill the backlog: connect as a browser does after a reset.
            let started = Instant::now();
            let mut real = loop {
                match TcpStream::connect(("127.0.0.1", port)) {
                    Ok(s) => break s,
                    Err(_) if started.elapsed() < Duration::from_secs(3) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            write!(
                real,
                "GET /callback?code=c&state=not-this-one HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
            )
            .unwrap();
            let burst: Vec<TcpStream> = (0..MAX_PENDING + 36)
                .filter_map(|_| burst_connect(("127.0.0.1", port)).ok())
                .collect();
            let _ = real.set_read_timeout(Some(Duration::from_millis(500)));
            let mut answer = String::new();
            let _ = real.read_to_string(&mut answer);
            if !answer.starts_with("HTTP/1.1 400") {
                unanswered += 1;
            }
            drop(burst);
        }
        cancel.store(true, Ordering::SeqCst);
        let _ = handle.join().unwrap();
        assert_eq!(
            unanswered, 0,
            "{unanswered} of 30 requests were not answered"
        );
    }

    /// A flood timed to the loop's sleep between passes (10 ms when a pass found less than 16
    /// waiting): what waits meanwhile is bounded by the listener's backlog, so a burst bigger
    /// than it (300 connections) leaves the browser's own connect refused (reset on macOS,
    /// dropped and retried a second later on Linux) if it comes right behind.
    #[cfg(unix)]
    #[test]
    fn rev580r6_a_burst_between_passes_does_not_refuse_the_browsers_connect() {
        let _one = flooding();
        let (port, cancel, handle) = waiting(Duration::from_secs(60));
        let mut failed = Vec::new();
        for round in 0..30 {
            let burst: Vec<TcpStream> = (0..300)
                .filter_map(|_| burst_connect(("127.0.0.1", port)).ok())
                .collect();
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(mut real) => {
                    let _ = write!(
                        real,
                        "GET /callback?code=c&state=not-this-one HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
                    );
                    let _ = real.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut answer = String::new();
                    let _ = real.read_to_string(&mut answer);
                    if !answer.starts_with("HTTP/1.1 400") {
                        failed.push((round, "no answer".to_owned()));
                    }
                }
                Err(e) => failed.push((round, format!("{:?}", e.kind()))),
            }
            drop(burst);
            std::thread::sleep(Duration::from_millis(100));
        }
        cancel.store(true, Ordering::SeqCst);
        let _ = handle.join().unwrap();
        assert!(
            failed.is_empty(),
            "the browser's connect failed in {} of 30 rounds: {:?}",
            failed.len(),
            &failed[..failed.len().min(3)]
        );
    }

    /// Makes every log call site interesting for good, process-wide, so a test's own logger sees its
    /// events however other tests' threads met the call site first. It drops what it is sent.
    fn every_call_site_logs() {
        struct Accepting;
        impl tracing::Subscriber for Accepting {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, _: &tracing::Event<'_>) {}
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = tracing::subscriber::set_global_default(Accepting);
            tracing::callsite::rebuild_interest_cache();
        });
    }

    /// The `refused` counts of the log lines `wait_for_code` writes while it runs.
    #[derive(Clone, Default)]
    struct RefusedLines(Arc<Mutex<Vec<u64>>>);

    impl tracing::Subscriber for RefusedLines {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Count(Option<u64>);
            impl tracing::field::Visit for Count {
                fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                    if field.name() == "refused" {
                        self.0 = Some(value);
                    }
                }
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            }
            let mut count = Count(None);
            event.record(&mut count);
            if let Some(n) = count.0 {
                self.0.lock().unwrap().push(n);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Review of #580 (round 6): the wiring of the refusal log. `RefusalLog` is tested alone, but
    /// nothing tests that the sign-in listener uses it: a build that logs every refusal, or never
    /// writes the last line when the sign-in ends, passes every other test. Six strangers' requests
    /// are one line at once (1) and one more when the sign-in ends (5).
    #[test]
    fn rev580r6_refusals_are_one_line_at_once_and_a_last_line_when_the_sign_in_ends() {
        every_call_site_logs();
        let (loopback, redirect) = bind_loopback().unwrap();
        let port = Url::parse(&redirect).unwrap().port().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let lines = RefusedLines::default();
        let handle = {
            let (flag, lines) = (cancel.clone(), lines.clone());
            std::thread::spawn(move || {
                tracing::subscriber::with_default(lines, || {
                    wait_for_code(
                        loopback,
                        Instant::now() + Duration::from_secs(60),
                        &flag,
                        "st",
                        &server(),
                    )
                })
            })
        };
        for _ in 0..6 {
            assert!(get(port, "/favicon.ico").starts_with("HTTP/1.1 404"));
        }
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(handle.join().unwrap(), Err(SignInError::Cancelled));
        assert_eq!(*lines.0.lock().unwrap(), vec![1, 5]);
    }

    /// A connection that says nothing is closed, with nothing said, once its window passes; one
    /// that sends more than a request head without ending it is refused.
    #[test]
    fn a_silent_or_endless_request_is_closed_or_refused() {
        let (port, _cancel, handle) = waiting(Duration::from_secs(20));
        let mut silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
        silent.set_read_timeout(Some(REQUEST_WINDOW * 3)).unwrap();
        let started = Instant::now();
        let mut answer = Vec::new();
        let _ = silent.read_to_end(&mut answer);
        assert!(answer.is_empty(), "{answer:?}");
        assert!(started.elapsed() < REQUEST_WINDOW * 2);

        let mut endless = TcpStream::connect(("127.0.0.1", port)).unwrap();
        endless.write_all(&[b'a'; 8192]).unwrap();
        let mut answer = String::new();
        let _ = endless.read_to_string(&mut answer);
        assert!(
            answer.starts_with("HTTP/1.1 400 Bad Request\r\n"),
            "{answer}"
        );

        let page = get(
            port,
            "/callback?code=the-code&state=st&iss=https%3A%2F%2Fauth.tryjuice.ai",
        );
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        assert_eq!(handle.join().unwrap(), Ok("the-code".to_owned()));
    }

    /// Connections that keep arriving (any command can open them) keep the accept round from
    /// ending, and the deadline and the cancel flag are looked at only between rounds, so the
    /// sign-in neither times out nor can be cancelled while they last.
    #[test]
    fn rev580r5_a_flood_of_connections_does_not_keep_the_sign_in_from_timing_out() {
        let _one = flooding();
        let (port, _cancel, handle) = waiting(Duration::from_millis(1500));
        let stop = Arc::new(AtomicBool::new(false));
        let flooders: Vec<_> = (0..32)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    // Bounded, so the computer's ports last the test.
                    for _ in 0..250 {
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = burst_connect(("127.0.0.1", port));
                    }
                })
            })
            .collect();
        let started = Instant::now();
        while !handle.is_finished() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let ended = handle.is_finished();
        stop.store(true, Ordering::SeqCst);
        for f in flooders {
            f.join().unwrap();
        }
        let result = handle.join().unwrap();
        assert!(
            ended,
            "a 1.5 s sign-in was still waiting 5 s into a flood of connections"
        );
        assert_eq!(result, Err(SignInError::TimedOut));
    }

    #[test]
    fn https_addresses_have_a_host_and_no_user_info() {
        assert!(https_url("https://a.example/x").is_some());
        for bad in [
            "http://a.example",
            "https://u@a.example",
            "https://u:p@a.example",
            "x",
        ] {
            assert!(https_url(bad).is_none(), "{bad}");
        }
    }
}
