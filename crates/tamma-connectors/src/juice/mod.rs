//! The Juice connector: design generation from <https://tryjuice.ai>.
//!
//! Juice is reached as it publishes itself, a stateless Streamable HTTP MCP server, from the
//! daemon. The credential (an OAuth sign-in through the browser, or an API key) is kept in the
//! secret vault the daemon supplies, the operating system's credential store, and is only ever
//! placed in an outbound `Authorization` header. An agent never holds it: agents call Tamma's
//! own governed tools, which call [`Juice::call`].
//!
//! Every call ends in a value or one typed [`JuiceFailure`]. There is no fallback path.

mod mcp;
mod oauth;
mod outcome;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tamma_core::ErrorCode;

pub use oauth::SignInError;
pub use outcome::{generation_failure, is_generation_id, JuiceError, JuiceFailure};

use crate::http::{now_epoch_secs, HttpRequest, HttpTransport};
use crate::vault::{Secret, SecretRef, SecretVault};
use mcp::{McpHttp, Session};
use oauth::TokenReply;

#[cfg(feature = "test-fixtures")]
pub(crate) use oauth::challenge as pkce_challenge;

/// Juice's MCP server.
pub const MCP_URL: &str = "https://api.tryjuice.ai/mcp";
/// The single vault slot the Juice credential lives in.
pub const VAULT_ACCOUNT: &str = "juice";
const VAULT_GENERATION: u64 = 1;
/// How long the browser sign-in may take.
const SIGN_IN_WINDOW: Duration = Duration::from_secs(300);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// `wait_for_generation` holds the request open while the design is made.
const WAIT_TIMEOUT: Duration = Duration::from_secs(150);
/// Refresh an access token this long before it expires.
const REFRESH_MARGIN_SECS: u64 = 60;

/// One Juice operation: exactly one tool of Juice's MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JuiceOp {
    GetAccount,
    ListModels,
    ListGenerations,
    GetGeneration,
    WaitForGeneration,
    GetGenerationHtml,
    GetGenerationDownloadUrl,
    GetGenerationShare,
    CreateGeneration,
    CancelGeneration,
    ShareGeneration,
    UnshareGeneration,
    DeleteGeneration,
}

impl JuiceOp {
    pub const ALL: [JuiceOp; 13] = [
        JuiceOp::GetAccount,
        JuiceOp::ListModels,
        JuiceOp::ListGenerations,
        JuiceOp::GetGeneration,
        JuiceOp::WaitForGeneration,
        JuiceOp::GetGenerationHtml,
        JuiceOp::GetGenerationDownloadUrl,
        JuiceOp::GetGenerationShare,
        JuiceOp::CreateGeneration,
        JuiceOp::CancelGeneration,
        JuiceOp::ShareGeneration,
        JuiceOp::UnshareGeneration,
        JuiceOp::DeleteGeneration,
    ];

    /// The tool's name on Juice's MCP server.
    pub const fn tool(self) -> &'static str {
        match self {
            JuiceOp::GetAccount => "get_account",
            JuiceOp::ListModels => "list_models",
            JuiceOp::ListGenerations => "list_generations",
            JuiceOp::GetGeneration => "get_generation",
            JuiceOp::WaitForGeneration => "wait_for_generation",
            JuiceOp::GetGenerationHtml => "get_generation_html",
            JuiceOp::GetGenerationDownloadUrl => "get_generation_download_url",
            JuiceOp::GetGenerationShare => "get_generation_share",
            JuiceOp::CreateGeneration => "create_generation",
            JuiceOp::CancelGeneration => "cancel_generation",
            JuiceOp::ShareGeneration => "share_generation",
            JuiceOp::UnshareGeneration => "unshare_generation",
            JuiceOp::DeleteGeneration => "delete_generation",
        }
    }

    /// The operation with this MCP tool name.
    pub fn from_tool(tool: &str) -> Option<JuiceOp> {
        JuiceOp::ALL.into_iter().find(|op| op.tool() == tool)
    }

    /// Changes nothing on the account.
    pub const fn is_read(self) -> bool {
        matches!(
            self,
            JuiceOp::GetAccount
                | JuiceOp::ListModels
                | JuiceOp::ListGenerations
                | JuiceOp::GetGeneration
                | JuiceOp::WaitForGeneration
                | JuiceOp::GetGenerationHtml
                | JuiceOp::GetGenerationDownloadUrl
                | JuiceOp::GetGenerationShare
        )
    }

    const fn timeout(self) -> Duration {
        match self {
            JuiceOp::WaitForGeneration => WAIT_TIMEOUT,
            _ => CALL_TIMEOUT,
        }
    }
}

/// What is stored in the vault: one compact JSON value. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Credential {
    ApiKey {
        key: String,
    },
    Oauth {
        access_token: String,
        #[serde(default)]
        refresh_token: Option<String>,
        /// Epoch seconds.
        #[serde(default)]
        expires_at: Option<u64>,
        client_id: String,
        token_endpoint: String,
    },
}

impl Credential {
    const fn method(&self) -> &'static str {
        match self {
            Credential::ApiKey { .. } => "api_key",
            Credential::Oauth { .. } => "oauth",
        }
    }

    fn bearer(&self) -> &str {
        match self {
            Credential::ApiKey { key } => key,
            Credential::Oauth { access_token, .. } => access_token,
        }
    }

    fn from_tokens(tokens: oauth::Tokens, client_id: &str, token_endpoint: &str) -> Self {
        Credential::Oauth {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens
                .expires_in
                .map(|s| now_epoch_secs().saturating_add(s)),
            client_id: client_id.to_owned(),
            token_endpoint: token_endpoint.to_owned(),
        }
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Credential({}, <redacted>)", self.method())
    }
}

/// Where the browser sign-in stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Waiting,
    Failed(SignInError),
}

#[derive(Debug)]
struct SignIn {
    phase: Phase,
    /// Bumped by every start, cancel and sign-out, so a finished older attempt is ignored.
    seq: u64,
    cancel: Option<Arc<AtomicBool>>,
}

/// What Settings shows. Never a key, a token or any part of one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JuiceStatus {
    pub connected: bool,
    /// `oauth` or `api_key` when connected.
    pub method: Option<&'static str>,
    /// `idle`, `waiting` (the browser sign-in is open) or `failed`.
    pub sign_in: &'static str,
    pub sign_in_error: Option<SignInError>,
    /// False when the OS credential store cannot be used.
    pub store_available: bool,
}

/// The Juice connector runtime.
pub struct Juice {
    transport: Arc<dyn HttpTransport>,
    vault: Option<Arc<dyn SecretVault>>,
    session: Mutex<Session>,
    sign_in: Mutex<SignIn>,
    /// Serializes token refreshes so two calls never spend the same refresh token.
    refreshing: Mutex<()>,
    sign_in_window: Duration,
}

impl std::fmt::Debug for Juice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Juice")
            .field("vault", &self.vault.as_ref().map(|v| v.backend()))
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A Juice API key: `ms_live_` and its URL-safe body.
fn valid_api_key(key: &str) -> bool {
    key.strip_prefix("ms_live_").is_some_and(|body| {
        (8..=512).contains(&body.len())
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

impl Juice {
    /// `vault` is where the credential is kept; without one nothing can be signed in.
    pub fn new(
        transport: Arc<dyn HttpTransport>,
        vault: Option<Arc<dyn SecretVault>>,
    ) -> Arc<Self> {
        Self::with_sign_in_window(transport, vault, SIGN_IN_WINDOW)
    }

    /// [`Self::new`] with a shorter browser sign-in window (tests).
    pub fn with_sign_in_window(
        transport: Arc<dyn HttpTransport>,
        vault: Option<Arc<dyn SecretVault>>,
        sign_in_window: Duration,
    ) -> Arc<Self> {
        Arc::new(Juice {
            transport,
            vault,
            session: Mutex::new(Session::default()),
            sign_in: Mutex::new(SignIn {
                phase: Phase::Idle,
                seq: 0,
                cancel: None,
            }),
            refreshing: Mutex::new(()),
            sign_in_window,
        })
    }

    fn reference(vault: &dyn SecretVault) -> SecretRef {
        SecretRef {
            backend: vault.backend().to_owned(),
            account_id: VAULT_ACCOUNT.to_owned(),
            generation: VAULT_GENERATION,
        }
    }

    /// The stored credential, `None` when there is none, or `Store` when the vault fails.
    fn load(&self) -> Result<Option<Credential>, SignInError> {
        let vault = self.vault.as_deref().ok_or(SignInError::Store)?;
        match vault.resolve(VAULT_ACCOUNT, &Self::reference(vault)) {
            // A value this version cannot read is no sign-in.
            Ok(secret) => Ok(serde_json::from_str(secret.expose()).ok()),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(_) => Err(SignInError::Store),
        }
    }

    fn store(&self, credential: &Credential) -> Result<(), SignInError> {
        let vault = self.vault.as_deref().ok_or(SignInError::Store)?;
        let secret = serde_json::to_string(credential)
            .ok()
            .and_then(|json| Secret::new(json).ok())
            .ok_or(SignInError::Store)?;
        vault
            .stage(VAULT_ACCOUNT, VAULT_GENERATION, &secret)
            .map_err(|_| SignInError::Store)?;
        *lock(&self.session) = Session::default();
        Ok(())
    }

    /// Whether Juice is connected and where a browser sign-in stands.
    pub fn status(&self) -> JuiceStatus {
        // The phase first: a sign-in stores its credential and only then leaves `Waiting`, so a
        // phase read as finished is always matched by the credential loaded after it. (Loaded
        // the other way round, a sign-in ending in between read as "idle, not connected".)
        let phase = lock(&self.sign_in).phase;
        let stored = self.load();
        JuiceStatus {
            connected: matches!(stored, Ok(Some(_))),
            method: stored
                .as_ref()
                .ok()
                .and_then(|c| c.as_ref())
                .map(Credential::method),
            sign_in: match phase {
                Phase::Idle => "idle",
                Phase::Waiting => "waiting",
                Phase::Failed(_) => "failed",
            },
            sign_in_error: match phase {
                Phase::Failed(e) => Some(e),
                _ => None,
            },
            store_available: stored.is_ok(),
        }
    }

    /// The person set Juice up and has not signed out: a credential is stored, or the store
    /// that should hold one cannot be read. A sign-in Juice no longer accepts still counts,
    /// so design work stops and asks instead of carrying on without Juice.
    pub fn in_use(&self) -> bool {
        self.vault.is_some() && !matches!(self.load(), Ok(None))
    }

    /// Stops a waiting browser sign-in and forgets its result.
    fn supersede(&self, phase: Phase) -> u64 {
        let mut state = lock(&self.sign_in);
        if let Some(cancel) = state.cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        state.seq += 1;
        state.phase = phase;
        state.seq
    }

    /// Saves an API key after Juice accepts it.
    pub fn set_api_key(&self, key: &str) -> Result<JuiceStatus, SignInError> {
        let key = key.trim();
        if !valid_api_key(key) {
            return Err(SignInError::InvalidKey);
        }
        if self.vault.is_none() {
            return Err(SignInError::Store);
        }
        let mcp = McpHttp {
            transport: self.transport.as_ref(),
            url: MCP_URL,
        };
        let checked = mcp.initialize(key, CALL_TIMEOUT).and_then(|session| {
            mcp.call_tool(
                key,
                &session,
                JuiceOp::GetAccount.tool(),
                &serde_json::json!({}),
                CALL_TIMEOUT,
                false,
            )
        });
        match checked.map_err(|e| e.failure) {
            // Juice answered the account read for this key: the key is good.
            Ok(_) => {}
            Err(JuiceFailure::NotSignedIn | JuiceFailure::AccessDisabled) => {
                return Err(SignInError::KeyRefused)
            }
            Err(JuiceFailure::Unavailable) => return Err(SignInError::Unreachable),
            // A timeout, a lost reply, or any other error does not prove the key, so nothing is
            // saved. That includes out of credits and too many jobs: a bare 402 or 429 maps to
            // them too, and a gateway or rate limiter can send one before the key is looked up.
            Err(_) => return Err(SignInError::KeyUnchecked),
        }
        self.supersede(Phase::Idle);
        self.store(&Credential::ApiKey {
            key: key.to_owned(),
        })?;
        Ok(self.status())
    }

    /// Removes the stored credential.
    pub fn sign_out(&self) -> Result<JuiceStatus, SignInError> {
        self.supersede(Phase::Idle);
        let vault = self.vault.as_deref().ok_or(SignInError::Store)?;
        vault
            .prune(VAULT_ACCOUNT, None)
            .map_err(|_| SignInError::Store)?;
        *lock(&self.session) = Session::default();
        Ok(self.status())
    }

    /// Cancels a browser sign-in that is still open.
    pub fn sign_in_cancel(&self) -> JuiceStatus {
        if lock(&self.sign_in).phase == Phase::Waiting {
            self.supersede(Phase::Failed(SignInError::Cancelled));
        }
        self.status()
    }

    /// Starts a browser sign-in and returns the address to open. The sign-in finishes in the
    /// background; [`Self::status`] says when.
    pub fn sign_in_start(self: &Arc<Self>) -> Result<String, SignInError> {
        if self.vault.is_none() {
            return Err(SignInError::Store);
        }
        let transport = self.transport.as_ref();
        let server = oauth::discover(transport, MCP_URL)?;
        let (loopback, redirect) = oauth::bind_loopback().map_err(|_| SignInError::NotSupported)?;
        let client_id = oauth::register(transport, &server, &redirect)?;
        let verifier = oauth::random_token();
        let state = oauth::random_token();
        let url = oauth::authorize_url(&server, &client_id, &redirect, &verifier, &state, MCP_URL)?;

        let cancel = Arc::new(AtomicBool::new(false));
        let seq = self.supersede(Phase::Waiting);
        lock(&self.sign_in).cancel = Some(cancel.clone());
        let juice = Arc::clone(self);
        let deadline = Instant::now() + self.sign_in_window;
        std::thread::spawn(move || {
            let result = oauth::wait_for_code(loopback, deadline, &cancel, &state, &server)
                .and_then(|code| {
                    match oauth::exchange(
                        juice.transport.as_ref(),
                        &server,
                        &client_id,
                        &code,
                        &verifier,
                        &redirect,
                        MCP_URL,
                    ) {
                        TokenReply::Tokens(tokens) => Ok(tokens),
                        TokenReply::Refused | TokenReply::Failed => Err(SignInError::Exchange),
                    }
                });
            juice.finish_sign_in(seq, result, &client_id, &server.token_endpoint);
        });
        Ok(url)
    }

    /// Records how the sign-in numbered `seq` ended, unless a later one replaced it.
    fn finish_sign_in(
        &self,
        seq: u64,
        result: Result<oauth::Tokens, SignInError>,
        client_id: &str,
        token_endpoint: &str,
    ) {
        if lock(&self.sign_in).seq != seq {
            return;
        }
        let phase = match result.and_then(|tokens| {
            self.store(&Credential::from_tokens(tokens, client_id, token_endpoint))
        }) {
            Ok(()) => Phase::Idle,
            Err(e) => Phase::Failed(e),
        };
        let mut state = lock(&self.sign_in);
        if state.seq == seq {
            state.phase = phase;
            state.cancel = None;
        }
    }

    /// The credential to send, refreshed first when it is about to expire.
    fn credential(&self, force_refresh: bool) -> Result<Credential, JuiceError> {
        let not_signed_in = |reason: &str| {
            JuiceError::new(JuiceFailure::NotSignedIn).with("reason", reason.to_owned())
        };
        let load = || match self.load() {
            Ok(Some(credential)) => Ok(credential),
            Ok(None) => Err(not_signed_in("no_credential")),
            Err(_) => Err(not_signed_in("credential_store_unavailable")),
        };
        let stale = |credential: &Credential| match credential {
            Credential::Oauth {
                refresh_token: Some(_),
                expires_at,
                ..
            } => {
                force_refresh
                    || expires_at.is_some_and(|at| {
                        at <= now_epoch_secs().saturating_add(REFRESH_MARGIN_SECS)
                    })
            }
            _ => false,
        };
        let credential = load()?;
        if !stale(&credential) {
            return Ok(credential);
        }
        let before = credential.bearer().to_owned();
        let _one_at_a_time = lock(&self.refreshing);
        // Another call may have refreshed while this one waited.
        let credential = load()?;
        let Credential::Oauth {
            refresh_token: Some(refresh_token),
            client_id,
            token_endpoint,
            ..
        } = &credential
        else {
            return Ok(credential);
        };
        if credential.bearer() != before {
            return Ok(credential);
        }
        match oauth::refresh(
            self.transport.as_ref(),
            token_endpoint,
            client_id,
            refresh_token,
            MCP_URL,
        ) {
            TokenReply::Tokens(mut tokens) => {
                // A server that does not rotate refresh tokens keeps the one it gave.
                if tokens.refresh_token.is_none() {
                    tokens.refresh_token = Some(refresh_token.clone());
                }
                let fresh = Credential::from_tokens(tokens, client_id, token_endpoint);
                self.store(&fresh)
                    .map_err(|_| not_signed_in("credential_store_unavailable"))?;
                Ok(fresh)
            }
            TokenReply::Refused => Err(not_signed_in("sign_in_expired")),
            TokenReply::Failed => Err(JuiceError::new(JuiceFailure::Unavailable)),
        }
    }

    fn call_with(
        &self,
        credential: &Credential,
        op: JuiceOp,
        arguments: &Value,
    ) -> Result<Value, JuiceError> {
        let mcp = McpHttp {
            transport: self.transport.as_ref(),
            url: MCP_URL,
        };
        let bearer = credential.bearer();
        let known = lock(&self.session).clone();
        let session = if known.initialized {
            known
        } else {
            let opened = mcp.initialize(bearer, CALL_TIMEOUT)?;
            *lock(&self.session) = opened.clone();
            opened
        };
        // Only a create spends, so only its unclear reply is left unknown; any other call is
        // safe to send again.
        let spends = op == JuiceOp::CreateGeneration;
        let called = mcp.call_tool(bearer, &session, op.tool(), arguments, op.timeout(), spends);
        if spends {
            called
        } else {
            called.map_err(mcp::nothing_was_done)
        }
    }

    /// Runs one Juice operation with the stored credential. A wait whose job failed, was
    /// canceled, or did not finish in time is that failure, not a value.
    pub fn call(&self, op: JuiceOp, arguments: &Value) -> Result<Value, JuiceError> {
        let value = self.call_once_renewed(op, arguments)?;
        match generation_failure(&value) {
            Some(failure) if op == JuiceOp::WaitForGeneration => Err(failure),
            _ => Ok(value),
        }
    }

    fn call_once_renewed(&self, op: JuiceOp, arguments: &Value) -> Result<Value, JuiceError> {
        let credential = self.credential(false)?;
        match self.call_with(&credential, op, arguments) {
            // An access token Juice no longer accepts is renewed once with its refresh token.
            Err(e)
                if e.failure == JuiceFailure::NotSignedIn
                    && matches!(
                        credential,
                        Credential::Oauth {
                            refresh_token: Some(_),
                            ..
                        }
                    ) =>
            {
                let renewed = self.credential(true)?;
                self.call_with(&renewed, op, arguments)
            }
            other => other,
        }
    }

    /// Downloads a design from the private link `get_generation_download_url` returned. The
    /// link is the whole permission: no credential is sent with it. Only an HTTPS address on
    /// `tryjuice.ai` is followed.
    pub fn fetch_design(&self, url: &str) -> Result<String, JuiceError> {
        let unavailable = || JuiceError::new(JuiceFailure::Unavailable);
        // Only a Juice address is followed: the link comes from a remote answer.
        if !outcome::is_juice_https(url) {
            return Err(unavailable());
        }
        let request = HttpRequest {
            method: "GET".into(),
            url: url.to_owned(),
            headers: vec![("Accept".into(), "text/html".into())],
            body: None,
        };
        let response = self
            .transport
            .send_read(&request)
            .map_err(|_| unavailable())?;
        if response.status == 404 {
            return Err(JuiceError::new(JuiceFailure::NotFound));
        }
        if !response.is_success() {
            return Err(unavailable());
        }
        String::from_utf8(response.body)
            .ok()
            .filter(|html| !html.trim().is_empty())
            .ok_or_else(unavailable)
    }
}

#[cfg(test)]
mod tests;
