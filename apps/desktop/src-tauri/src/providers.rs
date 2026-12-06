//! Host-side CLI provider detection for TammaDesktop.
//!
//! Performs real PATH lookup (including Windows `.exe`/`.cmd`/`.bat` shims via `PATHEXT` and
//! standard CLI install directories), bounded `--version` probes, and quiet auth checks with
//! `MISE_OFFLINE=1` and Windows `CREATE_NO_WINDOW` (`0x0800_0000`) so no console window ever
//! flashes. Never returns fake/demo values or reads OAuth tokens.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::ipc::CommandError;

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
    /// Where the program was looked for, when it wasn't found.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub searched: Vec<String>,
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
pub fn init_tool_lookup() {
    let home = crate::daemon_link::user_home();
    if let Some(root) =
        crate::ipc::tamma_home(std::env::var("TAMMA_HOME").ok().as_deref(), home.as_deref())
    {
        tamma_core::tool_path::set_excluded_roots(vec![root]);
    }
    // Short (8.3) names are expanded the way the daemon does, so both check `FNM_MU~1` as
    // `fnm_multishells`, through junctions too.
    #[cfg(windows)]
    tamma_core::tool_path::install_long_path_expander(long_path);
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
        let home =
            home_from_env(env, is_windows).filter(|h| tamma_core::tool_path::is_local_absolute(h));
        let expanded = expand_home_path(trimmed.trim_matches('"'), home.as_deref());
        if trimmed.contains('\0')
            || !tamma_core::tool_path::is_local_absolute(&expanded)
            || expanded
                .components()
                .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        {
            return None;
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
            .find(|c| is_executable_file(c, is_windows, &pathext))?;
        // A program whose real path can't be read isn't run: where it leads is unknown.
        let real = std::fs::canonicalize(&found).ok()?;
        // A local link may lead to a network share: what it leads to must be local too.
        if !tamma_core::tool_path::is_local_absolute(&real) {
            return None;
        }
        return (!tamma_core::tool_path::inside_any_with(&found, Some(&real), &excluded))
            .then_some(found);
    }

    let candidates = candidate_filenames(trimmed, &pathext, is_windows);
    for dir in search_dirs(env, is_windows) {
        for name in &candidates {
            let candidate = dir.join(name);
            // A link into a worktree, a project or another app's copy is not run.
            if is_executable_file(&candidate, is_windows, &pathext)
                && tamma_core::tool_path::usable_program(&candidate)
            {
                return Some(candidate);
            }
        }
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

/// The folders shown as "looked in" when a tool isn't found: those [`search_dirs`] would
/// search, including ones that aren't there yet. Nothing is read from disk.
fn looked_in(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in path_entries(env, is_windows) {
        if tamma_core::tool_path::lexically_usable(&dir) && !dirs.contains(&dir) {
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

fn build_command_no_window(program: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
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

    let mut child = cmd.spawn()?;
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

    let (binary_name, resolved) = if let Some(ov) = override_clean {
        (
            ov.to_owned(),
            resolve_executable_in_env(ov, env, cfg!(windows)),
        )
    } else {
        let found = candidates.iter().find_map(|c| {
            resolve_executable_in_env(c, env, cfg!(windows)).map(|p| ((*c).to_owned(), p))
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
        return ProviderDetection {
            driver: driver.to_owned(),
            binary_name: binary_name.clone(),
            binary_path: None,
            installed: false,
            version: None,
            auth_state: AuthState::Unknown,
            auth_method: None,
            auth_email: None,
            auth_detail: format!("`{binary_name}` was not found."),
            login_command,
            searched: match override_clean {
                // Only a local path is named at all.
                Some(ov) if !tamma_core::tool_path::is_bare_program_name(ov) => {
                    let home = home_from_env(env, cfg!(windows))
                        .filter(|h| tamma_core::tool_path::is_local_absolute(h));
                    let expanded = expand_home_path(ov, home.as_deref());
                    tamma_core::tool_path::is_local_absolute(&expanded)
                        .then(|| expanded.display().to_string())
                        .into_iter()
                        .collect()
                }
                _ => looked_in(env, cfg!(windows))
                    .iter()
                    .map(|d| d.display().to_string())
                    .collect(),
            },
            checked_at_ms,
        };
    };

    let path_str = resolved_path.to_string_lossy().into_owned();
    let (version, version_err) = match run_version_probe(&resolved_path, env, VERSION_TIMEOUT) {
        Ok(out) => {
            let v = parse_cli_version(&out.stdout, &out.stderr, out.success);
            let err = if out.timed_out {
                Some("Version check timed out.".to_owned())
            } else if !out.success {
                Some(format!("`--version` exited with {:?}.", out.code))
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
                searched: Vec::new(),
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
        searched: Vec::new(),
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
            });
        }
    }
    let env: Vec<(String, String)> = crate::account_env::launch_env();
    let ts = now_ms();
    crate::ipc::spawn_blocking(move || detect_driver_in_env(canonical, binary.as_deref(), &env, ts))
        .await
        .map_err(|_| CommandError {
            code: "PROVIDER.DETECT_FAILED".into(),
            message: "provider detection task failed".into(),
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
    let env: Vec<(String, String)> = crate::account_env::launch_env();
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
