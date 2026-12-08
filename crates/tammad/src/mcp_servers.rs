//! The MCP servers the person adds to Tamma, and the connections Tamma keeps to them.
//!
//! Added servers are never given to a harness. An agent reaches them only through Tamma's own
//! `tamma` server (`tamma_mcp_list_servers`, `tamma_mcp_list_tools`, `tamma_mcp_call`), and each
//! call is decided by the calling turn's approvals as `mcp__<server>__<tool>` before Tamma runs
//! it on the connection it owns here. The harness never sees a server's command, arguments,
//! environment, address, headers or tokens.
//!
//! * **Where it is kept.** The list is Tamma's own (`<state root>/mcp/servers.json`, owner-only),
//!   never a harness's configuration (`~/.claude.json`, `~/.codex`, Cursor's, ...). A value
//!   marked secret (an environment variable or header holding a key) is a secret reference
//!   (`tamma_secrets`): a value typed in Settings is saved to this computer's keychain, or the
//!   person points at their own keychain item or 1Password item. The list records only the
//!   reference, never the value; the value is read inside the daemon only when Tamma connects,
//!   and never reaches a log, an event, a command line or a harness.
//! * **Kinds.** `stdio` (a command Tamma starts, with its own environment only) and `http` /
//!   `sse` (a remote server over HTTPS, or HTTP on this computer, with headers and an optional
//!   browser sign-in).
//! * **Bounds.** At most [`MAX_USER_SERVERS`] servers; every request has a timeout; tool lists
//!   and replies are capped and scrubbed of credential-shaped text.
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_connectors::mcp_remote::{
    self, oauth as remote_oauth, BearerSource, RemoteKind, RemoteLimits, RemoteMcpClient,
    RemoteServer,
};
use tamma_providers::mcp_client::{
    self, McpClientError, McpTool, McpToolResult, StdioLaunch, StdioLimits, StdioMcpClient,
};
use tamma_secrets::{SecretError, SecretErrorKind, SecretReference, SecretRegistry, SecretValue};
use zeroize::Zeroizing;

/// The most servers a person may add (the same cap as servers given to one session).
pub(crate) const MAX_USER_SERVERS: usize = tamma_providers::mcp_config::MAX_MCP_SERVERS;
/// The most tools Tamma lists from one server.
pub(crate) const MAX_TOOLS_PER_SERVER: usize = 256;
/// The most bytes of a tool's reply given back to the agent.
pub(crate) const MAX_REPLY_BYTES: usize = 256 * 1024;
const MAX_ARGS: usize = 128;
const MAX_ARG_BYTES: usize = 8192;
const MAX_ENV: usize = 64;
const MAX_HEADERS: usize = 32;
const MAX_COMMAND_BYTES: usize = 4096;
/// How long a browser sign-in waits for the person.
const SIGN_IN_WINDOW: Duration = Duration::from_secs(300);
/// The server name Tamma's own server has; an added server can't take it.
const TAMMA: &str = "tamma";

/// Header names whose value is always kept as a secret.
const SECRET_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "cookie",
];

/// Why a request about the added servers was refused. The message never holds a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpError {
    Invalid(String),
    NotFound(String),
    Limit,
    Store,
    Connect(String),
    Denied(String),
}

impl McpError {
    pub(crate) fn message(&self) -> String {
        match self {
            McpError::Invalid(m) => m.clone(),
            McpError::NotFound(name) => format!("there is no MCP server named “{name}”"),
            McpError::Limit => format!("at most {MAX_USER_SERVERS} MCP servers can be added"),
            McpError::Store => "Tamma couldn't save the MCP server settings".to_owned(),
            McpError::Connect(m) => m.clone(),
            McpError::Denied(m) => m.clone(),
        }
    }
}

fn invalid(m: impl Into<String>) -> McpError {
    McpError::Invalid(m.into())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The keychain key of a value Tamma saves for a server: `mcp:<server>:env.<NAME>`,
/// `mcp:<server>:header.<name>` or `mcp:<server>:oauth`.
fn secret_key(server: &str, slot: &str) -> String {
    format!("mcp:{server}:{slot}")
}

/// The slot of a server's browser sign-in.
const OAUTH_SLOT: &str = "oauth";

/// One environment variable or header: a plain value, or a secret reference (#125). The
/// reference is kept; the value never is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Slot {
    Plain { value: String },
    Secret { reference: SecretReference },
}

/// How a server is reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Transport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, Slot>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, Slot>,
        #[serde(default)]
        oauth: bool,
    },
    Sse {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, Slot>,
        #[serde(default)]
        oauth: bool,
    },
}

impl Transport {
    fn kind(&self) -> &'static str {
        match self {
            Transport::Stdio { .. } => "stdio",
            Transport::Http { .. } => "http",
            Transport::Sse { .. } => "sse",
        }
    }

    /// The variables (stdio) or headers (remote).
    fn slot_map(&self) -> &BTreeMap<String, Slot> {
        match self {
            Transport::Stdio { env, .. } => env,
            Transport::Http { headers, .. } | Transport::Sse { headers, .. } => headers,
        }
    }

    fn slot_map_mut(&mut self) -> &mut BTreeMap<String, Slot> {
        match self {
            Transport::Stdio { env, .. } => env,
            Transport::Http { headers, .. } | Transport::Sse { headers, .. } => headers,
        }
    }

    /// The slot name of a variable or header (`env.NAME`, `header.name`).
    fn slot_name(&self, name: &str) -> String {
        match self {
            Transport::Stdio { .. } => format!("env.{name}"),
            _ => format!("header.{}", name.to_ascii_lowercase()),
        }
    }

    /// The secret references the server's variables or headers hold.
    fn references(&self) -> Vec<SecretReference> {
        self.slot_map()
            .values()
            .filter_map(|s| match s {
                Slot::Secret { reference } => Some(reference.clone()),
                Slot::Plain { .. } => None,
            })
            .collect()
    }

    fn oauth(&self) -> bool {
        matches!(
            self,
            Transport::Http { oauth: true, .. } | Transport::Sse { oauth: true, .. }
        )
    }
}

/// One added server as kept in the list. Holds no secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServerRecord {
    pub name: String,
    pub enabled: bool,
    #[serde(flatten)]
    pub transport: Transport,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ListFile {
    version: u32,
    servers: Vec<ServerRecord>,
}

/// A server name: 1-64 of `[A-Za-z0-9_-]`, and not `tamma`. Tool identities are
/// `mcp__<server>__<tool>`, so a name never holds `__`.
pub(crate) fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !name.contains("__")
        && !name.starts_with('_')
        && !name.ends_with('_')
        && !name.eq_ignore_ascii_case(TAMMA)
}

/// Whether an environment variable name holds a credential.
fn secret_env_name(name: &str) -> bool {
    tamma_providers::launch_env::looks_like_credential(name)
        || tamma_core::redact::is_sensitive_key(name)
}

/// Whether a header holds a credential.
fn secret_header_name(name: &str) -> bool {
    SECRET_HEADERS.contains(&name.to_ascii_lowercase().as_str())
        || tamma_core::redact::is_sensitive_key(name)
        || tamma_providers::launch_env::looks_like_credential(&name.replace('-', "_"))
}

/// A secret given for a variable or header, not yet a reference.
#[derive(Debug)]
pub(crate) enum PendingSecret {
    /// A value typed in: saved to this computer's keychain.
    New(SecretValue),
    /// The person's own keychain item or 1Password item.
    Reference(SecretReference),
}

/// Secrets given, by variable or header name.
type PendingSecrets = Vec<(String, PendingSecret)>;

/// Each server of an imported file: its name, and its description or why it can't be used.
type ImportEntries = Vec<(String, Result<Value, McpError>)>;

/// A value given for a variable or header: the text or a secret reference, and whether the
/// caller marked it secret.
#[derive(Debug, Clone)]
struct GivenValue {
    value: Option<Zeroizing<String>>,
    reference: Option<SecretReference>,
    secret: Option<bool>,
}

fn given_value(v: &Value, what: &str) -> Result<GivenValue, McpError> {
    match v {
        Value::String(s) => Ok(GivenValue {
            value: Some(Zeroizing::new(s.clone())),
            reference: None,
            secret: None,
        }),
        Value::Object(o) => {
            let reference = match o.get("reference") {
                None | Some(Value::Null) => None,
                Some(r) => Some(
                    serde_json::from_value::<SecretReference>(r.clone()).map_err(|_| {
                        invalid(format!("{what} has a secret reference Tamma can't read"))
                    })?,
                ),
            };
            Ok(GivenValue {
                value: o
                    .get("value")
                    .and_then(Value::as_str)
                    .map(|s| Zeroizing::new(s.to_owned())),
                secret: o
                    .get("secret")
                    .and_then(Value::as_bool)
                    .or(reference.as_ref().map(|_| true)),
                reference,
            })
        }
        _ => Err(invalid(format!("{what} must be text"))),
    }
}

/// A server as the person (or an imported file) describes it, with the secrets given still in
/// hand. Each becomes a secret reference before the server is kept ([`McpServers::add`]); only
/// [`ServerRecord`] is kept in the list.
#[derive(Debug)]
pub(crate) struct ServerInput {
    record: ServerRecord,
    secrets: PendingSecrets,
}

/// Whether `value` looks like a key, token or password whatever its name says (`ghp_…`,
/// `Bearer …`, `?api_key=…`).
fn looks_like_secret(value: &str) -> bool {
    tamma_core::redact::redact(value) != value
        || tamma_core::redact::redact_known_tokens(value) != value
}

/// `value` as a 1Password reference (`op://vault/item/field`), when it is one.
fn one_password_reference(value: &str) -> Option<SecretReference> {
    let value = value.trim();
    value
        .starts_with("op://")
        .then(|| SecretReference::new("one_password", value).ok())
        .flatten()
}

/// Reads the variables (or headers) in `raw`. Each is kept plain or as a secret:
/// - the caller's `secret` flag, if given; a value that looks like a key with `secret: false`
///   is refused (it would be kept as plain text);
/// - otherwise a credential-like name (`is_secret`) or a credential-like value makes it a
///   secret, and an `op://…` value becomes a 1Password reference.
///
/// Header names are compared without case (`fold_case`): two that differ only by case are
/// refused, and a kept secret is found by either spelling.
#[allow(clippy::too_many_arguments)]
fn take_slots(
    raw: &Value,
    max: usize,
    what: &str,
    is_secret: fn(&str) -> bool,
    check: &dyn Fn(&str, &str, bool) -> Result<(), McpError>,
    previous: Option<&BTreeMap<String, Slot>>,
    fold_case: bool,
) -> Result<(BTreeMap<String, Slot>, PendingSecrets), McpError> {
    let mut slots = BTreeMap::new();
    let mut secrets = Vec::new();
    let Some(map) = raw.as_object() else {
        if raw.is_null() {
            return Ok((slots, secrets));
        }
        return Err(invalid(format!(
            "{what} must be an object of names and values"
        )));
    };
    if map.len() > max {
        return Err(invalid(format!("at most {max} {what}")));
    }
    let mut seen = std::collections::BTreeSet::new();
    for (name, v) in map {
        let key = if fold_case {
            name.to_ascii_lowercase()
        } else {
            name.clone()
        };
        if !seen.insert(key) {
            return Err(invalid(format!(
                "{name} is given twice (names differ only by case)"
            )));
        }
        let mut given = given_value(v, &format!("{what} {name}"))?;
        if given.reference.is_none() && given.secret.is_none() {
            if let Some(reference) = given
                .value
                .as_deref()
                .and_then(|v| one_password_reference(v))
            {
                given.reference = Some(reference);
                given.secret = Some(true);
            }
        }
        if let Some(reference) = given.reference {
            check(name, "x", true)?;
            secrets.push((name.clone(), PendingSecret::Reference(reference)));
            continue;
        }
        let value_looks_secret = given
            .value
            .as_deref()
            .is_some_and(|v| looks_like_secret(v.as_str()));
        if given.secret == Some(false) && value_looks_secret {
            return Err(invalid(format!(
                "{name} looks like a key or password, so it is kept as a secret"
            )));
        }
        let secret = given
            .secret
            .unwrap_or_else(|| is_secret(name) || value_looks_secret);
        match (secret, given.value) {
            (true, Some(value)) if !value.is_empty() => {
                check(name, &value, true)?;
                let value = SecretValue::new(value.as_str())
                    .map_err(|e| invalid(format!("{name}: {}", e.message)))?;
                secrets.push((name.clone(), PendingSecret::New(value)));
            }
            // A secret with no new value keeps the reference already kept.
            (true, _) => {
                check(name, "x", true)?;
                let kept = previous.and_then(|p| {
                    p.get(name).or_else(|| {
                        fold_case
                            .then(|| {
                                p.iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                                    .map(|(_, v)| v)
                            })
                            .flatten()
                    })
                });
                let Some(Slot::Secret { reference }) = kept else {
                    return Err(invalid(format!("enter a value for {name}")));
                };
                slots.insert(
                    name.clone(),
                    Slot::Secret {
                        reference: reference.clone(),
                    },
                );
            }
            (false, value) => {
                let value = value.map(|v| v.to_string()).unwrap_or_default();
                check(name, &value, false)?;
                slots.insert(name.clone(), Slot::Plain { value });
            }
        }
    }
    Ok((slots, secrets))
}

fn check_env(name: &str, value: &str, secret: bool) -> Result<(), McpError> {
    tamma_providers::env_secrets::check_name(name, secret).map_err(|e| invalid(e.message))?;
    tamma_providers::env_secrets::check_value(name, value, secret).map_err(|e| invalid(e.message))
}

fn check_header(name: &str, value: &str, secret: bool) -> Result<(), McpError> {
    mcp_remote::validate_header(name, value).map_err(|e| invalid(e.to_string()))?;
    if !secret && secret_header_name(name) {
        return Err(invalid(format!(
            "{name} holds a credential, so it is kept as a secret"
        )));
    }
    Ok(())
}

fn check_command(command: &str, args: &[String]) -> Result<(), McpError> {
    if command.trim().is_empty() || command.len() > MAX_COMMAND_BYTES || command.contains('\0') {
        return Err(invalid("enter the command that starts the server"));
    }
    if command.chars().any(|c| c.is_control()) {
        return Err(invalid("the command has a character that can't be used"));
    }
    if args.len() > MAX_ARGS {
        return Err(invalid(format!("at most {MAX_ARGS} arguments")));
    }
    if args
        .iter()
        .any(|a| a.len() > MAX_ARG_BYTES || a.contains('\0'))
    {
        return Err(invalid(
            "an argument is too long or has a character that can't be used",
        ));
    }
    // A key belongs in a secret variable: an argument is seen by every process on the computer.
    if args.iter().any(|a| {
        tamma_core::redact::redact(a) != *a || tamma_core::redact::redact_known_tokens(a) != *a
    }) {
        return Err(invalid(
            "an argument looks like a key or password; put it in a secret variable instead",
        ));
    }
    Ok(())
}

/// Reads one server's description from `raw` (`name`, `kind`, `command`/`args`/`env` or
/// `url`/`headers`/`oauth`, `enabled`). `previous` is the server being changed, if any.
pub(crate) fn parse_input(
    raw: &Value,
    previous: Option<&ServerRecord>,
) -> Result<ServerInput, McpError> {
    let name = raw["name"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| invalid("enter a name for the server"))?
        .to_owned();
    if !valid_server_name(&name) {
        return Err(invalid(
            "a server name has 1-64 letters, digits, hyphens or single underscores, and can't be “tamma”",
        ));
    }
    let kind = raw["kind"]
        .as_str()
        .or_else(|| raw["type"].as_str())
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            if raw.get("command").is_some() {
                Some("stdio".into())
            } else if raw.get("url").is_some() {
                Some("http".into())
            } else {
                None
            }
        })
        .ok_or_else(|| {
            invalid("say whether the server is started by a command or reached at a URL")
        })?;
    let enabled = raw["enabled"]
        .as_bool()
        .unwrap_or_else(|| previous.is_none_or(|p| p.enabled));
    let (transport, secrets) = match kind.as_str() {
        "stdio" => {
            let command = raw["command"].as_str().unwrap_or_default().to_owned();
            let args: Vec<String> = match &raw["args"] {
                Value::Null => Vec::new(),
                Value::Array(a) => a
                    .iter()
                    .map(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| invalid("arguments must be text"))
                    })
                    .collect::<Result<_, _>>()?,
                _ => return Err(invalid("arguments must be a list")),
            };
            check_command(&command, &args)?;
            let prev_env = match previous.map(|p| &p.transport) {
                Some(Transport::Stdio { env, .. }) => Some(env),
                _ => None,
            };
            let (env, secrets) = take_slots(
                &raw["env"],
                MAX_ENV,
                "environment variables",
                secret_env_name,
                &check_env,
                prev_env,
                false,
            )?;
            (Transport::Stdio { command, args, env }, secrets)
        }
        "http" | "streamable-http" | "streamable_http" | "sse" => {
            let url = raw["url"].as_str().unwrap_or_default().trim().to_owned();
            mcp_remote::validate_url(&url).map_err(|e| invalid(e.to_string()))?;
            // The address is kept in plain text and shown in Settings: a key in it belongs in
            // a secret header instead.
            if looks_like_secret(&url) {
                return Err(invalid(
                    "the address holds a key or token; put it in a secret header instead",
                ));
            }
            let prev_headers = match previous.map(|p| &p.transport) {
                Some(Transport::Http { headers, .. } | Transport::Sse { headers, .. }) => {
                    Some(headers)
                }
                _ => None,
            };
            let (headers, secrets) = take_slots(
                &raw["headers"],
                MAX_HEADERS,
                "headers",
                secret_header_name,
                &check_header,
                prev_headers,
                true,
            )?;
            let oauth = raw["oauth"]
                .as_bool()
                .unwrap_or_else(|| previous.is_some_and(|p| p.transport.oauth()));
            if oauth && !url.starts_with("https://") {
                return Err(invalid("a browser sign-in needs an https:// address"));
            }
            let transport = if kind == "sse" {
                Transport::Sse {
                    url,
                    headers,
                    oauth,
                }
            } else {
                Transport::Http {
                    url,
                    headers,
                    oauth,
                }
            };
            (transport, secrets)
        }
        other => {
            return Err(invalid(format!(
                "“{}” is not a server kind Tamma knows (stdio, http or sse)",
                other.chars().take(32).collect::<String>()
            )))
        }
    };
    Ok(ServerInput {
        record: ServerRecord {
            name,
            enabled,
            transport,
        },
        secrets,
    })
}

/// Reads `{"mcpServers": {...}}` (or the bare map) into server descriptions: a `command` is a
/// stdio server; a `url` is remote (`sse` when `type` says so or the path ends in `/sse`).
pub(crate) fn parse_import(doc: &Value) -> Result<ImportEntries, McpError> {
    let map = doc
        .get("mcpServers")
        .or_else(|| doc.get("servers"))
        .unwrap_or(doc)
        .as_object()
        .ok_or_else(|| invalid("the JSON has no “mcpServers” object"))?;
    if map.is_empty() {
        return Err(invalid("the JSON lists no servers"));
    }
    let mut out = Vec::new();
    for (name, spec) in map {
        let entry = (|| {
            let o = spec
                .as_object()
                .ok_or_else(|| invalid("each server must be an object"))?;
            let mut raw = json!({"name": name});
            if let Some(command) = o.get("command") {
                raw["kind"] = json!("stdio");
                raw["command"] = command.clone();
                raw["args"] = o.get("args").cloned().unwrap_or(Value::Null);
                raw["env"] = o.get("env").cloned().unwrap_or(Value::Null);
            } else if let Some(url) = o.get("url").or_else(|| o.get("serverUrl")) {
                let ty = o
                    .get("type")
                    .or_else(|| o.get("transport"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let sse = ty == "sse"
                    || (ty.is_empty()
                        && url
                            .as_str()
                            .is_some_and(|u| u.trim_end_matches('/').ends_with("/sse")));
                raw["kind"] = json!(if sse { "sse" } else { "http" });
                raw["url"] = url.clone();
                raw["headers"] = o.get("headers").cloned().unwrap_or(Value::Null);
            } else {
                return Err(invalid("a server needs a “command” or a “url”"));
            }
            if o.get("disabled").and_then(Value::as_bool) == Some(true) {
                raw["enabled"] = json!(false);
            }
            Ok(raw)
        })();
        out.push((name.clone(), entry));
    }
    Ok(out)
}

/// What is known about a server's connection.
#[derive(Debug, Clone, Default)]
struct Health {
    connected: bool,
    tool_count: Option<usize>,
    last_error: Option<String>,
}

enum Session {
    Stdio(Box<StdioMcpClient>),
    Remote(Box<RemoteMcpClient>),
}

/// A live connection and its tools.
struct Connection {
    session: Session,
    tools: Option<Vec<McpTool>>,
    /// The secret values the connection was opened with (variables or headers), read once
    /// when it opened, to take out of what the server sends back. Zeroized when it drops.
    known: Vec<Zeroizing<String>>,
    /// The browser sign-in's bearer: its token is read again after each use, so one refreshed
    /// during a call is taken out too.
    bearer: Option<Arc<dyn BearerSource>>,
    /// The sign-in's tokens as last read from the keychain.
    sign_in: Vec<Zeroizing<String>>,
}

impl Connection {
    /// Every secret value to take out of what the server sent: the connection's own, and the
    /// sign-in's tokens as they are now (read again from the keychain only when the bearer's
    /// token is not one of them, that is after a refresh).
    fn secrets_now(
        &mut self,
        registry: Arc<SecretRegistry>,
        server: &str,
    ) -> Vec<Zeroizing<String>> {
        if let Some(current) = self.bearer.as_ref().and_then(|b| b.bearer()) {
            if !self.sign_in.iter().any(|t| t.as_str() == current) {
                // Kept, not replaced: a token from before the refresh may still be echoed.
                for token in sign_in_tokens(registry, server)
                    .into_iter()
                    .chain(std::iter::once(Zeroizing::new(current)))
                {
                    if !self.sign_in.iter().any(|t| t.as_str() == token.as_str()) {
                        self.sign_in.push(token);
                    }
                }
            }
        }
        self.known.iter().chain(&self.sign_in).cloned().collect()
    }
}

/// A server's browser sign-in tokens (access and refresh), if it has one.
fn sign_in_tokens(registry: Arc<SecretRegistry>, server: &str) -> Vec<Zeroizing<String>> {
    use remote_oauth::TokenStore;
    let mut out = Vec::new();
    if let Ok(Some(s)) = SlotTokens::new(registry, server).load() {
        out.push(Zeroizing::new(s.access_token.clone()));
        if let Some(r) = &s.refresh_token {
            out.push(Zeroizing::new(r.clone()));
        }
    }
    out
}

/// `e` with the server's secret values taken out of its message.
fn scrubbed(e: McpError, known: &[Zeroizing<String>]) -> McpError {
    match e {
        McpError::Connect(m) => McpError::Connect(scrub_text(&m, known)),
        McpError::Denied(m) => McpError::Denied(scrub_text(&m, known)),
        other => other,
    }
}

/// An event about the added servers. Metadata only: names, kinds and outcomes.
pub(crate) type EventSink = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// Tamma's list of added servers and its connections to them.
pub(crate) struct McpServers {
    path: PathBuf,
    root: PathBuf,
    /// Tamma's secret providers (#125): the keychain the values typed in go to, and the
    /// person's own keychain or 1Password items.
    registry: RwLock<Arc<SecretRegistry>>,
    http: Arc<dyn tamma_connectors::http::HttpTransport>,
    /// Whether each server's sign-in gets its own pinned client, reaching only where that
    /// server is ([`tamma_connectors::mcp_remote::PinnedHttps::for_server`]); off when a test
    /// gives `http`.
    pinned: bool,
    list: Mutex<Vec<ServerRecord>>,
    connections: Mutex<HashMap<String, Arc<Mutex<Option<Connection>>>>>,
    health: Mutex<HashMap<String, Health>>,
    sign_ins: Mutex<HashMap<String, remote_oauth::PendingSignIn>>,
    /// Held by each change to the list (add, update, remove, turn on or off), so two changes
    /// never interleave between the checks and the save.
    changing: Mutex<()>,
    /// Set when the daemon stops: no connection is opened after it.
    closed: AtomicBool,
    events: Mutex<Option<EventSink>>,
    stdio_limits: StdioLimits,
    remote_limits: RemoteLimits,
}

impl std::fmt::Debug for McpServers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServers")
            .field("servers", &lock(&self.list).len())
            .finish_non_exhaustive()
    }
}

/// A server's browser sign-in, kept as one keychain entry (`mcp:<server>:oauth`) through the
/// secret providers.
#[derive(Debug)]
struct SlotTokens {
    registry: Arc<SecretRegistry>,
    key: String,
}

impl SlotTokens {
    fn new(registry: Arc<SecretRegistry>, server: &str) -> Self {
        SlotTokens {
            registry,
            key: secret_key(server, OAUTH_SLOT),
        }
    }
}

impl remote_oauth::TokenStore for SlotTokens {
    fn load(&self) -> Result<Option<remote_oauth::StoredSignIn>, remote_oauth::SignInError> {
        let reference = self
            .registry
            .stored_reference(&self.key)
            .map_err(|_| remote_oauth::SignInError::Store)?;
        match self.registry.resolve(&reference) {
            Ok(v) => Ok(serde_json::from_str(v.expose()).ok()),
            Err(e) if e.kind == SecretErrorKind::NotFound => Ok(None),
            Err(_) => Err(remote_oauth::SignInError::Store),
        }
    }
    fn save(&self, sign_in: &remote_oauth::StoredSignIn) -> Result<(), remote_oauth::SignInError> {
        let text = Zeroizing::new(
            serde_json::to_string(sign_in).map_err(|_| remote_oauth::SignInError::Store)?,
        );
        let value =
            SecretValue::new(text.as_str()).map_err(|_| remote_oauth::SignInError::Store)?;
        self.registry
            .store(&self.key, &value)
            .map(|_| ())
            .map_err(|_| remote_oauth::SignInError::Store)
    }
    fn clear(&self) -> Result<(), remote_oauth::SignInError> {
        let Ok(reference) = self.registry.stored_reference(&self.key) else {
            return Ok(());
        };
        match self.registry.delete_owned(&reference) {
            Ok(_) => Ok(()),
            Err(e) if e.kind == SecretErrorKind::NotFound => Ok(()),
            Err(_) => Err(remote_oauth::SignInError::Store),
        }
    }
}

/// Why a secret couldn't be saved or read, without the value.
fn secret_error(what: &str, e: &SecretError) -> McpError {
    match e.kind {
        SecretErrorKind::Invalid => invalid(format!("{what}: {}", e.message)),
        _ => McpError::Connect(format!("{what}: {}", e.message)),
    }
}

/// Text from a server, with credential-shaped substrings and the server's own secret values
/// taken out.
fn scrub_text(text: &str, known: &[Zeroizing<String>]) -> String {
    let mut out = tamma_core::redact::redact(text);
    for secret in known {
        if secret.len() >= 4 && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[REDACTED]");
        }
    }
    out
}

/// A JSON value from a server, scrubbed string by string.
fn scrub_value(v: &Value, known: &[Zeroizing<String>]) -> Value {
    match v {
        Value::String(s) => Value::String(scrub_text(s, known)),
        Value::Array(a) => Value::Array(a.iter().map(|x| scrub_value(x, known)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    if tamma_core::redact::is_sensitive_key(k) && x.is_string() {
                        (k.clone(), json!("[REDACTED]"))
                    } else {
                        (k.clone(), scrub_value(x, known))
                    }
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The reply given back to the agent: text items scrubbed and capped, others noted.
fn reply_for_agent(result: &McpToolResult, known: &[Zeroizing<String>]) -> Value {
    let mut content = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    for item in result.content.as_array().into_iter().flatten() {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = scrub_text(item["text"].as_str().unwrap_or_default(), known);
                let room = MAX_REPLY_BYTES.saturating_sub(used);
                if text.len() > room {
                    let mut cut = room;
                    while cut > 0 && !text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    content.push(json!({"type": "text", "text": &text[..cut]}));
                    truncated = true;
                    break;
                }
                used += text.len();
                content.push(json!({"type": "text", "text": text}));
            }
            Some(kind) => content.push(json!({
                "type": "text",
                "text": format!("[{} content omitted]", kind.chars().take(32).collect::<String>()),
            })),
            None => {}
        }
    }
    let mut out = json!({"content": content, "isError": result.is_error});
    if let Some(structured) = &result.structured {
        let scrubbed = scrub_value(structured, known);
        if serde_json::to_vec(&scrubbed).map_or(0, |b| b.len()) + used <= MAX_REPLY_BYTES {
            out["structuredContent"] = scrubbed;
        } else {
            truncated = true;
        }
    }
    if truncated {
        out["truncated"] = json!(true);
    }
    out
}

fn connect_error(e: McpClientError) -> McpError {
    McpError::Connect(e.to_string())
}

fn remote_error(e: mcp_remote::RemoteError) -> McpError {
    McpError::Connect(match e {
        mcp_remote::RemoteError::Unauthorized => {
            "the server needs a sign-in: connect it in Tamma's Settings".to_owned()
        }
        other => other.to_string(),
    })
}

impl McpServers {
    /// Opens the list kept under `root` (`<root>/mcp/servers.json`). A missing or unreadable
    /// list is empty; it is never read from a harness's configuration.
    pub(crate) fn open(
        root: &Path,
        registry: Arc<SecretRegistry>,
        http: Arc<dyn tamma_connectors::http::HttpTransport>,
    ) -> Self {
        let path = root.join("mcp").join("servers.json");
        let list = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<ListFile>(&b).ok())
            .map(|f| {
                f.servers
                    .into_iter()
                    .filter(|s| valid_server_name(&s.name))
                    .take(MAX_USER_SERVERS)
                    .collect()
            })
            .unwrap_or_default();
        McpServers {
            path,
            root: root.to_owned(),
            registry: RwLock::new(registry),
            http,
            pinned: false,
            list: Mutex::new(list),
            connections: Mutex::default(),
            health: Mutex::default(),
            sign_ins: Mutex::default(),
            changing: Mutex::default(),
            closed: AtomicBool::new(false),
            events: Mutex::new(None),
            stdio_limits: StdioLimits::default(),
            remote_limits: RemoteLimits::default(),
        }
    }

    /// The daemon's list under `root`, its events in `store`. Its secret providers are set by
    /// the daemon ([`Self::set_registry`]); until then no secret is saved or read.
    pub(crate) fn for_state(store: &tamma_store::Store, root: &Path) -> Arc<Self> {
        let mut servers = Self::open(
            root,
            Arc::new(SecretRegistry::empty()),
            Arc::new(tamma_connectors::mcp_remote::PinnedHttps::default()),
        );
        servers.pinned = true;
        let store = store.clone();
        servers.set_events(Arc::new(move |ty: &str, payload: Value| {
            let server = payload["server"].as_str().unwrap_or_default().to_owned();
            crate::ipc::record_event(&store, ty, payload, &[("mcpServer", server.as_str())]);
        }));
        Arc::new(servers)
    }

    /// The HTTPS client for the sign-in of the server at `url`: one that reaches only where
    /// the server is (the internet; a private network for a server on one; this computer for
    /// a server on it).
    fn sign_in_http(&self, url: &str) -> Arc<dyn tamma_connectors::http::HttpTransport> {
        if self.pinned {
            Arc::new(tamma_connectors::mcp_remote::PinnedHttps::for_server(url))
        } else {
            self.http.clone()
        }
    }

    /// The secret providers (#125) the servers' secrets are saved to and read from.
    pub(crate) fn set_registry(&self, registry: Arc<SecretRegistry>) {
        *self.registry.write().unwrap_or_else(|p| p.into_inner()) = registry;
    }

    fn registry(&self) -> Arc<SecretRegistry> {
        self.registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Where events about the servers go.
    pub(crate) fn set_events(&self, sink: EventSink) {
        *lock(&self.events) = Some(sink);
    }

    fn event(&self, ty: &str, payload: Value) {
        let sink = lock(&self.events).clone();
        if let Some(sink) = sink {
            sink(ty, payload);
        }
    }

    fn save(&self, list: &[ServerRecord]) -> Result<(), McpError> {
        let dir = tamma_core::private_dir::ensure_private_dir(&self.root, &["mcp"])
            .map_err(|_| McpError::Store)?;
        let body = serde_json::to_vec_pretty(&ListFile {
            version: 1,
            servers: list.to_vec(),
        })
        .map_err(|_| McpError::Store)?;
        let tmp = dir.join(format!(
            "servers.json.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            file.write_all(&body)?;
            file.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        };
        write().map_err(|_| {
            let _ = std::fs::remove_file(&tmp);
            McpError::Store
        })
    }

    fn record(&self, name: &str) -> Result<ServerRecord, McpError> {
        lock(&self.list)
            .iter()
            .find(|s| s.name == name)
            .cloned()
            .ok_or_else(|| McpError::NotFound(name.chars().take(64).collect()))
    }

    /// Closes a server's connection (it is opened again on next use). A call still running on
    /// the old connection finishes there and records nothing about the server.
    fn disconnect(&self, name: &str) {
        lock(&self.connections).remove(name);
        lock(&self.health).remove(name);
    }

    /// Stops everything when the daemon stops: browser sign-ins still waiting are cancelled
    /// (their listeners close), idle connections are closed (a command server is stopped), and
    /// no connection is opened after. A call still running finishes on its own connection,
    /// which closes when it returns.
    pub(crate) fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        for (_, pending) in lock(&self.sign_ins).drain() {
            pending.cancel();
        }
        let slots: Vec<_> = lock(&self.connections).drain().map(|(_, s)| s).collect();
        for slot in slots {
            let idle = match slot.try_lock() {
                Ok(guard) => Some(guard),
                Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            if let Some(mut guard) = idle {
                *guard = None;
            }
        }
        lock(&self.health).clear();
    }

    /// Turns the secrets given into references: a value typed in is saved to this computer's
    /// keychain (`mcp:<server>:env.NAME` / `header.name`); a reference to the person's own
    /// keychain item or 1Password item is checked (never one of Tamma's own entries) and kept.
    /// Returns the references Tamma saved, to undo them if the list can't be saved.
    fn store_secrets(&self, input: &mut ServerInput) -> Result<Vec<SecretReference>, McpError> {
        let registry = self.registry();
        let mut saved = Vec::new();
        let pending = std::mem::take(&mut input.secrets);
        for (name, secret) in pending {
            let reference = match secret {
                PendingSecret::New(value) => {
                    let key =
                        secret_key(&input.record.name, &input.record.transport.slot_name(&name));
                    match registry.store(&key, &value) {
                        Ok(r) => {
                            saved.push(r.clone());
                            r
                        }
                        Err(e) => {
                            self.forget(&saved);
                            return Err(secret_error(&name, &e));
                        }
                    }
                }
                PendingSecret::Reference(r) => {
                    if let Err(e) = registry.validate_user_reference(&r) {
                        self.forget(&saved);
                        return Err(secret_error(&name, &e));
                    }
                    r
                }
            };
            input
                .record
                .transport
                .slot_map_mut()
                .insert(name, Slot::Secret { reference });
        }
        Ok(saved)
    }

    /// Deletes the keychain entries Tamma saved among `references`; the person's own items are
    /// left alone.
    fn forget(&self, references: &[SecretReference]) {
        let registry = self.registry();
        for r in references {
            let _ = registry.delete_owned(r);
        }
    }

    /// Deletes a server's browser sign-in.
    fn forget_sign_in(&self, name: &str) -> Result<(), McpError> {
        use remote_oauth::TokenStore;
        SlotTokens::new(self.registry(), name)
            .clear()
            .map_err(|_| McpError::Store)
    }

    /// `mcp.servers.add`.
    pub(crate) fn add(&self, raw: &Value) -> Result<Value, McpError> {
        let _changing = lock(&self.changing);
        let mut input = parse_input(raw, None)?;
        let name = input.record.name.clone();
        let room = |list: &[ServerRecord]| {
            if list.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
                return Err(invalid(format!("there is already a server named “{name}”")));
            }
            if list.len() >= MAX_USER_SERVERS {
                return Err(McpError::Limit);
            }
            Ok(())
        };
        room(&lock(&self.list))?;
        let saved = self.store_secrets(&mut input)?;
        let mut list = lock(&self.list);
        // Checked again with the list held: nothing may have been added meanwhile.
        if let Err(e) = room(&list) {
            drop(list);
            self.forget(&saved);
            return Err(e);
        }
        list.push(input.record.clone());
        if let Err(e) = self.save(&list) {
            list.pop();
            drop(list);
            self.forget(&saved);
            return Err(e);
        }
        drop(list);
        self.event(
            "MCP.SERVER.ADDED",
            json!({"server": name, "kind": input.record.transport.kind()}),
        );
        Ok(self.masked(&input.record))
    }

    /// `mcp.servers.update`: replaces a server's description; a secret given with no value
    /// keeps the one kept.
    pub(crate) fn update(&self, raw: &Value) -> Result<Value, McpError> {
        let _changing = lock(&self.changing);
        let name = raw["name"].as_str().unwrap_or_default().trim().to_owned();
        let previous = self.record(&name)?;
        let mut input = parse_input(raw, Some(&previous))?;
        let saved = self.store_secrets(&mut input)?;
        let kept = input.record.transport.references();
        let dropped: Vec<SecretReference> = previous
            .transport
            .references()
            .into_iter()
            .filter(|r| !kept.contains(r))
            .collect();
        {
            let mut list = lock(&self.list);
            let mut next = list.clone();
            // Checked again with the list held: the server may have been removed meanwhile.
            let saved_list = match next.iter_mut().find(|s| s.name == name) {
                Some(slot) => {
                    *slot = input.record.clone();
                    self.save(&next)
                }
                None => Err(McpError::NotFound(name.chars().take(64).collect())),
            };
            if let Err(e) = saved_list {
                drop(list);
                // A value saved under a key the previous description also used replaced it,
                // so only the new keys are undone.
                let previous_refs = previous.transport.references();
                let fresh: Vec<SecretReference> = saved
                    .into_iter()
                    .filter(|r| !previous_refs.contains(r))
                    .collect();
                self.forget(&fresh);
                return Err(e);
            }
            *list = next;
        }
        self.forget(&dropped);
        if previous.transport.oauth() && !input.record.transport.oauth() {
            let _ = self.forget_sign_in(&name);
        }
        self.disconnect(&name);
        self.event(
            "MCP.SERVER.UPDATED",
            json!({"server": name, "kind": input.record.transport.kind()}),
        );
        Ok(self.masked(&input.record))
    }

    /// `mcp.servers.remove`: the server, its connection and its secrets.
    pub(crate) fn remove(&self, name: &str) -> Result<Value, McpError> {
        let _changing = lock(&self.changing);
        let previous = self.record(name)?;
        {
            let mut list = lock(&self.list);
            let next: Vec<ServerRecord> = list.iter().filter(|s| s.name != name).cloned().collect();
            self.save(&next)?;
            *list = next;
        }
        self.disconnect(name);
        if let Some(pending) = lock(&self.sign_ins).remove(name) {
            pending.cancel();
        }
        self.forget(&previous.transport.references());
        let _ = self.forget_sign_in(name);
        self.event("MCP.SERVER.REMOVED", json!({"server": name}));
        Ok(json!({"removed": name}))
    }

    /// `mcp.servers.set_enabled`.
    pub(crate) fn set_enabled(&self, name: &str, enabled: bool) -> Result<Value, McpError> {
        let _changing = lock(&self.changing);
        let record = {
            let mut list = lock(&self.list);
            let mut next = list.clone();
            let record = next
                .iter_mut()
                .find(|s| s.name == name)
                .ok_or_else(|| McpError::NotFound(name.chars().take(64).collect()))?;
            record.enabled = enabled;
            let record = record.clone();
            self.save(&next)?;
            *list = next;
            record
        };
        if !enabled {
            self.disconnect(name);
        }
        self.event(
            if enabled {
                "MCP.SERVER.ENABLED"
            } else {
                "MCP.SERVER.DISABLED"
            },
            json!({"server": name}),
        );
        Ok(self.masked(&record))
    }

    /// `mcp.servers.import`: adds each server of a `{"mcpServers": {...}}` document. A server
    /// that is invalid or already added is skipped, with the reason.
    pub(crate) fn import(&self, raw: &Value) -> Result<Value, McpError> {
        let doc = match &raw["json"] {
            Value::String(text) => {
                if text.len() > 1024 * 1024 {
                    return Err(invalid("the JSON is too large"));
                }
                serde_json::from_str::<Value>(text)
                    .map_err(|_| invalid("that is not valid JSON"))?
            }
            Value::Object(_) => raw["json"].clone(),
            _ => raw.clone(),
        };
        let mut added = Vec::new();
        let mut skipped = Vec::new();
        for (name, entry) in parse_import(&doc)? {
            let shown: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
            match entry.and_then(|raw| self.add(&raw)) {
                Ok(server) => added.push(server),
                Err(e) => skipped.push(json!({"name": shown, "reason": e.message()})),
            }
        }
        Ok(json!({"added": added, "skipped": skipped}))
    }

    /// What Settings shows about a server: no secret value, ever.
    fn masked(&self, record: &ServerRecord) -> Value {
        let registry = self.registry();
        // A secret shows only where it is kept: a value Tamma saved shows as "saved in this
        // computer's keychain"; the person's own item shows the reference they chose.
        let slots = |m: &BTreeMap<String, Slot>| -> Vec<Value> {
            m.iter()
                .map(|(k, s)| match s {
                    Slot::Plain { value } => json!({"name": k, "secret": false, "value": tamma_core::redact::redact(value)}),
                    Slot::Secret { reference } => {
                        let mut out = json!({
                            "name": k,
                            "secret": true,
                            "provider": reference.provider,
                            "saved_by_tamma": registry.owns(reference),
                        });
                        if !registry.owns(reference) {
                            out["reference"] = json!(reference.reference);
                        }
                        out
                    }
                })
                .collect()
        };
        let health = lock(&self.health)
            .get(&record.name)
            .cloned()
            .unwrap_or_default();
        let mut out = json!({
            "name": record.name,
            "kind": record.transport.kind(),
            "enabled": record.enabled,
            "connected": health.connected,
            "tool_count": health.tool_count,
            "last_error": health.last_error,
        });
        match &record.transport {
            Transport::Stdio { command, args, env } => {
                out["command"] = json!(command);
                out["args"] = json!(args
                    .iter()
                    .map(|a| tamma_core::redact::redact(a))
                    .collect::<Vec<_>>());
                out["env"] = json!(slots(env));
            }
            Transport::Http {
                url,
                headers,
                oauth,
            }
            | Transport::Sse {
                url,
                headers,
                oauth,
            } => {
                out["url"] = json!(tamma_core::redact::redact(url));
                out["headers"] = json!(slots(headers));
                out["oauth"] = json!(oauth);
                if *oauth {
                    let signed_in = {
                        use remote_oauth::TokenStore;
                        SlotTokens::new(registry.clone(), &record.name)
                            .load()
                            .ok()
                            .flatten()
                            .is_some()
                    };
                    out["signed_in"] = json!(signed_in);
                    if let Some(p) = lock(&self.sign_ins).get(&record.name) {
                        out["sign_in"] = serde_json::to_value(p.phase()).unwrap_or(Value::Null);
                    }
                }
            }
        }
        out
    }

    /// `mcp.servers.list`: every server, masked (Tamma Desktop only).
    pub(crate) fn list_masked(&self) -> Value {
        let list = lock(&self.list).clone();
        json!({
            "servers": list.iter().map(|r| self.masked(r)).collect::<Vec<_>>(),
            "max_servers": MAX_USER_SERVERS,
        })
    }

    /// `mcp.list_servers`: the enabled servers as an agent may see them: name, kind, whether
    /// connected and how many tools. Never a command, argument, variable, address or header.
    pub(crate) fn list_for_agent(&self) -> Value {
        let list = lock(&self.list).clone();
        let health = lock(&self.health).clone();
        let servers: Vec<Value> = list
            .iter()
            .filter(|r| r.enabled)
            .map(|r| {
                let h = health.get(&r.name).cloned().unwrap_or_default();
                json!({
                    "name": r.name,
                    "kind": r.transport.kind(),
                    "enabled": true,
                    "connected": h.connected,
                    "tool_count": h.tool_count,
                })
            })
            .collect();
        json!({"servers": servers})
    }

    /// Reads a secret reference: Tamma's own entry for this state folder, or the person's own
    /// item (never another of Tamma's entries).
    fn resolve(
        registry: &SecretRegistry,
        r: &SecretReference,
    ) -> tamma_secrets::Result<SecretValue> {
        if registry.owns(r) {
            registry.resolve(r)
        } else {
            registry.resolve_user_reference(r)
        }
    }

    /// The server's secret values, read now (tests: a connection keeps its own).
    #[cfg(test)]
    fn known_secrets(&self, record: &ServerRecord) -> Vec<Zeroizing<String>> {
        let registry = self.registry();
        let mut out: Vec<Zeroizing<String>> = record
            .transport
            .references()
            .iter()
            .filter_map(|r| Self::resolve(&registry, r).ok())
            .map(|v| Zeroizing::new(v.expose().to_owned()))
            .collect();
        if record.transport.oauth() {
            use remote_oauth::TokenStore;
            if let Ok(Some(s)) = SlotTokens::new(registry, &record.name).load() {
                out.push(Zeroizing::new(s.access_token.clone()));
                if let Some(r) = &s.refresh_token {
                    out.push(Zeroizing::new(r.clone()));
                }
            }
        }
        out
    }

    /// The variables or headers with their values, secrets read only now, to connect.
    fn resolve_slots(
        &self,
        slots: &BTreeMap<String, Slot>,
    ) -> Result<Vec<(String, Zeroizing<String>)>, McpError> {
        let registry = self.registry();
        let mut out = Vec::new();
        for (k, s) in slots {
            match s {
                Slot::Plain { value } => out.push((k.clone(), Zeroizing::new(value.clone()))),
                Slot::Secret { reference } => {
                    let value = Self::resolve(&registry, reference).map_err(|e| {
                        McpError::Connect(format!(
                            "the secret {k} of this server couldn't be read ({}): check it in Tamma's Settings",
                            e.message
                        ))
                    })?;
                    out.push((k.clone(), Zeroizing::new(value.expose().to_owned())));
                }
            }
        }
        Ok(out)
    }

    /// Opens a connection to `record`, reading its secrets now. An error is scrubbed of the
    /// values read.
    fn open_connection(&self, record: &ServerRecord) -> Result<Connection, McpError> {
        let secret_values = |slots: &BTreeMap<String, Slot>,
                             resolved: &[(String, Zeroizing<String>)]|
         -> Vec<Zeroizing<String>> {
            resolved
                .iter()
                .filter(|(k, _)| matches!(slots.get(k), Some(Slot::Secret { .. })))
                .map(|(_, v)| v.clone())
                .collect()
        };
        match &record.transport {
            Transport::Stdio { command, args, env } => {
                let resolved = self.resolve_slots(env)?;
                let known = secret_values(env, &resolved);
                let launch = StdioLaunch {
                    command: command.clone(),
                    args: args.clone(),
                    env: resolved
                        .into_iter()
                        .map(|(k, v)| (k, v.to_string()))
                        .collect(),
                    cwd: None,
                };
                match StdioMcpClient::start(&launch, self.stdio_limits) {
                    Ok(client) => Ok(Connection {
                        session: Session::Stdio(Box::new(client)),
                        tools: None,
                        known,
                        bearer: None,
                        sign_in: Vec::new(),
                    }),
                    Err(e) => Err(scrubbed(connect_error(e), &known)),
                }
            }
            Transport::Http {
                url,
                headers,
                oauth,
            }
            | Transport::Sse {
                url,
                headers,
                oauth,
            } => {
                let resolved = self.resolve_slots(headers)?;
                let mut known = secret_values(headers, &resolved);
                let headers = resolved
                    .into_iter()
                    .map(|(k, v)| (k, v.to_string()))
                    .collect();
                let sign_in = if *oauth {
                    sign_in_tokens(self.registry(), &record.name)
                } else {
                    Vec::new()
                };
                let bearer: Option<Arc<dyn BearerSource>> = oauth.then(|| {
                    Arc::new(remote_oauth::OAuthBearer::new(
                        self.sign_in_http(url),
                        Arc::new(SlotTokens::new(self.registry(), &record.name)),
                    )) as Arc<dyn BearerSource>
                });
                let kind = if matches!(record.transport, Transport::Sse { .. }) {
                    RemoteKind::Sse
                } else {
                    RemoteKind::Http
                };
                let connected = RemoteMcpClient::connect(
                    RemoteServer {
                        url: url.clone(),
                        kind,
                        headers,
                        bearer: bearer.clone(),
                    },
                    self.remote_limits,
                );
                let mut conn = Connection {
                    session: match connected {
                        Ok(c) => Session::Remote(Box::new(c)),
                        Err(e) => {
                            known.extend(sign_in);
                            if let Some(t) = bearer.as_ref().and_then(|b| b.bearer()) {
                                known.push(Zeroizing::new(t));
                            }
                            return Err(scrubbed(remote_error(e), &known));
                        }
                    },
                    tools: None,
                    known,
                    bearer,
                    sign_in,
                };
                // A token refreshed while connecting is known from the start.
                let _ = conn.secrets_now(self.registry(), &record.name);
                Ok(conn)
            }
        }
    }

    /// Runs `f` on the server's connection, opening it first, and returns its result with the
    /// secret values to take out of it (read after `f`, so a sign-in refreshed during the call
    /// is among them). An error is scrubbed of them. A connection that broke is dropped, so the
    /// next use opens a new one. Only the server's current connection records its health: a
    /// call that finishes after the server was changed, turned off or removed records nothing.
    fn with_connection<T>(
        &self,
        name: &str,
        f: impl FnOnce(&mut Connection) -> Result<T, (McpError, bool)>,
    ) -> Result<(T, Vec<Zeroizing<String>>), McpError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::Connect("Tamma is stopping".into()));
        }
        let record = self.record(name)?;
        if !record.enabled {
            return Err(McpError::Denied(format!(
                "the MCP server “{name}” is turned off in Tamma's Settings"
            )));
        }
        let slot = lock(&self.connections)
            .entry(name.to_owned())
            .or_default()
            .clone();
        let current = || {
            lock(&self.connections)
                .get(name)
                .is_some_and(|s| Arc::ptr_eq(s, &slot))
                && !self.closed.load(Ordering::SeqCst)
        };
        let mut guard = lock(&slot);
        let broken = match guard.as_mut().map(|c| &mut c.session) {
            Some(Session::Stdio(c)) => c.is_broken(),
            Some(Session::Remote(c)) => c.is_broken(),
            None => true,
        };
        if broken {
            *guard = None;
            match self.open_connection(&record) {
                Ok(conn) => *guard = Some(conn),
                Err(e) => {
                    if current() {
                        self.note(name, false, None, Some(e.message()));
                    }
                    return Err(e);
                }
            }
        }
        let Some(conn) = guard.as_mut() else {
            return Err(McpError::Connect("the server could not be reached".into()));
        };
        let result = f(conn);
        let known = conn.secrets_now(self.registry(), name);
        match result {
            Ok(v) => {
                let count = conn.tools.as_ref().map(Vec::len);
                if current() {
                    self.note(name, true, count, None);
                }
                Ok((v, known))
            }
            Err((e, drop_session)) => {
                let e = scrubbed(e, &known);
                if drop_session {
                    *guard = None;
                }
                if current() {
                    self.note(name, !drop_session, None, Some(e.message()));
                }
                Err(e)
            }
        }
    }

    fn note(&self, name: &str, connected: bool, tools: Option<usize>, error: Option<String>) {
        // Only a server still listed and turned on has a health to show.
        if !lock(&self.list).iter().any(|s| s.name == name && s.enabled) {
            return;
        }
        let mut health = lock(&self.health);
        let h = health.entry(name.to_owned()).or_default();
        h.connected = connected;
        if tools.is_some() {
            h.tool_count = tools;
        }
        h.last_error = error.map(|e| e.chars().take(300).collect());
    }

    fn tools_of(conn: &mut Connection) -> Result<Vec<McpTool>, (McpError, bool)> {
        if let Some(t) = &conn.tools {
            return Ok(t.clone());
        }
        let tools = match &mut conn.session {
            Session::Stdio(c) => c.list_tools().map_err(|e| {
                let usable = e.session_usable();
                (connect_error(e), !usable)
            })?,
            Session::Remote(c) => c
                .list_tools(MAX_TOOLS_PER_SERVER)
                .map_err(|e| (remote_error(e), true))?
                .iter()
                .filter_map(mcp_client::parse_tool)
                .collect(),
        };
        let tools: Vec<McpTool> = tools.into_iter().take(MAX_TOOLS_PER_SERVER).collect();
        conn.tools = Some(tools.clone());
        Ok(tools)
    }

    /// `mcp.list_tools`: one enabled server's tools, scrubbed.
    pub(crate) fn list_tools(&self, name: &str) -> Result<Value, McpError> {
        let (tools, known) = self.with_connection(name, Self::tools_of)?;
        let tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": scrub_text(&t.description, &known),
                    "input_schema": scrub_value(&t.input_schema, &known),
                    "annotations": scrub_value(&t.annotations, &known),
                })
            })
            .collect();
        Ok(json!({"server": name, "tools": tools}))
    }

    /// Whether `tool` is one the server lists (looked up before the call is decided, so a
    /// call names a real tool).
    #[cfg(test)]
    pub(crate) fn has_tool(&self, name: &str, tool: &str) -> Result<bool, McpError> {
        Ok(self.tool_info(name, tool)?.is_some())
    }

    /// What the server says about `tool`, if it lists it: `{"fingerprint", "description",
    /// "input_schema", "annotations"}`, scrubbed. The fingerprint (SHA-256) covers the server's
    /// description (kind, command and arguments or address, and the names of its variables or
    /// headers, never a value) and the tool's description, schema and annotations, so a judge's
    /// read remembered for the tool no longer applies once any of them changes.
    pub(crate) fn tool_info(&self, name: &str, tool: &str) -> Result<Option<Value>, McpError> {
        let record = self.record(name)?;
        let (tools, known) = self.with_connection(name, Self::tools_of)?;
        let Some(t) = tools.iter().find(|t| t.name == tool) else {
            return Ok(None);
        };
        let server = match &record.transport {
            Transport::Stdio { command, args, env } => json!({
                "kind": "stdio", "command": command, "args": args,
                "env": env.keys().collect::<Vec<_>>(),
            }),
            Transport::Http {
                url,
                headers,
                oauth,
            }
            | Transport::Sse {
                url,
                headers,
                oauth,
            } => {
                json!({
                    "kind": record.transport.kind(), "url": url, "oauth": oauth,
                    "headers": headers.keys().collect::<Vec<_>>(),
                })
            }
        };
        let about = json!({
            "server": server,
            "tool": t.name,
            "description": t.description,
            "input_schema": t.input_schema,
            "annotations": t.annotations,
        });
        let digest = <sha2::Sha256 as sha2::Digest>::digest(about.to_string().as_bytes());
        Ok(Some(json!({
            "fingerprint": hex::encode(digest),
            "description": scrub_text(&t.description, &known),
            "input_schema": scrub_value(&t.input_schema, &known),
            "annotations": scrub_value(&t.annotations, &known),
        })))
    }

    /// Runs an already-approved call and returns the scrubbed reply. Records a metadata-only
    /// event (server, tool, outcome, time).
    pub(crate) fn call(
        &self,
        name: &str,
        tool: &str,
        arguments: &Value,
    ) -> Result<Value, McpError> {
        let started = Instant::now();
        let result = self.with_connection(name, |conn| match &mut conn.session {
            Session::Stdio(c) => c.call_tool(tool, arguments, None).map_err(|e| {
                let usable = e.session_usable();
                (connect_error(e), !usable)
            }),
            Session::Remote(c) => c
                .call_tool(tool, arguments.clone())
                .map(|r| mcp_client::parse_tool_result(&r))
                .map_err(|e| {
                    let drop = !matches!(e, mcp_remote::RemoteError::Rpc { .. });
                    (remote_error(e), drop)
                }),
        });
        let outcome = match &result {
            Ok((r, _)) if r.is_error => "tool_error",
            Ok(_) => "ok",
            Err(_) => "failed",
        };
        self.event(
            "MCP.TOOL.CALLED",
            json!({
                "server": name,
                "tool": tool,
                "outcome": outcome,
                "duration_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            }),
        );
        result.map(|(r, known)| reply_for_agent(&r, &known))
    }

    /// Records a call the turn's approvals refused (metadata only).
    pub(crate) fn note_denied(&self, name: &str, tool: &str) {
        self.event(
            "MCP.TOOL.CALLED",
            json!({"server": name, "tool": tool, "outcome": "denied"}),
        );
    }

    /// `mcp.servers.oauth.start`: opens a browser sign-in for a remote server and returns the
    /// address to open.
    pub(crate) fn oauth_start(&self, name: &str) -> Result<Value, McpError> {
        let record = self.record(name)?;
        let url = match &record.transport {
            Transport::Http {
                url, oauth: true, ..
            }
            | Transport::Sse {
                url, oauth: true, ..
            } => url.clone(),
            _ => return Err(invalid("this server does not use a browser sign-in")),
        };
        if let Some(previous) = lock(&self.sign_ins).remove(name) {
            previous.cancel();
        }
        let store = Arc::new(SlotTokens::new(self.registry(), name));
        let pending = remote_oauth::start(self.sign_in_http(&url), &url, store, SIGN_IN_WINDOW)
            .map_err(|e| McpError::Connect(e.message().replace("Juice", "The server")))?;
        let open = pending.url.clone();
        lock(&self.sign_ins).insert(name.to_owned(), pending);
        self.disconnect(name);
        self.event("MCP.OAUTH.STARTED", json!({"server": name}));
        Ok(json!({"server": name, "url": open}))
    }

    /// `mcp.servers.oauth.cancel`.
    pub(crate) fn oauth_cancel(&self, name: &str) -> Result<Value, McpError> {
        self.record(name)?;
        if let Some(pending) = lock(&self.sign_ins).remove(name) {
            pending.cancel();
        }
        Ok(json!({"server": name, "cancelled": true}))
    }

    /// `mcp.servers.oauth.disconnect`: forgets the sign-in.
    pub(crate) fn oauth_disconnect(&self, name: &str) -> Result<Value, McpError> {
        self.record(name)?;
        if let Some(pending) = lock(&self.sign_ins).remove(name) {
            pending.cancel();
        }
        self.forget_sign_in(name)?;
        self.disconnect(name);
        self.event("MCP.OAUTH.DISCONNECTED", json!({"server": name}));
        Ok(json!({"server": name, "signed_in": false}))
    }
}

#[cfg(test)]
#[path = "mcp_servers/tests.rs"]
mod tests;
