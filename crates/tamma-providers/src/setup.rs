//! Guided provider setup and official interactive sign-in (Wave 13D).
//!
//! Everything in this module is **explicit and user-initiated**: background health checks and
//! quota probes never call it. It never reads, copies or forwards OAuth material — official
//! harnesses sign in with their own commands inside the instance's isolated profile
//! (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, …) and Tamma only observes the exit status, a
//! verification URL and a device code it may show the person.
//!
//! * [`setup_report`] — binary presence/version, isolated profile, auth state, endpoint and the
//!   recommended ToS-safe setup steps for any [`DriverKind`].
//! * [`default_auth_status`] — the quiet sign-in status check (`claude auth status`, `codex
//!   login status`, …) or BYOK validation against the configured endpoint for HTTP drivers.
//! * [`run_cli_login`] — runs the vendor's official login command, non-blocking for callers
//!   (the hub runs it on a worker thread), capturing only a verification URL / device code.
//! * [`LoginRegistry`] — `pending` / `completed` / `failed` / `cancelled` login sessions.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};
use tamma_core::spawn_retry::SpawnRetry as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::driver::{
    DriverContext, ErrorKind, HealthReport, HealthStatus, ProviderDriver, ProviderError,
    TurnControl,
};
use crate::drivers::harness::{run_bounded, HarnessDriver, HarnessSpec};
use crate::drivers::http_api::{is_loopback_url, HttpApiDriver};
use crate::error::HubError;
use crate::ids::{DriverFamily, DriverKind};

/// Bound on a quiet sign-in status command.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
/// Bound on an interactive official login (the person completes it in a browser).
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Longest line kept from a login command's output while scanning it.
const MAX_LOGIN_LINE: usize = 4096;
/// Sanitized output tail kept to classify a failed login.
const LOGIN_TAIL: usize = 2048;
/// Finished login sessions kept for `login.status`.
const MAX_FINISHED_LOGINS: usize = 64;

/// Sign-in state of one instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    Authenticated,
    Required,
    /// Local engines run without an account.
    NotNeeded,
    /// The harness has no quiet status check, or it could not be read.
    Unknown,
    /// This account's setup cannot run with the installed tool, so nothing was checked and it
    /// must not be signed in here; [`AuthStatus::code`] says why.
    CannotRun,
}

/// Result of a quiet sign-in status check. Never carries tokens, and never serializes the
/// signed-in identity: it is kept in memory only, until the hub stores a salted hash of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    pub state: AuthState,
    /// Sign-in method label reported by the harness (e.g. `claude.ai`, `api_key`), when known.
    #[serde(default)]
    pub method: Option<String>,
    pub detail: String,
    /// The signed-in identity, when the harness's status command reports one. Used to tell
    /// whether two account folders are signed in to the same account.
    #[serde(skip)]
    pub identity: Option<IdentityKey>,
    /// A stable reason code the app translates, for [`AuthState::CannotRun`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl AuthStatus {
    pub fn new(state: AuthState, detail: impl AsRef<str>) -> Self {
        AuthStatus {
            state,
            method: None,
            detail: tamma_core::redact::sanitize(detail.as_ref(), 512),
            identity: None,
            code: None,
        }
    }

    /// The status of an account that cannot run: `e`'s message and reason code.
    pub fn cannot_run(e: &crate::driver::ProviderError) -> Self {
        let mut status = AuthStatus::new(AuthState::CannotRun, &e.message);
        status.code = e.code.map(|c| c.as_str().to_owned());
        status
    }
}

/// The stable identifier of a signed-in person: the user id when the tool reports one, else
/// the email (case and surrounding spaces ignored). The organization is deliberately left
/// out — the same person in two organizations is still the same reviewer. Its `Debug` output
/// never shows the value, and it is never serialized; store only [`IdentityKey::salted_hash`].
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityKey(String);

impl std::fmt::Debug for IdentityKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdentityKey(<redacted>)")
    }
}

impl IdentityKey {
    /// One-way hash of the identity, salted with this install's own random salt so the stored
    /// value cannot be matched against hashes of known emails or across installs.
    pub fn salted_hash(&self, salt: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(salt);
        h.update(b"\0tamma-identity\0");
        h.update(self.0.as_bytes());
        hex::encode(&h.finalize()[..16])
    }

    /// The hidden history key for this login at `vendor` ([`account_key`]).
    pub fn account_key(&self, salt: &[u8], vendor: &str) -> String {
        account_key(salt, vendor, &format!("login:{}", self.0))
    }
}

/// Hidden history key: a one-way hash of the provider and what identifies the account there,
/// salted with the same per-install salt as [`IdentityKey::salted_hash`]. Each field is length-
/// prefixed, so no vendor/material pair can collide with another. `vendor` is the canonical
/// tool (`DriverKind::system_tool`), so `claude` and `claude-acp` share keys while the same
/// email at Codex does not.
pub fn account_key(salt: &[u8], vendor: &str, material: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(salt);
    h.update(b"\0tamma-account\0");
    for part in [vendor, material] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    hex::encode(&h.finalize()[..16])
}

/// The history key of an API-key account: from the key's SHA-256 fingerprint. The key itself
/// is never hashed into anything stored, never kept and never logged.
pub fn api_key_account_key(salt: &[u8], vendor: &str, secret: &str) -> String {
    use sha2::{Digest, Sha256};
    let fingerprint = hex::encode(Sha256::digest(secret.as_bytes()));
    account_key(salt, vendor, &format!("api-key:{fingerprint}"))
}

/// The identity key for a user id and/or email (`None` when neither is usable).
pub fn identity_key(email: Option<&str>, user_id: Option<&str>) -> Option<IdentityKey> {
    fn clean(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|v| !v.is_empty() && v.len() <= 256)
    }
    if let Some(user) = clean(user_id) {
        return Some(IdentityKey(format!("user:{user}")));
    }
    clean(email).map(|e| IdentityKey(format!("email:{}", e.to_lowercase())))
}

/// The signed-in identity a JSON status answer reports (Claude: `accountUuid`, `email`; other
/// harnesses use similar names). Organization ids are ignored.
fn json_identity(v: &Value) -> Option<IdentityKey> {
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| v.get(*k).and_then(Value::as_str))
            .map(str::to_owned)
    };
    let email = pick(&["email", "accountEmail", "account_email", "emailAddress"]);
    let user = pick(&[
        "accountUuid",
        "account_uuid",
        "userId",
        "user_id",
        "accountId",
        "account_id",
    ]);
    identity_key(email.as_deref(), user.as_deref())
}

/// How an instance signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginMethod {
    /// The vendor's official sign-in command, run inside the isolated profile.
    OfficialCli,
    /// The ACP agent's own `authenticate` flow.
    AcpAuthenticate,
    /// Validate the explicitly bound API credential against the configured endpoint.
    ApiKey,
    /// Local inference engine: confirm the endpoint answers (no account).
    LocalEndpoint,
    /// No automated flow; follow the setup steps.
    Manual,
}

/// Default login method for a driver kind.
pub fn login_method(kind: &DriverKind) -> LoginMethod {
    match kind.family() {
        DriverFamily::ApiKey => LoginMethod::ApiKey,
        DriverFamily::LocalInference => LoginMethod::LocalEndpoint,
        _ if matches!(kind, DriverKind::Antigravity | DriverKind::AcpRegistry(_)) => {
            LoginMethod::AcpAuthenticate
        }
        _ if default_login_args(kind).is_some() => LoginMethod::OfficialCli,
        _ => LoginMethod::Manual,
    }
}

/// The official sign-in subcommand of each harness (documented vendor CLIs only).
fn default_login_args(kind: &DriverKind) -> Option<&'static [&'static str]> {
    crate::detect::driver_login_args(kind)
}

/// The official quiet sign-in status subcommand of each harness.
fn default_status_args(kind: &DriverKind) -> Option<&'static [&'static str]> {
    crate::detect::driver_status_args(kind)
}

/// Accepts one configured argv element: a plain flag or token, never shell syntax.
fn plain_arg(a: &str) -> bool {
    !a.is_empty()
        && a.len() <= 64
        && a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@=-".contains(&b))
}

/// Reads an argv override (`config.<name>`: up to 8 plain tokens).
fn config_args(ctx: &DriverContext, name: &str) -> Option<Vec<String>> {
    let items = ctx.instance.config.get(name)?.as_array()?;
    let args: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .filter(|a| plain_arg(a))
        .map(str::to_owned)
        .collect();
    (args.len() == items.len() && !args.is_empty() && args.len() <= 8).then_some(args)
}

fn harness_program(ctx: &DriverContext) -> Option<String> {
    HarnessDriver::new(HarnessSpec::for_driver(&ctx.instance.driver)).program(&ctx.instance)
}

/// The official login command (`program`, argv) for an instance, when it has one.
pub fn official_login_command(ctx: &DriverContext) -> Option<(String, Vec<String>)> {
    let program = harness_program(ctx)?;
    let args = config_args(ctx, "login_args").or_else(|| {
        default_login_args(&ctx.instance.driver)
            .map(|args| crate::detect::login_args_for_binary(&ctx.instance.driver, &program, args))
            .map(|a| a.iter().map(|s| (*s).to_owned()).collect())
    })?;
    Some((program, args))
}

/// The official quiet status command (`program`, argv) for an instance, when it has one.
pub fn official_status_command(ctx: &DriverContext) -> Option<(String, Vec<String>)> {
    let program = harness_program(ctx)?;
    let args = config_args(ctx, "auth_status_args").or_else(|| {
        default_status_args(&ctx.instance.driver)
            .map(|a| a.iter().map(|s| (*s).to_owned()).collect())
    })?;
    Some((program, args))
}

fn mentions_signed_out(lc: &str) -> bool {
    [
        "not logged in",
        "not signed in",
        "not authenticated",
        "logged out",
        "signed out",
        "no credentials",
        "login required",
        "please log in",
        "please login",
        "please sign in",
    ]
    .iter()
    .any(|p| lc.contains(p))
}

fn mentions_unknown_command(lc: &str) -> bool {
    [
        "unknown command",
        "unrecognized",
        "unexpected argument",
        "invalid choice",
        "no such command",
        "unknown option",
    ]
    .iter()
    .any(|p| lc.contains(p))
}

/// Reads a structured status answer (`{"loggedIn": bool, "authMethod": "…"}` and variants).
fn json_status(stdout: &str) -> Option<(bool, Option<String>)> {
    let v: Value = serde_json::from_str(stdout.trim()).ok()?;
    let logged = ["loggedIn", "logged_in", "authenticated", "signedIn"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_bool))?;
    let method = ["authMethod", "auth_method", "method"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .filter(|m| plain_arg(m))
        .map(str::to_owned);
    Some((logged, method))
}

/// Interprets a quiet status command's captured output.
pub fn interpret_status(success: bool, timed_out: bool, stdout: &str, stderr: &str) -> AuthStatus {
    if let Some((logged, method)) = json_status(stdout) {
        let mut s = if logged {
            AuthStatus::new(
                AuthState::Authenticated,
                "signed in (official status check)",
            )
        } else {
            AuthStatus::new(AuthState::Required, "signed out (official status check)")
        };
        s.method = method;
        if logged {
            s.identity = serde_json::from_str::<Value>(stdout.trim())
                .ok()
                .as_ref()
                .and_then(json_identity);
        }
        return s;
    }
    if timed_out {
        return AuthStatus::new(AuthState::Unknown, "the sign-in status check timed out");
    }
    let lc = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if mentions_signed_out(&lc) {
        AuthStatus::new(AuthState::Required, "signed out (official status check)")
    } else if success {
        AuthStatus::new(
            AuthState::Authenticated,
            "signed in (official status check)",
        )
    } else if mentions_unknown_command(&lc) {
        AuthStatus::new(
            AuthState::Unknown,
            "this harness version has no quiet sign-in status command",
        )
    } else {
        AuthStatus::new(AuthState::Unknown, "the sign-in status check failed")
    }
}

/// Runs the official quiet status command (bounded; no session, no browser, no spend).
pub fn run_status_command(ctx: &DriverContext, program: &str, args: &[String]) -> AuthStatus {
    match run_bounded(program, args, ctx, STATUS_TIMEOUT) {
        Ok(c) if ctx.instance.driver == DriverKind::OpenCode && args == ["auth", "list"] => {
            crate::detect::interpret_opencode_auth_list(&crate::detect::ProbeOutput {
                success: c.success,
                code: c.code,
                stdout: c.stdout,
                stderr: c.stderr,
                timed_out: c.timed_out,
            })
        }
        Ok(c) if ctx.instance.driver == DriverKind::Pi && args == ["--list-models"] => {
            crate::detect::pi_auth(c.success, &c.stdout)
        }
        Ok(c) => interpret_status(c.success, c.timed_out, &c.stdout, &c.stderr),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => AuthStatus::new(
            AuthState::Unknown,
            format!("`{program}` is not installed in the CLI search path"),
        ),
        Err(e) => AuthStatus::new(
            AuthState::Unknown,
            format!("could not start the status check: {}", e.kind()),
        ),
    }
}

/// A separate Antigravity account on `agy` 1.5.22+: signed in when its own sign-in file is in
/// place. Nothing is run (`agy models` would answer as this computer's account) and the file is
/// never read. `None` for every other account.
pub fn own_sign_in_file_status(ctx: &DriverContext) -> Option<AuthStatus> {
    if ctx.instance.driver != DriverKind::Antigravity
        || !crate::drivers::antigravity_layout::account_needs_file_sign_in(ctx)
    {
        return None;
    }
    let signed_in = crate::drivers::antigravity_layout::own_folder(ctx)
        .is_some_and(|g| crate::drivers::antigravity_layout::sign_in_file_ok(&g));
    Some(if signed_in {
        AuthStatus::new(
            AuthState::Authenticated,
            "signed in with this account's own sign-in",
        )
    } else {
        AuthStatus::new(
            AuthState::Required,
            "not signed in: sign in with the code from the Google page",
        )
    })
}

/// The default auth status: BYOK / endpoint validation for HTTP drivers, the official quiet
/// status command for harnesses that have one, `unknown` otherwise.
pub fn default_auth_status<D: ProviderDriver + ?Sized>(
    driver: &D,
    ctx: &DriverContext,
) -> AuthStatus {
    let kind = &ctx.instance.driver;
    if let Some(status) = own_sign_in_file_status(ctx) {
        return status;
    }
    match kind.family() {
        DriverFamily::ApiKey => {
            let bound = kind
                .api_key_env_var()
                .and_then(|v| ctx.env.get(v))
                .is_some_and(|v| !v.trim().is_empty());
            if !bound {
                return AuthStatus::new(
                    AuthState::Required,
                    "no API credential is bound to this instance",
                );
            }
            match driver.discover_models(ctx) {
                Ok(models) => AuthStatus::new(
                    AuthState::Authenticated,
                    format!(
                        "the endpoint accepted the bound key ({} models)",
                        models.len()
                    ),
                ),
                Err(e) if e.kind == ErrorKind::AuthExpired => {
                    AuthStatus::new(AuthState::Required, e.message)
                }
                Err(e) => AuthStatus::new(AuthState::Unknown, e.message),
            }
        }
        DriverFamily::LocalInference => match driver.discover_models(ctx) {
            Ok(models) => AuthStatus::new(
                AuthState::NotNeeded,
                format!("the local endpoint answered with {} models", models.len()),
            ),
            Err(e) => AuthStatus::new(
                AuthState::NotNeeded,
                format!("no account needed; endpoint check failed: {}", e.message),
            ),
        },
        _ => match official_status_command(ctx) {
            Some((program, args)) => run_status_command(ctx, &program, &args),
            None => AuthStatus::new(
                AuthState::Unknown,
                "this harness has no quiet sign-in status command; sign in with its official login",
            ),
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Setup report.
// ---------------------------------------------------------------------------------------------

/// Binary presence / version.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BinaryCheck {
    pub program: String,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub detail: String,
}

/// HTTP endpoint configuration.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EndpointCheck {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub loopback: bool,
    pub credential_bound: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Isolated profile facts (the directory is the instance's private `TAMMA_HOME` profile).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileCheck {
    pub isolated: bool,
    pub exists: bool,
    pub dir: String,
    /// The vendor variable pointing the harness at the private profile (`CODEX_HOME`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_env: Option<String>,
}

/// One recommended setup step.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SetupStep {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// The official command this step runs (shown verbatim; Tamma runs it in the private
    /// profile when the person starts `login.start`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    pub done: bool,
}

/// `provider.account.setup.check` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SetupReport {
    pub instance_id: String,
    pub driver: String,
    pub provider: String,
    pub family: DriverFamily,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<BinaryCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<EndpointCheck>,
    pub profile: ProfileCheck,
    pub auth: AuthStatus,
    pub login: LoginMethod,
    pub models: usize,
    pub ready: bool,
    pub steps: Vec<SetupStep>,
}

fn step(id: &str, title: &str, detail: impl Into<String>, done: bool) -> SetupStep {
    SetupStep {
        id: id.into(),
        title: title.into(),
        detail: detail.into(),
        command: None,
        done,
    }
}

/// Builds the setup report from an explicit health and auth check.
pub fn setup_report(ctx: &DriverContext, health: &HealthReport, auth: AuthStatus) -> SetupReport {
    let inst = &ctx.instance;
    let kind = &inst.driver;
    let family = kind.family();
    let method = login_method(kind);
    let profile = ProfileCheck {
        isolated: inst.account_home == crate::registry::AccountHome::Isolated,
        exists: ctx.profile_root.is_dir(),
        dir: ctx.profile_root.to_string_lossy().into_owned(),
        profile_env: kind
            .profile_env_var()
            .filter(|key| ctx.env.get(key).is_some())
            .map(str::to_owned),
    };
    let signed_in = matches!(auth.state, AuthState::Authenticated | AuthState::NotNeeded);
    let mut steps = Vec::new();
    let mut binary = None;
    let mut endpoint = None;
    let models = inst.models.len();
    match family {
        DriverFamily::ApiKey | DriverFamily::LocalInference => {
            let http = HttpApiDriver::for_driver(kind);
            let base = http.as_ref().map(|d| d.base_url(ctx));
            let credential_bound = kind
                .api_key_env_var()
                .and_then(|v| ctx.env.get(v))
                .is_some_and(|v| !v.trim().is_empty());
            let (base_url, error) = match base {
                Some(Ok(b)) => (Some(b), None),
                Some(Err(e)) => (None, Some(e.message)),
                None => (None, Some("not an HTTP driver".to_owned())),
            };
            let loopback = base_url.as_deref().is_some_and(is_loopback_url);
            steps.push(step(
                "endpoint",
                "Configure the endpoint",
                match &base_url {
                    Some(b) => format!("Requests go to {b}. Override with config.base_url."),
                    None => "config.base_url must be a plain http(s) URL without credentials."
                        .to_owned(),
                },
                error.is_none(),
            ));
            if family == DriverFamily::ApiKey {
                steps.push(step(
                    "bind_credential",
                    "Bind an API key",
                    "Store the key in this instance's private vault (provider.account.credential.set) or name the environment variable that holds it. Keys are never shown again.",
                    credential_bound,
                ));
                steps.push(step(
                    "validate",
                    "Validate the key",
                    "Start sign-in to check the bound key against the endpoint's model list (read-only, no spend).",
                    auth.state == AuthState::Authenticated,
                ));
            } else {
                steps.push(step(
                    "start_engine",
                    "Start the local engine",
                    "Run the engine and load at least one model; no account is needed.",
                    models > 0 || auth.detail.contains("answered"),
                ));
            }
            endpoint = Some(EndpointCheck {
                base_url,
                loopback,
                credential_bound,
                error,
            });
        }
        DriverFamily::Unknown => {
            steps.push(step(
                "unsupported",
                "Driver not supported",
                format!("`{kind}` is not a driver this build knows; the instance stays disabled."),
                false,
            ));
        }
        _ => {
            let program = harness_program(ctx);
            let installed = matches!(health.status, HealthStatus::Healthy);
            if let Some(p) = &program {
                binary = Some(BinaryCheck {
                    program: p.clone(),
                    installed,
                    version: health.version.clone(),
                    detail: health.detail.clone(),
                });
            }
            if family == DriverFamily::AcpRegistry && program.is_none() {
                steps.push(step(
                    "configure_binary",
                    "Point at the agent binary",
                    "ACP registry instances need an absolute config.binary entrypoint.",
                    false,
                ));
            }
            steps.push(step(
                "install",
                "Install the official CLI",
                format!(
                    "Install `{}` from the vendor's official distribution; Tamma launches your own copy.",
                    program.as_deref().unwrap_or("the harness")
                ),
                installed,
            ));
            // An account that cannot run here must not be signed in here either (signing a
            // separate Antigravity account in on agy 1.5.22+ replaces the computer's sign-in).
            if auth.state == AuthState::CannotRun {
                steps.push(step(
                    "cannot_run",
                    "Needs attention",
                    auth.detail.clone(),
                    false,
                ));
                return SetupReport {
                    instance_id: inst.instance_id.to_string(),
                    driver: kind.wire(),
                    provider: kind.display_provider(),
                    family,
                    binary,
                    endpoint,
                    profile,
                    auth,
                    login: method,
                    models,
                    ready: false,
                    steps,
                };
            }
            let mut sign_in = step(
                "sign_in",
                "Sign in with the official login",
                match method {
                    LoginMethod::AcpAuthenticate => "Start sign-in to run the agent's own authentication flow with the selected CLI account.".to_owned(),
                    LoginMethod::OfficialCli => "Start sign-in to run the vendor's official login with the selected CLI account. Tamma never reads or copies the resulting tokens.".to_owned(),
                    _ => "Sign in interactively with the harness with the selected CLI account (see its documentation).".to_owned(),
                },
                signed_in,
            );
            sign_in.command = official_login_command(ctx).map(|(p, mut a)| {
                a.insert(0, p);
                a
            });
            steps.push(sign_in);
        }
    }
    if family != DriverFamily::Unknown {
        steps.push(step(
            "refresh_models",
            "Refresh the model catalog",
            "Explicitly list the models this account can serve (provider.account.models.refresh).",
            models > 0,
        ));
    }
    let ready = family != DriverFamily::Unknown
        && signed_in
        && steps
            .iter()
            .filter(|s| s.id != "refresh_models" && s.id != "sign_in" && s.id != "validate")
            .all(|s| s.done);
    SetupReport {
        instance_id: inst.instance_id.to_string(),
        driver: kind.wire(),
        provider: kind.display_provider(),
        family,
        binary,
        endpoint,
        profile,
        auth,
        login: method,
        models,
        ready,
        steps,
    }
}

// ---------------------------------------------------------------------------------------------
// Official login runner.
// ---------------------------------------------------------------------------------------------

/// What a login flow may show the person while it is pending.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LoginProgress {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Whether the sign-in now waits for a code the person pastes (`None`: unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaiting_code: Option<bool>,
}

/// A completed login.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LoginOutcome {
    /// The sign-in was verified (status check / endpoint answer), not merely exited 0.
    pub verified: bool,
    pub detail: String,
    /// Models observed while validating (HTTP drivers), persisted by the hub.
    #[serde(default)]
    pub models: Vec<String>,
}

/// Query parameters that may carry credentials; a URL holding one is never surfaced.
const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "code",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "secret",
    "client_secret",
    "password",
    "api_key",
    "key",
];

/// Extracts a verification URL a login command printed (`https://…`, or a loopback `http://`
/// callback page). URLs carrying credential-like query parameters are dropped.
pub fn extract_verification_uri(line: &str) -> Option<String> {
    for start in ["https://", "http://localhost", "http://127.0.0.1"] {
        let Some(pos) = line.find(start) else {
            continue;
        };
        let raw: String = line[pos..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !"\"'<>`".contains(*c))
            .collect();
        let raw = raw.trim_end_matches(['.', ',', ';', ':', ')', ']', '}']);
        if raw.len() > 2048 {
            return None;
        }
        let url = reqwest::Url::parse(raw).ok()?;
        let secure = url.scheme() == "https"
            || (url.scheme() == "http" && is_loopback_url(raw) && url.username().is_empty());
        if !secure || url.password().is_some() || !url.username().is_empty() {
            return None;
        }
        let sensitive = url.query_pairs().any(|(k, _)| {
            SENSITIVE_QUERY_KEYS
                .iter()
                .any(|s| k.eq_ignore_ascii_case(s))
        });
        if sensitive {
            return None;
        }
        return Some(url.to_string());
    }
    None
}

fn is_code_group(g: &str) -> bool {
    (3..=10).contains(&g.len())
        && g.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Extracts a device / user code (`ABCD-EFGH`, `ABCD-1234-WXYZ`) from a login line.
pub fn extract_user_code(line: &str) -> Option<String> {
    line.split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-'))
        .find(|w| {
            let groups: Vec<&str> = w.split('-').collect();
            (2..=3).contains(&groups.len())
                && groups.iter().all(|g| is_code_group(g))
                && w.bytes().any(|b| b.is_ascii_uppercase())
        })
        .map(str::to_owned)
}

fn spawn_lines(r: impl Read + Send + 'static, tx: mpsc::Sender<String>) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader
                .by_ref()
                .take(MAX_LOGIN_LINE as u64)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(String::from_utf8_lossy(&buf).into_owned()).is_err() {
                        // Keep draining so the child never blocks on a full pipe.
                        let _ = std::io::copy(&mut reader, &mut std::io::sink());
                        break;
                    }
                }
            }
        }
    });
}

/// Runs an official login command inside the isolated launch environment.
///
/// Blocking: the hub runs it on a worker thread. Output is scanned line by line for a
/// verification URL and a device code (reported through `progress`); nothing else is kept
/// except a sanitized tail used to classify a failure. Cancellation and the timeout kill the
/// command.
pub fn run_cli_login(
    ctx: &DriverContext,
    program: &str,
    args: &[String],
    cancel: &TurnControl,
    timeout: Duration,
    progress: &dyn Fn(LoginProgress),
) -> Result<LoginOutcome, ProviderError> {
    let env_vec: Vec<(String, String)> = ctx
        .env
        .vars()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let not_started = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("`{program}` is not installed in the CLI search path"),
            )
        } else {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("could not start the official login: {}", e.kind()),
            )
        }
    };
    let mut cmd =
        crate::detect::build_command_no_window(program, args, &env_vec).map_err(not_started)?;
    cmd.env_clear()
        .envs(ctx.env.vars())
        .current_dir(&ctx.profile_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn_retrying().map_err(not_started)?;
    let (tx, rx) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        spawn_lines(out, tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_lines(err, tx);
    }
    let deadline = Instant::now() + timeout;
    let mut seen = LoginProgress::default();
    let mut tail = String::new();
    let scan = |line: &str, seen: &mut LoginProgress, tail: &mut String| {
        let mut changed = false;
        if seen.verification_uri.is_none() {
            if let Some(u) = extract_verification_uri(line) {
                seen.verification_uri = Some(u);
                changed = true;
            }
        }
        if seen.user_code.is_none() {
            if let Some(c) = extract_user_code(line) {
                seen.user_code = Some(c);
                changed = true;
            }
        }
        tail.push_str(&tamma_core::redact::sanitize(line, 512));
        if tail.len() > LOGIN_TAIL {
            let cut = tail.len() - LOGIN_TAIL;
            let cut = (cut..tail.len())
                .find(|i| tail.is_char_boundary(*i))
                .unwrap_or(tail.len());
            tail.drain(..cut);
        }
        if changed {
            progress(seen.clone());
        }
    };
    let status = loop {
        while let Ok(line) = rx.try_recv() {
            scan(&line, &mut seen, &mut tail);
        }
        if let Some(status) = child.try_wait().map_err(|e| {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("login process wait failed: {}", e.kind()),
            )
        })? {
            break status;
        }
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProviderError::new(
                ErrorKind::Cancelled,
                "sign-in cancelled by the operator",
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "the official login did not finish in time",
            ));
        }
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(50)) {
            scan(&line, &mut seen, &mut tail);
        }
    };
    // Drain whatever the readers still hold.
    let drain_until = Instant::now() + Duration::from_millis(200);
    while let Ok(line) = rx.recv_timeout(drain_until.saturating_duration_since(Instant::now())) {
        scan(&line, &mut seen, &mut tail);
    }
    if status.success() {
        Ok(LoginOutcome {
            verified: false,
            detail: "the official login finished".into(),
            models: Vec::new(),
        })
    } else {
        let lc = tail.to_ascii_lowercase();
        let kind = if mentions_unknown_command(&lc) {
            ErrorKind::Unsupported
        } else {
            ErrorKind::AuthExpired
        };
        Err(ProviderError::new(
            kind,
            format!("the official login exited with {:?}", status.code()),
        ))
    }
}

/// The default login flow for a driver: BYOK / endpoint validation for HTTP drivers, the
/// official CLI login (then a status re-check) for harnesses that have one.
pub fn default_login<D: ProviderDriver + ?Sized>(
    driver: &D,
    ctx: &DriverContext,
    cancel: &TurnControl,
    progress: &dyn Fn(LoginProgress),
) -> Result<LoginOutcome, ProviderError> {
    match login_method(&ctx.instance.driver) {
        LoginMethod::ApiKey | LoginMethod::LocalEndpoint => {
            progress(LoginProgress {
                message: Some("validating against the configured endpoint".into()),
                ..LoginProgress::default()
            });
            let models = driver.discover_models(ctx)?;
            Ok(LoginOutcome {
                verified: true,
                detail: format!("the endpoint answered with {} models", models.len()),
                models,
            })
        }
        LoginMethod::OfficialCli => {
            let (program, args) = official_login_command(ctx).ok_or_else(|| {
                ProviderError::unsupported("this harness has no official login command")
            })?;
            let mut outcome = run_cli_login(ctx, &program, &args, cancel, LOGIN_TIMEOUT, progress)?;
            if let Some((sp, sa)) = official_status_command(ctx) {
                let status = run_status_command(ctx, &sp, &sa);
                match status.state {
                    AuthState::Required => {
                        return Err(ProviderError::new(
                            ErrorKind::AuthExpired,
                            "the official login finished but the harness still reports signed out",
                        ))
                    }
                    AuthState::Authenticated => {
                        outcome.verified = true;
                        outcome.detail = "signed in (verified by the official status check)".into();
                    }
                    _ => {}
                }
            } else {
                // No quiet status command exists: the official login's clean exit is the
                // strongest evidence available.
                outcome.verified = true;
                outcome.detail = "the official login finished successfully".into();
            }
            Ok(outcome)
        }
        LoginMethod::AcpAuthenticate | LoginMethod::Manual => Err(ProviderError::unsupported(
            "this harness has no automated sign-in; follow the setup steps",
        )),
    }
}

// ---------------------------------------------------------------------------------------------
// Login sessions.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginStatus {
    Pending,
    Completed,
    Failed,
    Cancelled,
}

/// The externally visible state of one login session (no secrets, no raw output).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LoginView {
    pub login_id: String,
    pub instance_id: String,
    pub method: LoginMethod,
    pub status: LoginStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    /// The sign-in waits for a code the person pastes (`provider.account.login.submit_code`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_code: bool,
    pub detail: String,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<ErrorKind>,
    pub started_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
}

#[derive(Debug)]
struct LoginEntry {
    view: LoginView,
    control: TurnControl,
    inbox: crate::drivers::antigravity_login::CodeInbox,
}

/// Login sessions, keyed by login id.
#[derive(Debug, Default)]
pub struct LoginRegistry {
    entries: Mutex<HashMap<String, LoginEntry>>,
}

impl LoginRegistry {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LoginEntry>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts a session, or returns the instance's already-pending one (`false`).
    pub fn begin(
        &self,
        instance_id: &str,
        method: LoginMethod,
        now_ms: i64,
    ) -> (LoginView, TurnControl, bool) {
        let mut g = self.lock();
        if let Some(e) = g.values().find(|e| {
            e.view.status == LoginStatus::Pending
                && e.view.instance_id.eq_ignore_ascii_case(instance_id)
        }) {
            return (e.view.clone(), e.control.clone(), false);
        }
        let finished: Vec<(i64, String)> = g
            .values()
            .filter(|e| e.view.status != LoginStatus::Pending)
            .map(|e| (e.view.started_at_ms, e.view.login_id.clone()))
            .collect();
        if finished.len() >= MAX_FINISHED_LOGINS {
            let mut finished = finished;
            finished.sort();
            for (_, id) in finished
                .iter()
                .take(finished.len() + 1 - MAX_FINISHED_LOGINS)
            {
                g.remove(id);
            }
        }
        let view = LoginView {
            login_id: uuid::Uuid::now_v7().to_string(),
            instance_id: instance_id.to_owned(),
            method,
            status: LoginStatus::Pending,
            verification_uri: None,
            user_code: None,
            awaiting_code: false,
            detail: "sign-in started".into(),
            verified: false,
            error_kind: None,
            started_at_ms: now_ms,
            finished_at_ms: None,
        };
        let control = TurnControl::new();
        g.insert(
            view.login_id.clone(),
            LoginEntry {
                view: view.clone(),
                control: control.clone(),
                inbox: Default::default(),
            },
        );
        (view, control, true)
    }

    pub fn progress(&self, login_id: &str, p: &LoginProgress) {
        if let Some(e) = self.lock().get_mut(login_id) {
            if e.view.status != LoginStatus::Pending {
                return;
            }
            if p.verification_uri.is_some() {
                e.view.verification_uri.clone_from(&p.verification_uri);
            }
            if p.user_code.is_some() {
                e.view.user_code.clone_from(&p.user_code);
            }
            if let Some(m) = &p.message {
                e.view.detail = tamma_core::redact::sanitize(m, 256);
            }
            if let Some(awaiting) = p.awaiting_code {
                e.view.awaiting_code = awaiting;
            }
        }
    }

    /// Where a pending session's pasted code goes.
    pub fn inbox(&self, login_id: &str) -> Option<crate::drivers::antigravity_login::CodeInbox> {
        self.lock().get(login_id).map(|e| e.inbox.clone())
    }

    /// Hands a pasted code to a pending session that waits for one. The code is checked and
    /// kept only in memory until `agy` reads it; no error or view ever includes it.
    pub fn submit_code(&self, login_id: &str, code: &str) -> Result<LoginView, HubError> {
        use crate::drivers::antigravity_login::CodeRefused;
        let mut g = self.lock();
        let e = g
            .get_mut(login_id)
            .ok_or_else(|| HubError::not_found("unknown login session"))?;
        if e.view.status != LoginStatus::Pending {
            return Err(HubError::invalid("this sign-in has already finished"));
        }
        match e.inbox.submit(code) {
            Ok(()) => {
                e.view.awaiting_code = false;
                e.view.detail = "Checking the code".into();
                Ok(e.view.clone())
            }
            Err(CodeRefused::NotWaiting) => {
                Err(HubError::invalid("this sign-in isn't waiting for a code"))
            }
            Err(CodeRefused::NotACode) => Err(HubError::invalid(
                "that doesn't look like the code from the Google page; copy it again",
            )),
        }
    }

    /// Records the terminal state. Returns the final view.
    pub fn finish(
        &self,
        login_id: &str,
        result: &Result<LoginOutcome, ProviderError>,
        now_ms: i64,
    ) -> Option<LoginView> {
        let mut g = self.lock();
        let e = g.get_mut(login_id)?;
        e.view.finished_at_ms = Some(now_ms);
        e.view.awaiting_code = false;
        match result {
            Ok(o) => {
                e.view.status = LoginStatus::Completed;
                e.view.verified = o.verified;
                e.view.detail = tamma_core::redact::sanitize(&o.detail, 256);
            }
            Err(err) => {
                e.view.status = if err.kind == ErrorKind::Cancelled {
                    LoginStatus::Cancelled
                } else {
                    LoginStatus::Failed
                };
                e.view.error_kind = Some(err.kind);
                e.view.detail = err.message.clone();
            }
        }
        Some(e.view.clone())
    }

    pub fn get(&self, login_id: &str) -> Option<LoginView> {
        self.lock().get(login_id).map(|e| e.view.clone())
    }

    /// The most recent session for an instance.
    pub fn latest_for(&self, instance_id: &str) -> Option<LoginView> {
        self.lock()
            .values()
            .filter(|e| e.view.instance_id.eq_ignore_ascii_case(instance_id))
            .max_by(|a, b| {
                a.view
                    .started_at_ms
                    .cmp(&b.view.started_at_ms)
                    .then_with(|| a.view.login_id.cmp(&b.view.login_id))
            })
            .map(|e| e.view.clone())
    }

    /// Forgets every session of a removed account: pending ones are cancelled, and none is
    /// returned for a new account that reuses the name.
    pub fn cancel_for(&self, instance_id: &str) {
        self.lock().retain(|_, e| {
            let theirs = e.view.instance_id.eq_ignore_ascii_case(instance_id);
            if theirs && e.view.status == LoginStatus::Pending {
                e.control.cancel();
            }
            !theirs
        });
    }

    /// Requests cancellation of a pending session.
    pub fn cancel(&self, login_id: &str) -> Result<LoginView, HubError> {
        let g = self.lock();
        let e = g
            .get(login_id)
            .ok_or_else(|| HubError::not_found("unknown login session"))?;
        if e.view.status == LoginStatus::Pending {
            e.control.cancel();
        }
        Ok(e.view.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_code_goes_only_to_the_waiting_sign_in() {
        let r = LoginRegistry::default();
        let (v, _, _) = r.begin("agy-work", LoginMethod::AcpAuthenticate, 1);
        let canary = "4/registry-canary";
        let err = r.submit_code(&v.login_id, canary).unwrap_err();
        assert!(!err.message.contains("canary"), "{}", err.message);
        r.inbox(&v.login_id).unwrap().expect(
            crate::drivers::antigravity_login::parse_authorization_url(
                "https://accounts.google.com/o/oauth2/auth?response_type=code\
                 &redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=s",
            )
            .unwrap(),
        );
        r.progress(
            &v.login_id,
            &LoginProgress {
                awaiting_code: Some(true),
                ..LoginProgress::default()
            },
        );
        assert!(r.get(&v.login_id).unwrap().awaiting_code);
        let err = r
            .submit_code(&v.login_id, "not a code canary!")
            .unwrap_err();
        assert!(!err.message.contains("canary"), "{}", err.message);
        let view = r.submit_code(&v.login_id, canary).unwrap();
        assert!(!view.awaiting_code);
        assert!(!serde_json::to_string(&view).unwrap().contains("canary"));
        assert!(!format!("{:?}", r.entries).contains("canary"));
        assert!(r.submit_code("nope", canary).is_err());
    }

    #[test]
    fn verification_uri_extraction_drops_credential_urls() {
        assert_eq!(
            extract_verification_uri("Open https://auth.example.com/device. Then enter the code"),
            Some("https://auth.example.com/device".into())
        );
        assert_eq!(
            extract_verification_uri(
                "Browser: (https://auth.example.com/oauth/authorize?client_id=app&state=s1)"
            ),
            Some("https://auth.example.com/oauth/authorize?client_id=app&state=s1".into())
        );
        assert!(extract_verification_uri("callback http://localhost:1455/cb?code=abc").is_none());
        assert!(extract_verification_uri("http://evil.example/login").is_none());
        assert!(extract_verification_uri("https://u:p@host/x").is_none());
        assert!(extract_verification_uri("no url here").is_none());
        assert_eq!(
            extract_verification_uri("listening on http://127.0.0.1:8085/"),
            Some("http://127.0.0.1:8085/".into())
        );
    }

    #[test]
    fn user_code_extraction() {
        assert_eq!(
            extract_user_code("Enter the code: WDJB-MJHT"),
            Some("WDJB-MJHT".into())
        );
        assert_eq!(
            extract_user_code("one-time code ABCD-1234-WXYZ."),
            Some("ABCD-1234-WXYZ".into())
        );
        assert!(extract_user_code("UTF-8 output").is_none());
        assert!(extract_user_code("well-known-path here").is_none());
    }

    #[test]
    fn status_interpretation() {
        let s = interpret_status(
            true,
            false,
            r#"{"loggedIn": true, "authMethod": "claude.ai"}"#,
            "",
        );
        assert_eq!(s.state, AuthState::Authenticated);
        assert_eq!(s.method.as_deref(), Some("claude.ai"));
        assert_eq!(
            interpret_status(true, false, r#"{"loggedIn": false}"#, "").state,
            AuthState::Required
        );
        assert_eq!(
            interpret_status(false, false, "Not logged in", "").state,
            AuthState::Required
        );
        assert_eq!(
            interpret_status(true, false, "Logged in using ChatGPT", "").state,
            AuthState::Authenticated
        );
        assert_eq!(
            interpret_status(false, false, "", "error: unknown command 'auth'").state,
            AuthState::Unknown
        );
        assert_eq!(
            interpret_status(false, true, "", "").state,
            AuthState::Unknown
        );
    }

    #[test]
    fn login_registry_lifecycle() {
        let r = LoginRegistry::default();
        let (v, control, fresh) = r.begin("acct", LoginMethod::OfficialCli, 1);
        assert!(fresh);
        let (again, _, fresh2) = r.begin("ACCT", LoginMethod::OfficialCli, 2);
        assert!(!fresh2, "one pending login per instance");
        assert_eq!(again.login_id, v.login_id);
        r.progress(
            &v.login_id,
            &LoginProgress {
                verification_uri: Some("https://auth.example.com/device".into()),
                user_code: Some("ABCD-EFGH".into()),
                message: None,
                awaiting_code: None,
            },
        );
        assert_eq!(
            r.get(&v.login_id).unwrap().user_code.as_deref(),
            Some("ABCD-EFGH")
        );
        r.cancel(&v.login_id).unwrap();
        assert!(control.is_cancelled());
        let done = r
            .finish(
                &v.login_id,
                &Err(ProviderError::new(ErrorKind::Cancelled, "x")),
                3,
            )
            .unwrap();
        assert_eq!(done.status, LoginStatus::Cancelled);
        assert_eq!(r.latest_for("acct").unwrap().login_id, v.login_id);
        assert!(r.cancel("nope").is_err());
    }

    #[test]
    fn config_arg_overrides_are_plain_tokens() {
        assert!(plain_arg("--device-auth"));
        assert!(plain_arg("login"));
        assert!(!plain_arg("a b"));
        assert!(!plain_arg("$(x)"));
        assert!(!plain_arg(""));
    }
}

#[cfg(test)]
mod session_history_tests;
