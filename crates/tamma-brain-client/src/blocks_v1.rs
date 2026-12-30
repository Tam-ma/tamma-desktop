//! HTTP client for `blocks.v1` (`/v1/runs/{start,report,where,end}`) and per-connection server
//! capability probing for old-server compatibility.
//!
//! Rules enforced here:
//! - Server capabilities are queried fresh per connection (never cached forever) because the
//!   server can be rolled back to an older version while a run is open.
//! - `POST /v1/workflows/active` via [`BlocksV1Client::active_runs_fresh`] probes capabilities
//!   fresh on every call and includes `"blocks_v1": true` and `"computer"` ONLY when the server
//!   currently advertises `blocks_v1`; otherwise sends ONLY `device_id`, `thread_id`, `project_id`
//!   so older servers that reject unknown fields with HTTP 400 continue working normally.
//! - Supports optional seat bearer (`Authorization`) and device-bound `DPoP` headers matching
//!   existing Brain gateway authentication.
//! - `POST /v1/runs/start`:
//!   - `no_block_version` -> [`RunsStartOutcome::FallBackToOldWay`].
//!   - HTTP 404 without an error code -> [`RunsStartOutcome::FallBackToOldWay`] ONLY when
//!     `was_ever_sent == false`; after a lost answer (`was_ever_sent == true`) it returns
//!     [`RunsStartOutcome::RetryAskAgain`] so the same work is never started twice.
//!   - HTTP 503 or transport failure -> [`RunsStartOutcome::RetryAskAgain`] (never falls back to
//!     the old way).
//!   - HTTP 426 -> [`RunsStartOutcome::UpgradeRequired426`].

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// Outcome of `POST /v1/runs/start`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunsStartOutcome {
    /// Server handed out the first block (or returned the existing run on repeated start).
    Block(Value),
    /// Server answered that this flow/server has no block version -> caller may start the old way
    /// (ONLY on `no_block_version`, or HTTP 404 without a code when `was_ever_sent == false`).
    FallBackToOldWay,
    /// Transient or ambiguous failure (HTTP 503, transport error, or 404 without code after
    /// `was_ever_sent == true`): ask again and allow the person to end it; NEVER fall back to
    /// the old way.
    RetryAskAgain,
    /// HTTP 426: app version too old.
    UpgradeRequired426,
    /// Clear server refusal code (e.g. `other_form_version`, `not_built_yet`, `withdrawn`,
    /// `run_id_taken`).
    Refused { status: u16, code: String },
}

/// Outcome of `POST /v1/runs/report`, `where`, or `end`.
#[derive(Debug, Clone, PartialEq)]
pub enum RunsCallOutcome {
    Ok(Value),
    UpgradeRequired426,
    UnknownRun,
    RetryAskAgain,
    Refused { status: u16, code: String },
}

/// Lightweight HTTP client for `blocks.v1` endpoints and capabilities-gated `/v1/workflows/active`.
#[derive(Debug, Clone)]
pub struct BlocksV1Client {
    base_url: String,
    http: reqwest::Client,
    client_capabilities_header: Option<String>,
    auth: RequestAuth,
}

impl BlocksV1Client {
    /// Creates a client pointing at `base_url` (trailing slash stripped).
    pub fn new(base_url: impl Into<String>, client_capabilities_header: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            http: reqwest::Client::new(),
            client_capabilities_header,
            auth: RequestAuth::default(),
        }
    }

    /// Attaches seat bearer token and device-bound DPoP proof headers for gateway authentication.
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
    ) -> reqwest::RequestBuilder {
        if let Some(caps) = &self.client_capabilities_header {
            req = req.header(CLIENT_CAPABILITIES_HEADER, caps);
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
    /// Returns [`ServerBlocksSupport::Unreadable`] if the endpoint fails or returns invalid JSON.
    pub async fn probe_server_capabilities(&self) -> ServerBlocksSupport {
        let url = format!("{}{}", self.base_url, runs_paths::CAPABILITIES);
        let resp = match self
            .apply_headers(self.http.get(&url), "GET", runs_paths::CAPABILITIES)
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

    /// Probes capabilities fresh on this connection and then calls `POST /v1/workflows/active`,
    /// guaranteeing stale cached capabilities can never leak `blocks_v1`/`computer` after a
    /// server rollback.
    pub async fn active_runs_fresh(
        &self,
        base: &ActiveRunsRequest,
        computer_id: &str,
    ) -> BrainResult<(ServerBlocksSupport, Value)> {
        let support = self.probe_server_capabilities().await;
        let body = self.active_runs_gated(base, support, computer_id).await?;
        Ok((support, body))
    }

    /// Calls `POST /v1/workflows/active`, including `"blocks_v1": true` and `"computer"` ONLY when
    /// `server_support == ServerBlocksSupport::Supported`.
    pub async fn active_runs_gated(
        &self,
        base: &ActiveRunsRequest,
        server_support: ServerBlocksSupport,
        computer_id: &str,
    ) -> BrainResult<Value> {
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
        if server_support == ServerBlocksSupport::Supported {
            map.insert("blocks_v1".into(), Value::Bool(true));
            map.insert("computer".into(), Value::String(computer_id.to_owned()));
        }
        let url = format!("{}{}", self.base_url, runs_paths::ACTIVE);
        let resp = self
            .apply_headers(
                self.http.post(&url).json(&Value::Object(map)),
                "POST",
                runs_paths::ACTIVE,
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
        resp.json()
            .await
            .map_err(|e| BrainClientError::Protocol(e.to_string()))
    }

    /// Calls `POST /v1/runs/start`, applying the `was_ever_sent` rule:
    /// - `no_block_version` -> `FallBackToOldWay`.
    /// - HTTP 404 without a code -> `FallBackToOldWay` ONLY if `!was_ever_sent`; otherwise
    ///   `RetryAskAgain`.
    /// - HTTP 503 or transport failure -> `RetryAskAgain`.
    /// - HTTP 426 -> `UpgradeRequired426`.
    pub async fn start_run(&self, req: &RunsStartRequest, was_ever_sent: bool) -> RunsStartOutcome {
        let url = format!("{}{}", self.base_url, runs_paths::START);
        let resp = match self
            .apply_headers(self.http.post(&url).json(req), "POST", runs_paths::START)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return RunsStartOutcome::RetryAskAgain,
        };
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return match resp.json::<Value>().await {
                Ok(v) => RunsStartOutcome::Block(v),
                Err(_) => RunsStartOutcome::RetryAskAgain,
            };
        }
        if status == 426 {
            return RunsStartOutcome::UpgradeRequired426;
        }
        if status == 503 {
            return RunsStartOutcome::RetryAskAgain;
        }
        let code = resp
            .json::<RunsErrorBody>()
            .await
            .ok()
            .map(|e| e.code)
            .filter(|c| !c.is_empty());
        match (status, code.as_deref()) {
            (_, Some("no_block_version")) => RunsStartOutcome::FallBackToOldWay,
            (404, None) if !was_ever_sent => RunsStartOutcome::FallBackToOldWay,
            (404, None) => RunsStartOutcome::RetryAskAgain,
            (_, Some(c)) => RunsStartOutcome::Refused {
                status,
                code: c.to_owned(),
            },
            _ => RunsStartOutcome::RetryAskAgain,
        }
    }

    async fn post_run_endpoint<T: Serialize>(&self, path: &str, body: &T) -> RunsCallOutcome {
        let url = format!("{}{}", self.base_url, path);
        let resp = match self
            .apply_headers(self.http.post(&url).json(body), "POST", path)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return RunsCallOutcome::RetryAskAgain,
        };
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return match resp.json::<Value>().await {
                Ok(v) => RunsCallOutcome::Ok(v),
                Err(_) => RunsCallOutcome::RetryAskAgain,
            };
        }
        if status == 426 {
            return RunsCallOutcome::UpgradeRequired426;
        }
        if status == 503 {
            return RunsCallOutcome::RetryAskAgain;
        }
        let code = resp
            .json::<RunsErrorBody>()
            .await
            .ok()
            .map(|e| e.code)
            .filter(|c| !c.is_empty());
        match code.as_deref() {
            Some("unknown_run") => RunsCallOutcome::UnknownRun,
            Some(c) => RunsCallOutcome::Refused {
                status,
                code: c.to_owned(),
            },
            None => RunsCallOutcome::RetryAskAgain,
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
