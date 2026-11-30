//! Kernel-verified human consent for Epic D11 native methods.
//!
//! `tammad` treats every local peer as an **agent** unless a call presents the per-start
//! attestation it minted into `<TAMMA_HOME>/native/consent.attest` (owner-only) *and* the
//! peer's executable, read from kernel-reported credentials, is the configured consent
//! surface (this Desktop binary). This module is the Desktop half of that protocol:
//!
//! - The attestation is read **only** in this Rust host, freshly on every human-confirmed
//!   native call. It is never cached (a daemon restart re-mints it), never serialized to the
//!   WebView, never logged, and its `Debug` form is redacted.
//! - The file must be a regular, non-symlink file owned by the current user with no group or
//!   other permission bits; anything else is refused without reading it.
//! - Which calls may carry it is decided by [`crate::daemon_ops::prepare`]: only the typed
//!   native-consent ops, and only when the UI's confirmation flow set `human_confirmed`.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Sub-directory of the state root holding the native runtime (`RuntimeConfig` default).
pub const NATIVE_DIR: &str = "native";
/// Owner-only file `tammad` mints the attestation into at start.
pub const ATTESTATION_FILE: &str = "consent.attest";
/// The JSON-RPC param `tammad` strips and verifies before the native runtime sees params.
pub const ATTESTATION_PARAM: &str = "consent_attestation";
/// `tammad` mints two simple UUIDs (64 hex chars); anything far larger is not an attestation.
#[cfg(unix)]
const MAX_ATTESTATION_BYTES: u64 = 256;

/// The per-start attestation value. Deliberately not `Clone`, `Serialize` or `Display`: it
/// can only be moved into the outbound JSON-RPC params of one consent-bearing call.
pub struct Attestation(String);

impl std::fmt::Debug for Attestation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Attestation(<redacted>)")
    }
}

impl Attestation {
    /// Consumes the value into the wire param. Crate-private so nothing else can extract it.
    pub(crate) fn into_param(self) -> Value {
        Value::String(self.0)
    }

    #[cfg(test)]
    pub(crate) fn for_test(v: &str) -> Self {
        Attestation(v.to_owned())
    }
}

/// Why a consent-bearing call was refused host-side. Messages are static and never contain
/// the attestation, the file contents or a path under the user's home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentError {
    /// The op needs a person, but the UI confirmation flow did not set `human_confirmed`.
    NotConfirmed,
    /// No attestation: `tammad` is not running with this Desktop as its consent surface.
    Unavailable,
    /// The attestation file exists but is not an owner-only regular file.
    Insecure,
    /// The attestation file does not hold a well-formed value.
    Malformed,
}

impl ConsentError {
    pub fn code(self) -> &'static str {
        match self {
            ConsentError::NotConfirmed => "CONSENT.NOT_CONFIRMED",
            ConsentError::Unavailable => "CONSENT.UNAVAILABLE",
            ConsentError::Insecure => "CONSENT.INSECURE",
            ConsentError::Malformed => "CONSENT.MALFORMED",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            ConsentError::NotConfirmed => {
                "this native action needs explicit confirmation from a person in the Desktop"
            }
            ConsentError::Unavailable => {
                "Approval is unavailable: the background service is not running with this app as its approval window"
            }
            ConsentError::Insecure => {
                "native consent refused: the attestation file is not an owner-only regular file"
            }
            ConsentError::Malformed => "native consent refused: the attestation file is malformed",
        }
    }
}

/// `<state_root>/native/consent.attest`.
pub fn attestation_path(state_root: &Path) -> PathBuf {
    state_root.join(NATIVE_DIR).join(ATTESTATION_FILE)
}

/// This Desktop's canonical executable: the path `tammad` must be configured with as its
/// `native_consent_executable` for human consent to verify (the daemon compares it with the
/// kernel-reported executable of the connected peer).
pub fn consent_surface_executable() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok())
}

/// Reads the attestation for the state root resolved like the daemon link does
/// (`TAMMA_HOME` if absolute, else `~/.tamma`). Never cached: every call re-reads the file.
pub fn read_current() -> Result<Attestation, ConsentError> {
    let env = std::env::var("TAMMA_HOME").ok();
    let home = crate::daemon_link::user_home();
    let root =
        crate::ipc::tamma_home(env.as_deref(), home.as_deref()).ok_or(ConsentError::Unavailable)?;
    read_attestation(&root)
}

/// Reads and validates `<state_root>/native/consent.attest`.
#[cfg(unix)]
pub fn read_attestation(state_root: &Path) -> Result<Attestation, ConsentError> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let path = attestation_path(state_root);
    let before = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ConsentError::Unavailable)
        }
        Err(_) => return Err(ConsentError::Insecure),
    };
    owner_only(&before)?;
    // O_NOFOLLOW + a post-open identity check close the swap-after-stat window.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| ConsentError::Insecure)?;
    let opened = file.metadata().map_err(|_| ConsentError::Insecure)?;
    owner_only(&opened)?;
    if opened.dev() != before.dev() || opened.ino() != before.ino() {
        return Err(ConsentError::Insecure);
    }
    if opened.len() > MAX_ATTESTATION_BYTES {
        return Err(ConsentError::Malformed);
    }
    let mut raw = String::new();
    file.take(MAX_ATTESTATION_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|_| ConsentError::Malformed)?;
    let value = raw.trim();
    let well_formed = !value.is_empty()
        && value.len() as u64 <= MAX_ATTESTATION_BYTES
        && value.bytes().all(|b| b.is_ascii_alphanumeric());
    if !well_formed {
        return Err(ConsentError::Malformed);
    }
    Ok(Attestation(value.to_owned()))
}

/// `tammad` cannot verify a consent surface off Unix (no kernel peer executable), so the
/// Desktop never presents an attestation there.
#[cfg(not(unix))]
pub fn read_attestation(_state_root: &Path) -> Result<Attestation, ConsentError> {
    Err(ConsentError::Unavailable)
}

#[cfg(unix)]
fn owner_only(meta: &std::fs::Metadata) -> Result<(), ConsentError> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let ok = meta.file_type().is_file() && meta.uid() == euid && meta.mode() & 0o077 == 0;
    if ok {
        Ok(())
    } else {
        Err(ConsentError::Insecure)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const VALUE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tamma-consent-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(dir.join(NATIVE_DIR)).unwrap();
        dir
    }

    fn write(root: &Path, contents: &str, mode: u32) {
        let p = attestation_path(root);
        std::fs::write(&p, contents).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn reads_an_owner_only_attestation_fresh_every_time() {
        let r = root("ok");
        write(&r, VALUE, 0o600);
        let first = read_attestation(&r).unwrap().into_param();
        assert!(first.as_str() == Some(VALUE), "attestation round-trips");
        // A daemon restart re-mints the value; the next read sees the new one (no cache).
        let reminted = "f".repeat(64);
        write(&r, &reminted, 0o600);
        let second = read_attestation(&r).unwrap().into_param();
        assert!(second.as_str() == Some(reminted.as_str()), "never cached");
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn refuses_missing_insecure_symlinked_and_malformed_files() {
        let r = root("bad");
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Unavailable);
        write(&r, VALUE, 0o644);
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Insecure);
        write(&r, VALUE, 0o640);
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Insecure);
        write(&r, "not an attestation!", 0o600);
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Malformed);
        write(&r, &"a".repeat(1024), 0o600);
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Malformed);
        write(&r, "   ", 0o600);
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Malformed);

        let target = r.join("elsewhere");
        std::fs::write(&target, VALUE).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(attestation_path(&r)).unwrap();
        std::os::unix::fs::symlink(&target, attestation_path(&r)).unwrap();
        assert_eq!(read_attestation(&r).unwrap_err(), ConsentError::Insecure);
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn debug_and_errors_never_reveal_the_value() {
        let r = root("redact");
        write(&r, VALUE, 0o600);
        let a = read_attestation(&r).unwrap();
        let shown = format!("{a:?}");
        assert!(!shown.contains(VALUE), "Debug is redacted");
        assert_eq!(shown, "Attestation(<redacted>)");
        for e in [
            ConsentError::NotConfirmed,
            ConsentError::Unavailable,
            ConsentError::Insecure,
            ConsentError::Malformed,
        ] {
            assert!(!e.message().contains(VALUE) && !format!("{e:?}").contains(VALUE));
            assert!(e.code().starts_with("CONSENT."));
        }
        std::fs::remove_dir_all(r).ok();
    }

    #[test]
    fn consent_surface_is_the_canonical_current_executable() {
        let exe = consent_surface_executable().expect("current_exe resolves");
        assert!(exe.is_absolute());
        assert_eq!(std::fs::canonicalize(&exe).unwrap(), exe);
    }
}
