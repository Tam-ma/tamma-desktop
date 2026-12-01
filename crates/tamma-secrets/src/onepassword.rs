//! 1Password, read-only, through the `op` CLI.
//!
//! One default account (whatever `op` is signed in to). Used only when `op` is installed and
//! signed in. The value is read from `op`'s stdout into memory; failures record only the exit
//! code, never output. Adapted from T3 Code's `packages/secret-provider-onepassword`.

use std::fmt;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use crate::{ProviderStatus, Result, SecretError, SecretProvider, SecretValue};

/// Provider id recorded in references.
pub const ID: &str = "one_password";
/// Long enough to reach for a fingerprint reader, short enough not to wedge a launch.
pub const READ_TIMEOUT: Duration = Duration::from_secs(45);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// What a finished command returned. `stdout` is zeroized on drop; stderr is never kept.
pub struct CommandOutput {
    pub success: bool,
    pub stdout: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for CommandOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandOutput")
            .field("success", &self.success)
            .field("stdout", &"<redacted>")
            .finish()
    }
}

/// Runs `op`. Swappable so tests never need a real 1Password.
pub trait CommandRunner: Send + Sync + fmt::Debug {
    /// `Err(NotFound)` when the program is not installed.
    fn run(&self, args: &[String], timeout: Duration) -> std::io::Result<CommandOutput>;
}

/// The real `op` binary on `PATH`.
#[derive(Debug, Default)]
pub struct SystemOp;

impl CommandRunner for SystemOp {
    fn run(&self, args: &[String], timeout: Duration) -> std::io::Result<CommandOutput> {
        let mut child = Command::new("op")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let reader = std::thread::spawn(move || {
            let mut buf = Zeroizing::new(Vec::new());
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        let stdout = reader.join().unwrap_or_default();
        Ok(CommandOutput {
            success: status.is_some_and(|s| s.success()),
            stdout,
        })
    }
}

/// Whether `reference` is 1Password syntax: `op://vault/item[/section]/field[?attribute=x]`.
///
/// Names use letters, digits, `.`, `_`, `-` and inner spaces; anything else must be written as
/// an item id. It also keeps line breaks and argument-like strings out of the `op` command line.
pub fn is_reference(reference: &str) -> bool {
    if reference.len() > crate::MAX_REFERENCE {
        return false;
    }
    let Some(rest) = reference.strip_prefix("op://") else {
        return false;
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let name_ok = |n: &str| {
        let b = n.as_bytes();
        let edge = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-');
        !b.is_empty()
            && edge(b[0])
            && edge(b[b.len() - 1])
            && b.iter().all(|&c| edge(c) || c == b' ')
    };
    let parts: Vec<&str> = path.split('/').collect();
    if !(3..=4).contains(&parts.len()) || !parts.iter().all(|p| name_ok(p)) {
        return false;
    }
    match query {
        None => true,
        Some(q) => q.split_once('=').is_some_and(|(k, v)| {
            !k.is_empty()
                && k.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
                && !v.is_empty()
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        }),
    }
}

/// 1Password through `op`, signed in to its default account.
#[derive(Debug)]
pub struct OnePasswordProvider {
    runner: Arc<dyn CommandRunner>,
}

impl OnePasswordProvider {
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        Self { runner }
    }
    /// The real `op`. In test builds, a scripted `op` that is not installed.
    pub fn system() -> Self {
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            Self::new(Arc::new(ScriptedOp::default()))
        }
        #[cfg(not(any(test, feature = "test-fixtures")))]
        {
            Self::new(Arc::new(SystemOp))
        }
    }
    // `--cache=false` skips the `op` daemon, which can hang on prompts a background process
    // cannot show.
    fn args(rest: &[&str]) -> Vec<String> {
        std::iter::once("--cache=false")
            .chain(rest.iter().copied())
            .map(str::to_owned)
            .collect()
    }
}

impl SecretProvider for OnePasswordProvider {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "1Password"
    }
    fn reference_hint(&self) -> &'static str {
        "op://vault/item/field"
    }
    fn is_reference(&self, reference: &str) -> bool {
        is_reference(reference)
    }
    fn status(&self) -> ProviderStatus {
        match self.runner.run(&Self::args(&["whoami"]), PROBE_TIMEOUT) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ProviderStatus::NotInstalled,
            Err(_) => ProviderStatus::Unavailable,
            Ok(out) if out.success => ProviderStatus::Ready,
            Ok(_) => ProviderStatus::SignedOut,
        }
    }
    fn resolve(&self, reference: &str) -> Result<SecretValue> {
        if !is_reference(reference) {
            return Err(SecretError::invalid(
                "use a 1Password reference like op://vault/item/field",
            ));
        }
        if self.status() != ProviderStatus::Ready {
            return Err(SecretError::unavailable(
                "1Password is not installed or not signed in",
            ));
        }
        let out = self
            .runner
            .run(
                &Self::args(&["read", "--no-newline", reference]),
                READ_TIMEOUT,
            )
            .map_err(|_| SecretError::unavailable("1Password could not be run"))?;
        if !out.success {
            return Err(SecretError::unavailable(
                "1Password could not read that item; check that it exists and 1Password is unlocked",
            ));
        }
        // Borrowed from the zeroizing buffer; the only copy is the one SecretValue owns.
        let text = std::str::from_utf8(&out.stdout)
            .map_err(|_| SecretError::invalid("the 1Password item is not text"))?;
        SecretValue::new(text).map_err(|_| SecretError::not_found("the 1Password item is empty"))
    }
}

/// Scripted `op` for tests: `whoami` answers `signed_in`; `read` answers from `items`.
#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Debug, Default)]
pub struct ScriptedOp {
    pub installed: bool,
    pub signed_in: bool,
    pub items: std::collections::BTreeMap<String, String>,
    pub calls: std::sync::Mutex<Vec<Vec<String>>>,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl CommandRunner for ScriptedOp {
    fn run(&self, args: &[String], _timeout: Duration) -> std::io::Result<CommandOutput> {
        self.calls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(args.to_vec());
        if !self.installed {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "op"));
        }
        let out = |success: bool, s: &str| CommandOutput {
            success,
            stdout: Zeroizing::new(s.as_bytes().to_vec()),
        };
        match args.get(1).map(String::as_str) {
            Some("whoami") => Ok(out(self.signed_in, "")),
            Some("read") if self.signed_in => match args.last().and_then(|r| self.items.get(r)) {
                Some(v) => Ok(out(true, v)),
                None => Ok(out(false, "")),
            },
            _ => Ok(out(false, "")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SecretErrorKind, SecretReference, SecretRegistry};

    #[test]
    fn reference_syntax() {
        assert!(is_reference("op://Private/GitHub/token"));
        assert!(is_reference("op://Private/My Item/section/field"));
        assert!(is_reference("op://v/i/f?attribute=otp"));
        assert!(!is_reference("op://v/i"));
        assert!(!is_reference("op://v/i/f/g/h"));
        assert!(!is_reference("op://v/ i/f"));
        assert!(!is_reference("op://v/i/f\n"));
        assert!(!is_reference("--account=x"));
        assert!(!is_reference("op://v/i/f?attribute"));
    }

    fn provider(installed: bool, signed_in: bool) -> (Arc<ScriptedOp>, OnePasswordProvider) {
        let mut op = ScriptedOp {
            installed,
            signed_in,
            ..Default::default()
        };
        op.items
            .insert("op://Dev/Api/token".into(), "op-marker-value-77".into());
        let op = Arc::new(op);
        (op.clone(), OnePasswordProvider::new(op))
    }

    #[test]
    fn resolves_through_registry_when_signed_in() {
        let (op, p) = provider(true, true);
        let reg = SecretRegistry::new(vec![Arc::new(p)]).unwrap();
        let r = SecretReference::new(ID, "op://Dev/Api/token").unwrap();
        assert_eq!(reg.resolve(&r).unwrap().expose(), "op-marker-value-77");
        // The reference is the last argument; the value never appears in argv.
        let calls = op.calls.lock().unwrap();
        let read = calls
            .iter()
            .find(|c| c.contains(&"read".to_owned()))
            .unwrap();
        assert_eq!(
            read,
            &[
                "--cache=false",
                "read",
                "--no-newline",
                "op://Dev/Api/token"
            ]
        );
        assert!(calls.iter().flatten().all(|a| !a.contains("op-marker")));
        // Read-only: no store, no delete.
        assert!(reg.default_store().is_none());
        assert!(!reg.delete_owned(&r).unwrap());
    }

    #[test]
    fn missing_or_signed_out_is_unavailable() {
        let (_, p) = provider(false, false);
        assert_eq!(p.status(), ProviderStatus::NotInstalled);
        assert_eq!(
            p.resolve("op://Dev/Api/token").unwrap_err().kind,
            SecretErrorKind::Unavailable
        );
        let (op, p) = provider(true, false);
        assert_eq!(p.status(), ProviderStatus::SignedOut);
        assert!(p.resolve("op://Dev/Api/token").is_err());
        assert!(op.calls.lock().unwrap().iter().all(|c| c[1] != "read"));
        let (_, p) = provider(true, true);
        assert!(p.resolve("op://Dev/Api/missing").is_err());
        assert!(p.resolve("not-a-ref").is_err());
    }
}
