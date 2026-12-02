//! Where the installed `agy` keeps an account's state and sign-in, and whether an Antigravity
//! account with a sign-in of its own can run on it.
//!
//! * **Up to 1.5.21** (and the older `antigravity-acp` binary), `agy` kept everything under
//!   `GEMINI_HOME`: its state in `<GEMINI_HOME>/antigravity-acp`, and, with
//!   `AGY_ACP_FORCE_FILE_STORAGE=1`, its sign-in in a file there. A separate account had a
//!   sign-in of its own.
//! * **From 1.5.22**, `agy` reads neither variable. Its state is `$HOME/.gemini/<app data dir>`
//!   (`--gemini-dir`, `--app-data-dir`, default `antigravity-cli`), and its sign-in is one entry
//!   in the system keyring whatever folder is used: on macOS the login Keychain item `gemini` /
//!   `antigravity`. Both flags move the state only. Changing `HOME` hides the login Keychain on
//!   macOS, but that is not a supported way to keep accounts apart, and it would also hide the
//!   person's own dotfiles from every tool `agy` runs.
//!
//! So on 1.5.22 and later, an account set to keep its own sign-in would silently run as this
//! computer's Antigravity account. Tamma does not run, sign in, check or list models for such an
//! account, and says why ([`shared_sign_in_refusal`], code [`SHARED_SIGN_IN_CODE`]). An account
//! on the normal sign-in keeps working. Its sessions stay in `~/.gemini/antigravity-acp`, as they
//! did before 1.5.22 (`--app-data-dir`, [`launch_args`]), apart from the person's own `agy`
//! history and settings, and its session logs are read there ([`conversations_dir`]).
//!
//! The version comes from `<agy> --version`, cached per executable by its size, modified and
//! changed times and file id. A version that cannot be read counts as 1.5.22 or later, so an
//! unknown `agy` never runs a separate account as the wrong one.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::driver::{DriverContext, ErrorKind, ProviderError, ReasonCode};
use crate::ids::DriverKind;
use crate::registry::AccountHome;

/// The first `agy` version that keeps one sign-in for every folder.
pub const FIRST_SHARED_SIGN_IN: (u64, u64, u64) = (1, 5, 22);

/// The stable reason code the app translates for [`SHARED_SIGN_IN_MESSAGE`]
/// ([`ReasonCode::AgySharedSignIn`] on the wire).
pub const SHARED_SIGN_IN_CODE: &str = "agy_shared_sign_in";

/// Why a separate Antigravity account cannot run on this `agy` (English, for logs and errors).
pub const SHARED_SIGN_IN_MESSAGE: &str = "agy 1.5.22 and later always use this computer's \
    normal Antigravity sign-in, so this separate account would run as that account instead. \
    Tamma won't run it. Switch this account to the normal sign-in, or install agy 1.5.21 or \
    earlier.";

/// The `agy` app data folder Tamma's own sessions use under the Gemini folder: the name `agy`
/// itself used for its ACP agent before 1.5.22.
pub const TAMMA_APP_DATA_DIR: &str = "antigravity-acp";

/// How the installed `agy` lays out an account's state and sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyLayout {
    /// 1.5.21 and earlier, and `antigravity-acp`: state and sign-in under `GEMINI_HOME`,
    /// sessions in `<GEMINI_HOME>/antigravity-acp/conversations`.
    GeminiHome,
    /// 1.5.22 and later, or a version that cannot be read: one shared sign-in, state under
    /// `$HOME/.gemini/<app data dir>`.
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

/// Whether `program` is the older `antigravity-acp` binary, which always keeps the old layout.
fn is_legacy_binary(program: &str) -> bool {
    Path::new(program)
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("antigravity-acp"))
}

/// The layout of the executable at `program` that printed `version` to `--version`.
pub fn layout_of(program: &str, version: Option<&str>) -> AgyLayout {
    if is_legacy_binary(program) {
        AgyLayout::GeminiHome
    } else {
        layout_for_version(version)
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

/// What identifies one build of an executable: replacing it, even in place, changes this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
}

impl Fingerprint {
    fn of(meta: &std::fs::Metadata) -> Fingerprint {
        Fingerprint {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            unix: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        }
    }
}

fn cache() -> &'static Mutex<HashMap<PathBuf, (Fingerprint, AgyLayout)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Fingerprint, AgyLayout)>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The layout of the `agy` at `program`, run with `env`. `antigravity-acp` is the older layout
/// without asking; anything else is found the way it is launched (`PATH`, `PATHEXT`) and asked
/// for its version once per build.
pub fn layout(program: &str, env: &BTreeMap<String, String>) -> AgyLayout {
    if is_legacy_binary(program) {
        return AgyLayout::GeminiHome;
    }
    let pairs: Vec<(String, String)> = env.clone().into_iter().collect();
    let Some(resolved) = crate::detect::resolve_executable_in_env(program, &pairs, cfg!(windows))
    else {
        return AgyLayout::SharedSignIn;
    };
    let Ok(meta) = std::fs::metadata(&resolved) else {
        return AgyLayout::SharedSignIn;
    };
    let print = Fingerprint::of(&meta);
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

/// Whether this account keeps a sign-in of its own (a separate account, or an existing folder).
pub fn wants_own_sign_in(home: &AccountHome) -> bool {
    *home != AccountHome::System
}

/// The error a separate account gets on an `agy` that shares one sign-in: the account is set
/// aside (work moves to the next one), and [`ProviderError::code`] says why.
pub fn shared_sign_in_error() -> ProviderError {
    ProviderError::new(ErrorKind::CannotRun, SHARED_SIGN_IN_MESSAGE)
        .with_code(ReasonCode::AgySharedSignIn)
}

/// `Some` when this is an Antigravity account set to keep its own sign-in and its `agy` cannot
/// keep that sign-in apart. Normal sign-in accounts and other drivers never ask `agy` here.
pub fn shared_sign_in_refusal(ctx: &DriverContext) -> Option<ProviderError> {
    if ctx.instance.driver != DriverKind::Antigravity
        || !wants_own_sign_in(&ctx.instance.account_home)
    {
        return None;
    }
    (account_layout(ctx) == AgyLayout::SharedSignIn).then(shared_sign_in_error)
}

/// Whether Tamma chooses `agy`'s arguments for this launch: `agy` itself, with no
/// `config.args` of the person's own.
fn tamma_args(ctx: &DriverContext, program: &str) -> bool {
    Path::new(program)
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("agy"))
        && ctx.instance.config.get("args").is_none()
}

/// The arguments Tamma starts `agy` with, when it chooses them: `acp`, and on 1.5.22 and later
/// `--app-data-dir antigravity-acp`, so Tamma's sessions stay out of the person's own `agy`
/// history and settings (the sign-in is not affected).
pub fn launch_args(ctx: &DriverContext, program: &str) -> Option<Vec<String>> {
    if !tamma_args(ctx, program) {
        return None;
    }
    Some(match layout(program, ctx.env.vars()) {
        AgyLayout::GeminiHome => vec!["acp".into()],
        AgyLayout::SharedSignIn => vec![
            "acp".into(),
            "--app-data-dir".into(),
            TAMMA_APP_DATA_DIR.into(),
        ],
    })
}

/// The folder holding this account's `agy` session databases (`<session id>.db`):
///
/// * [`AgyLayout::GeminiHome`]: `<GEMINI_HOME>/antigravity-acp/conversations`, with the Gemini
///   home this account's `agy` runs with;
/// * [`AgyLayout::SharedSignIn`], for an account on the normal sign-in:
///   `$HOME/.gemini/antigravity-acp/conversations` when Tamma chose the arguments
///   ([`launch_args`]), else `agy`'s default `$HOME/.gemini/antigravity-cli/conversations`.
///   A separate account never runs there, so it has none.
pub fn conversations_dir(ctx: &DriverContext, layout: AgyLayout) -> Option<PathBuf> {
    match layout {
        AgyLayout::GeminiHome => Some(
            crate::drivers::antigravity_errors::gemini_home(ctx)?
                .join("antigravity-acp")
                .join("conversations"),
        ),
        AgyLayout::SharedSignIn => {
            if wants_own_sign_in(&ctx.instance.account_home) {
                return None;
            }
            let app_dir = if tamma_args(ctx, &program(ctx)) {
                TAMMA_APP_DATA_DIR
            } else {
                "antigravity-cli"
            };
            let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            ctx.env
                .get(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".gemini").join(app_dir).join("conversations"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_code_is_the_same_everywhere() {
        assert_eq!(ReasonCode::AgySharedSignIn.as_str(), SHARED_SIGN_IN_CODE);
        assert_eq!(
            serde_json::to_value(ReasonCode::AgySharedSignIn).unwrap(),
            SHARED_SIGN_IN_CODE
        );
        let newer: ReasonCode = serde_json::from_value(serde_json::json!("from_later")).unwrap();
        assert_eq!(newer, ReasonCode::Other);
    }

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
        // A self-update rewrites the same file in place, at the same size: still a new answer.
        fake_agy(dir.path(), "1.5.22");
        assert_eq!(
            layout(&agy.to_string_lossy(), &env),
            AgyLayout::SharedSignIn
        );
        // And one replaced by a new file.
        std::fs::remove_file(&agy).unwrap();
        fake_agy(dir.path(), "1.5.20");
        assert_eq!(layout(&agy.to_string_lossy(), &env), AgyLayout::GeminiHome);
    }

    #[test]
    fn the_older_binary_and_a_reported_version_pick_the_layout() {
        assert_eq!(
            layout_of("/x/antigravity-acp", Some("9.9.9")),
            AgyLayout::GeminiHome
        );
        assert_eq!(layout_of("/x/agy", Some("1.5.21")), AgyLayout::GeminiHome);
        assert_eq!(layout_of("/x/agy", None), AgyLayout::SharedSignIn);
    }
}
