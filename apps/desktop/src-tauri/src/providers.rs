//! Host-side CLI provider detection for TammaDesktop.
//!
//! Performs real PATH lookup (including Windows `.exe`/`.cmd`/`.bat` shims via `PATHEXT` and
//! standard CLI install directories), bounded `--version` probes, and quiet auth checks with
//! `MISE_OFFLINE=1` and Windows `CREATE_NO_WINDOW` (`0x0800_0000`) so no console window ever
//! flashes. Never returns fake/demo values or reads OAuth tokens.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tamma_core::process::Cmd;

use serde::Serialize;
use serde_json::Value;

use crate::ipc::CommandError;
pub use tamma_core::lookup_log::LookupStep;

/// Win32 creation flag preventing console window flashes for child probes/shims.
pub const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;

const VERSION_TIMEOUT: Duration = Duration::from_secs(8);
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_CAP: usize = 256 * 1024;

/// Supported CLI subscription drivers.
pub const KNOWN_CLI_DRIVERS: &[&str] = &[
    "claudeAgent",
    "codex",
    "gemini",
    "cursor",
    "opencode",
    "pi",
    "antigravity",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    Authenticated,
    Required,
    NotNeeded,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderDetection {
    pub driver: String,
    pub binary_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub auth_state: AuthState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_email: Option<String>,
    pub auth_detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_command: Option<Vec<String>>,
    pub checked_at_ms: i64,
}

struct Captured {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

fn canonical_driver(raw: &str) -> Result<&'static str, CommandError> {
    match raw.trim() {
        "claudeAgent" | "claude" => Ok("claudeAgent"),
        "codex" => Ok("codex"),
        "gemini" => Ok("gemini"),
        "cursor" => Ok("cursor"),
        "opencode" => Ok("opencode"),
        "pi" => Ok("pi"),
        "antigravity" => Ok("antigravity"),
        other => Err(CommandError {
            code: "PROVIDER.UNKNOWN_DRIVER".into(),
            message: format!("unsupported CLI provider driver `{other}`"),
            details: None,
        }),
    }
}

pub fn binary_candidates(driver: &str) -> &'static [&'static str] {
    match driver {
        "claudeAgent" => &["claude"],
        "codex" => &["codex"],
        "gemini" => &["gemini"],
        "cursor" => &["cursor-agent", "agent"],
        "opencode" => &["opencode"],
        "pi" => &["pi"],
        "antigravity" => &["agy", "antigravity-acp"],
        _ => &[],
    }
}

pub fn login_args(driver: &str) -> Option<&'static [&'static str]> {
    match driver {
        "claudeAgent" => Some(&["auth", "login"]),
        "codex" => Some(&["login"]),
        "gemini" => Some(&[]),
        "cursor" => Some(&["login"]),
        "opencode" => Some(&["auth", "login"]),
        "pi" => Some(&[]),
        "antigravity" => Some(&["acp", "--login"]),
        _ => None,
    }
}

fn status_args(driver: &str) -> Option<&'static [&'static str]> {
    match driver {
        "claudeAgent" => Some(&["auth", "status"]),
        "codex" => Some(&["login", "status"]),
        "cursor" => Some(&["status"]),
        "opencode" => Some(&["auth", "list"]),
        "antigravity" => Some(&["models"]),
        _ => None,
    }
}

fn env_lookup<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.trim().is_empty())
}

fn home_from_env(env: &[(String, String)], is_windows: bool) -> Option<PathBuf> {
    let key = if is_windows { "USERPROFILE" } else { "HOME" };
    env_lookup(env, key)
        .or_else(|| env_lookup(env, "HOME"))
        .or_else(|| env_lookup(env, "USERPROFILE"))
        .map(PathBuf::from)
}

/// Before any tool is looked up in this app: no tool comes from Tamma's own folder (with its
/// worktrees). The daemon does the same in its own process.
///
/// On Windows the app also keeps the daemon's tool `PATH`: the live `Path` from the registry
/// (the person's and the machine's), merged with the one the app was started with and the
/// install folders ([`tamma_core::tool_path::Resolver`]). Started from the Start menu, the app
/// has Explorer's copy, which misses a folder added since (an installer that didn't announce
/// it); every lookup here ([`lookup_env`], and `apply_to_vars` for git and gh) reads the live
/// one instead.
pub fn init_tool_lookup() {
    let home = crate::daemon_link::user_home();
    let excluded: Vec<PathBuf> =
        crate::ipc::tamma_home(std::env::var("TAMMA_HOME").ok().as_deref(), home.as_deref())
            .into_iter()
            .collect();
    tamma_core::tool_path::set_excluded_roots(excluded.clone());
    if let Some(home) = excluded.first() {
        set_lookup_log(home.join("logs").join(LOOKUP_LOG_FILE));
    }
    // Short (8.3) names are expanded the way the daemon does, so both check `FNM_MU~1` as
    // `fnm_multishells`, through junctions too.
    #[cfg(windows)]
    {
        tamma_core::tool_path::install_long_path_expander(long_path);
        let registry: std::sync::Arc<dyn tamma_core::tool_path::EnvRegistry> =
            std::sync::Arc::new(tamma_core::tool_path::SystemRegistry);
        if let Some(resolver) =
            tamma_core::tool_path::Resolver::from_process(&excluded, Some(registry))
        {
            let cache =
                tamma_core::tool_path::install(tamma_core::tool_path::ToolPathCache::new(resolver));
            cache.refresh(Duration::ZERO);
        }
    }
    #[cfg(not(windows))]
    let _ = excluded;
}

/// The environment a provider's program is looked up and checked in: the app's own, with the
/// tool `PATH` read again when it is older than a few seconds (on Windows, the registry's,
/// [`init_tool_lookup`]).
pub fn lookup_env() -> Vec<(String, String)> {
    tamma_core::tool_path::refresh(tamma_core::tool_path::CACHE_AGE);
    let mut env = crate::account_env::launch_env();
    tamma_core::tool_path::apply_to_vars(&mut env);
    env
}

/// An existing `path` with each short (8.3) name expanded to its long name (`GetLongPathNameW`,
/// as in the daemon); `None` when the call fails (the path is gone, or can't be read).
#[cfg(windows)]
fn long_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return None;
    }
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; a null output
    // buffer with a size of 0 only asks for the size needed (in u16s, with the NUL).
    let needed = unsafe { GetLongPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 || needed > 32_768 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: `buf` holds `needed` u16s and `needed` is passed as its size; Windows writes at
    // most that many, NUL included, and returns the length written without the NUL.
    let written = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return None;
    }
    buf.truncate(written as usize);
    Some(PathBuf::from(OsString::from_wide(&buf)))
}

pub fn expand_home_path(raw: &str, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        if let Some(h) = home {
            return h.to_path_buf();
        }
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// The Windows extensions Tamma can start, in `PATHEXT` order (the daemon's rule: never a
/// `.ps1` or `.js`).
pub fn windows_pathext(env: &[(String, String)]) -> Vec<String> {
    tamma_core::tool_path::launchable_pathext(env_lookup(env, "PATHEXT"))
}

pub fn candidate_filenames(name: &str, pathext: &[String], is_windows: bool) -> Vec<String> {
    if !is_windows {
        return vec![name.to_owned()];
    }
    let lower = name.to_ascii_lowercase();
    if pathext.iter().any(|ext| lower.ends_with(ext)) {
        return vec![name.to_owned()];
    }
    let mut out = Vec::with_capacity(pathext.len() + 1);
    for ext in pathext {
        out.push(format!("{name}{ext}"));
    }
    out.push(name.to_owned());
    out
}

/// The same fixed install folders the daemon searches (`%USERPROFILE%\.local\bin`,
/// `%LOCALAPPDATA%\agy\bin`, npm, WinGet, Scoop, … on Windows; Homebrew, `~/.local/bin`, …
/// elsewhere).
fn extra_search_dirs(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    tamma_core::tool_path::install_dirs(&|k| env_lookup(env, k).map(str::to_owned), is_windows)
}

fn is_executable_file(path: &Path, is_windows: bool, pathext: &[String]) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if is_windows {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let dotted = format!(".{}", ext.to_ascii_lowercase());
        return pathext.iter().any(|p| p == &dotted);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The daemon's rules: only a plain name (`claude`, never `C:claude.exe` or `bin\claude`) is
/// looked up, in usable `PATH` folders and the standard install folders, and each program found
/// must itself be usable ([`tamma_core::tool_path::usable_program`]). Anything else is a path:
/// a local absolute one (`~` is the home folder), without `.` or `..`, outside Tamma's folder,
/// to a program Tamma can start. Nothing is read from disk before a path passes those checks.
pub fn resolve_executable_in_env(
    program: &str,
    env: &[(String, String)],
    is_windows: bool,
) -> Option<PathBuf> {
    resolve_in(program, env, is_windows, &mut None)
}

/// [`resolve_executable_in_env`], adding each place tried, in order, to `steps` (for the log:
/// [`log_lookup`]).
pub fn resolve_traced(
    program: &str,
    env: &[(String, String)],
    is_windows: bool,
    steps: &mut Vec<LookupStep>,
) -> Option<PathBuf> {
    resolve_in(program, env, is_windows, &mut Some(steps))
}

/// Adds a step when tracing; `result` is only worked out then.
fn note(
    trace: &mut Option<&mut Vec<LookupStep>>,
    program: &str,
    path: &Path,
    result: impl FnOnce() -> String,
) {
    if let Some(steps) = trace.as_deref_mut() {
        steps.push(LookupStep {
            program: program.to_owned(),
            path: path.display().to_string(),
            result: result(),
        });
    }
}

fn resolve_in(
    program: &str,
    env: &[(String, String)],
    is_windows: bool,
    trace: &mut Option<&mut Vec<LookupStep>>,
) -> Option<PathBuf> {
    use std::path::Component;
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let pathext = if is_windows {
        windows_pathext(env)
    } else {
        Vec::new()
    };

    if !tamma_core::tool_path::is_bare_program_name(trimmed) {
        let found = (|| {
            let home = home_from_env(env, is_windows)
                .filter(|h| tamma_core::tool_path::is_local_absolute(h));
            let expanded = expand_home_path(trimmed.trim_matches('"'), home.as_deref());
            if trimmed.contains('\0')
                || !tamma_core::tool_path::is_local_absolute(&expanded)
                || expanded
                    .components()
                    .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
            {
                return Err("not usable: not a full path on this computer");
            }
            let mut candidates = vec![expanded.clone()];
            if is_windows && expanded.extension().is_none() {
                candidates.extend(pathext.iter().map(|ext| {
                    let mut os = expanded.as_os_str().to_os_string();
                    os.push(ext);
                    PathBuf::from(os)
                }));
            }
            let excluded = tamma_core::tool_path::excluded_roots();
            let found = candidates
                .into_iter()
                .find(|c| is_executable_file(c, is_windows, &pathext))
                .ok_or("not found")?;
            // A program whose real path can't be read isn't run: where it leads is unknown.
            let real = std::fs::canonicalize(&found)
                .map_err(|_| "not usable: its real path can't be read")?;
            // A local link may lead to a network share: what it leads to must be local too.
            if !tamma_core::tool_path::is_local_absolute(&real) {
                return Err("not usable: it leads off this computer");
            }
            if tamma_core::tool_path::inside_any_with(&found, Some(&real), &excluded) {
                return Err("not usable: in Tamma's own folder or a task's worktree");
            }
            Ok(found)
        })();
        note(trace, trimmed, Path::new(trimmed), || match &found {
            Ok(_) => "found".to_owned(),
            Err(why) => (*why).to_owned(),
        });
        return found.ok();
    }

    let excluded = tamma_core::tool_path::excluded_roots();
    let candidates = candidate_filenames(trimmed, &pathext, is_windows);
    let mut seen: Vec<PathBuf> = Vec::new();
    for dir in path_entries(env, is_windows) {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        if let Some(why) = tamma_core::tool_path::entry_skip_reason(&dir, &excluded) {
            note(trace, trimmed, &dir, || why.into_owned());
            continue;
        }
        let mut unusable = None;
        for name in &candidates {
            let candidate = dir.join(name);
            // A link into a worktree, a project or another app's copy is not run.
            if is_executable_file(&candidate, is_windows, &pathext) {
                if tamma_core::tool_path::usable_program(&candidate) {
                    note(trace, trimmed, &candidate, || "found".to_owned());
                    return Some(candidate);
                }
                unusable.get_or_insert(candidate);
            }
        }
        note(trace, trimmed, &dir, || {
            match unusable {
            Some(p) => format!(
                "{} is there but not usable: it leads into Tamma's folder, a project or another app's copy",
                p.file_name().unwrap_or_default().to_string_lossy()
            ),
            None => "not found".to_owned(),
        }
        });
    }
    None
}

fn path_entries(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    let delim = if is_windows { ';' } else { ':' };
    env_lookup(env, "PATH")
        .into_iter()
        .flat_map(|v| v.split(delim))
        .map(|raw| raw.trim().trim_matches('"'))
        .filter(|e| !e.is_empty())
        .map(PathBuf::from)
        .chain(extra_search_dirs(env, is_windows))
        .collect()
}

/// The folders a bare program name is looked for in: `PATH`, then the standard install
/// folders. Only local absolute folders that are there, aren't a project's own
/// (`node_modules`), another app's copy, Tamma's folder, or writable by anyone, so a program
/// planted in a project is never found.
pub fn search_dirs(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    let excluded = tamma_core::tool_path::excluded_roots();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in path_entries(env, is_windows) {
        if tamma_core::tool_path::usable_entry(&dir, &excluded) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

pub fn is_windows_batch_shim(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

fn build_command_no_window(program: &Path, args: &[&str]) -> Cmd {
    let mut cmd = Cmd::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
    }
    cmd
}

pub fn parse_cli_version(stdout: &str, stderr: &str, success: bool) -> Option<String> {
    if !success {
        return None;
    }
    let combined = format!("{stdout}\n{stderr}");
    for raw_token in
        combined.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';'))
    {
        let token = raw_token.trim_matches(|c: char| matches!(c, '"' | '\'' | ':' | '[' | ']'));
        let stripped = token
            .strip_prefix('v')
            .or_else(|| token.strip_prefix('V'))
            .unwrap_or(token);
        if is_semver(stripped) {
            return Some(stripped.to_owned());
        }
    }
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.bytes().any(|b| b.is_ascii_digit()))
        .map(|line| line.chars().take(64).collect())
}

fn is_semver(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let (Some(a), Some(b), Some(c), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let digits = |p: &str| !p.is_empty() && p.len() <= 8 && p.bytes().all(|x| x.is_ascii_digit());
    digits(a)
        && digits(b)
        && digits(c)
        && s.bytes()
            .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'-' | b'+'))
}

fn read_stream(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut r).take(OUTPUT_CAP as u64).read_to_end(&mut buf);
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// `program --version`, run again once with the daemon's longer limit when it timed out on
/// the program's first start (the antivirus scan of a fresh download), as the daemon's check
/// does ([`tamma_core::first_start`]).
fn run_version_probe(
    program: &Path,
    env: &[(String, String)],
    first: Duration,
) -> std::io::Result<Captured> {
    let out = run_probe(program, &["--version"], env, first)?;
    if !out.timed_out || !tamma_core::first_start::retry_slow_start(program) {
        return Ok(out);
    }
    run_probe(
        program,
        &["--version"],
        env,
        tamma_core::first_start::FIRST_START_TIMEOUT,
    )
}

fn run_probe(
    program: &Path,
    args: &[&str],
    env: &[(String, String)],
    timeout: Duration,
) -> std::io::Result<Captured> {
    let mut probe_env: BTreeMap<String, String> = env.iter().cloned().collect();
    probe_env.insert("MISE_OFFLINE".into(), "1".into());
    if cfg!(windows) {
        // `cmd.exe` (an npm shim) and `CreateProcess` never look in the working folder.
        probe_env.insert(tamma_core::tool_path::NO_CWD_EXE_SEARCH.into(), "1".into());
    }
    let excluded = tamma_core::tool_path::excluded_roots();
    for (key, value) in probe_env.iter_mut() {
        if key.eq_ignore_ascii_case("PATH") {
            // Only usable folders, with a version manager's Node beside the program first.
            *value = tamma_core::tool_path::with_own_node_first(
                &tamma_core::tool_path::sanitize(value),
                program,
                &excluded,
            );
        }
    }
    let env_vec: Vec<(String, String)> = probe_env.into_iter().collect();

    // Only a program resolved to a local absolute path is started, never a bare name.
    if !tamma_core::tool_path::is_local_absolute(program) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "not a local absolute path",
        ));
    }
    let mut cmd = build_command_no_window(program, args);
    cmd.env_clear()
        .envs(env_vec.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // A CLI that just updated itself can be briefly busy being written (Linux `ETXTBSY`): wait
    // that out, so a fresh install never reads as "found but could not run".
    let mut child = cmd.spawn_retrying()?;
    let out = child.stdout.take().map(read_stream);
    let err = child.stderr.take().map(read_stream);
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Captured {
        success: status.success() && !timed_out,
        code: status.code(),
        stdout,
        stderr,
        timed_out,
    })
}

fn interpret_auth(
    driver: &str,
    out: &Captured,
) -> (AuthState, Option<String>, Option<String>, String) {
    if out.timed_out {
        return (
            AuthState::Unknown,
            None,
            None,
            "Sign-in status check timed out.".into(),
        );
    }
    if driver == "opencode" {
        let lc = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
        if lc.contains("no authenticated integrations")
            || lc.contains("no credentials")
            || lc.contains("0 credentials")
            || lc.contains("no providers")
            || lc.contains("not logged in")
        {
            return (
                AuthState::Required,
                None,
                None,
                "No OpenCode providers signed in.".into(),
            );
        }
        if out.success && !out.stdout.trim().is_empty() {
            return (
                AuthState::Authenticated,
                Some("opencode".into()),
                None,
                "OpenCode credentials configured.".into(),
            );
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(out.stdout.trim()) {
        if let Some(logged) = ["loggedIn", "logged_in", "authenticated", "signedIn"]
            .iter()
            .find_map(|k| v.get(*k).and_then(Value::as_bool))
        {
            let method = [
                "authMethod",
                "auth_method",
                "method",
                "subscriptionType",
                "subscription_type",
            ]
            .iter()
            .find_map(|k| v.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .map(str::to_owned);
            let email = ["email", "accountEmail", "account_email"]
                .iter()
                .find_map(|k| v.get(*k).and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.contains('@') && s.len() <= 128)
                .map(str::to_owned);
            return if logged {
                (AuthState::Authenticated, method, email, "Signed in.".into())
            } else {
                (AuthState::Required, method, email, "Not signed in.".into())
            };
        }
    }
    let lc = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
    let signed_out = [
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
    .any(|p| lc.contains(p));
    if signed_out {
        (AuthState::Required, None, None, "Not signed in.".into())
    } else if out.success {
        (AuthState::Authenticated, None, None, "Signed in.".into())
    } else {
        (
            AuthState::Unknown,
            None,
            None,
            "Could not verify sign-in status.".into(),
        )
    }
}

fn check_gemini_auth(env: &[(String, String)]) -> (AuthState, Option<String>, String) {
    let dirs: Vec<PathBuf> = [
        // Only local folders: a network share is never opened.
        env_lookup(env, "GEMINI_HOME").and_then(tamma_core::tool_path::local_folder),
        home_from_env(env, cfg!(windows))
            .filter(|h| tamma_core::tool_path::is_local_absolute(h))
            .map(|h| h.join(".gemini")),
    ]
    .into_iter()
    .flatten()
    .collect();
    for dir in dirs {
        for file in ["oauth_creds.json", "google_accounts.json"] {
            let p = dir.join(file);
            if std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() > 2) {
                return (
                    AuthState::Authenticated,
                    Some("google".into()),
                    "Signed in via Gemini CLI.".into(),
                );
            }
        }
    }
    (
        AuthState::Required,
        None,
        "Not signed in — run `gemini` in a terminal to sign in.".into(),
    )
}

/// The app's own log, beside the daemon's (`tammad.jsonl`): where it looked for each provider's
/// program when it checks one itself ([`log_lookup`]).
pub const LOOKUP_LOG_FILE: &str = "desktop.jsonl";

/// Above this size the log is moved to `desktop.jsonl.1` before the next entry.
const LOOKUP_LOG_ROTATE_BYTES: u64 = 4 * 1024 * 1024;

static LOOKUP_LOG: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Where [`log_lookup`] writes (set at start-up from Tamma's folder).
pub fn set_lookup_log(path: PathBuf) {
    *LOOKUP_LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}

/// Logs one check of a provider's program the way the daemon does
/// ([`tamma_core::lookup_log`]): the driver, the outcome and each place tried, the first time
/// and each time what it found changes. The line is redacted like the daemon's (secrets,
/// emails, the home folder's name). Returns whether an entry was written.
pub fn log_lookup(key: &str, driver: &str, steps: &[LookupStep], outcome: &str, ok: bool) -> bool {
    use tamma_core::lookup_log;
    if !lookup_log::first_or_changed(key, outcome, steps) {
        return false;
    }
    let Some(path) = LOOKUP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    let entry = lookup_log::entry("tamma_desktop", driver, outcome, ok, steps).to_string();
    let redacted = tamma_core::redact::redact(&entry);
    let line = tamma_core::redact::redact_personal(&redacted);
    append_log_line(&path, &line).is_ok()
}

fn append_log_line(path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOOKUP_LOG_ROTATE_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("jsonl.1"));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Synchronously probes one driver against `env`.
pub fn detect_driver_in_env(
    driver: &str,
    binary_override: Option<&str>,
    env: &[(String, String)],
    checked_at_ms: i64,
) -> ProviderDetection {
    let candidates = binary_candidates(driver);
    let override_clean = binary_override.map(str::trim).filter(|s| !s.is_empty());
    let default_name = candidates.first().copied().unwrap_or("");

    // Every place tried, logged with the outcome when it changed ([`log_lookup`]).
    let mut steps: Vec<LookupStep> = Vec::new();
    let log_key = tamma_core::lookup_log::check_key(
        driver,
        &["desktop", override_clean.unwrap_or_default()],
        env,
    );
    let (binary_name, resolved) = if let Some(ov) = override_clean {
        (
            ov.to_owned(),
            resolve_traced(ov, env, cfg!(windows), &mut steps),
        )
    } else {
        let found = candidates.iter().find_map(|c| {
            resolve_traced(c, env, cfg!(windows), &mut steps).map(|p| ((*c).to_owned(), p))
        });
        match found {
            Some((n, p)) => (n, Some(p)),
            None => (default_name.to_owned(), None),
        }
    };

    let login_command = login_args(driver).and_then(|args| {
        let prog = resolved
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| (!binary_name.is_empty()).then_some(binary_name.clone()))?;
        let mut cmd = Vec::with_capacity(args.len() + 1);
        cmd.push(prog);
        cmd.extend(args.iter().map(|s| (*s).to_owned()));
        Some(cmd)
    });

    let Some(resolved_path) = resolved else {
        log_lookup(&log_key, driver, &steps, "not found", false);
        return ProviderDetection {
            driver: driver.to_owned(),
            binary_name: binary_name.clone(),
            binary_path: None,
            installed: false,
            version: None,
            auth_state: AuthState::Unknown,
            auth_method: None,
            auth_email: None,
            auth_detail: format!(
                "`{binary_name}` wasn't found on this computer. If it's installed, choose the file."
            ),
            login_command,
            checked_at_ms,
        };
    };

    let path_str = resolved_path.to_string_lossy().into_owned();
    let version_out = run_version_probe(&resolved_path, env, VERSION_TIMEOUT);
    let outcome = match &version_out {
        Ok(out) if out.timed_out => "spawn failed: `--version` timed out".to_owned(),
        Ok(out) if !out.success => format!("found; `--version` exited with {:?}", out.code),
        Ok(out) => format!(
            "found; version {}",
            parse_cli_version(&out.stdout, &out.stderr, true).unwrap_or_default()
        ),
        Err(e) => format!("spawn failed: {e}"),
    };
    log_lookup(
        &log_key,
        driver,
        &steps,
        &outcome,
        version_out.as_ref().is_ok_and(|o| o.success),
    );
    let (version, version_err) = match version_out {
        Ok(out) => {
            let v = parse_cli_version(&out.stdout, &out.stderr, out.success);
            let err = if out.timed_out {
                Some("Version check timed out.".to_owned())
            } else if !out.success {
                Some(tamma_core::version_check::failure_detail(
                    out.code,
                    &out.stdout,
                    &out.stderr,
                ))
            } else {
                None
            };
            (v, err)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let auth_detail = format!(
                "`{binary_name}` was found but could not be started: it is no longer there."
            );
            return ProviderDetection {
                driver: driver.to_owned(),
                binary_name,
                binary_path: None,
                installed: false,
                version: None,
                auth_state: AuthState::Unknown,
                auth_method: None,
                auth_email: None,
                auth_detail,
                login_command,
                checked_at_ms,
            };
        }
        Err(e) => (
            None,
            Some(format!("Could not run `{binary_name}`: {}.", e.kind())),
        ),
    };

    let (auth_state, auth_method, auth_email, auth_detail) = if let Some(err) = version_err {
        (AuthState::Unknown, None, None, err)
    } else if driver == "gemini" {
        let (st, m, d) = check_gemini_auth(env);
        (st, m, None, d)
    } else if let Some(args) = status_args(driver) {
        match run_probe(&resolved_path, args, env, AUTH_TIMEOUT) {
            Ok(out) => interpret_auth(driver, &out),
            Err(e) => (
                AuthState::Unknown,
                None,
                None,
                format!("Could not check sign-in status: {}.", e.kind()),
            ),
        }
    } else {
        (
            AuthState::Unknown,
            None,
            None,
            "Installed. Sign in via the terminal when needed.".into(),
        )
    };

    ProviderDetection {
        driver: driver.to_owned(),
        binary_name,
        binary_path: Some(path_str),
        installed: true,
        version,
        auth_state,
        auth_method,
        auth_email,
        auth_detail,
        login_command,
        checked_at_ms,
    }
}

#[tauri::command]
pub async fn detect_provider(
    driver: String,
    binary: Option<String>,
) -> Result<ProviderDetection, CommandError> {
    let canonical = canonical_driver(&driver)?;
    if let Some(ref b) = binary {
        if b.len() > 1024 || b.contains('\0') || b.split(['/', '\\']).any(|seg| seg == "..") {
            return Err(CommandError {
                code: "PROVIDER.INVALID_BINARY".into(),
                message: "invalid binary path".into(),
                details: None,
            });
        }
    }
    let env = lookup_env();
    let ts = now_ms();
    crate::ipc::spawn_blocking(move || detect_driver_in_env(canonical, binary.as_deref(), &env, ts))
        .await
        .map_err(|_| CommandError {
            code: "PROVIDER.DETECT_FAILED".into(),
            message: "provider detection task failed".into(),
            details: None,
        })
}

#[tauri::command]
pub async fn detect_providers(
    drivers: Option<Vec<String>>,
) -> Result<Vec<ProviderDetection>, CommandError> {
    let list: Vec<&'static str> = match drivers {
        Some(raw) if !raw.is_empty() => raw
            .iter()
            .map(|d| canonical_driver(d))
            .collect::<Result<Vec<_>, _>>()?,
        _ => KNOWN_CLI_DRIVERS.to_vec(),
    };
    let env = lookup_env();
    let ts = now_ms();
    let mut handles = Vec::with_capacity(list.len());
    for drv in list {
        let env_clone = env.clone();
        handles.push(crate::ipc::spawn_blocking(move || {
            detect_driver_in_env(drv, None, &env_clone, ts)
        }));
    }
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        let det = h.await.map_err(|_| CommandError {
            code: "PROVIDER.DETECT_FAILED".into(),
            message: "provider detection task failed".into(),
            details: None,
        })?;
        out.push(det);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_semver_and_ignores_nonzero_exit() {
        assert_eq!(
            parse_cli_version("2.1.12 (Claude Code)\n", "", true).as_deref(),
            Some("2.1.12")
        );
        assert_eq!(
            parse_cli_version("codex-cli 0.160.0-beta.2\n", "", true).as_deref(),
            Some("0.160.0-beta.2")
        );
        assert_eq!(parse_cli_version("v3.0.1\n", "", false), None);
    }

    #[test]
    fn windows_shims_and_pathext_order() {
        let env = vec![("PATHEXT".into(), ".EXE;.CMD;.BAT".into())];
        let exts = windows_pathext(&env);
        assert_eq!(
            candidate_filenames("claude", &exts, true),
            vec![
                "claude.exe",
                "claude.cmd",
                "claude.bat",
                "claude.com",
                "claude"
            ]
        );
        assert!(is_windows_batch_shim(Path::new("C:\\npm\\claude.CMD")));
        assert!(!is_windows_batch_shim(Path::new("C:\\bin\\claude.exe")));
    }

    #[test]
    fn canonical_driver_rejects_unknown_and_api_drivers() {
        assert_eq!(canonical_driver("claude").unwrap(), "claudeAgent");
        assert_eq!(canonical_driver("codex").unwrap(), "codex");
        assert_eq!(canonical_driver("gemini").unwrap(), "gemini");
        assert!(canonical_driver("anthropicApi").is_err());
        assert!(canonical_driver("openaiApi").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn detects_executable_version_and_auth_end_to_end() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tamma-detect-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("codex");
        std::fs::write(
            &bin,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"codex-cli 0.155.0\"; exit 0; fi\nif [ \"$1\" = \"login\" ] && [ \"$2\" = \"status\" ]; then echo \"Not logged in\"; exit 1; fi\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = vec![
            ("PATH".into(), dir.to_string_lossy().into_owned()),
            ("HOME".into(), dir.to_string_lossy().into_owned()),
        ];
        let det = detect_driver_in_env("codex", None, &env, 1234);
        assert!(det.installed);
        assert_eq!(det.version.as_deref(), Some("0.155.0"));
        assert_eq!(det.auth_state, AuthState::Required);
        assert_eq!(
            det.binary_path.as_deref(),
            Some(bin.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[path = "provider_probe_tests.rs"]
mod probe_tests;

#[cfg(test)]
#[test]
fn driver_tools_resolve_home_from_either_platform_variable() {
    let vars = |key: &str| vec![(key.to_owned(), "user".to_owned())];
    for windows in [true, false] {
        for key in ["HOME", "USERPROFILE"] {
            assert_eq!(
                home_from_env(&vars(key), windows),
                Some(PathBuf::from("user"))
            );
        }
        assert_eq!(home_from_env(&[], windows), None);
    }
}
