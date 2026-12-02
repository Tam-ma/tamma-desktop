//! Where the installed `agy` keeps an account's state and sign-in, and whether an Antigravity
//! account with a sign-in of its own can run on it.
//!
//! * **Up to 1.5.21** (and the older `antigravity-acp` binary), `agy` kept everything under
//!   `GEMINI_HOME`: its state in `<GEMINI_HOME>/antigravity-acp`, and, with
//!   `AGY_ACP_FORCE_FILE_STORAGE=1`, its sign-in in a file there. A separate account had a
//!   sign-in of its own.
//! * **From 1.5.22**, `agy` reads neither variable. Its state is `$HOME/.gemini/antigravity-cli`
//!   (or `--gemini-dir`), and its sign-in is one entry in the system keyring, whatever folder
//!   is used: on macOS the login Keychain item `gemini` / `antigravity`. `--gemini-dir` moves
//!   the state only. Changing `HOME` hides the login Keychain on macOS, but that is not a
//!   supported way to keep accounts apart, and it would also hide the person's own dotfiles from
//!   every tool `agy` runs.
//!
//! So on 1.5.22 and later, an account set to keep its own sign-in would silently run as this
//! computer's Antigravity account. Tamma refuses to run, sign in or check such an account and
//! says why ([`shared_sign_in_refusal`]). An account on the normal sign-in keeps working, and
//! its session logs are read from wherever that version writes them ([`conversations_dir`]).
//!
//! The version comes from `<agy> --version`, cached per executable by its size and modified
//! time. A version that cannot be read counts as 1.5.22 or later, so an unknown `agy` never
//! runs a separate account as the wrong one.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::driver::{DriverContext, ErrorKind, ProviderError};
use crate::ids::DriverKind;
use crate::registry::AccountHome;

/// The first `agy` version that keeps one sign-in for every folder.
pub const FIRST_SHARED_SIGN_IN: (u64, u64, u64) = (1, 5, 22);

/// Why a separate Antigravity account cannot run on this `agy`. Shown on the account.
pub const SHARED_SIGN_IN_MESSAGE: &str = "agy 1.5.22 and later always use this computer's \
    normal Antigravity sign-in, so this separate account would run as that account instead. \
    Tamma won't run it. Switch this account to the normal sign-in, or install agy 1.5.21 or \
    earlier.";

/// How the installed `agy` lays out an account's state and sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyLayout {
    /// 1.5.21 and earlier, and `antigravity-acp`: state and sign-in under `GEMINI_HOME`,
    /// sessions in `<GEMINI_HOME>/antigravity-acp/conversations`.
    GeminiHome,
    /// 1.5.22 and later, or a version that cannot be read: one shared sign-in, sessions in
    /// `$HOME/.gemini/antigravity-cli/conversations`.
    SharedSignIn,
}

/// The layout for an `agy` that printed `version` (`None` when it printed none).
pub fn layout_for_version(version: Option<&str>) -> AgyLayout {
    let parsed = version.and_then(|v| {
        let core = v.trim().split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let found = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(found)
    });
    match parsed {
        Some(v) if v < FIRST_SHARED_SIGN_IN => AgyLayout::GeminiHome,
        _ => AgyLayout::SharedSignIn,
    }
}

/// The Antigravity entrypoint for an account: an absolute `config.binary`, else the first of
/// `agy` and `antigravity-acp` found on the account's `PATH`, else `antigravity-acp`.
pub fn program(ctx: &DriverContext) -> String {
    if let Some(program) = crate::drivers::codex::absolute_config_path(&ctx.instance, "binary") {
        return program;
    }
    let env: Vec<_> = ctx.env.vars().clone().into_iter().collect();
    crate::detect::driver_binary_candidates(&DriverKind::Antigravity)
        .iter()
        .find_map(|name| crate::detect::resolve_executable_in_env(name, &env, cfg!(windows)))
        .map_or_else(
            || "antigravity-acp".to_owned(),
            |path| path.to_string_lossy().into_owned(),
        )
}

type Fingerprint = (u64, Option<SystemTime>);

fn cache() -> &'static Mutex<HashMap<PathBuf, (Fingerprint, AgyLayout)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Fingerprint, AgyLayout)>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The layout of the `agy` at `program`, run with `env`. `antigravity-acp` is the older layout
/// without asking; anything else is asked for its version once per executable.
pub fn layout(program: &str, env: &BTreeMap<String, String>) -> AgyLayout {
    let path = Path::new(program);
    if path
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("antigravity-acp"))
    {
        return AgyLayout::GeminiHome;
    }
    let pairs: Vec<(String, String)> = env.clone().into_iter().collect();
    let resolved = if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        crate::detect::resolve_executable_in_env(program, &pairs, cfg!(windows))
    };
    let Some(resolved) = resolved else {
        return AgyLayout::SharedSignIn;
    };
    let Ok(meta) = std::fs::metadata(&resolved) else {
        return AgyLayout::SharedSignIn;
    };
    let print: Fingerprint = (meta.len(), meta.modified().ok());
    if let Some((seen, layout)) = cache().lock().ok().and_then(|c| c.get(&resolved).copied()) {
        if seen == print {
            return layout;
        }
    }
    let Ok(out) = crate::detect::run_probe_command(
        &resolved.to_string_lossy(),
        &["--version".to_owned()],
        &pairs,
        None,
        crate::detect::VERSION_PROBE_TIMEOUT,
    ) else {
        return AgyLayout::SharedSignIn;
    };
    let version = crate::detect::parse_cli_version(&out.stdout, &out.stderr, out.success);
    let layout = layout_for_version(version.as_deref());
    // A slow start is asked again next time rather than remembered.
    if !out.timed_out {
        if let Ok(mut c) = cache().lock() {
            if c.len() >= 16 {
                c.clear();
            }
            c.insert(resolved, (print, layout));
        }
    }
    layout
}

/// The layout of this account's `agy`.
pub fn account_layout(ctx: &DriverContext) -> AgyLayout {
    layout(&program(ctx), ctx.env.vars())
}

/// The error a separate account gets on an `agy` that shares one sign-in: it needs attention
/// (it is set aside like an account that must sign in again), and the message says why.
pub fn shared_sign_in_error() -> ProviderError {
    ProviderError::new(ErrorKind::AuthExpired, SHARED_SIGN_IN_MESSAGE)
}

/// `Some` when this is an Antigravity account set to keep its own sign-in (a separate account,
/// or an existing folder) and its `agy` cannot keep that sign-in apart. Normal sign-in
/// accounts and other drivers never ask `agy` anything here.
pub fn shared_sign_in_refusal(ctx: &DriverContext) -> Option<ProviderError> {
    if ctx.instance.driver != DriverKind::Antigravity
        || ctx.instance.account_home == AccountHome::System
    {
        return None;
    }
    (account_layout(ctx) == AgyLayout::SharedSignIn).then(shared_sign_in_error)
}

/// The folder holding this account's `agy` session databases (`<session id>.db`):
///
/// * [`AgyLayout::GeminiHome`]: `<GEMINI_HOME>/antigravity-acp/conversations`, with the Gemini
///   home this account's `agy` runs with;
/// * [`AgyLayout::SharedSignIn`]: `$HOME/.gemini/antigravity-cli/conversations` for an account
///   on the normal sign-in. A separate account never runs there, so it has none.
pub fn conversations_dir(ctx: &DriverContext, layout: AgyLayout) -> Option<PathBuf> {
    match layout {
        AgyLayout::GeminiHome => Some(
            crate::drivers::antigravity_errors::gemini_home(ctx)?
                .join("antigravity-acp")
                .join("conversations"),
        ),
        AgyLayout::SharedSignIn => {
            if ctx.instance.account_home != AccountHome::System {
                return None;
            }
            let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            ctx.env
                .get(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| {
                    h.join(".gemini")
                        .join("antigravity-cli")
                        .join("conversations")
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_before_1_5_22_keep_their_own_sign_in() {
        for v in ["1.5.21", "1.4.9", "0.9.0", "1.5.21-beta.1", " 1.5.0 "] {
            assert_eq!(layout_for_version(Some(v)), AgyLayout::GeminiHome, "{v}");
        }
    }

    #[test]
    fn later_or_unreadable_versions_share_one_sign_in() {
        for v in [
            "1.5.22",
            "1.5.22-rc.1",
            "1.6.0",
            "2.0.0",
            "1.5",
            "x.y.z",
            "1.5.22.1",
            "",
        ] {
            assert_eq!(layout_for_version(Some(v)), AgyLayout::SharedSignIn, "{v}");
        }
        assert_eq!(layout_for_version(None), AgyLayout::SharedSignIn);
    }

    #[test]
    fn the_older_binary_is_never_asked() {
        let env = BTreeMap::new();
        assert_eq!(layout("antigravity-acp", &env), AgyLayout::GeminiHome);
        assert_eq!(
            layout("/nowhere/antigravity-acp", &env),
            AgyLayout::GeminiHome
        );
        assert_eq!(layout("/nowhere/agy", &env), AgyLayout::SharedSignIn);
    }

    #[cfg(unix)]
    fn fake_agy(dir: &Path, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("agy");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\nexit 1\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_fake_agy_is_asked_its_version_and_asked_again_once_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let env = BTreeMap::from([("PATH".to_owned(), dir.path().display().to_string())]);
        let agy = fake_agy(dir.path(), "1.5.21");
        assert_eq!(layout("agy", &env), AgyLayout::GeminiHome);
        assert_eq!(layout(&agy.to_string_lossy(), &env), AgyLayout::GeminiHome);
        // An update replaces the executable: a new size is a new answer.
        fake_agy(dir.path(), "1.5.22 (update)");
        assert_eq!(
            layout(&agy.to_string_lossy(), &env),
            AgyLayout::SharedSignIn
        );
    }
}
