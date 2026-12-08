//! Browser sign-in (OAuth 2.1 with PKCE and dynamic client registration) for an added remote
//! MCP server, reusing Juice's sign-in (`juice::oauth`) with the endpoints held to the
//! server's own host and the issuer it names. The tokens go to a [`TokenStore`] (the OS
//! credential store in the daemon), never to SQLite, a log or an event.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::BearerSource;
use crate::http::{now_epoch_secs, HttpTransport};
use crate::juice::oauth::{self, EndpointHosts, TokenReply, Tokens};
pub use crate::juice::SignInError;

/// Refresh a token this many seconds before it expires.
const REFRESH_MARGIN_SECS: u64 = 60;

/// A finished sign-in. `Debug` never prints the tokens.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSignIn {
    pub client_id: String,
    pub token_endpoint: String,
    /// The hosts the token endpoint may be on.
    pub hosts: Vec<String>,
    /// The MCP server's address (the `resource` the tokens are for).
    pub resource: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for StoredSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredSignIn")
            .field("hosts", &self.hosts)
            .field("refresh", &self.refresh_token.is_some())
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl StoredSignIn {
    fn from_tokens(
        tokens: Tokens,
        client_id: &str,
        token_endpoint: &str,
        hosts: &[String],
        resource: &str,
    ) -> Self {
        Self {
            client_id: client_id.to_owned(),
            token_endpoint: token_endpoint.to_owned(),
            hosts: hosts.to_vec(),
            resource: resource.to_owned(),
            expires_at: tokens
                .expires_in
                .map(|s| now_epoch_secs().saturating_add(s)),
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
        }
    }
}

/// Where one server's sign-in is kept.
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredSignIn>, SignInError>;
    fn save(&self, sign_in: &StoredSignIn) -> Result<(), SignInError>;
    fn clear(&self) -> Result<(), SignInError>;
}

/// How a browser sign-in is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "error")]
pub enum SignInPhase {
    Waiting,
    Done,
    Failed(SignInError),
}

/// A browser sign-in in progress: open [`Self::url`]; it finishes in the background.
#[derive(Debug, Clone)]
pub struct PendingSignIn {
    pub url: String,
    cancel: Arc<AtomicBool>,
    phase: Arc<Mutex<SignInPhase>>,
}

impl PendingSignIn {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn phase(&self) -> SignInPhase {
        *self.phase.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Starts a browser sign-in for the MCP server at `mcp_url` (HTTPS only). The tokens are saved
/// to `store` when the person finishes within `window`.
pub fn start(
    transport: Arc<dyn HttpTransport>,
    mcp_url: &str,
    store: Arc<dyn TokenStore>,
    window: Duration,
) -> Result<PendingSignIn, SignInError> {
    let server = oauth::discover_for(transport.as_ref(), mcp_url, true)?;
    let hosts = match &server.hosts {
        EndpointHosts::Exact(h) => h.clone(),
        EndpointHosts::Juice => return Err(SignInError::NotSupported),
    };
    let (loopback, redirect) = oauth::bind_loopback().map_err(|_| SignInError::NotSupported)?;
    let client_id = oauth::register(transport.as_ref(), &server, &redirect)?;
    let verifier = oauth::random_token();
    let state = oauth::random_token();
    let url = oauth::authorize_url(&server, &client_id, &redirect, &verifier, &state, mcp_url)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let phase = Arc::new(Mutex::new(SignInPhase::Waiting));
    let pending = PendingSignIn {
        url,
        cancel: cancel.clone(),
        phase: phase.clone(),
    };
    let resource = mcp_url.to_owned();
    let deadline = Instant::now() + window;
    std::thread::Builder::new()
        .name("tamma-mcp-sign-in".into())
        .spawn(move || {
            let result = oauth::wait_for_code(loopback, deadline, &cancel, &state, &server)
                .and_then(|code| {
                    match oauth::exchange(
                        transport.as_ref(),
                        &server,
                        &client_id,
                        &code,
                        &verifier,
                        &redirect,
                        &resource,
                    ) {
                        TokenReply::Tokens(tokens) => Ok(tokens),
                        TokenReply::Refused | TokenReply::Failed => Err(SignInError::Exchange),
                    }
                })
                .and_then(|tokens| {
                    store.save(&StoredSignIn::from_tokens(
                        tokens,
                        &client_id,
                        &server.token_endpoint,
                        &hosts,
                        &resource,
                    ))
                });
            *phase.lock().unwrap_or_else(|p| p.into_inner()) = match result {
                Ok(()) => SignInPhase::Done,
                Err(e) => SignInPhase::Failed(e),
            };
        })
        .map_err(|_| SignInError::NotSupported)?;
    Ok(pending)
}

/// The bearer token of a stored sign-in, refreshed when it is about to expire or the server
/// refused it.
pub struct OAuthBearer {
    transport: Arc<dyn HttpTransport>,
    store: Arc<dyn TokenStore>,
    refreshing: Mutex<()>,
}

impl std::fmt::Debug for OAuthBearer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthBearer").finish_non_exhaustive()
    }
}

impl OAuthBearer {
    pub fn new(transport: Arc<dyn HttpTransport>, store: Arc<dyn TokenStore>) -> Self {
        Self {
            transport,
            store,
            refreshing: Mutex::new(()),
        }
    }

    /// Trades the refresh token for a new one. False when there is none or it was refused.
    fn renew(&self, seen: &str) -> bool {
        let _one = self.refreshing.lock().unwrap_or_else(|p| p.into_inner());
        let Ok(Some(current)) = self.store.load() else {
            return false;
        };
        // Another call refreshed while this one waited.
        if current.access_token != seen {
            return true;
        }
        let Some(refresh_token) = current.refresh_token.clone() else {
            return false;
        };
        match oauth::refresh_for(
            self.transport.as_ref(),
            &EndpointHosts::Exact(current.hosts.clone()),
            &current.token_endpoint,
            &current.client_id,
            &refresh_token,
            &current.resource,
        ) {
            TokenReply::Tokens(mut tokens) => {
                if tokens.refresh_token.is_none() {
                    tokens.refresh_token = Some(refresh_token);
                }
                let fresh = StoredSignIn::from_tokens(
                    tokens,
                    &current.client_id,
                    &current.token_endpoint,
                    &current.hosts,
                    &current.resource,
                );
                self.store.save(&fresh).is_ok()
            }
            TokenReply::Refused => {
                let _ = self.store.clear();
                false
            }
            TokenReply::Failed => false,
        }
    }
}

impl BearerSource for OAuthBearer {
    fn bearer(&self) -> Option<String> {
        let current = self.store.load().ok().flatten()?;
        let stale = current.refresh_token.is_some()
            && current
                .expires_at
                .is_some_and(|at| at <= now_epoch_secs().saturating_add(REFRESH_MARGIN_SECS));
        if stale && self.renew(&current.access_token) {
            return self.store.load().ok().flatten().map(|s| s.access_token);
        }
        Some(current.access_token)
    }

    fn refresh(&self) -> bool {
        match self.store.load() {
            Ok(Some(current)) => self.renew(&current.access_token),
            _ => false,
        }
    }
}
