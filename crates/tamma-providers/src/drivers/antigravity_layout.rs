//! Where the installed `agy` keeps an account's state and sign-in, and how Tamma keeps a
//! separate Antigravity account on a sign-in of its own.
//!
//! * **Up to 1.5.21** (and the older `antigravity-acp` binary), `agy` kept everything under
//!   `GEMINI_HOME`: its state in `<GEMINI_HOME>/antigravity-acp`, and, with
//!   `AGY_ACP_FORCE_FILE_STORAGE=1`, its sign-in in a file there.
//! * **From 1.5.22**, `agy`'s state is `<gemini dir>/<app data dir>` (`--gemini-dir`,
//!   `--app-data-dir`), and its sign-in is one entry in the system keyring by default, whatever
//!   folder is used. With [`FORCE_FILE_TOKEN_ENV`] set, `agy` keeps the sign-in in a file in the
//!   app data folder instead and never falls back to the keyring.
//!
//! So on 1.5.22 and later a separate account runs `agy acp --gemini-dir <its folder>
//! --app-data-dir antigravity-acp` with [`FORCE_FILE_TOKEN_ENV`] ([`launch_args`],
//! [`own_sign_in_env`]). `HOME` stays the person's own. Before the first prompt on each new
//! `agy` process, Tamma reads that process's own log in the account's folder and goes on only
//! when it says the sign-in came from the file ([`confirm_own_sign_in`]). Otherwise the account
//! stops with [`SIGN_IN_UNCONFIRMED_CODE`] before anything is sent.
//!
//! An account on the normal sign-in keeps its sessions in `~/.gemini/antigravity-acp`, apart
//! from the person's own `agy` history and settings.
//!
//! The version comes from `<agy> --version`, cached per executable by its size, modified and
//! changed times and file id. A version that cannot be read counts as 1.5.22 or later.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::driver::{DriverContext, ErrorKind, ProviderError, ReasonCode};
use crate::ids::DriverKind;
use crate::registry::AccountHome;

/// The first `agy` version that keeps its sign-in in the system keyring by default.
pub const FIRST_KEYRING_SIGN_IN: (u64, u64, u64) = (1, 5, 22);

/// Makes `agy` 1.5.22+ keep its sign-in in a file in its app data folder, never the keyring.
pub const FORCE_FILE_TOKEN_ENV: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";

/// Stops `agy` updating itself while Tamma runs it: updates happen only from Settings.
pub const DISABLE_AUTO_UPDATE_ENV: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";

/// The file `agy` keeps a separate account's sign-in in, inside `<folder>/antigravity-acp`.
/// Tamma looks only at whether it exists, is not a link and is private: it never reads it.
// TODO(test sign-in): confirm the name and place with a real sign-in on agy 1.5.22.
pub const TOKEN_FILE_NAME: &str = "acp_token.json";

/// What `agy` writes to its own log when [`FORCE_FILE_TOKEN_ENV`] took effect.
const FILE_STORAGE_PHRASE: &str =
    "Using file-based token storage because AGY_CLI_FORCE_FILE_TOKEN_STORAGE is set";

/// What `agy` writes to its own log when it signed in from the system keyring.
const KEYRING_PHRASE: &str = "authenticated via keyring";

/// How long Tamma waits for `agy`'s log to confirm the sign-in before it stops.
pub const LOG_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// The most of one log file Tamma looks through.
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// The stable reason code the app translates for [`SIGN_IN_UNCONFIRMED_MESSAGE`]
/// ([`ReasonCode::AgySignInUnconfirmed`] on the wire).
pub const SIGN_IN_UNCONFIRMED_CODE: &str = "agy_sign_in_unconfirmed";

/// Why a separate account stopped before its prompt (English, for logs and errors).
pub const SIGN_IN_UNCONFIRMED_MESSAGE: &str = "Tamma couldn't confirm that this separate \
    Antigravity account is using its own sign-in, so it stopped before sending anything. Sign \
    in to this account again in Settings. If that doesn't help, update agy.";

/// The `agy` app data folder Tamma's own sessions use under the Gemini folder: the name `agy`
/// itself used for its ACP agent before 1.5.22.
pub const TAMMA_APP_DATA_DIR: &str = "antigravity-acp";

/// How the installed `agy` lays out an account's state and sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyLayout {
    /// 1.5.21 and earlier, and `antigravity-acp`: state and sign-in under `GEMINI_HOME`,
    /// sessions in `<GEMINI_HOME>/antigravity-acp/conversations`.
    GeminiHome,
    /// 1.5.22 and later, or a version that cannot be read: the sign-in is in the system keyring
    /// unless [`FORCE_FILE_TOKEN_ENV`] is set, state under `<gemini dir>/<app data dir>`.
    KeyringSignIn,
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
        Some(v) if v < FIRST_KEYRING_SIGN_IN => AgyLayout::GeminiHome,
        _ => AgyLayout::KeyringSignIn,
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
/// for its version once per build, through `agent_pids` ([`crate::detect::run_probe_command`]).
pub fn layout(
    program: &str,
    env: &BTreeMap<String, String>,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> AgyLayout {
    if is_legacy_binary(program) {
        return AgyLayout::GeminiHome;
    }
    let mut pairs: Vec<(String, String)> = env.clone().into_iter().collect();
    agy_env_pairs(&mut pairs);
    let Some(resolved) = crate::detect::resolve_executable_in_env(program, &pairs, cfg!(windows))
    else {
        return AgyLayout::KeyringSignIn;
    };
    let Ok(meta) = std::fs::metadata(&resolved) else {
        return AgyLayout::KeyringSignIn;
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
        agent_pids,
    ) else {
        return AgyLayout::KeyringSignIn;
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
    layout(&program(ctx), ctx.env.vars(), &ctx.agent_pids)
}

/// Whether this account keeps a sign-in of its own (a separate account, or an existing folder).
pub fn wants_own_sign_in(home: &AccountHome) -> bool {
    *home != AccountHome::System
}

/// The folder a separate account's `agy` keeps its state and sign-in in: its Gemini folder
/// (`GEMINI_HOME`, or the private one Tamma made for a separate account). `None` for an account
/// on the normal sign-in, and for one whose folder is unknown: never the person's `~/.gemini`.
pub fn own_folder(ctx: &DriverContext) -> Option<PathBuf> {
    match &ctx.instance.account_home {
        AccountHome::System => None,
        AccountHome::Isolated => crate::drivers::antigravity_errors::gemini_home(ctx),
        AccountHome::Custom(_) => ctx
            .env
            .get("GEMINI_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute()),
    }
}

/// Whether this is a separate Antigravity account on an `agy` that keeps its sign-in in the
/// keyring by default: it runs only with its own sign-in file, checked before each prompt.
pub fn needs_file_sign_in(ctx: &DriverContext, program: &str) -> bool {
    ctx.instance.driver == DriverKind::Antigravity
        && wants_own_sign_in(&ctx.instance.account_home)
        && layout(program, ctx.env.vars(), &ctx.agent_pids) == AgyLayout::KeyringSignIn
}

/// [`needs_file_sign_in`] for this account's own `agy`.
pub fn account_needs_file_sign_in(ctx: &DriverContext) -> bool {
    needs_file_sign_in(ctx, &program(ctx))
}

/// The error a separate account gets when its own sign-in could not be confirmed: the account
/// is set aside (work moves to the next one), and [`ProviderError::code`] says why.
pub fn sign_in_unconfirmed() -> ProviderError {
    ProviderError::new(ErrorKind::CannotRun, SIGN_IN_UNCONFIRMED_MESSAGE)
        .with_code(ReasonCode::AgySignInUnconfirmed)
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
/// history and settings. A separate account also gets `--gemini-dir <its folder>`.
pub fn launch_args(ctx: &DriverContext, program: &str) -> Option<Vec<String>> {
    if !tamma_args(ctx, program) {
        return None;
    }
    Some(match layout(program, ctx.env.vars(), &ctx.agent_pids) {
        AgyLayout::GeminiHome => vec!["acp".into()],
        AgyLayout::KeyringSignIn => {
            let mut args = vec!["acp".to_owned()];
            if wants_own_sign_in(&ctx.instance.account_home) {
                args.push("--gemini-dir".into());
                args.push(own_folder(ctx)?.to_string_lossy().into_owned());
            }
            args.push("--app-data-dir".into());
            args.push(TAMMA_APP_DATA_DIR.into());
            args
        }
    })
}

/// The arguments of a separate account's sign-in on 1.5.22 and later.
pub fn login_args(folder: &Path) -> Vec<String> {
    vec![
        "acp".into(),
        "--login".into(),
        "--gemini-dir".into(),
        folder.to_string_lossy().into_owned(),
        "--app-data-dir".into(),
        TAMMA_APP_DATA_DIR.into(),
    ]
}

/// Sets `key` to `value`, after removing the name in any spelling (`gemini_home` counts on
/// Windows, where names are not case-sensitive): Tamma's own values always win.
pub fn set_env(env: &mut BTreeMap<String, String>, key: &str, value: &str) {
    env.retain(|k, _| !k.eq_ignore_ascii_case(key));
    env.insert(key.to_owned(), value.to_owned());
}

/// What every `agy` process Tamma starts gets, whatever it is for (`--version`, `models`,
/// `usage`, a turn, a sign-in): automatic updates off. Updates happen only from Settings.
pub fn agy_env(env: &mut BTreeMap<String, String>) {
    set_env(env, DISABLE_AUTO_UPDATE_ENV, "true");
}

/// [`agy_env`] for an environment kept as pairs.
pub fn agy_env_pairs(env: &mut Vec<(String, String)>) {
    env.retain(|(k, _)| !k.eq_ignore_ascii_case(DISABLE_AUTO_UPDATE_ENV));
    env.push((DISABLE_AUTO_UPDATE_ENV.to_owned(), "true".to_owned()));
}

/// Sets what keeps a separate account on its own sign-in file on 1.5.22 and later. The older
/// variables are set too, so an older `agy` found later on the same path behaves the same.
pub fn own_sign_in_env(env: &mut BTreeMap<String, String>, folder: &Path) {
    set_env(env, FORCE_FILE_TOKEN_ENV, "1");
    set_env(env, "GEMINI_HOME", &folder.to_string_lossy());
    set_env(env, "AGY_ACP_FORCE_FILE_STORAGE", "1");
    agy_env(env);
}

/// The folder holding this account's `agy` session databases (`<session id>.db`):
///
/// * [`AgyLayout::GeminiHome`]: `<GEMINI_HOME>/antigravity-acp/conversations`, with the Gemini
///   home this account's `agy` runs with;
/// * [`AgyLayout::KeyringSignIn`]: for a separate account
///   `<its folder>/antigravity-acp/conversations`; for one on the normal sign-in
///   `$HOME/.gemini/antigravity-acp/conversations` when Tamma chose the arguments
///   ([`launch_args`]), else `agy`'s default `$HOME/.gemini/antigravity-cli/conversations`.
pub fn conversations_dir(ctx: &DriverContext, layout: AgyLayout) -> Option<PathBuf> {
    match layout {
        AgyLayout::GeminiHome => Some(
            crate::drivers::antigravity_errors::gemini_home(ctx)?
                .join("antigravity-acp")
                .join("conversations"),
        ),
        AgyLayout::KeyringSignIn => {
            let tamma = tamma_args(ctx, &program(ctx));
            if wants_own_sign_in(&ctx.instance.account_home) {
                // A separate account runs only with the arguments Tamma chose.
                return tamma
                    .then(|| own_folder(ctx))
                    .flatten()
                    .map(|g| g.join(TAMMA_APP_DATA_DIR).join("conversations"));
            }
            let app_dir = if tamma {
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

/// `<folder>/antigravity-acp`, or a folder inside it, when every step from the account's
/// folder down is a real folder (never a link) that stays inside it.
fn app_dir(folder: &Path, child: Option<&str>) -> Option<PathBuf> {
    let root = folder.canonicalize().ok()?;
    let mut path = root.clone();
    for part in [Some(TAMMA_APP_DATA_DIR), child].into_iter().flatten() {
        path.push(part);
        if !std::fs::symlink_metadata(&path).ok()?.file_type().is_dir() {
            return None;
        }
    }
    let real = path.canonicalize().ok()?;
    (real == path && real.starts_with(&root)).then_some(real)
}

/// Whether a separate account's sign-in file is in place: `<folder>/antigravity-acp/<file>`,
/// where neither the folder nor the file is a link and both stay inside the account's folder,
/// and (on Unix) only the folder's owner can read the file. A file others could read is made
/// private first, through the file itself. Its contents are never read.
pub fn sign_in_file_ok(folder: &Path) -> bool {
    let Some(dir) = app_dir(folder, None) else {
        return false;
    };
    let path = dir.join(TOKEN_FILE_NAME);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    meta.file_type().is_file() && private_to_owner(&dir, &path, &meta)
}

#[cfg(unix)]
fn private_to_owner(dir: &Path, path: &Path, seen: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    // Opened only to look at and fix its permissions: never followed through a link, never
    // waiting on something that isn't a file, and not one byte read.
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    // The very file that was looked at, owned by whoever owns the account's folder.
    let owner = std::fs::metadata(dir).map(|m| m.uid()).ok();
    if !meta.is_file()
        || (meta.dev(), meta.ino()) != (seen.dev(), seen.ino())
        || owner != Some(meta.uid())
    {
        return false;
    }
    if meta.mode() & 0o077 != 0
        && file
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .is_err()
    {
        return false;
    }
    file.metadata().is_ok_and(|m| m.mode() & 0o077 == 0)
}

/// Windows keeps the file's access in its folder's ACL, which Tamma made private.
#[cfg(not(unix))]
fn private_to_owner(_dir: &Path, _path: &Path, _seen: &std::fs::Metadata) -> bool {
    true
}

/// What one `agy` process's own log says about where its sign-in came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogVerdict {
    /// From the account's own file, and never the keyring.
    OwnFile,
    /// From the system keyring: this computer's account.
    Keyring,
    /// Nothing yet.
    Unknown,
}

/// How much clock difference between Tamma and the file system is allowed.
const CLOCK_SKEW: Duration = Duration::from_secs(2);

/// The account's `agy` logs as they were just before Tamma started a process: when, and how
/// long each log already was. Only what that process writes afterwards can confirm its sign-in,
/// so a log left by an earlier process with the same id never counts.
#[derive(Debug, Clone)]
pub struct LogBaseline {
    folder: PathBuf,
    started: SystemTime,
    lengths: HashMap<std::ffi::OsString, u64>,
}

impl LogBaseline {
    /// Taken right before the process is started.
    pub fn before_launch(folder: PathBuf) -> LogBaseline {
        let started = SystemTime::now();
        let mut lengths = HashMap::new();
        if let Some(dir) = app_dir(&folder, Some("log")) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten().take(4096) {
                    // `DirEntry::metadata` never follows a link.
                    if let Ok(meta) = entry.metadata() {
                        lengths.insert(entry.file_name(), meta.len());
                    }
                }
            }
        }
        LogBaseline {
            folder,
            started,
            lengths,
        }
    }

    /// The account folder the logs are in.
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

/// Reads only what was written after `baseline` to the log `agy` keeps for process `pid` in
/// `<folder>/antigravity-acp/log` (`acp-server-<time>-<pid>.log`), looking only for two fixed
/// phrases. No line is kept, returned or logged. Only that one folder is ever looked in.
pub fn read_log_verdict(baseline: &LogBaseline, pid: u32) -> LogVerdict {
    let Some(dir) = app_dir(&baseline.folder, Some("log")) else {
        return LogVerdict::Unknown;
    };
    let suffix = format!("-{pid}.log");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return LogVerdict::Unknown;
    };
    let not_before = baseline
        .started
        .checked_sub(CLOCK_SKEW)
        .unwrap_or(baseline.started);
    let mut verdict = LogVerdict::Unknown;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(text_name) = name.to_str() else {
            continue;
        };
        if !text_name.starts_with("acp-server-") || !text_name.ends_with(&suffix) {
            continue;
        }
        // A plain file only (never a link), written to since the process started.
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.file_type().is_file() || meta.modified().map_or(true, |m| m < not_before) {
            continue;
        }
        let before = baseline.lengths.get(&name).copied().unwrap_or(0);
        let from = if meta.len() >= before { before } else { 0 };
        let Some(text) = read_from(&entry.path(), from) else {
            continue;
        };
        if text.contains(KEYRING_PHRASE) {
            return LogVerdict::Keyring;
        }
        if text.contains(FILE_STORAGE_PHRASE) {
            verdict = LogVerdict::OwnFile;
        }
    }
    verdict
}

/// A log's text from byte `from` on, bounded, opened without following a link.
fn read_from(path: &Path, from: u64) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let mut file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_LOG_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Confirms that the `agy` process `pid`, started after `baseline`, signed in from the
/// account's own file, waiting up to `timeout` for its log. Anything else, including no log or
/// no process id, is an error: the caller stops before the prompt.
pub fn confirm_own_sign_in(
    baseline: &LogBaseline,
    pid: Option<u32>,
    timeout: Duration,
) -> Result<(), ProviderError> {
    let Some(pid) = pid else {
        return Err(sign_in_unconfirmed());
    };
    let deadline = Instant::now() + timeout;
    loop {
        match read_log_verdict(baseline, pid) {
            LogVerdict::OwnFile => return Ok(()),
            LogVerdict::Keyring => return Err(sign_in_unconfirmed()),
            LogVerdict::Unknown if Instant::now() >= deadline => return Err(sign_in_unconfirmed()),
            LogVerdict::Unknown => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_code_is_the_same_everywhere() {
        assert_eq!(
            ReasonCode::AgySignInUnconfirmed.as_str(),
            SIGN_IN_UNCONFIRMED_CODE
        );
        assert_eq!(
            serde_json::to_value(ReasonCode::AgySignInUnconfirmed).unwrap(),
            SIGN_IN_UNCONFIRMED_CODE
        );
        // The code #164 used is gone: an older saved one reads as a code from elsewhere.
        for other in ["from_later", "agy_shared_sign_in"] {
            let code: ReasonCode = serde_json::from_value(serde_json::json!(other)).unwrap();
            assert_eq!(code, ReasonCode::Other);
        }
    }

    fn log_path(folder: &Path, pid: u32) -> PathBuf {
        let dir = folder.join(TAMMA_APP_DATA_DIR).join("log");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("acp-server-20261202_063215-{pid}.log"))
    }

    fn write_log(folder: &Path, pid: u32, text: &str) {
        std::fs::write(log_path(folder, pid), text).unwrap();
    }

    fn append_log(folder: &Path, pid: u32, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(log_path(folder, pid))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    const FILE_LINE: &str = "I1202 storage.go:1] Using file-based token storage because \
        AGY_CLI_FORCE_FILE_TOKEN_STORAGE is set\n";

    #[test]
    fn the_log_of_this_very_process_decides() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path();
        let baseline = LogBaseline::before_launch(g.to_path_buf());
        assert_eq!(baseline.folder(), g);
        assert_eq!(read_log_verdict(&baseline, 4242), LogVerdict::Unknown);
        // Another process's log never counts, even one that says the right thing.
        write_log(g, 42420, FILE_LINE);
        write_log(g, 424, FILE_LINE);
        assert_eq!(read_log_verdict(&baseline, 4242), LogVerdict::Unknown);
        write_log(g, 4242, "I1202 started\n");
        assert_eq!(read_log_verdict(&baseline, 4242), LogVerdict::Unknown);
        write_log(g, 4242, FILE_LINE);
        assert_eq!(read_log_verdict(&baseline, 4242), LogVerdict::OwnFile);
        assert!(confirm_own_sign_in(&baseline, Some(4242), Duration::ZERO).is_ok());
        // The keyring wins over anything else in the same log.
        append_log(g, 4242, "I1202 auth.go:9] authenticated via keyring\n");
        assert_eq!(read_log_verdict(&baseline, 4242), LogVerdict::Keyring);
        let err = confirm_own_sign_in(&baseline, Some(4242), Duration::from_secs(5)).unwrap_err();
        assert_eq!(err.kind, ErrorKind::CannotRun);
        assert_eq!(err.code, Some(ReasonCode::AgySignInUnconfirmed));
        assert_eq!(err.message, SIGN_IN_UNCONFIRMED_MESSAGE);
    }

    /// A log an earlier process left under the same process id says nothing about this one:
    /// only what is written after Tamma starts the process counts.
    #[test]
    fn a_stale_log_for_the_same_process_id_never_counts() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path();
        write_log(g, 77, FILE_LINE);
        let baseline = LogBaseline::before_launch(g.to_path_buf());
        assert_eq!(read_log_verdict(&baseline, 77), LogVerdict::Unknown);
        // The new process writes to the same file, but not the phrase.
        append_log(g, 77, "I1202 started again\n");
        assert_eq!(read_log_verdict(&baseline, 77), LogVerdict::Unknown);
        assert!(confirm_own_sign_in(&baseline, Some(77), Duration::from_millis(100)).is_err());
        // Only once this process says so.
        append_log(g, 77, FILE_LINE);
        assert_eq!(read_log_verdict(&baseline, 77), LogVerdict::OwnFile);
    }

    /// A log not written since the process started is skipped, whatever it says.
    #[test]
    fn an_old_log_is_skipped_by_its_time() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path();
        let mut baseline = LogBaseline::before_launch(g.to_path_buf());
        write_log(g, 78, FILE_LINE);
        assert_eq!(read_log_verdict(&baseline, 78), LogVerdict::OwnFile);
        baseline.started = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(read_log_verdict(&baseline, 78), LogVerdict::Unknown);
    }

    #[test]
    fn no_log_or_no_process_id_stops_before_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let baseline = LogBaseline::before_launch(dir.path().to_path_buf());
        let started = Instant::now();
        let err = confirm_own_sign_in(&baseline, Some(7), Duration::from_millis(150)).unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(150));
        assert_eq!(err.code, Some(ReasonCode::AgySignInUnconfirmed));
        write_log(dir.path(), 7, FILE_LINE);
        assert!(confirm_own_sign_in(&baseline, None, Duration::ZERO).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_log_folder_or_sign_in_file_never_counts() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = elsewhere.path().join("x.log");
        std::fs::write(&real, FILE_LINE).unwrap();
        let baseline = LogBaseline::before_launch(dir.path().to_path_buf());
        let logs = dir.path().join(TAMMA_APP_DATA_DIR).join("log");
        std::fs::create_dir_all(&logs).unwrap();
        std::os::unix::fs::symlink(&real, logs.join("acp-server-1-9.log")).unwrap();
        assert_eq!(read_log_verdict(&baseline, 9), LogVerdict::Unknown);

        let token = dir.path().join(TAMMA_APP_DATA_DIR).join(TOKEN_FILE_NAME);
        std::os::unix::fs::symlink(&real, &token).unwrap();
        assert!(!sign_in_file_ok(dir.path()));

        // A `log` folder that is a link to somewhere else.
        std::fs::remove_dir_all(&logs).unwrap();
        let other_logs = elsewhere.path().join("log");
        std::fs::create_dir_all(&other_logs).unwrap();
        std::fs::write(other_logs.join("acp-server-1-9.log"), FILE_LINE).unwrap();
        std::os::unix::fs::symlink(&other_logs, &logs).unwrap();
        assert_eq!(read_log_verdict(&baseline, 9), LogVerdict::Unknown);
    }

    /// The sign-in file counts only inside the account's own `antigravity-acp` folder: a linked
    /// `antigravity-acp` pointing elsewhere is refused, even with a private file there.
    #[cfg(unix)]
    #[test]
    fn a_linked_app_folder_never_counts() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join(TOKEN_FILE_NAME);
        std::fs::write(&file, "x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), dir.path().join(TAMMA_APP_DATA_DIR)).unwrap();
        assert!(!sign_in_file_ok(dir.path()));
    }

    #[test]
    fn the_sign_in_file_is_checked_without_being_read() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!sign_in_file_ok(dir.path()));
        let acp = dir.path().join(TAMMA_APP_DATA_DIR);
        std::fs::create_dir_all(acp.join(TOKEN_FILE_NAME)).unwrap();
        assert!(!sign_in_file_ok(dir.path()), "a folder is not a sign-in");
        std::fs::remove_dir(acp.join(TOKEN_FILE_NAME)).unwrap();
        std::fs::write(acp.join(TOKEN_FILE_NAME), "not looked at").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = acp.join(TOKEN_FILE_NAME);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(sign_in_file_ok(dir.path()));
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "made private to its owner");
        }
        assert!(sign_in_file_ok(dir.path()));
    }

    #[test]
    fn a_separate_account_signs_in_to_its_own_folder() {
        let g = Path::new("/profiles/work/driver-home");
        let args = login_args(g);
        assert_eq!(
            args,
            [
                "acp",
                "--login",
                "--gemini-dir",
                "/profiles/work/driver-home",
                "--app-data-dir",
                "antigravity-acp"
            ]
        );
        let mut env = BTreeMap::new();
        own_sign_in_env(&mut env, g);
        assert_eq!(env[FORCE_FILE_TOKEN_ENV], "1");
        assert_eq!(env["GEMINI_HOME"], "/profiles/work/driver-home");
        assert_eq!(env["AGY_ACP_FORCE_FILE_STORAGE"], "1");
        assert!(!env.contains_key("HOME"), "HOME stays the person's own");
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
            assert_eq!(layout_for_version(Some(v)), AgyLayout::KeyringSignIn, "{v}");
        }
        assert_eq!(layout_for_version(None), AgyLayout::KeyringSignIn);
    }

    #[test]
    fn the_older_binary_is_never_asked() {
        let env = BTreeMap::new();
        assert_eq!(
            layout(
                "antigravity-acp",
                &env,
                &tamma_core::agent_pids::AgentPidRegistry::new()
            ),
            AgyLayout::GeminiHome
        );
        assert_eq!(
            layout(
                "/nowhere/antigravity-acp",
                &env,
                &tamma_core::agent_pids::AgentPidRegistry::new(),
            ),
            AgyLayout::GeminiHome
        );
        assert_eq!(
            layout(
                "/nowhere/agy",
                &env,
                &tamma_core::agent_pids::AgentPidRegistry::new()
            ),
            AgyLayout::KeyringSignIn
        );
    }

    #[cfg(unix)]
    fn fake_agy(dir: &Path, version: &str) -> PathBuf {
        let path = dir.join("agy");
        tamma_core::spawn_retry::write_executable(
            &path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '{version}'; exit 0; fi\nexit 1\n"
            ),
        )
        .unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_fake_agy_is_asked_its_version_and_asked_again_once_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let env = BTreeMap::from([("PATH".to_owned(), dir.path().display().to_string())]);
        let agy = fake_agy(dir.path(), "1.5.21");
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        assert_eq!(layout("agy", &env, &pids), AgyLayout::GeminiHome);
        assert_eq!(
            layout(&agy.to_string_lossy(), &env, &pids),
            AgyLayout::GeminiHome
        );
        // A self-update rewrites the same file in place, at the same size: still a new answer.
        // The filesystem records times at its own granularity (a few milliseconds on Linux), so
        // a rewrite within the same tick is indistinguishable from no rewrite at all; write
        // again until the times it records have moved on, as they have for any real update.
        let before = Fingerprint::of(&std::fs::metadata(&agy).unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            fake_agy(dir.path(), "1.5.22");
            let after = Fingerprint::of(&std::fs::metadata(&agy).unwrap());
            assert_eq!(after.len, before.len, "the rewrite keeps the size");
            if after != before {
                break;
            }
            assert!(Instant::now() < deadline, "the file's times never moved on");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            layout(&agy.to_string_lossy(), &env, &pids),
            AgyLayout::KeyringSignIn
        );
        // And one replaced by a new file.
        std::fs::remove_file(&agy).unwrap();
        fake_agy(dir.path(), "1.5.20");
        assert_eq!(
            layout(&agy.to_string_lossy(), &env, &pids),
            AgyLayout::GeminiHome
        );
    }

    #[test]
    fn the_older_binary_and_a_reported_version_pick_the_layout() {
        assert_eq!(
            layout_of("/x/antigravity-acp", Some("9.9.9")),
            AgyLayout::GeminiHome
        );
        assert_eq!(layout_of("/x/agy", Some("1.5.21")), AgyLayout::GeminiHome);
        assert_eq!(layout_of("/x/agy", None), AgyLayout::KeyringSignIn);
    }
}
