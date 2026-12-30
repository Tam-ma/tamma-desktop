//! HTTP client for `blocks.v1` (`/v1/runs/{start,report,where,end}`) and per-connection server
//! capability probing for old-server compatibility.
//!
//! Rules enforced here:
//! - Built via [`crate::client::build_http`] and [`crate::client::validate_brain_url`] (10 s
//!   connect timeout, 60 s request timeout, no redirects, HTTPS required for non-loopback unless
//!   explicitly opted in).
//! - Server capabilities are queried fresh per connection (never cached forever) because the
//!   server can be rolled back to an older version while a run is open.
//! - `POST /v1/workflows/active` via [`BlocksV1Client::active_runs_fresh`] probes capabilities
//!   fresh on every call and sends BOTH `blocks_v1` in `x-tamma-client-capabilities` AND
//!   `"blocks_v1": true` + `"computer"` in the body ONLY when `supported_piece >= 1` AND the
//!   server currently advertises `blocks_v1`; otherwise omits BOTH so older servers that reject
//!   unknown fields with HTTP 400 continue working normally.
//! - Missing `runs` in `/v1/workflows/active` (e.g. after subscription end or HTTP 426) is NEVER
//!   treated as an empty list (`ActiveRunsListed::runs` is `Option<Vec<Value>>`).
//! - HTTP `401` -> `ReauthRequired`; `403 ENTITLEMENT.TAMMA_AI_REQUIRED` -> `SubscriptionRequired`;
//!   `408`, `429`, `5xx`, redirects, transport errors, and any `(status, code)` pair not listed in
//!   the contract's wrong-message table -> `RetryAskAgain { retry_after_ms }`.
//! - `POST /v1/runs/start`:
//!   - `no_block_version` -> `FallBackToOldWay` (caller MUST also verify via
//!     [`can_fall_back_to_old_way`] that the flow's catalog entry has no `form_version`).
//!   - HTTP 404 without an error code -> `FallBackToOldWay` ONLY when `was_ever_sent == false`;
//!     after a lost answer (`was_ever_sent == true`) it returns `RetryAskAgain`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::{build_http, validate_brain_url, HttpSettings};
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{ActiveRunsRequest, CLIENT_CAPABILITIES_HEADER, DPOP_HEADER};

/// Wire paths for `blocks.v1` runs.
pub mod runs_paths {
    pub const START: &str = "/v1/runs/start";
    pub const REPORT: &str = "/v1/runs/report";
    pub const WHERE: &str = "/v1/runs/where";
    pub const END: &str = "/v1/runs/end";
    pub const CAPABILITIES: &str = "/v1/capabilities";
    pub const ACTIVE: &str = "/v1/workflows/active";
}

/// Server's current `blocks_v1` support, read fresh on each connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerBlocksSupport {
    Supported,
    NotSupported,
    Unreadable,
}

/// Per-request DPoP proof generator bound to `(http_method, path)`.
pub type DpopSigner = Arc<dyn Fn(&str, &str) -> String + Send + Sync>;

/// Optional seat `Bearer` token and per-request `(method, path)`-bound DPoP signer matching the
/// Brain gateway's authentication contract.
#[derive(Clone, Default)]
pub struct RequestAuth {
    pub bearer_token: Option<String>,
    pub dpop_signer: Option<DpopSigner>,
}

impl std::fmt::Debug for RequestAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestAuth")
            .field("has_bearer", &self.bearer_token.is_some())
            .field("has_dpop_signer", &self.dpop_signer.is_some())
            .finish()
    }
}

/// Request body for `POST /v1/runs/start`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunsStartRequest {
    pub run_id: String,
    pub computer: String,
    pub flow: String,
    pub inputs: Value,
}

/// Request body for `POST /v1/runs/report`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunsReportRequest {
    pub computer: String,
    pub run_id: String,
    pub flow: String,
    pub version: String,
    pub block: String,
    pub number: u64,
    pub result: String,
    pub state: Value,
}

/// Request body for `POST /v1/runs/where`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunsWhereRequest {
    pub run_id: String,
}

/// Request body for `POST /v1/runs/end`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunsEndRequest {
    pub run_id: String,
}

/// Error body returned by `/v1/runs/*` (`{"code": "..."}`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunsErrorBody {
    pub code: String,
}

/// Parsed response from `POST /v1/workflows/active`.
///
/// Both `runs` and `blocks_v1_runs` are `Option`: a missing `runs` field (e.g. after subscription
/// end or on an old app version) is `None`, NEVER `Some(vec![])`, so no old run is ever treated
/// as gone because the field was omitted.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveRunsListed {
    pub runs: Option<Vec<Value>>,
    pub blocks_v1_runs: Option<Vec<Value>>,
    pub raw: Value,
}

/// Outcome of `POST /v1/runs/start`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunsStartOutcome {
    /// Server handed out the first block (or returned the existing run on repeated start).
    Block(Value),
    /// Server answered `no_block_version` (or HTTP 404 without a code on first send): caller may
    /// start the old way ONLY if [`can_fall_back_to_old_way`] returns `true` (flow's catalog
    /// entry has no `form_version`).
    FallBackToOldWay,
    /// Transient, rate-limited (`408`/`429`/`5xx`), redirect, timeout, or unknown `(status, code)`
    /// pair: keep the message and ask again later; NEVER fall back to the old way.
    RetryAskAgain { retry_after_ms: Option<u64> },
    /// HTTP 401: sign in again, then send the same message.
    ReauthRequired,
    /// HTTP 403 `ENTITLEMENT.TAMMA_AI_REQUIRED`: subscription ended; keep the start and send the
    /// same one after the person pays again.
    SubscriptionRequired,
    /// HTTP 426: app version too old.
    UpgradeRequired426,
    /// Known contract refusal `(status, code)` from `wrong-messages.json`.
    Refused { status: u16, code: String },
}

/// Outcome of `POST /v1/runs/report`, `where`, or `end`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunsCallOutcome {
    Ok(Value),
    UpgradeRequired426,
    ReauthRequired,
    SubscriptionRequired,
    UnknownRun,
    RetryAskAgain { retry_after_ms: Option<u64> },
    Refused { status: u16, code: String },
}

/// Caller-side guard required by CONTRACT §10 before acting on [`RunsStartOutcome::FallBackToOldWay`]:
/// falling back to the old start path is permitted ONLY when the flow's catalog entry has NO
/// `form_version`.
pub const fn can_fall_back_to_old_way(
    outcome: &RunsStartOutcome,
    catalog_entry_has_form_version: bool,
) -> bool {
    matches!(outcome, RunsStartOutcome::FallBackToOldWay) && !catalog_entry_has_form_version
}

/// Returns `true` ONLY for known `(status, code)` refusal pairs from `wrong-messages.json`.
fn is_known_refusal_pair(status: u16, code: &str) -> bool {
    matches!(
        (status, code),
        (400, "unknown_field" | "invalid_state" | "invalid_result")
            | (
                409,
                "other_computer"
                    | "not_built_yet"
                    | "run_id_taken"
                    | "withdrawn"
                    | "other_form_version"
                    | "other_way"
                    | "not_this_step"
                    | "already_answered"
            )
    )
}

/// Parses a numeric `Retry-After` HTTP header (seconds) into milliseconds.
fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    raw.parse::<u64>()
        .ok()
        .map(|secs| secs.saturating_mul(1000))
}

/// Strips `blocks_v1` from a comma-separated capability header list.
fn strip_blocks_v1_capability(caps: &str) -> String {
    caps.split(',')
        .map(str::trim)
        .filter(|tok| !tok.is_empty() && *tok != "blocks_v1")
        .collect::<Vec<_>>()
        .join(",")
}

/// Ensures `blocks_v1` is present in a comma-separated capability header list.
fn with_blocks_v1_capability(caps: Option<&str>) -> String {
    let mut parts: Vec<&str> = caps
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .collect();
    if !parts.contains(&"blocks_v1") {
        parts.push("blocks_v1");
    }
    parts.join(",")
}

/// Hardened HTTP client for `blocks.v1` endpoints and capabilities-gated `/v1/workflows/active`.
#[derive(Debug, Clone)]
pub struct BlocksV1Client {
    base_url: String,
    http: reqwest::Client,
    client_capabilities_header: Option<String>,
    supported_piece: u32,
    auth: RequestAuth,
}

impl BlocksV1Client {
    /// Creates a client using [`HttpSettings::default()`] (10 s connect, 60 s request, no
    /// redirects, HTTPS required for non-loopback).
    pub fn new(
        base_url: impl Into<String>,
        client_capabilities_header: Option<String>,
        supported_piece: u32,
    ) -> BrainResult<Self> {
        Self::with_http_settings(
            base_url,
            client_capabilities_header,
            supported_piece,
            &HttpSettings::default(),
        )
    }

    /// Creates a client with explicit [`HttpSettings`] (e.g. shorter timeout in tests).
    pub fn with_http_settings(
        base_url: impl Into<String>,
        client_capabilities_header: Option<String>,
        supported_piece: u32,
        settings: &HttpSettings,
    ) -> BrainResult<Self> {
        let normalized = base_url.into().trim_end_matches('/').to_owned();
        validate_brain_url(&normalized, settings.allow_insecure_http)?;
        let http = build_http(settings)?;
        Ok(Self {
            base_url: normalized,
            http,
            client_capabilities_header,
            supported_piece,
            auth: RequestAuth::default(),
        })
    }

    /// Attaches seat bearer token and per-request `(method, path)`-bound DPoP signer.
    #[must_use]
    pub fn with_auth(mut self, auth: RequestAuth) -> Self {
        self.auth = auth;
        self
    }

    fn apply_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        method: &str,
        path: &str,
        advertise_blocks_v1: bool,
    ) -> reqwest::RequestBuilder {
        if advertise_blocks_v1 {
            let caps = with_blocks_v1_capability(self.client_capabilities_header.as_deref());
            if !caps.is_empty() {
                req = req.header(CLIENT_CAPABILITIES_HEADER, caps);
            }
        } else if let Some(caps) = &self.client_capabilities_header {
            let stripped = strip_blocks_v1_capability(caps);
            if !stripped.is_empty() {
                req = req.header(CLIENT_CAPABILITIES_HEADER, stripped);
            }
        }
        if let Some(bearer) = &self.auth.bearer_token {
            req = req.header("authorization", format!("Bearer {bearer}"));
        }
        if let Some(signer) = &self.auth.dpop_signer {
            req = req.header(DPOP_HEADER, signer(method, path));
        }
        req
    }

    /// Probes the server's capabilities fresh on this connection (never cached).
    /// Returns [`ServerBlocksSupport::Unreadable`] if the endpoint fails, redirects, times out,
    /// or returns invalid JSON.
    pub async fn probe_server_capabilities(&self) -> ServerBlocksSupport {
        let url = format!("{}{}", self.base_url, runs_paths::CAPABILITIES);
        let resp = match self
            .apply_headers(
                self.http.get(&url),
                "GET",
                runs_paths::CAPABILITIES,
                self.supported_piece >= 1,
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return ServerBlocksSupport::Unreadable,
        };
        if !resp.status().is_success() {
            return if resp.status().as_u16() == 404 {
                ServerBlocksSupport::NotSupported
            } else {
                ServerBlocksSupport::Unreadable
            };
        }
        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => return ServerBlocksSupport::Unreadable,
        };
        let Some(arr) = body.get("capabilities").and_then(Value::as_array) else {
            return ServerBlocksSupport::Unreadable;
        };
        if arr.iter().any(|v| v.as_str() == Some("blocks_v1")) {
            ServerBlocksSupport::Supported
        } else {
            ServerBlocksSupport::NotSupported
        }
    }

    /// Probes capabilities fresh on this connection and then calls `POST /v1/workflows/active`.
    /// Sends BOTH `blocks_v1` in `x-tamma-client-capabilities` AND `"blocks_v1": true` +
    /// `"computer"` in the body ONLY when `supported_piece >= 1` AND the server advertises
    /// `blocks_v1`. Preserves missing `runs` as `None` (never an empty list).
    pub async fn active_runs_fresh(
        &self,
        base: &ActiveRunsRequest,
        computer_id: &str,
    ) -> BrainResult<(ServerBlocksSupport, ActiveRunsListed)> {
        let support = self.probe_server_capabilities().await;
        let listed = self.active_runs_gated(base, support, computer_id).await?;
        Ok((support, listed))
    }

    /// Calls `POST /v1/workflows/active`, gating BOTH header and body fields on
    /// `self.supported_piece >= 1 && server_support == ServerBlocksSupport::Supported`.
    pub async fn active_runs_gated(
        &self,
        base: &ActiveRunsRequest,
        server_support: ServerBlocksSupport,
        computer_id: &str,
    ) -> BrainResult<ActiveRunsListed> {
        let send_blocks =
            self.supported_piece >= 1 && server_support == ServerBlocksSupport::Supported;
        let mut map = serde_json::Map::new();
        if let Some(d) = &base.device_id {
            map.insert("device_id".into(), Value::String(d.clone()));
        }
        if let Some(t) = &base.thread_id {
            map.insert("thread_id".into(), Value::String(t.clone()));
        }
        if let Some(p) = &base.project_id {
            map.insert("project_id".into(), Value::String(p.clone()));
        }
        if send_blocks {
            map.insert("blocks_v1".into(), Value::Bool(true));
            map.insert("computer".into(), Value::String(computer_id.to_owned()));
        }
        let url = format!("{}{}", self.base_url, runs_paths::ACTIVE);
        let resp = self
            .apply_headers(
                self.http.post(&url).json(&Value::Object(map)),
                "POST",
                runs_paths::ACTIVE,
                send_blocks,
            )
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(BrainClientError::Api {
                status: status.as_u16(),
                code: None,
                message: resp.text().await.unwrap_or_default(),
                retry_after_ms: None,
            });
        }
        let raw: Value = resp
            .json()
            .await
            .map_err(|e| BrainClientError::Protocol(e.to_string()))?;
        let runs = raw.get("runs").and_then(Value::as_array).cloned();
        let blocks_v1_runs = raw.get("blocks_v1_runs").and_then(Value::as_array).cloned();
        Ok(ActiveRunsListed {
            runs,
            blocks_v1_runs,
            raw,
        })
    }

    /// Calls `POST /v1/runs/start`.
    pub async fn start_run(&self, req: &RunsStartRequest, was_ever_sent: bool) -> RunsStartOutcome {
        let url = format!("{}{}", self.base_url, runs_paths::START);
        let resp = match self
            .apply_headers(
                self.http.post(&url).json(req),
                "POST",
                runs_paths::START,
                self.supported_piece >= 1,
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                return RunsStartOutcome::RetryAskAgain {
                    retry_after_ms: None,
                }
            }
        };
        let status = resp.status().as_u16();
        let retry_after_ms = parse_retry_after_ms(resp.headers());
        if (200..300).contains(&status) {
            return match resp.json::<Value>().await {
                Ok(v) => RunsStartOutcome::Block(v),
                Err(_) => RunsStartOutcome::RetryAskAgain {
                    retry_after_ms: None,
                },
            };
        }
        if status == 401 {
            return RunsStartOutcome::ReauthRequired;
        }
        if status == 426 {
            return RunsStartOutcome::UpgradeRequired426;
        }
        if matches!(status, 300..=399 | 408 | 429 | 500..=599) {
            return RunsStartOutcome::RetryAskAgain { retry_after_ms };
        }
        // Read the full response body first so a transport/timeout failure during body read
        // NEVER gets mistaken for a missing error code (and never triggers legacy fallback).
        let Ok(bytes) = resp.bytes().await else {
            return RunsStartOutcome::RetryAskAgain { retry_after_ms };
        };
        let code = serde_json::from_slice::<RunsErrorBody>(&bytes)
            .ok()
            .map(|e| e.code)
            .filter(|c| !c.is_empty());
        match (status, code.as_deref()) {
            (403, Some("ENTITLEMENT.TAMMA_AI_REQUIRED")) => RunsStartOutcome::SubscriptionRequired,
            (404, Some("no_block_version")) => RunsStartOutcome::FallBackToOldWay,
            (404, None) if !was_ever_sent => RunsStartOutcome::FallBackToOldWay,
            (404, None) => RunsStartOutcome::RetryAskAgain {
                retry_after_ms: None,
            },
            (st, Some(c)) if is_known_refusal_pair(st, c) => RunsStartOutcome::Refused {
                status: st,
                code: c.to_owned(),
            },
            _ => RunsStartOutcome::RetryAskAgain { retry_after_ms },
        }
    }

    async fn post_run_endpoint<T: Serialize>(&self, path: &str, body: &T) -> RunsCallOutcome {
        let url = format!("{}{}", self.base_url, path);
        let resp = match self
            .apply_headers(
                self.http.post(&url).json(body),
                "POST",
                path,
                self.supported_piece >= 1,
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                return RunsCallOutcome::RetryAskAgain {
                    retry_after_ms: None,
                }
            }
        };
        let status = resp.status().as_u16();
        let retry_after_ms = parse_retry_after_ms(resp.headers());
        if (200..300).contains(&status) {
            return match resp.json::<Value>().await {
                Ok(v) => RunsCallOutcome::Ok(v),
                Err(_) => RunsCallOutcome::RetryAskAgain {
                    retry_after_ms: None,
                },
            };
        }
        if status == 401 {
            return RunsCallOutcome::ReauthRequired;
        }
        if status == 426 {
            return RunsCallOutcome::UpgradeRequired426;
        }
        if matches!(status, 300..=399 | 408 | 429 | 500..=599) {
            return RunsCallOutcome::RetryAskAgain { retry_after_ms };
        }
        let Ok(bytes) = resp.bytes().await else {
            return RunsCallOutcome::RetryAskAgain { retry_after_ms };
        };
        let code = serde_json::from_slice::<RunsErrorBody>(&bytes)
            .ok()
            .map(|e| e.code)
            .filter(|c| !c.is_empty());
        match (status, code.as_deref()) {
            (403, Some("ENTITLEMENT.TAMMA_AI_REQUIRED")) => RunsCallOutcome::SubscriptionRequired,
            (404, Some("unknown_run")) => RunsCallOutcome::UnknownRun,
            (st, Some(c)) if is_known_refusal_pair(st, c) => RunsCallOutcome::Refused {
                status: st,
                code: c.to_owned(),
            },
            _ => RunsCallOutcome::RetryAskAgain { retry_after_ms },
        }
    }

    /// Calls `POST /v1/runs/report`.
    pub async fn report_block(&self, req: &RunsReportRequest) -> RunsCallOutcome {
        self.post_run_endpoint(runs_paths::REPORT, req).await
    }

    /// Calls `POST /v1/runs/where`.
    pub async fn where_is_run(&self, req: &RunsWhereRequest) -> RunsCallOutcome {
        self.post_run_endpoint(runs_paths::WHERE, req).await
    }

    /// Calls `POST /v1/runs/end`.
    pub async fn end_run(&self, req: &RunsEndRequest) -> RunsCallOutcome {
        self.post_run_endpoint(runs_paths::END, req).await
    }
}
