//! `tamma unattended …`: set up a new, empty data folder without Tamma Desktop (benchmark kits,
//! CI). Whether a folder is unattended is decided only by [`tamma_core::unattended`]; the
//! daemon makes the same check at start and only then accepts the Fast-decisions key and
//! consent from this client.
//!
//! The steps reuse Desktop's own daemon calls: `brain.auth.set_session` (seat sign-in, as
//! `tamma ai login --token-stdin`), `decision.key.set` / `decision.key.verify` (the key in the
//! OS keychain) and `config.set_local decisions.consent`. Secrets come from a file, stdin or
//! (the key) `TAMMA_JEV_KEY`, never argv, and are never printed.

use std::io::Read as _;
use std::path::Path;

use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::cli::UnattendedAction;
use crate::commands::{Ctx, Outcome};
use crate::exit::{CliError, Exit};

/// Environment variable the Fast-decisions key may come from.
pub const JEV_KEY_ENV: &str = "TAMMA_JEV_KEY";

/// Largest secret read from a file or stdin.
const MAX_SECRET_BYTES: u64 = 16 * 1024;

fn refused(why: impl std::fmt::Display) -> CliError {
    CliError::new(Exit::Governance, why.to_string())
}

/// `tamma unattended init`: marks `explicit` (from `--home` / `TAMMA_HOME`).
pub fn init(explicit: Option<&Path>) -> Result<Outcome, CliError> {
    let home = tamma_core::unattended::init(explicit).map_err(refused)?;
    Ok(Outcome::ok(
        "unattended.init",
        json!({"home": home, "marker": tamma_core::unattended::MARKER_FILE}),
        format!("marked {} as an unattended data folder", home.display()),
    ))
}

/// Refuses unless `explicit` is an unattended data folder.
pub fn check(explicit: Option<&Path>) -> Result<(), CliError> {
    let home = explicit.ok_or_else(|| refused(tamma_core::unattended::Refusal::DefaultHome))?;
    tamma_core::unattended::check(home).map_err(refused)
}

pub async fn run(ctx: &Ctx, action: &UnattendedAction) -> Result<Outcome, CliError> {
    match action {
        UnattendedAction::Init => Err(CliError::internal(
            "`unattended init` runs before the state root is resolved",
        )),
        UnattendedAction::Signin {
            token_file,
            token_stdin,
            argv_secret,
        } => {
            no_argv_secret(argv_secret)?;
            let token = read_secret(
                token_file.as_deref(),
                *token_stdin,
                None,
                "seat token",
                "--token-file PATH or --token-stdin",
            )?;
            if !looks_like_seat(&token) {
                return Err(CliError::new(Exit::Auth, "the seat token is not valid"));
            }
            signin(ctx, token).await
        }
        UnattendedAction::DecisionsKey {
            key_file,
            key_stdin,
            no_verify,
            argv_secret,
        } => {
            no_argv_secret(argv_secret)?;
            let key = read_secret(
                key_file.as_deref(),
                *key_stdin,
                Some(JEV_KEY_ENV),
                "Fast-decisions key",
                "--key-file PATH, --key-stdin or TAMMA_JEV_KEY",
            )?;
            if !plain_token(&key) {
                return Err(CliError::new(
                    Exit::Auth,
                    "the Fast-decisions key is not valid",
                ));
            }
            decisions_key(ctx, key, !*no_verify).await
        }
        UnattendedAction::DecisionsConsent => {
            let mut s = ctx.session().await?;
            s.client
                .call(
                    "config.set_local",
                    json!({"path": "decisions.consent", "value": true}),
                )
                .await
                .map_err(|e| classify(e.into()))?;
            Ok(Outcome::ok(
                "unattended.decisions_consent",
                json!({"consent": true}),
                "Fast-decisions consent given".into(),
            ))
        }
    }
}

async fn signin(ctx: &Ctx, token: Zeroizing<String>) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    crate::ops::require(&s, "brain", "`tamma unattended signin`")?;
    let params = json!({"seat_jwt": token.as_str(), "auto_register_device": true});
    drop(token);
    let v = s
        .client
        .call("brain.auth.set_session", params)
        .await
        .map_err(|e| classify(e.into()))?;
    if let Some(code) = v["auto_register_error"].as_str() {
        let mut e = CliError::new(
            Exit::Internal,
            format!("signed in, but registering this device failed ({code})"),
        );
        e.daemon_code = Some(code.to_owned());
        return Err(classify(e));
    }
    let body = json!({
        "signed_in": v["signed_in"],
        "seat_tier": v["seat_tier"],
        "tamma_ai_enabled": v["tamma_ai_enabled"],
        "device_registered": v["device_registered"],
    });
    let tier = v["seat_tier"].as_str().unwrap_or("free").to_owned();
    Ok(Outcome::ok(
        "unattended.signin",
        body,
        format!("signed in ({tier} seat)"),
    ))
}

async fn decisions_key(
    ctx: &Ctx,
    key: Zeroizing<String>,
    verify: bool,
) -> Result<Outcome, CliError> {
    let mut s = ctx.session().await?;
    let params: Value = json!({"key": key.as_str()});
    drop(key);
    let stored = s.client.call("decision.key.set", params).await;
    let stored = stored.map_err(|e| {
        let e = classify(e.into());
        if e.exit == Exit::Usage {
            CliError::new(Exit::Auth, "the Fast-decisions key is not valid")
        } else {
            e
        }
    })?;
    let mut body = json!({"present": stored["present"], "last4": stored["last4"]});
    if !verify {
        return Ok(Outcome::ok(
            "unattended.decisions_key",
            body,
            "Fast-decisions key stored (not checked)".into(),
        ));
    }
    let checked = s
        .client
        .call("decision.key.verify", json!({}))
        .await
        .map_err(|e| classify(e.into()))?;
    let status = checked["status"]
        .as_str()
        .unwrap_or("unreachable")
        .to_owned();
    body["status"] = json!(status);
    match status.as_str() {
        "valid" => Ok(Outcome::ok(
            "unattended.decisions_key",
            body,
            "Fast-decisions key stored and checked".into(),
        )),
        "rejected" | "missing" => Err(CliError::new(
            Exit::Auth,
            "the Fast-decisions service rejected the key",
        )),
        _ => {
            let mut e = CliError::new(
                Exit::Network,
                format!("the key is stored but could not be checked ({status}); try again"),
            );
            e.retryable = true;
            Err(e)
        }
    }
}

/// Maps the daemon's answer to the documented `tamma unattended` exit codes.
fn classify(mut e: CliError) -> CliError {
    let code = e.daemon_code.clone().unwrap_or_default();
    let exit = match code.as_str() {
        tammad::CODE_USER_SESSION_REQUIRED => {
            e.message = "the running daemon does not accept unattended setup here: the folder \
                         was not unattended when it started (restart it after `tamma unattended \
                         init`), Tamma Desktop has opened it, or an agent has already run"
                .into();
            Exit::Governance
        }
        tammad::CODE_AGENT_FORBIDDEN => Exit::Governance,
        tammad::CODE_KEYCHAIN_UNAVAILABLE => Exit::Keychain,
        "BRAIN.INVALID_INPUT"
        | "BRAIN.UNAUTHORIZED"
        | "BRAIN.FORBIDDEN"
        | "BRAIN.NOT_SIGNED_IN" => Exit::Auth,
        c if c.starts_with("ENTITLEMENT.") => Exit::Auth,
        "BRAIN.UNREACHABLE" | "BRAIN.UNAVAILABLE" | "BRAIN.RATE_LIMITED" | "BRAIN.HTTP_ERROR" => {
            Exit::Network
        }
        c if c.starts_with("CELL.") => Exit::Network,
        _ => return e,
    };
    e.exit = exit;
    e.retryable = exit == Exit::Network;
    e
}

/// Refuses every `tamma unattended` command inside an agent session (a process Tamma started
/// for an agent): setup is for the kit, never for the agents it benchmarks.
pub fn refuse_agent_session() -> Result<(), CliError> {
    if crate::governance::is_agent_session() {
        let mut e = CliError::new(
            Exit::Governance,
            "agent sessions cannot run `tamma unattended`",
        );
        e.daemon_code = Some(tammad::CODE_AGENT_FORBIDDEN.to_owned());
        return Err(e);
    }
    Ok(())
}

/// Refuses a secret given on the command line, before anything else is checked.
pub fn refuse_argv_secret(action: &UnattendedAction) -> Result<(), CliError> {
    match action {
        UnattendedAction::Signin { argv_secret, .. }
        | UnattendedAction::DecisionsKey { argv_secret, .. } => no_argv_secret(argv_secret),
        UnattendedAction::Init | UnattendedAction::DecisionsConsent => Ok(()),
    }
}

fn no_argv_secret(argv: &[String]) -> Result<(), CliError> {
    if argv.is_empty() {
        Ok(())
    } else {
        // Never echo what was given: it may be the secret.
        Err(CliError::usage(
            "secrets are never accepted on the command line; use a file, stdin or the \
             environment (see --help)",
        ))
    }
}

/// Reads one secret from `file`, stdin, or `env` (in that order of the flags given).
fn read_secret(
    file: Option<&Path>,
    stdin: bool,
    env: Option<&str>,
    what: &str,
    how: &str,
) -> Result<Zeroizing<String>, CliError> {
    let mut raw = Zeroizing::new(String::new());
    if let Some(path) = file {
        std::fs::File::open(path)
            .and_then(|f| f.take(MAX_SECRET_BYTES + 1).read_to_string(&mut raw))
            .map_err(|e| CliError::usage(format!("cannot read the {what} file: {e}")))?;
    } else if stdin {
        std::io::stdin()
            .take(MAX_SECRET_BYTES + 1)
            .read_to_string(&mut raw)
            .map_err(|e| CliError::usage(format!("cannot read the {what} from stdin: {e}")))?;
    } else if let Some(value) = env.and_then(|name| std::env::var(name).ok()) {
        raw = Zeroizing::new(value);
    } else {
        return Err(CliError::usage(format!("give the {what} with {how}")));
    }
    if raw.len() as u64 > MAX_SECRET_BYTES {
        return Err(CliError::new(Exit::Auth, format!("the {what} is too long")));
    }
    let trimmed = Zeroizing::new(raw.trim().to_owned());
    if trimmed.is_empty() {
        return Err(CliError::usage(format!("the {what} is empty")));
    }
    Ok(trimmed)
}

/// One line with no spaces or control characters.
fn plain_token(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A seat token is a compact JWT: three non-empty dot-separated parts.
fn looks_like_seat(value: &str) -> bool {
    plain_token(value) && {
        let parts: Vec<&str> = value.split('.').collect();
        parts.len() == 3 && parts.iter().all(|p| !p.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seat_and_key_shapes() {
        assert!(looks_like_seat("test-seat-token.e30.sig"));
        assert!(!looks_like_seat("test-seat-token"));
        assert!(!looks_like_seat("a..c"));
        assert!(!looks_like_seat("a.b c.d"));
        assert!(plain_token("test-jev-key"));
        assert!(!plain_token("test jev key"));
        assert!(!plain_token("test\njev"));
    }

    #[test]
    fn argv_secrets_are_refused_without_echo() {
        let e = no_argv_secret(&["test-seat-token".into()]).unwrap_err();
        assert_eq!(e.exit, Exit::Usage);
        assert!(!e.message.contains("test-seat-token"));
        assert!(no_argv_secret(&[]).is_ok());
    }

    #[test]
    fn daemon_codes_map_to_documented_exits() {
        let with = |code: &str| {
            let mut e = CliError::new(Exit::Internal, "x");
            e.daemon_code = Some(code.into());
            classify(e).exit
        };
        assert_eq!(with(tammad::CODE_USER_SESSION_REQUIRED), Exit::Governance);
        assert_eq!(with(tammad::CODE_KEYCHAIN_UNAVAILABLE), Exit::Keychain);
        assert_eq!(with("BRAIN.INVALID_INPUT"), Exit::Auth);
        assert_eq!(with("BRAIN.UNREACHABLE"), Exit::Network);
        assert_eq!(with("BRAIN.UNAVAILABLE"), Exit::Network);
        assert_eq!(with("CELL.UNAVAILABLE"), Exit::Network);
        assert_eq!(with("CELL.UPSTREAM_ERROR"), Exit::Network);
        assert_eq!(with("ENTITLEMENT.TAMMA_AI_REQUIRED"), Exit::Auth);
        assert_eq!(with(tammad::CODE_AGENT_FORBIDDEN), Exit::Governance);
        assert_eq!(with("OTHER.CODE"), Exit::Internal);
    }
}
