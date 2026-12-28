//! `RemoteWorkflowBrain`: the pooled HTTP client for `tamma-brain`.
//!
//! * One `reqwest::Client` (rustls, HTTP/2 via ALPN, connection pool) is shared by every call.
//! * Non-loopback Brain URLs must be `https://`; plain `http://` is accepted only for
//!   `127.0.0.1`, `localhost` and `[::1]` (local development and tests) unless the caller
//!   explicitly opts in. Redirects are never followed, so a server cannot downgrade us.
//! * Every authenticated request carries `Authorization: Bearer …` plus a fresh DPoP proof
//!   bound to the method, path and bearer hash. Neither value is ever logged.
//! * With a managed seat ([`crate::auth_flow::SeatAuth`]) the bearer is refreshed silently
//!   shortly before it expires, and a `401` is retried exactly once after a refresh.
//! * Non-2xx responses are decoded into [`BrainClientError::Api`] with the server's
//!   structured `ErrorCode`, HTTP status and `retry_after_ms` preserved.

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::auth_flow::SeatAuth;
use crate::device::{now_ms, unverified_seat_tier, AuthorizeClaim, DeviceIdentity};
use crate::engine::{Engine, Route};
use crate::error::{BrainClientError, BrainResult};
use crate::protocol::{
    limits, paths, ActiveRunsRequest, ActiveRunsResponse, ApiErrorBody, CancelRunRequest,
    EvaluateRequest, EvaluateResponse, NextStepRequest, NextStepResponse, RegisterDeviceRequest,
    RegisterDeviceResponse, RespondRequest, RevokeDeviceRequest, RevokeDeviceResponse,
    RunEventsRequest, RunEventsResponse, StartRunRequest, StartRunResponse,
    WorkflowCatalogResponse, CLIENT_CAPABILITIES_HEADER, DPOP_AUTHORIZER_HEADER, DPOP_HEADER,
    HEADER_CLIENT_CAPABILITIES, PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION_V2,
};

/// Result of fetching the server's playbook catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogFetch {
    /// Server returned a fresh catalog body (`200`).
    Updated {
        catalog: WorkflowCatalogResponse,
        etag: Option<String>,
    },
    /// Cached `ETag` is still current (`304 Not Modified`).
    NotModified,
    /// Gateway does not serve a catalog endpoint on this route yet (`404`).
    NotSupported,
}

/// Largest response body accepted from the Brain (4 MiB so fan-out responses carrying full
/// compiled prompts and JSON escaping fit comfortably while still bounding memory).
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// HTTP client settings.
#[derive(Debug, Clone)]
pub struct HttpSettings {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    /// Accept plain `http://` for non-loopback hosts (never set in production).
    pub allow_insecure_http: bool,
}

impl Default for HttpSettings {
    fn default() -> Self {
        HttpSettings {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(60),
            allow_insecure_http: false,
        }
    }
}

/// Builds the shared pooled client.
pub fn build_http(settings: &HttpSettings) -> BrainResult<reqwest::Client> {
    build_http_with(reqwest::Client::builder(), settings)
}

fn build_http_with(
    builder: reqwest::ClientBuilder,
    settings: &HttpSettings,
) -> BrainResult<reqwest::Client> {
    builder
        .connect_timeout(settings.connect_timeout)
        .timeout(settings.request_timeout)
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(8)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("tamma-desktop/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| BrainClientError::Transport(e.to_string()))
}

pub(crate) fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

/// Validates and normalizes a Brain base URL (`scheme://host[:port]`, no path, query,
/// fragment or userinfo).
pub fn validate_brain_url(raw: &str, allow_insecure_http: bool) -> BrainResult<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 2048 {
        return Err(BrainClientError::InvalidUrl(
            "must be 1-2048 characters".into(),
        ));
    }
    let url = reqwest::Url::parse(raw)
        .map_err(|e| BrainClientError::InvalidUrl(format!("not a URL ({e})")))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(BrainClientError::InvalidUrl(
            "must not embed credentials".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(BrainClientError::InvalidUrl(
            "must not carry a query or fragment".into(),
        ));
    }
    if !(url.path().is_empty() || url.path() == "/") {
        return Err(BrainClientError::InvalidUrl(
            "must be a bare origin without a path".into(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| BrainClientError::InvalidUrl("must name a host".into()))?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(host) || allow_insecure_http => {}
        "http" => {
            return Err(BrainClientError::InvalidUrl(
                "must use https:// (plain http is allowed only for 127.0.0.1, localhost or [::1])"
                    .into(),
            ))
        }
        _ => {
            return Err(BrainClientError::InvalidUrl(
                "scheme must be https://".into(),
            ))
        }
    }
    let mut origin = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Ok(origin)
}

/// Where the seat bearer comes from.
#[derive(Clone)]
enum Bearer {
    /// A fixed value (tests, the one-shot registration after sign-in).
    Static(Arc<Zeroizing<String>>),
    /// The stored session, refreshed silently near expiry and after a `401`.
    Managed(Arc<SeatAuth>),
}

/// One authenticated view of the Brain: base URL + device key + (optional) seat bearer.
#[derive(Clone)]
pub struct RemoteWorkflowBrain {
    http: reqwest::Client,
    base_url: String,
    device: Arc<DeviceIdentity>,
    bearer: Option<Bearer>,
    store: Arc<crate::store::BrainStore>,
    /// Seat requests made with this view go out only as this seat (a GitHub App seat key).
    pinned_seat: Option<String>,
}

impl std::fmt::Debug for RemoteWorkflowBrain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteWorkflowBrain")
            .field("base_url", &self.base_url)
            .field("device_id", &self.device.device_id())
            .field("signed_in", &self.bearer.is_some())
            .finish_non_exhaustive()
    }
}

impl RemoteWorkflowBrain {
    /// `base_url` must already be validated with [`validate_brain_url`].
    pub fn new(
        http: reqwest::Client,
        base_url: String,
        device: Arc<DeviceIdentity>,
        bearer: Option<Zeroizing<String>>,
        store: Arc<crate::store::BrainStore>,
    ) -> Self {
        RemoteWorkflowBrain {
            http,
            base_url,
            device,
            store,
            bearer: bearer.map(|b| Bearer::Static(Arc::new(b))),
            pinned_seat: None,
        }
    }

    /// A view whose bearer is the stored session, refreshed silently (`base_url` must already
    /// be validated and equal the session's Brain binding).
    pub fn with_seat_auth(
        http: reqwest::Client,
        base_url: String,
        device: Arc<DeviceIdentity>,
        auth: Arc<SeatAuth>,
        store: Arc<crate::store::BrainStore>,
    ) -> Self {
        RemoteWorkflowBrain {
            http,
            base_url,
            device,
            store,
            bearer: Some(Bearer::Managed(auth)),
            pinned_seat: None,
        }
    }

    /// This view, sending seat requests only as the seat with key `seat` (see
    /// [`crate::github_app::seat_key`]): any other bearer fails the request with `Cancelled`
    /// before it is sent.
    pub(crate) fn pinned_to(mut self, seat: String) -> Self {
        self.pinned_seat = Some(seat);
        self
    }

    fn seat_is_pinned_one(&self, bearer: &str) -> bool {
        self.pinned_seat.as_deref().is_none_or(|p| {
            crate::github_app::seat_key(&self.base_url, bearer).as_deref() == Some(p)
        })
    }

    fn require_consent(&self) -> BrainResult<()> {
        if !self.store.workflow_consent()? {
            return Err(BrainClientError::ConsentRequired);
        }
        Ok(())
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn device(&self) -> &DeviceIdentity {
        &self.device
    }

    /// `GET /healthz` (unauthenticated).
    pub async fn healthz(&self) -> BrainResult<bool> {
        self.require_consent()?;
        let url = format!("{}{}", self.base_url, paths::HEALTHZ);
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?;
        Ok(resp.status().is_success())
    }

    /// Where this seat's registration and run starts go: its tier (read from the bearer, as
    /// the edge router reads it, else the stored one) and the stored paid-seat choice.
    pub async fn route(&self) -> BrainResult<Route> {
        let settings = self.store.settings()?;
        let bearer = self.bearer().await?;
        let tier = unverified_seat_tier(bearer.as_str()).unwrap_or(settings.seat_tier);
        Ok(Route::for_seat(tier, settings.engine))
    }

    /// `POST /v1/devices/register` (or `/v1/lite/devices/register`, see [`Self::route`]) with
    /// a proof signed by this device's key (possession). `authorizer` is an optional
    /// `x-tamma-dpop-authorizer` proof from an already-registered device of the same seat.
    pub async fn register_device(
        &self,
        label: Option<String>,
        authorizer: Option<String>,
    ) -> BrainResult<RegisterDeviceResponse> {
        let route = self.route().await?;
        self.register_device_on(route, label, authorizer).await
    }

    /// Registration on `route`'s path (the body is the same on both).
    pub async fn register_device_on(
        &self,
        route: Route,
        label: Option<String>,
        authorizer: Option<String>,
    ) -> BrainResult<RegisterDeviceResponse> {
        let req = RegisterDeviceRequest {
            device_id: self.device.device_id().to_owned(),
            public_key: self.device.public_key_b64(),
            label,
        };
        self.post(route.register_path(), &req, authorizer).await
    }

    /// Registers this device on `route`'s path and records it. A paid seat that chose Lite is
    /// registered with the full Brain too when it isn't yet (best effort): GitHub updates and
    /// the runs only the full Brain serves (`desktop-requirements`) keep working.
    pub async fn register_and_record(
        &self,
        route: Route,
        label: Option<String>,
    ) -> BrainResult<RegisterDeviceResponse> {
        let resp = self.register_device_on(route, label.clone(), None).await?;
        self.check_ack(&resp)?;
        self.store.set_registered_for(route)?;
        let settings = self.store.settings()?;
        if route.is_chosen_lite()
            && settings.tamma_ai_enabled
            && !settings.registered_on(Engine::Full)
        {
            match self.register_device_on(Route::Full, label, None).await {
                Ok(full) if self.check_ack(&full).is_ok() => {
                    self.store.set_registered_for(Route::Full)?;
                }
                Ok(_) => tracing::warn!("full-brain registration acknowledged another device key"),
                Err(e) => tracing::info!(
                    code = %e.stable_code(),
                    "full-brain registration of a seat that chose lite failed"
                ),
            }
        }
        Ok(resp)
    }

    fn check_ack(&self, resp: &RegisterDeviceResponse) -> BrainResult<()> {
        if resp.device_id != self.device.device_id()
            || resp.key_thumbprint != self.device.thumbprint()
        {
            return Err(BrainClientError::Protocol(
                "registration acknowledged a different device key".into(),
            ));
        }
        Ok(())
    }

    /// Builds an authorizer proof approving `new_device_id` with `new_thumbprint` (sent by the
    /// *new* device as `x-tamma-dpop-authorizer`).
    pub async fn authorize_device(
        &self,
        new_device_id: &str,
        new_thumbprint: &str,
    ) -> BrainResult<String> {
        let bearer = self.bearer().await?;
        self.device.sign_dpop(
            "POST",
            paths::REGISTER_DEVICE,
            bearer.as_str(),
            now_ms(),
            Some(AuthorizeClaim {
                device_id: new_device_id.to_owned(),
                jkt: new_thumbprint.to_owned(),
            }),
        )
    }

    /// `POST /v1/devices/revoke`.
    pub async fn revoke_device(&self, device_id: &str) -> BrainResult<RevokeDeviceResponse> {
        let req = RevokeDeviceRequest {
            device_id: device_id.to_owned(),
            tenant_id: None,
            seat_id: None,
        };
        self.post(paths::REVOKE_DEVICE, &req, None).await
    }

    /// `POST /v1/workflows/start` (or `/v1/lite/workflows/start`, see [`Self::route`]),
    /// server-side playbooks only.
    pub async fn start_run(&self, req: &StartRunRequest) -> BrainResult<StartRunResponse> {
        let route = self.route().await?;
        self.start_run_on(route, req).await
    }

    /// A start on `route`'s path. Every later call of the run uses the ordinary paths: the
    /// edge router keeps it on the engine that sealed its token.
    ///
    /// For `desktop-triage`, issue titles, bodies and human labels are stripped before
    /// serialization so only closed `tamma:` eligibility labels reach the cell.
    pub async fn start_run_on(
        &self,
        route: Route,
        req: &StartRunRequest,
    ) -> BrainResult<StartRunResponse> {
        let path = route.start_path();
        let start_caps = req.capabilities.as_ref().map(|caps| caps.join(","));
        if req.workflow_id == crate::triage::DESKTOP_TRIAGE_WORKFLOW_ID {
            let safe = StartRunRequest {
                workflow_id: req.workflow_id.clone(),
                issue: crate::triage::sanitize_desktop_triage_issue(&req.issue),
                client_request_id: req.client_request_id.clone(),
                protocol_version: req.protocol_version.clone(),
                run_context: req.run_context.clone(),
                capabilities: req.capabilities.clone(),
                follow_up_of: None,
                client_facts: req.client_facts.clone(),
                inputs: std::collections::BTreeMap::new(),
            };
            validate_start(&safe)?;
            return self
                .post_with_caps(path, &safe, None, start_caps.as_deref())
                .await;
        }
        validate_start(req)?;
        self.post_with_caps(path, req, None, start_caps.as_deref())
            .await
    }

    /// `POST /v1/workflows/next-step`.
    ///
    /// For `desktop-triage` stages, receipts are filtered through the field and label allowlist
    /// as defense in depth before leaving this machine. Any outbound `StepReceipt.items` list is
    /// validated against the Engine 7/11 wire invariants before crossing the network.
    pub async fn next_step(&self, req: &NextStepRequest) -> BrainResult<NextStepResponse> {
        if crate::triage::is_desktop_triage_stage(&req.stage_id) {
            let safe = NextStepRequest {
                run_token: req.run_token.clone(),
                step_seq: req.step_seq,
                stage_id: req.stage_id.clone(),
                receipt: crate::triage::sanitize_desktop_triage_receipt(
                    &req.stage_id,
                    &req.receipt,
                ),
            };
            validate_next_step(&safe)?;
            return self.post(paths::NEXT_STEP, &safe, None).await;
        }
        validate_next_step(req)?;
        self.post(paths::NEXT_STEP, req, None).await
    }

    /// `POST /v1/workflows/respond`: answers an `await_human` wait. The answer text is sent
    /// here and nowhere else.
    pub async fn respond(&self, req: &RespondRequest) -> BrainResult<NextStepResponse> {
        validate_respond(req)?;
        self.post(paths::RESPOND, req, None).await
    }

    /// `POST /v1/workflows/events`: the run's events after `after_seq` (ids and codes only).
    pub async fn run_events(&self, req: &RunEventsRequest) -> BrainResult<RunEventsResponse> {
        self.post(paths::EVENTS, req, None).await
    }

    /// `POST /v1/workflows/active`: the seat's unfinished root runs (no tokens).
    pub async fn active_runs(&self, req: &ActiveRunsRequest) -> BrainResult<ActiveRunsResponse> {
        self.post(paths::ACTIVE, req, None).await
    }

    /// `POST /v1/workflows/cancel`: ends a root or a child run (`halt: cancelled`). Idempotent: a
    /// run that already ended answers with how it ended.
    pub async fn cancel_run(&self, req: &CancelRunRequest) -> BrainResult<NextStepResponse> {
        self.post(paths::CANCEL, req, None).await
    }

    /// `POST /v1/workflows/evaluate`.
    pub async fn evaluate(&self, req: &EvaluateRequest) -> BrainResult<EvaluateResponse> {
        validate_evaluate(req)?;
        self.post(paths::EVALUATE, req, None).await
    }

    /// `GET /v1/lite/workflows/catalog` (or `GET /v1/workflows/catalog` for Full), using the
    /// same bearer + DPoP + protocol/capability headers as start and optional `If-None-Match`.
    pub async fn workflow_catalog(&self, etag: Option<&str>) -> BrainResult<(Route, CatalogFetch)> {
        let route = self.route().await?;
        let fetch = self.workflow_catalog_on(route, etag).await?;
        Ok((route, fetch))
    }

    /// Fetches the catalog on `route`'s path.
    pub async fn workflow_catalog_on(
        &self,
        route: Route,
        etag: Option<&str>,
    ) -> BrainResult<CatalogFetch> {
        self.require_consent()?;
        let path = route.catalog_path();
        let bearer = self.bearer().await?;
        match self.get_catalog_once(path, etag, &bearer).await {
            Err(e) if e.is_unauthorized() => {
                let Some(Bearer::Managed(auth)) = &self.bearer else {
                    return Err(e);
                };
                match auth.after_unauthorized(bearer.as_str()).await {
                    Ok(Some(fresh))
                        if is_routed(path)
                            && free_seat(fresh.as_str()) != free_seat(bearer.as_str()) =>
                    {
                        Err(e)
                    }
                    Ok(Some(fresh)) => self.get_catalog_once(path, etag, &fresh).await,
                    Ok(None) => Err(e),
                    Err(re) => {
                        tracing::debug!(code = %re.stable_code(), "seat refresh after 401 failed");
                        Err(e)
                    }
                }
            }
            other => other,
        }
    }

    async fn get_catalog_once(
        &self,
        path: &'static str,
        etag: Option<&str>,
        bearer: &Zeroizing<String>,
    ) -> BrainResult<CatalogFetch> {
        let proof = self
            .device
            .sign_dpop("GET", path, bearer.as_str(), now_ms(), None)?;
        let auth_line = zeroize::Zeroizing::new(["Bearer ", bearer.as_str()].concat());
        let mut auth = HeaderValue::from_str(auth_line.as_str()).map_err(|_| {
            BrainClientError::Invalid("seat sign-in value is not a valid header".into())
        })?;
        auth.set_sensitive(true);
        let dpop = dpop_header(&proof);
        let mut req = self
            .http
            .get(format!("{}{}", self.base_url, path))
            .header(AUTHORIZATION, auth)
            .header(DPOP_HEADER, dpop)
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION_V2)
            .header(CLIENT_CAPABILITIES_HEADER, HEADER_CLIENT_CAPABILITIES);
        if let Some(tag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(v) = HeaderValue::from_str(tag) {
                req = req.header(IF_NONE_MATCH, v);
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(CatalogFetch::NotModified);
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(CatalogFetch::NotSupported);
        }
        let resp_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .map(str::to_owned);
        let bytes = read_bounded(resp, MAX_RESPONSE_BYTES).await?;
        if status.is_success() {
            let catalog: WorkflowCatalogResponse = serde_json::from_slice(&bytes)
                .map_err(|e| BrainClientError::Protocol(format!("{path}: {e}")))?;
            validate_catalog(&catalog)?;
            return Ok(CatalogFetch::Updated {
                catalog,
                etag: resp_etag,
            });
        }
        Err(api_error(status.as_u16(), &bytes))
    }

    async fn bearer(&self) -> BrainResult<Arc<Zeroizing<String>>> {
        match &self.bearer {
            None => Err(BrainClientError::NotSignedIn),
            Some(Bearer::Static(b)) => Ok(b.clone()),
            Some(Bearer::Managed(a)) => a.bearer().await.map(Arc::new),
        }
    }

    async fn post<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: &'static str,
        body: &Req,
        authorizer: Option<String>,
    ) -> BrainResult<Resp> {
        self.post_with_caps(path, body, authorizer, None).await
    }

    async fn post_with_caps<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        path: &'static str,
        body: &Req,
        authorizer: Option<String>,
        explicit_start_caps: Option<&str>,
    ) -> BrainResult<Resp> {
        self.require_consent()?;
        let bearer = self.bearer().await?;
        let payload =
            serde_json::to_vec(body).map_err(|e| BrainClientError::Invalid(e.to_string()))?;
        if payload.len() > limits::MAX_BODY_BYTES {
            return Err(BrainClientError::Invalid(format!(
                "request body exceeds {} bytes",
                limits::MAX_BODY_BYTES
            )));
        }
        match self
            .post_once(
                path,
                &payload,
                &bearer,
                authorizer.as_deref(),
                explicit_start_caps,
            )
            .await
        {
            Err(e) if e.is_unauthorized() => {
                let Some(Bearer::Managed(auth)) = &self.bearer else {
                    return Err(e);
                };
                // The seat may have expired server-side: refresh once and retry with a fresh
                // proof. A failed refresh reports the original rejection.
                match auth.after_unauthorized(bearer.as_str()).await {
                    // The refreshed seat moved between free and paid: the edge router would
                    // send this start or registration to the other engine than the one the
                    // path was chosen for. The caller picks the path again.
                    Ok(Some(fresh))
                        if is_routed(path)
                            && free_seat(fresh.as_str()) != free_seat(bearer.as_str()) =>
                    {
                        Err(e)
                    }
                    Ok(Some(fresh)) => {
                        self.post_once(
                            path,
                            &payload,
                            &fresh,
                            authorizer.as_deref(),
                            explicit_start_caps,
                        )
                        .await
                    }
                    Ok(None) => Err(e),
                    Err(re) => {
                        tracing::debug!(code = %re.stable_code(), "seat refresh after 401 failed");
                        Err(e)
                    }
                }
            }
            other => other,
        }
    }

    async fn post_once<Resp: DeserializeOwned>(
        &self,
        path: &'static str,
        payload: &[u8],
        bearer: &Zeroizing<String>,
        authorizer: Option<&str>,
        explicit_start_caps: Option<&str>,
    ) -> BrainResult<Resp> {
        let proof = self
            .device
            .sign_dpop("POST", path, bearer.as_str(), now_ms(), None)?;
        let auth_line = zeroize::Zeroizing::new(["Bearer ", bearer.as_str()].concat());
        let mut auth = HeaderValue::from_str(auth_line.as_str()).map_err(|_| {
            BrainClientError::Invalid("seat sign-in value is not a valid header".into())
        })?;
        auth.set_sensitive(true);
        let dpop = dpop_header(&proof);
        let mut req = self
            .http
            .post(format!("{}{}", self.base_url, path))
            .header(AUTHORIZATION, auth)
            .header(DPOP_HEADER, dpop)
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .body(payload.to_vec());
        if let Some(a) = authorizer {
            let mut v = HeaderValue::from_str(a).map_err(|_| {
                BrainClientError::Invalid("authorizer proof is not a valid header".into())
            })?;
            v.set_sensitive(true);
            req = req.header(DPOP_AUTHORIZER_HEADER, v);
        }
        if path == paths::START || path == paths::LITE_START {
            // Ask for protocol v2 and advertise client capabilities in headers: a v1-only
            // server ignores unknown headers whereas it rejects unknown start-body fields
            // (Lite serves v2 only). When the start body already lists explicit capabilities
            // (such as devruns or requirements, which intentionally omit `reads_stages`),
            // mirror that exact list so the header never advertises an unsupported capability.
            let caps = explicit_start_caps.unwrap_or(HEADER_CLIENT_CAPABILITIES);
            req = req
                .header(PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION_V2)
                .header(CLIENT_CAPABILITIES_HEADER, caps);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?;
        let status = resp.status();
        let bytes = read_bounded(resp, MAX_RESPONSE_BYTES).await?;
        if status.is_success() {
            return serde_json::from_slice(&bytes)
                .map_err(|e| BrainClientError::Protocol(format!("{path}: {e}")));
        }
        Err(api_error(status.as_u16(), &bytes))
    }
}

/// A seat request other than the v1 `POST`s: any method, an optional query string and an
/// optional JSON body. The DPoP proof covers the method and the path without the query, as
/// the gateway expects. `timeout` overrides the client's per-request limit (long-polls).
#[derive(Debug, Clone, Copy)]
pub(crate) struct SeatRequest<'a> {
    pub method: &'static str,
    pub path: &'static str,
    pub query: &'a str,
    pub timeout: Option<Duration>,
}

impl RemoteWorkflowBrain {
    /// Sends one seat request and decodes the JSON answer. A `401` is retried once after a
    /// silent seat refresh, exactly like [`Self::post`]. Neither the bearer nor the proof is
    /// ever logged.
    pub(crate) async fn seat_json<Resp: DeserializeOwned>(
        &self,
        req: SeatRequest<'_>,
        body: Option<&Value>,
    ) -> BrainResult<Resp> {
        self.require_consent()?;
        let bearer = self.bearer().await?;
        if !self.seat_is_pinned_one(&bearer) {
            return Err(BrainClientError::Cancelled);
        }
        // `Value`'s `Display` is its compact JSON encoding: the same bytes as `to_vec`.
        let payload = body.map(|b| b.to_string().into_bytes());
        match self.seat_once(req, payload.as_deref(), &bearer).await {
            Err(e) if e.is_unauthorized() => {
                let Some(Bearer::Managed(auth)) = &self.bearer else {
                    return Err(e);
                };
                match auth.after_unauthorized(bearer.as_str()).await {
                    // The request was made for one seat (an events request carries that
                    // seat's cursor): it is never sent again as another seat.
                    Ok(Some(fresh))
                        if !self.seat_is_pinned_one(&fresh)
                            || crate::github_app::seat_key(&self.base_url, &bearer)
                                != crate::github_app::seat_key(&self.base_url, &fresh) =>
                    {
                        Err(BrainClientError::Cancelled)
                    }
                    Ok(Some(fresh)) => self.seat_once(req, payload.as_deref(), &fresh).await,
                    Ok(None) => Err(e),
                    Err(BrainClientError::Cancelled) => Err(BrainClientError::Cancelled),
                    Err(re) => {
                        tracing::debug!(code = %re.stable_code(), "seat refresh after 401 failed");
                        Err(e)
                    }
                }
            }
            other => other,
        }
    }

    async fn seat_once<Resp: DeserializeOwned>(
        &self,
        req: SeatRequest<'_>,
        payload: Option<&[u8]>,
        bearer: &Zeroizing<String>,
    ) -> BrainResult<Resp> {
        let proof = self
            .device
            .sign_dpop(req.method, req.path, bearer.as_str(), now_ms(), None)?;
        let auth_line = zeroize::Zeroizing::new(["Bearer ", bearer.as_str()].concat());
        let mut auth = HeaderValue::from_str(auth_line.as_str()).map_err(|_| {
            BrainClientError::Invalid("seat sign-in value is not a valid header".into())
        })?;
        auth.set_sensitive(true);
        let dpop = dpop_header(&proof);
        let method = reqwest::Method::from_bytes(req.method.as_bytes())
            .map_err(|_| BrainClientError::Invalid("unsupported method".into()))?;
        let mut url = format!("{}{}", self.base_url, req.path);
        if !req.query.is_empty() {
            url.push('?');
            url.push_str(req.query);
        }
        let mut builder = self
            .http
            .request(method, url)
            .header(AUTHORIZATION, auth)
            .header(DPOP_HEADER, dpop)
            .header(ACCEPT, HeaderValue::from_static("application/json"));
        if let Some(t) = req.timeout {
            builder = builder.timeout(t);
        }
        if let Some(p) = payload {
            builder = builder
                .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
                .body(p.to_vec());
        }
        let resp = builder
            .send()
            .await
            .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?;
        let status = resp.status();
        let bytes = read_bounded(resp, MAX_RESPONSE_BYTES).await?;
        if status.is_success() {
            return serde_json::from_slice(&bytes)
                .map_err(|e| BrainClientError::Protocol(format!("{}: {e}", req.path)));
        }
        Err(api_error(status.as_u16(), &bytes))
    }
}

/// A DPoP proof as a sensitive header value. `DeviceIdentity::sign_claims` joins two URL-safe
/// Base64 strings with `.`, and every one of those characters is allowed in a header.
fn dpop_header(proof: &str) -> HeaderValue {
    let mut v = HeaderValue::from_str(proof).expect("a DPoP proof is URL-safe Base64 and `.`");
    v.set_sensitive(true);
    v
}

/// The paths whose engine the seat's tier picks (see [`Route`]).
fn is_routed(path: &str) -> bool {
    [
        paths::START,
        paths::LITE_START,
        paths::REGISTER_DEVICE,
        paths::LITE_REGISTER_DEVICE,
        paths::CATALOG,
        paths::LITE_CATALOG,
    ]
    .contains(&path)
}

fn validate_catalog(catalog: &WorkflowCatalogResponse) -> BrainResult<()> {
    let mut seen = std::collections::HashSet::with_capacity(catalog.workflows.len());
    for entry in &catalog.workflows {
        if !crate::driver::is_wire_id(&entry.id) {
            return Err(BrainClientError::Protocol(format!(
                "catalog entry has invalid workflow_id `{}`",
                clip(&entry.id, 64)
            )));
        }
        if !seen.insert(entry.id.as_str()) {
            return Err(BrainClientError::Protocol(format!(
                "catalog contains duplicate workflow_id `{}`",
                clip(&entry.id, 64)
            )));
        }
    }
    Ok(())
}

/// Whether `bearer` is a free seat, as the edge router reads it (`None` when it can't tell).
fn free_seat(bearer: &str) -> Option<bool> {
    unverified_seat_tier(bearer).map(|t| t == crate::protocol::SeatTier::Free)
}

pub(crate) fn transport_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "request timed out".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        // `without_url` keeps hosts/paths out of the message; no headers are ever included.
        let mut msg = String::from("request failed");
        if let Some(status) = e.status() {
            msg.push_str(&format!(" ({status})"));
        }
        msg
    }
}

pub(crate) async fn read_bounded(mut resp: reqwest::Response, max: usize) -> BrainResult<Vec<u8>> {
    if resp.content_length().is_some_and(|n| n > max as u64) {
        return Err(BrainClientError::Protocol("response too large".into()));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| BrainClientError::Transport(transport_reason(&e)))?
    {
        if out.len() + chunk.len() > max {
            return Err(BrainClientError::Protocol("response too large".into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(crate) fn api_error(status: u16, bytes: &[u8]) -> BrainClientError {
    match serde_json::from_slice::<ApiErrorBody>(bytes) {
        Ok(body) => BrainClientError::Api {
            status,
            code: Some(body.code),
            message: clip(&body.message, 300),
            retry_after_ms: body.retry_after_ms,
        },
        // The identity portal answers `{ "error": "<closed code>" }`: keep the code only.
        Err(_) => BrainClientError::Api {
            status,
            code: None,
            message: closed_error_code(bytes).unwrap_or_else(|| format!("HTTP {status}")),
            retry_after_ms: None,
        },
    }
}

/// A short snake_case `error` code from a JSON body, never free text.
fn closed_error_code(bytes: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Body {
        error: String,
    }
    let code = serde_json::from_slice::<Body>(bytes).ok()?.error;
    (!code.is_empty()
        && code.len() <= 64
        && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
    .then_some(code)
}

fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn is_closed_id_token(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_question_fingerprint(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("q-") else {
        return false;
    };
    (8..=78).contains(&hex.len())
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_issue_context(
    workflow_id: &str,
    issue: &crate::protocol::IssueContext,
) -> BrainResult<()> {
    if issue.title != crate::protocol::WIRE_REQUEST_TITLE {
        return Err(BrainClientError::Invalid(format!(
            "desktop start issue title must be `{}` (request text stays on this computer)",
            crate::protocol::WIRE_REQUEST_TITLE
        )));
    }
    if !issue.summary.is_empty() {
        return Err(BrainClientError::Invalid(
            "desktop start issue summary must be empty (request text stays on this computer)"
                .into(),
        ));
    }
    let labels_ok = if workflow_id == crate::triage::DESKTOP_TRIAGE_WORKFLOW_ID {
        issue.labels.len() <= limits::MAX_LABELS
            && issue
                .labels
                .iter()
                .all(|l| crate::triage::allow_tamma_label(l).is_some())
    } else {
        let allowed_labels = crate::devruns::allowed_labels(&issue.labels);
        issue.labels.len() <= limits::MAX_LABELS
            && issue.labels.len() == allowed_labels.len()
            && issue
                .labels
                .iter()
                .all(|l| allowed_labels.iter().any(|a| a == l))
    };
    if !labels_ok {
        return Err(BrainClientError::Invalid(
            "desktop start labels must be closed kind/bug/revision labels only".into(),
        ));
    }
    if issue.language.is_some() {
        return Err(BrainClientError::Invalid(
            "desktop start issue language must be omitted".into(),
        ));
    }
    Ok(())
}

/// Validates every field of a [`StepReceipt`] against the Desktop outgoing allowlist.
pub fn validate_receipt(r: &crate::protocol::StepReceipt) -> BrainResult<()> {
    if r.documents.len() > limits::MAX_DOCUMENTS {
        return Err(BrainClientError::Invalid(format!(
            "receipt may carry at most {} documents",
            limits::MAX_DOCUMENTS
        )));
    }
    for doc in &r.documents {
        if !is_valid_sha256_hex(&doc.sha256)
            || !crate::protocol::is_allowed_document_label(&doc.summary)
        {
            return Err(BrainClientError::Invalid(
                "receipt document must carry a 64-hex sha256 and a closed label only".into(),
            ));
        }
    }
    if r.child_summaries.len() > limits::MAX_CHILD_SUMMARIES {
        return Err(BrainClientError::Invalid(format!(
            "receipt may carry at most {} child summaries",
            limits::MAX_CHILD_SUMMARIES
        )));
    }
    for child in &r.child_summaries {
        if !is_closed_id_token(&child.child_run_id, limits::MAX_ID_CHARS)
            || child
                .summary_id
                .as_deref()
                .is_some_and(|id| !is_closed_id_token(id, limits::MAX_ID_CHARS))
            || child.completion_proof.is_empty()
            || child.completion_proof.len() > 4096
            || child
                .completion_proof
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return Err(BrainClientError::Invalid(
                "child_summaries must carry only closed ids and opaque completion proofs".into(),
            ));
        }
    }
    if let Some(action_key) = r.action_key.as_deref() {
        if !crate::protocol::is_delivery_action(action_key) {
            return Err(BrainClientError::Invalid(format!(
                "receipt action_key `{action_key}` is not an allowed delivery action"
            )));
        }
    }
    if let Some(req_rec) = r.requirements.as_ref() {
        // `new_questions` is `Option<bool>` (closed boolean); only `questions` carries question
        // payloads and must be restricted to `q-<hex>` fingerprints + `"option N"`.
        if let Some(questions) = req_rec.questions.as_deref() {
            if questions.len() > 5 {
                return Err(BrainClientError::Invalid(
                    "requirements receipt may carry at most 5 questions".into(),
                ));
            }
            for q in questions {
                let id_ok = q.id.as_deref().is_none_or(|id| is_closed_id_token(id, 32));
                let text_ok = is_valid_question_fingerprint(&q.text);
                let opts_ok = q.options.len() <= 5
                    && q.options
                        .iter()
                        .enumerate()
                        .all(|(i, o)| *o == format!("option {}", i + 1));
                if !id_ok || !text_ok || !opts_ok {
                    return Err(BrainClientError::Invalid(
                        "requirements questions must carry only q-<hex> fingerprints and numbered options".into(),
                    ));
                }
            }
        }
    }
    if let Some(triage) = r.triage.as_ref() {
        let sanitized = triage.sanitize();
        if sanitized.as_ref() != Some(triage) {
            return Err(BrainClientError::Invalid(
                "triage receipt contains values outside the closed allowlist".into(),
            ));
        }
    }
    if let Some(result) = r.result.as_deref() {
        if !crate::protocol::is_valid_receipt_result(result) {
            return Err(BrainClientError::Invalid(format!(
                "invalid receipt result `{result}`"
            )));
        }
    }
    if r.report.len() > crate::protocol::MAX_REPORT_FIELDS
        || r.report
            .iter()
            .any(|(k, v)| !crate::protocol::is_valid_report_key(k) || !v.is_valid())
    {
        return Err(BrainClientError::Invalid(
            "receipt report must carry only closed scalar values".into(),
        ));
    }
    if r.hashes.len() > 4
        || r.hashes
            .iter()
            .any(|(k, v)| !crate::protocol::is_valid_report_key(k) || !is_valid_sha256_hex(v))
    {
        return Err(BrainClientError::Invalid(
            "receipt hashes must carry at most 4 closed keys with 64-hex sha256 values".into(),
        ));
    }
    if let Some(items) = r.items.as_deref() {
        let require_contiguous = r.child_summaries.is_empty();
        crate::protocol::validate_outbound_items(items, require_contiguous)
            .map_err(BrainClientError::Invalid)?;
    }
    if let Some(calls) = r.calls.as_deref() {
        crate::protocol::validate_outbound_calls(calls).map_err(BrainClientError::Invalid)?;
    }
    if let Some(votes) = r.votes {
        crate::protocol::validate_outbound_votes(votes, r.result.as_deref())
            .map_err(BrainClientError::Invalid)?;
    }
    if let Some(reason) = r.reason_code.as_deref() {
        if !crate::protocol::is_valid_receipt_result(reason) {
            return Err(BrainClientError::Invalid(format!(
                "invalid receipt reason_code `{reason}`"
            )));
        }
    }
    if let Some(filed) = r.filed_issue.as_ref() {
        if filed.url.is_some() {
            return Err(BrainClientError::Invalid(
                "filed_issue.url must stay on this computer".into(),
            ));
        }
        if !filed.is_valid() {
            return Err(BrainClientError::Invalid(
                "filed_issue has an invalid number or doc_location".into(),
            ));
        }
    }
    if let Some(issues) = r.review_issues.as_deref() {
        if issues.len() > 32 || issues.iter().any(|i| !i.is_closed_wire()) {
            return Err(BrainClientError::Invalid(
                "review_issues must carry only opaque finding ids and closed severity/category"
                    .into(),
            ));
        }
    }
    if let Some(notes) = r.notes.as_deref() {
        let ok = notes
            .split("; ")
            .all(|seg| crate::protocol::receipt_reason(seg).is_some());
        if !ok {
            return Err(BrainClientError::Invalid(
                "receipt notes must carry only closed reason codes".into(),
            ));
        }
    }
    if r.debug.as_ref().is_some_and(|d| !d.is_closed())
        || r.coding.as_ref().is_some_and(|c| !c.is_closed())
    {
        return Err(BrainClientError::Invalid(
            "the receipt carries a value outside the cell's closed set".into(),
        ));
    }
    Ok(())
}

/// Central outgoing allowlist gate for `POST /v1/workflows/next-step`. Refuses any
/// disallowed field or free text before the request leaves this machine.
pub fn validate_next_step(req: &NextStepRequest) -> BrainResult<()> {
    if !is_closed_id_token(&req.stage_id, limits::MAX_ID_CHARS) {
        return Err(BrainClientError::Invalid(
            "stage_id must be a closed identifier".into(),
        ));
    }
    validate_receipt(&req.receipt)
}

/// Central outgoing allowlist gate for `POST /v1/workflows/evaluate`. Refuses any user issue
/// text or disallowed receipt field before leaving this machine.
pub fn validate_evaluate(req: &EvaluateRequest) -> BrainResult<()> {
    if let Some(issue) = req.issue.as_ref() {
        validate_issue_context("", issue)?;
    }
    if let Some(receipt) = req.receipt.as_ref() {
        validate_receipt(receipt)?;
    }
    Ok(())
}

/// Client-side pre-validation and outgoing allowlist gate for `respond`.
pub fn validate_respond(req: &RespondRequest) -> BrainResult<()> {
    let id_ok = |v: &Option<String>| {
        v.as_deref()
            .is_none_or(|s| is_closed_id_token(s, limits::MAX_ID_CHARS))
    };
    if !id_ok(&req.wait_id) || !id_ok(&req.choice) || !id_ok(&req.client_request_id) {
        return Err(BrainClientError::Invalid(format!(
            "wait_id, choice and client_request_id must be closed identifiers (1-{} of A-Za-z0-9._:-)",
            limits::MAX_ID_CHARS
        )));
    }
    if let Some(a) = req.answer.as_deref() {
        if !crate::protocol::is_digest_answer_ref(a)
            || req.answered_by == Some(crate::protocol::AnsweredBy::User)
        {
            return Err(BrainClientError::Invalid(
                "wait answer text must stay on this computer (only closed digest references are allowed for automated devrun answers)".into(),
            ));
        }
    }
    if let Some(reason) = req.reason_code.as_deref() {
        if !crate::protocol::is_valid_receipt_result(reason) {
            return Err(BrainClientError::Invalid(format!(
                "invalid respond reason_code `{reason}`"
            )));
        }
        if req.choice.is_some() || req.answer.is_some() || req.resume_state.is_some() {
            return Err(BrainClientError::Invalid(
                "answer_not_shown respond cannot carry choice, answer, or resume_state".into(),
            ));
        }
        if req.wait_id.is_none() || req.answered_by != Some(crate::protocol::AnsweredBy::Auto) {
            return Err(BrainClientError::Invalid(
                "answer_not_shown respond needs wait_id and answered_by: auto".into(),
            ));
        }
        return Ok(());
    }
    if req.resume_state.is_none() && (req.wait_id.is_none() || req.choice.is_none()) {
        return Err(BrainClientError::Invalid(
            "answering a wait needs its wait_id and a choice".into(),
        ));
    }
    Ok(())
}

pub fn validate_start(req: &StartRunRequest) -> BrainResult<()> {
    let id_ok = |s: &str| {
        !s.is_empty()
            && s.len() <= limits::MAX_ID_CHARS
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    };
    if !id_ok(&req.workflow_id) {
        return Err(BrainClientError::Invalid(
            "workflow_id must be a server-side playbook id (1-128 of A-Z a-z 0-9 - _ . :)".into(),
        ));
    }
    // A follow-up names its parent run and issue, and starts with the run id the parent handed
    // out (`<run_id>.follow-up.<issue_number>`), so a second start replays the first.
    if let Some(f) = &req.follow_up_of {
        let expected = format!("{}.follow-up.{}", f.run_id, f.issue_number);
        if !id_ok(&f.run_id)
            || f.issue_number == 0
            || req.client_request_id.as_deref() != Some(expected.as_str())
        {
            return Err(BrainClientError::Invalid(
                "a follow-up starts with the run id its parent handed out".into(),
            ));
        }
    }
    if req.inputs.len() > crate::protocol::MAX_REPORT_FIELDS
        || req
            .inputs
            .iter()
            .any(|(k, v)| !crate::protocol::is_valid_report_key(k) || !v.is_valid())
    {
        return Err(BrainClientError::Invalid(format!(
            "inputs may contain at most {} closed scalar entries (never free text)",
            crate::protocol::MAX_REPORT_FIELDS
        )));
    }
    if let Some(ver) = req.protocol_version.as_deref() {
        if ver != crate::protocol::PROTOCOL_VERSION && ver != PROTOCOL_VERSION_V2 {
            return Err(BrainClientError::Invalid(format!(
                "unsupported protocol_version `{ver}`"
            )));
        }
    }
    if let Some(caps) = req.capabilities.as_deref() {
        const KNOWN_CAPABILITIES: &[&str] = &[
            crate::protocol::CAPABILITY_FILE_ISSUE,
            crate::protocol::CAPABILITY_OPTIONAL_MAX_TURNS,
            crate::protocol::CAPABILITY_READS_STAGES,
            crate::protocol::CAPABILITY_FOR_EACH,
            crate::protocol::CAPABILITY_CALLS_AND_FILL,
            crate::protocol::CAPABILITY_SEATS,
            crate::protocol::CAPABILITY_STAGE_PROMPTS,
            crate::protocol::CAPABILITY_SETTLE_CHOICES,
            crate::protocol::CAPABILITY_PRIVATE_RUN_SCRATCH,
        ];
        if caps.len() > 32
            || caps
                .iter()
                .any(|c| !KNOWN_CAPABILITIES.contains(&c.as_str()))
        {
            return Err(BrainClientError::Invalid(
                "start capabilities must contain only known closed capability tokens".into(),
            ));
        }
    }
    validate_issue_context(&req.workflow_id, &req.issue)?;
    if let Some(cid) = &req.client_request_id {
        if !is_closed_id_token(cid, 128) {
            return Err(BrainClientError::Invalid(
                "client_request_id must be a closed identifier (1-128 of A-Za-z0-9._:-)".into(),
            ));
        }
    }
    if let Some(ctx) = &req.run_context {
        let ctx_id_ok = |s: &str| is_closed_id_token(s, limits::MAX_RUN_CONTEXT_FIELD_CHARS);
        if !ctx.is_bounded()
            || !ctx_id_ok(&ctx.device_id)
            || !ctx_id_ok(&ctx.thread_id)
            || ctx.project_id.as_deref().is_some_and(|s| !ctx_id_ok(s))
            || ctx.request_id.as_deref().is_some_and(|s| !ctx_id_ok(s))
        {
            return Err(BrainClientError::Invalid(format!(
                "run_context fields must be closed identifiers (1-{} of A-Za-z0-9._:-)",
                limits::MAX_RUN_CONTEXT_FIELD_CHARS
            )));
        }
        if req.protocol_version.as_deref() != Some(PROTOCOL_VERSION_V2) {
            return Err(BrainClientError::Invalid(
                "a run_context needs protocol_version v2".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_signed_proof_is_a_valid_sensitive_header() {
        let dir = tempfile::tempdir().unwrap();
        let id = DeviceIdentity::load_or_create(
            dir.path(),
            &*crate::seat_vault::MemorySeatVault::for_dir(dir.path()),
        )
        .unwrap();
        for i in 0..64u64 {
            let bearer = format!("seat-{i}");
            let proof = id.sign_dpop("post", "/v1/runs", &bearer, i, None).unwrap();
            let header = dpop_header(&proof);
            assert!(header.is_sensitive());
            assert_eq!(header.to_str().unwrap(), proof);
        }
    }

    #[test]
    fn brain_urls_require_tls_except_loopback() {
        assert_eq!(
            validate_brain_url("https://brain.tamma.dev/", false).unwrap(),
            "https://brain.tamma.dev"
        );
        assert_eq!(
            validate_brain_url("http://127.0.0.1:8080", false).unwrap(),
            "http://127.0.0.1:8080"
        );
        assert!(validate_brain_url("http://localhost:9", false).is_ok());
        assert!(validate_brain_url("http://[::1]:9", false).is_ok());
        assert!(validate_brain_url("http://brain.example.com", false).is_err());
        assert!(validate_brain_url("http://brain.example.com", true).is_ok());
        assert!(validate_brain_url("ftp://brain.example.com", false).is_err());
        assert!(validate_brain_url("https://u:p@brain.example.com", false).is_err());
        assert!(validate_brain_url("https://brain.example.com/x", false).is_err());
        assert!(validate_brain_url("https://brain.example.com/?q=1", false).is_err());
        assert!(validate_brain_url("", false).is_err());
    }

    #[test]
    fn api_errors_preserve_code_status_and_retry() {
        let e = api_error(
            503,
            br#"{"code":"CELL.UNAVAILABLE","message":"cell offline","retry_after_ms":250}"#,
        );
        assert_eq!(e.stable_code(), "CELL.UNAVAILABLE");
        assert_eq!(e.http_status(), Some(503));
        assert_eq!(e.retry_after_ms(), Some(250));
        assert!(e.is_transient());
        let e = api_error(401, b"not json");
        assert_eq!(e.stable_code(), "BRAIN.UNAUTHORIZED");
        assert!(e.is_unauthorized());
    }

    #[tokio::test]
    async fn read_bounded_accepts_up_to_4_mib_and_rejects_oversized_responses() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        async fn serve_bytes(len: usize) -> reqwest::Response {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 512];
                let _ = sock.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                );
                sock.write_all(header.as_bytes()).await.unwrap();
                let chunk = vec![b'a'; 64 * 1024];
                let mut left = len;
                while left > 0 {
                    let n = left.min(chunk.len());
                    if sock.write_all(&chunk[..n]).await.is_err() {
                        break;
                    }
                    left -= n;
                }
            });
            reqwest::Client::new()
                .get(format!("http://{addr}/"))
                .send()
                .await
                .unwrap()
        }

        // Above the old 1 MiB cap and above 2 MiB (e.g., 8-child fan-out with compiled prompts).
        let medium = 2 * 1024 * 1024 + 512 * 1024;
        let ok = read_bounded(serve_bytes(medium).await, MAX_RESPONSE_BYTES)
            .await
            .expect("2.5 MiB Brain response must fit under 4 MiB limit");
        assert_eq!(ok.len(), medium);

        // Exact 4 MiB cap succeeds; 4 MiB + 1 byte fails closed as Protocol error.
        let exact = read_bounded(serve_bytes(MAX_RESPONSE_BYTES).await, MAX_RESPONSE_BYTES)
            .await
            .expect("exact 4 MiB response must be accepted");
        assert_eq!(exact.len(), MAX_RESPONSE_BYTES);

        let err = read_bounded(
            serve_bytes(MAX_RESPONSE_BYTES + 1).await,
            MAX_RESPONSE_BYTES,
        )
        .await
        .expect_err("response above 4 MiB must be rejected");
        assert!(matches!(err, BrainClientError::Protocol(_)), "{err:?}");
    }
}

#[cfg(test)]
#[path = "../tests/unit/request_encoding.rs"]
mod request_encoding;
