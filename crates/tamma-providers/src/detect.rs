//! Real local CLI provider detection and cross-platform process execution.
//!
//! Resolves provider binaries across `PATH` (including Windows `.exe`/`.cmd`/`.bat` shims via
//! `PATHEXT` and common CLI install directories), runs bounded `--version` and quiet auth checks
//! with `MISE_OFFLINE=1`, and suppresses console window flashes on Windows (`CREATE_NO_WINDOW`).
//! Never fabricates status or reads/returns OAuth tokens.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::DriverKind;
use crate::setup::{interpret_status, AuthState, AuthStatus};

/// Win32 process creation flag that suppresses console windows when spawning CLI probes/shims.
pub const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Timeout for `--version` detection probes.
pub const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Timeout for quiet auth-status detection probes.
pub const AUTH_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

const PROBE_OUTPUT_LIMIT: usize = 256 * 1024;

/// Structured result of probing one CLI provider driver on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverDetection {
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
    /// A stable reason code the app translates, for [`AuthState::CannotRun`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_command: Option<Vec<String>>,
    /// How this account signs in when it is not the terminal: `code` for a separate Antigravity
    /// account on `agy` 1.5.22+, which pastes the code from the Google page in Settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_flow: Option<String>,
    /// Where the program was looked for, when it wasn't found.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub searched: Vec<String>,
    pub checked_at_ms: i64,
}

/// Captured output from a bounded probe command.
#[derive(Debug, Clone)]
pub struct ProbeOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Default candidate binary names for a CLI driver (in preference order).
pub fn driver_binary_candidates(driver: &DriverKind) -> &'static [&'static str] {
    match driver {
        DriverKind::ClaudeAgent => &["claude"],
        DriverKind::Codex => &["codex"],
        DriverKind::Gemini => &["gemini"],
        DriverKind::Cursor => &["cursor-agent", "agent"],
        DriverKind::OpenCode => &["opencode"],
        DriverKind::Pi => &["pi"],
        DriverKind::Antigravity => &["agy", "antigravity-acp"],
        _ => &[],
    }
}

/// Official login argv (subcommand arguments after the binary) for a CLI driver.
pub fn driver_login_args(driver: &DriverKind) -> Option<&'static [&'static str]> {
    match driver {
        DriverKind::AcpRegistry(id) => match id.as_str() {
            "kimi-code" | "kimi" => Some(&["login"]),
            "glm-acp-agent" => Some(&["--setup"]),
            "qwen-code" => Some(&[]),
            "goose" => Some(&["configure"]),
            _ => None,
        },
        DriverKind::ClaudeAgent => Some(&["auth", "login"]),
        DriverKind::Codex => Some(&["login"]),
        DriverKind::Gemini => Some(&[]),
        DriverKind::Cursor => Some(&["login"]),
        DriverKind::OpenCode => Some(&["auth", "login"]),
        DriverKind::Pi => Some(&[]),
        DriverKind::Antigravity => Some(&["acp", "--login"]),
        _ => None,
    }
}

pub(crate) fn login_args_for_binary<'a>(
    driver: &DriverKind,
    path: &str,
    args: &'a [&'a str],
) -> &'a [&'a str] {
    if *driver == DriverKind::Antigravity
        && Path::new(path)
            .file_stem()
            .is_some_and(|s| s.eq_ignore_ascii_case("antigravity-acp"))
    {
        &["--login"]
    } else {
        args
    }
}

/// Official quiet auth status argv (subcommand arguments after the binary) for a CLI driver.
pub fn driver_status_args(driver: &DriverKind) -> Option<&'static [&'static str]> {
    match driver {
        DriverKind::ClaudeAgent => Some(&["auth", "status"]),
        DriverKind::Codex => Some(&["login", "status"]),
        DriverKind::Cursor => Some(&["status"]),
        DriverKind::OpenCode => Some(&["auth", "list"]),
        DriverKind::Antigravity => Some(&["models"]),
        DriverKind::Pi => Some(&["--list-models"]),
        _ => None,
    }
}

/// Expands a leading `~` or `~/` / `~\` against `home`.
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

/// Windows executable extensions from `PATHEXT` that Tamma can start, in `PATHEXT` order
/// ([`tamma_core::tool_path::launchable_pathext`]).
pub fn windows_pathext(env: &[(String, String)]) -> Vec<String> {
    tamma_core::tool_path::launchable_pathext(env_lookup(env, "PATHEXT"))
}

/// Candidate filenames for `name` on the given OS (adds Windows shim extensions when absent).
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

/// Extra standard CLI installation directories checked after `PATH`: the same fixed folders
/// the daemon's tool `PATH` has ([`tamma_core::tool_path::install_dirs`]).
///
/// Packaged macOS/Windows desktop apps often inherit a minimal or stale `PATH` that omits
/// Homebrew, npm global shims, Volta, pnpm, Bun, Cargo, WinGet or Scoop.
pub fn extra_search_dirs(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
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

/// Resolves `program` (explicit path or bare binary name) across `PATH` and common CLI dirs.
pub fn resolve_executable_in_env(
    program: &str,
    env: &[(String, String)],
    is_windows: bool,
) -> Option<PathBuf> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let home = home_from_env(env, is_windows);
    let pathext = if is_windows {
        windows_pathext(env)
    } else {
        Vec::new()
    };

    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.starts_with('~') {
        let expanded = expand_home_path(trimmed, home.as_deref());
        // A relative path would resolve against whatever folder Tamma runs in.
        if !expanded.is_absolute() {
            return None;
        }
        if is_executable_file(&expanded, is_windows, &pathext) {
            return Some(expanded);
        }
        if is_windows && expanded.extension().is_none() {
            for ext in &pathext {
                let mut os = expanded.as_os_str().to_os_string();
                os.push(ext);
                let candidate = PathBuf::from(os);
                if is_executable_file(&candidate, true, &pathext) {
                    return Some(candidate);
                }
            }
        }
        return None;
    }

    let candidates = candidate_filenames(trimmed, &pathext, is_windows);
    for dir in search_dirs(env, is_windows) {
        for name in &candidates {
            let candidate = dir.join(name);
            // A link into a worktree is the worktree's program.
            if is_executable_file(&candidate, is_windows, &pathext)
                && tamma_core::tool_path::usable_program(&candidate)
            {
                return Some(candidate);
            }
        }
    }
    None
}

/// The folders a bare program name is looked for in, in order: `PATH`, then the standard
/// install folders ([`extra_search_dirs`]). Only absolute folders that aren't a project's own
/// (`node_modules`) or writable by anyone: a relative entry (`.`, `bin`) would resolve against
/// whatever folder Tamma runs in, so a program planted in a project or worktree is never found.
pub fn search_dirs(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    let delim = if is_windows { ';' } else { ':' };
    let mut dirs: Vec<PathBuf> = Vec::new();
    let path_entries = env_lookup(env, "PATH")
        .into_iter()
        .flat_map(|v| v.split(delim))
        .map(|raw| raw.trim().trim_matches('"'))
        .filter(|e| !e.is_empty())
        .map(PathBuf::from);
    let excluded = tamma_core::tool_path::excluded_roots();
    for dir in path_entries.chain(extra_search_dirs(env, is_windows)) {
        if tamma_core::tool_path::usable_entry(&dir, &excluded) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// A program named `name` on `PATH` or in an install folder that Tamma skips because other
/// accounts on this computer could change it ([`tamma_core::tool_path::writable_by_others`]):
/// named in the detail, never run.
pub fn found_in_open_folder(
    name: &str,
    env: &[(String, String)],
    is_windows: bool,
) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return None;
    }
    let pathext = if is_windows {
        windows_pathext(env)
    } else {
        Vec::new()
    };
    let candidates = candidate_filenames(name, &pathext, is_windows);
    let delim = if is_windows { ';' } else { ':' };
    env_lookup(env, "PATH")
        .into_iter()
        .flat_map(|v| v.split(delim))
        .map(|raw| raw.trim().trim_matches('"'))
        .filter(|e| !e.is_empty())
        .map(PathBuf::from)
        .chain(extra_search_dirs(env, is_windows))
        .filter(|d| d.is_absolute() && tamma_core::tool_path::writable_by_others(d))
        .find_map(|d| {
            candidates
                .iter()
                .map(|c| d.join(c))
                .find(|p| is_executable_file(p, is_windows, &pathext))
        })
}

/// A PowerShell script (`name.ps1`) in one of `dirs`, for a tool nothing Tamma can start was
/// found for: Windows only opens such a file, so it is named, never run. npm puts a `.cmd`
/// beside each one, which is what Tamma runs.
pub fn powershell_script_in(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return None;
    }
    dirs.iter()
        .map(|d| d.join(format!("{name}.ps1")))
        .find(|p| p.is_file())
}

/// Logs where a tool was found, or that it wasn't and every folder looked in, once per change
/// (detection runs each time Settings opens). Only the program's name, its path and the
/// folders searched: no other variable, no email, nothing read from a file.
pub fn log_lookup(tool: &str, driver: &str, found: Option<&Path>, searched: &[PathBuf]) -> bool {
    let Some(line) = lookup_line(tool, driver, found, searched) else {
        return false;
    };
    match found {
        Some(_) => tracing::info!(tool, driver, path = %line, "tool found"),
        None => tracing::warn!(tool, driver, searched = %line, "tool not found"),
    }
    true
}

/// What [`log_lookup`] logs (the path, or the folders looked in joined like `PATH`), or `None`
/// when it is the same as last time for this tool.
fn lookup_line(
    tool: &str,
    driver: &str,
    found: Option<&Path>,
    searched: &[PathBuf],
) -> Option<String> {
    static LAST: std::sync::Mutex<BTreeMap<String, String>> =
        std::sync::Mutex::new(BTreeMap::new());
    let (key, line) = match found {
        Some(p) => (format!("found:{}", p.display()), p.display().to_string()),
        None => {
            let dirs = join_dirs(searched);
            (format!("missing:{dirs}"), dirs)
        }
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let slot = format!("{driver}/{tool}");
    if last.get(&slot) == Some(&key) {
        return None;
    }
    last.insert(slot, key);
    Some(line)
}

fn join_dirs(dirs: &[PathBuf]) -> String {
    dirs.iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(if cfg!(windows) { ";" } else { ":" })
}

/// Tools Tamma runs: the coding tools, and what a project's own checks need.
pub const LOGGED_TOOLS: &[&str] = &[
    "claude",
    "codex",
    "gemini",
    "agy",
    "cursor-agent",
    "opencode",
    "kimi",
    "git",
    "node",
    "npm",
];

/// Looks up each of [`LOGGED_TOOLS`] in `env` and logs the result ([`log_lookup`]).
pub fn log_tool_lookup(env: &[(String, String)]) {
    let searched = search_dirs(env, cfg!(windows));
    for tool in LOGGED_TOOLS {
        let found = resolve_executable_in_env(tool, env, cfg!(windows));
        log_lookup(tool, "", found.as_deref(), &searched);
    }
}

/// Returns whether a path is a Windows batch/cmd shim (`.cmd` or `.bat`).
pub fn is_windows_batch_shim(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Builds a `std::process::Command` that resolves Windows `.cmd`/`.exe` shims and applies
/// `CREATE_NO_WINDOW` on Windows so background probes never flash a console window.
pub fn build_command_no_window(
    program: &str,
    args: &[String],
    env: &[(String, String)],
) -> Command {
    let resolved = resolve_executable_in_env(program, env, cfg!(windows))
        .unwrap_or_else(|| expand_home_path(program, home_from_env(env, cfg!(windows)).as_deref()));

    // Rust's Windows launcher wraps .cmd/.bat with cmd /d /c and escapes the
    // entire command tail, including paths containing spaces.
    let mut cmd = Command::new(resolved);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        // A caller that clears the environment sets it again ([`run_probe_command`],
        // `LaunchEnv`).
        cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
    }

    cmd
}

/// Extracts a clean semver string (`1.2.3` or `1.2.3-alpha.1`) from `--version` output.
///
/// Non-zero exit codes return `None` so wrapper error messages (e.g. mise/npm) are never
/// misreported as CLI versions.
pub fn parse_cli_version(stdout: &str, stderr: &str, success: bool) -> Option<String> {
    if !success {
        return None;
    }
    let combined = format!("{stdout}\n{stderr}");
    if let Some(v) = extract_semver(&combined) {
        return Some(v);
    }
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.bytes().any(|b| b.is_ascii_digit()))
        .map(|line| tamma_core::redact::sanitize(line, 64))
}

fn extract_semver(text: &str) -> Option<String> {
    for raw_token in text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';')) {
        let token = raw_token.trim_matches(|c: char| matches!(c, '"' | '\'' | ':' | '[' | ']'));
        let stripped = token
            .strip_prefix('v')
            .or_else(|| token.strip_prefix('V'))
            .unwrap_or(token);
        if is_semver(stripped) {
            return Some(stripped.to_owned());
        }
    }
    None
}

fn is_semver(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor) = parts.next() else {
        return false;
    };
    let Some(patch) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let digits = |p: &str| !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_digit());
    if !(digits(major) && digits(minor) && digits(patch)) {
        return false;
    }
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

fn read_probe_stream(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut r)
            .take(PROBE_OUTPUT_LIMIT as u64)
            .read_to_end(&mut buf);
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    })
}

/// Runs a bounded probe command with `MISE_OFFLINE=1` and `CREATE_NO_WINDOW` (Windows).
///
/// Like every process Tamma starts, it is marked as an agent session
/// ([`tamma_core::AGENT_SESSION_ENV`]), takes `agent_pids`' pre-launch step (which seals an
/// unattended data folder unless `agent_pids` is the
/// [`for_quiet_checks`](tamma_core::agent_pids::AgentPidRegistry::for_quiet_checks) view), and
/// stays tracked until it is reaped: neither it nor its children can act as the person.
pub fn run_probe_command(
    program: &str,
    args: &[String],
    env: &[(String, String)],
    cwd: Option<&Path>,
    timeout: Duration,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> std::io::Result<ProbeOutput> {
    let mut probe_env: BTreeMap<String, String> = env.iter().cloned().collect();
    probe_env.insert("MISE_OFFLINE".into(), "1".into());
    probe_env.insert(tamma_core::AGENT_SESSION_ENV.into(), "1".into());
    if cfg!(windows) {
        probe_env.insert(tamma_core::tool_path::NO_CWD_EXE_SEARCH.into(), "1".into());
    }
    let env_vec: Vec<(String, String)> = probe_env.into_iter().collect();

    let mut cmd = build_command_no_window(program, args, &env_vec);
    cmd.env_clear()
        .envs(env_vec.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        if dir.is_dir() {
            cmd.current_dir(dir);
        }
    }

    agent_pids.ensure_sealed()?;
    let mut child = cmd.spawn()?;
    // Held until the child is reaped (below), so its PID can't be reused meanwhile.
    let _pid_guard = agent_pids.register(child.id());
    let out = child.stdout.take().map(read_probe_stream);
    let err = child.stderr.take().map(read_probe_stream);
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
    Ok(ProbeOutput {
        success: status.success() && !timed_out,
        code: status.code(),
        stdout,
        stderr,
        timed_out,
    })
}

fn extract_json_auth_fields(stdout: &str) -> (Option<String>, Option<String>) {
    let Ok(v) = serde_json::from_str::<Value>(stdout.trim()) else {
        return (None, None);
    };
    let email = ["email", "accountEmail", "account_email"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.contains('@') && s.len() <= 128)
        .map(str::to_owned);
    let plan = ["subscriptionType", "subscription_type", "plan"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(str::to_owned);
    (email, plan)
}

pub(crate) fn interpret_opencode_auth_list(out: &ProbeOutput) -> AuthStatus {
    if out.timed_out {
        return AuthStatus::new(AuthState::Unknown, "OpenCode auth check timed out");
    }
    let combined = format!("{}\n{}", out.stdout, out.stderr);
    let lc = combined.to_ascii_lowercase();
    if lc.contains("no authenticated integrations")
        || lc.contains("no credentials")
        || lc.contains("0 credentials")
        || lc.contains("no providers")
        || lc.contains("not logged in")
    {
        return AuthStatus::new(AuthState::Required, "no OpenCode providers signed in");
    }
    if out.success && !out.stdout.trim().is_empty() {
        let mut st = AuthStatus::new(AuthState::Authenticated, "OpenCode credentials configured");
        st.method = Some("opencode".into());
        return st;
    }
    interpret_status(out.success, out.timed_out, &out.stdout, &out.stderr)
}

/// Pi lists only models with configured access. A successful exit with its
/// "No models available" message is an empty catalog, not an authenticated account.
pub(crate) fn pi_models(output: &str) -> Option<Vec<String>> {
    let mut lines = output.trim().lines();
    let first = lines.next()?.trim();
    if first.starts_with("No models available") {
        return Some(Vec::new());
    }
    if !first.split_whitespace().take(2).eq(["provider", "model"]) {
        return None;
    }
    Some(
        lines
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let id = format!("{}/{}", fields.next()?, fields.next()?);
                (crate::drivers::harness::safe_token("model", &id).is_ok()
                    && crate::probers::valid_model_id(&id))
                .then_some(id)
            })
            .collect(),
    )
}

pub(crate) fn pi_auth(success: bool, output: &str) -> AuthStatus {
    match success.then(|| pi_models(output)).flatten() {
        Some(ids) if !ids.is_empty() => {
            AuthStatus::new(AuthState::Authenticated, "Pi has configured models")
        }
        Some(_) => AuthStatus::new(AuthState::Required, "Pi has no configured models"),
        None => AuthStatus::new(AuthState::Unknown, "could not read the Pi model list"),
    }
}

fn check_gemini_auth(env: &[(String, String)]) -> AuthStatus {
    let folder = env_lookup(env, "GEMINI_HOME")
        .map(PathBuf::from)
        .or_else(|| home_from_env(env, cfg!(windows)).map(|h| h.join(".gemini")));
    if let Some(dir) = folder {
        for file in ["oauth_creds.json", "google_accounts.json"] {
            let p = dir.join(file);
            if std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() > 2) {
                let mut st = AuthStatus::new(
                    AuthState::Authenticated,
                    "signed in via Gemini CLI credentials",
                );
                st.method = Some("google".into());
                return st;
            }
        }
    }
    AuthStatus::new(
        AuthState::Required,
        "not signed in — run `gemini` in a terminal to sign in",
    )
}

/// Probes a CLI driver for real binary path, version, and authentication state.
pub fn detect_driver(
    driver: &DriverKind,
    binary_override: Option<&str>,
    env: &[(String, String)],
    cwd: Option<&Path>,
    now_ms: i64,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> DriverDetection {
    detect_account(
        driver,
        binary_override,
        env,
        cwd,
        false,
        None,
        now_ms,
        agent_pids,
    )
}

/// [`detect_driver`] for one account. `own_sign_in` is set for an account that keeps a sign-in
/// of its own (a separate account, or an existing folder), and `own_folder` is that folder. For
/// Antigravity 1.5.22+ (decided from `--version`), no status command runs at all (it would
/// answer as this computer's account): the account's own sign-in file decides. Every program
/// it runs goes through `agent_pids` ([`run_probe_command`]).
#[allow(clippy::too_many_arguments)]
pub fn detect_account(
    driver: &DriverKind,
    binary_override: Option<&str>,
    env: &[(String, String)],
    cwd: Option<&Path>,
    own_sign_in: bool,
    own_folder: Option<&Path>,
    now_ms: i64,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> DriverDetection {
    // Every agy run Tamma makes has automatic updates off: updates happen only from Settings.
    let agy_env;
    let env = if *driver == DriverKind::Antigravity {
        let mut pairs = env.to_vec();
        crate::drivers::antigravity_layout::agy_env_pairs(&mut pairs);
        agy_env = pairs;
        agy_env.as_slice()
    } else {
        env
    };
    let candidates = driver_binary_candidates(driver);
    let override_clean = binary_override.map(str::trim).filter(|s| !s.is_empty());
    let default_name = candidates.first().copied().unwrap_or("");

    let (binary_name, resolved_path) = if let Some(ov) = override_clean {
        (
            ov.to_owned(),
            resolve_executable_in_env(ov, env, cfg!(windows)),
        )
    } else {
        let found = candidates.iter().find_map(|cand| {
            resolve_executable_in_env(cand, env, cfg!(windows)).map(|p| ((*cand).to_owned(), p))
        });
        match found {
            Some((name, path)) => (name, Some(path)),
            None => (default_name.to_owned(), None),
        }
    };

    let login_command = driver_login_args(driver).and_then(|args| {
        let prog = resolved_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| (!binary_name.is_empty()).then_some(binary_name.clone()))?;
        let mut cmd = Vec::with_capacity(args.len() + 1);
        cmd.push(prog);
        cmd.extend(
            login_args_for_binary(driver, &cmd[0], args)
                .iter()
                .map(|s| (*s).to_owned()),
        );
        Some(cmd)
    });

    let driver_wire = driver.wire();
    let Some(resolved) = resolved_path else {
        // A path set by hand is looked for there only; a name, in every search folder.
        let searched: Vec<PathBuf> = match override_clean {
            Some(ov) if ov.contains('/') || ov.contains('\\') || ov.starts_with('~') => {
                vec![expand_home_path(
                    ov,
                    home_from_env(env, cfg!(windows)).as_deref(),
                )]
            }
            _ => search_dirs(env, cfg!(windows)),
        };
        log_lookup(&binary_name, &driver_wire, None, &searched);
        let path_override = override_clean
            .is_some_and(|ov| ov.contains('/') || ov.contains('\\') || ov.starts_with('~'));
        // A `.ps1` set by hand, or one found by name: named, never run.
        let script = cfg!(windows)
            .then(|| {
                if path_override {
                    searched
                        .first()
                        .filter(|p| {
                            p.is_file()
                                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ps1"))
                        })
                        .cloned()
                } else {
                    powershell_script_in(&binary_name, &searched)
                }
            })
            .flatten();
        let detail = if binary_name.is_empty() {
            "No CLI binary configured for this driver.".to_owned()
        } else if let Some(script) = script {
            format!(
                "`{binary_name}` is installed only as a PowerShell script ({}), which Tamma can't start. Install its `.exe` or `.cmd` version.",
                script.display()
            )
        } else if path_override {
            format!("`{binary_name}` was not found.")
        } else if let Some(open) = found_in_open_folder(&binary_name, env, cfg!(windows)) {
            format!(
                "`{binary_name}` is at {}, in a folder other accounts on this computer can change, so Tamma doesn't run it from there. Choose the file to use it anyway, or install it in a folder only you can change.",
                open.display()
            )
        } else {
            format!("`{binary_name}` was not found in any of the folders Tamma looked in.")
        };
        return DriverDetection {
            driver: driver.wire(),
            binary_name,
            binary_path: None,
            installed: false,
            version: None,
            auth_state: AuthState::Unknown,
            auth_method: None,
            auth_email: None,
            auth_detail: detail,
            auth_reason: None,
            login_command,
            login_flow: None,
            searched: searched.iter().map(|d| d.display().to_string()).collect(),
            checked_at_ms: now_ms,
        };
    };

    log_lookup(&binary_name, &driver_wire, Some(&resolved), &[]);
    let resolved_str = resolved.to_string_lossy().into_owned();
    let version_out = run_probe_command(
        &resolved_str,
        &["--version".to_owned()],
        env,
        cwd,
        VERSION_PROBE_TIMEOUT,
        agent_pids,
    );
    let (installed, version, version_err) = match version_out {
        Ok(out) => {
            let v = parse_cli_version(&out.stdout, &out.stderr, out.success);
            let err = if out.timed_out {
                Some("Version check timed out.".to_owned())
            } else if !out.success {
                Some(format!("`--version` exited with {:?}.", out.code))
            } else {
                None
            };
            (true, v, err)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
            false,
            None,
            Some(format!("`{binary_name}` was not found on PATH.")),
        ),
        Err(e) => (
            true,
            None,
            Some(format!("Could not run `{binary_name}`: {}.", e.kind())),
        ),
    };

    if !installed {
        return DriverDetection {
            driver: driver.wire(),
            binary_name,
            binary_path: None,
            installed: false,
            version: None,
            auth_state: AuthState::Unknown,
            auth_method: None,
            auth_email: None,
            auth_detail: version_err.unwrap_or_else(|| "CLI not found.".to_owned()),
            auth_reason: None,
            login_command,
            login_flow: None,
            searched: Vec::new(),
            checked_at_ms: now_ms,
        };
    }

    // A separate account on agy 1.5.22+: its own sign-in file decides, and nothing is run
    // (`agy models` would answer as this computer's account).
    if own_sign_in
        && *driver == DriverKind::Antigravity
        && crate::drivers::antigravity_layout::layout_of(&resolved_str, version.as_deref())
            == crate::drivers::antigravity_layout::AgyLayout::KeyringSignIn
    {
        let signed_in = own_folder.is_some_and(crate::drivers::antigravity_layout::sign_in_file_ok);
        return DriverDetection {
            driver: driver.wire(),
            binary_name,
            binary_path: Some(resolved_str),
            installed,
            version,
            auth_state: if signed_in {
                AuthState::Authenticated
            } else {
                AuthState::Required
            },
            auth_method: None,
            auth_email: None,
            auth_detail: if signed_in {
                "Signed in with this account's own sign-in.".to_owned()
            } else {
                "Not signed in. Sign in with the code from the Google page.".to_owned()
            },
            auth_reason: None,
            login_command: None,
            login_flow: Some("code".to_owned()),
            searched: Vec::new(),
            checked_at_ms: now_ms,
        };
    }

    let mut auth_email = None;
    let auth: AuthStatus = if let Some(err) = version_err {
        AuthStatus::new(AuthState::Unknown, err)
    } else if matches!(driver, DriverKind::Gemini) {
        check_gemini_auth(env)
    } else if let Some(status_args) = driver_status_args(driver) {
        let owned_args: Vec<String> = status_args.iter().map(|s| (*s).to_owned()).collect();
        match run_probe_command(
            &resolved_str,
            &owned_args,
            env,
            cwd,
            AUTH_PROBE_TIMEOUT,
            agent_pids,
        ) {
            Ok(out) => {
                if matches!(driver, DriverKind::OpenCode) {
                    interpret_opencode_auth_list(&out)
                } else if *driver == DriverKind::Pi {
                    pi_auth(out.success, &out.stdout)
                } else {
                    let (email, plan) = extract_json_auth_fields(&out.stdout);
                    auth_email = email;
                    let mut st =
                        interpret_status(out.success, out.timed_out, &out.stdout, &out.stderr);
                    if st.method.is_none() {
                        st.method = plan;
                    }
                    st
                }
            }
            Err(e) => AuthStatus::new(
                AuthState::Unknown,
                format!("Could not check sign-in status: {}.", e.kind()),
            ),
        }
    } else {
        AuthStatus::new(
            AuthState::Unknown,
            "Installed. Sign in via the terminal when needed.",
        )
    };

    DriverDetection {
        driver: driver.wire(),
        binary_name,
        binary_path: Some(resolved_str),
        installed,
        version,
        auth_state: auth.state,
        auth_method: auth.method,
        auth_email,
        auth_detail: auth.detail,
        auth_reason: auth.code,
        login_command,
        login_flow: None,
        searched: Vec::new(),
        checked_at_ms: now_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_authentication_uses_configured_model_rows() {
        let table = "provider  model        context  max-out  thinking  images
example   small-model  16K      4K       no        no";
        assert_eq!(pi_models(table), Some(vec!["example/small-model".into()]));
        assert_eq!(pi_auth(true, table).state, AuthState::Authenticated);
        assert_eq!(
            pi_auth(true, "No models available. Use /login.").state,
            AuthState::Required
        );
        assert_eq!(pi_auth(false, table).state, AuthState::Unknown);
        assert_eq!(
            pi_auth(true, "unsupported option").state,
            AuthState::Unknown
        );
    }

    #[test]
    fn parses_semver_versions_and_rejects_failures() {
        assert_eq!(
            parse_cli_version("2.1.42 (Claude Code)\n", "", true).as_deref(),
            Some("2.1.42")
        );
        assert_eq!(
            parse_cli_version("codex-cli 0.159.0-alpha.1\n", "", true).as_deref(),
            Some("0.159.0-alpha.1")
        );
        assert_eq!(
            parse_cli_version("v1.4.0\n", "", true).as_deref(),
            Some("1.4.0")
        );
        // Non-zero exit code must never report a wrapper's version.
        assert_eq!(parse_cli_version("mise 2025.1.0\n", "", false), None);
    }

    #[test]
    fn opencode_empty_integration_list_is_signed_out() {
        let output = ProbeOutput {
            success: true,
            code: Some(0),
            stdout: "No authenticated integrations".into(),
            stderr: String::new(),
            timed_out: false,
        };
        assert_eq!(
            interpret_opencode_auth_list(&output).state,
            AuthState::Required
        );
    }

    #[test]
    fn installer_search_paths() {
        let env = ["HOME", "USERPROFILE", "LOCALAPPDATA", "NPM_CONFIG_PREFIX"]
            .map(|k| (k.to_owned(), k.to_owned()));
        let windows = extra_search_dirs(&env, true);
        assert!(windows.contains(&Path::new("LOCALAPPDATA").join("Programs/OpenAI/Codex/bin")));
        assert!(windows.contains(&Path::new("USERPROFILE").join(".opencode/bin")));
        assert!(windows.contains(&PathBuf::from("NPM_CONFIG_PREFIX")));
        assert!(extra_search_dirs(&env, false).contains(&Path::new("HOME").join(".opencode/bin")));
        assert_eq!(driver_binary_candidates(&DriverKind::Antigravity)[0], "agy");
    }

    #[cfg(windows)]
    #[test]
    fn batch_command_preserves_arguments_through_a_path_with_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("provider shim.cmd");
        std::fs::write(&shim, "@echo off\r\necho [%~1][%~2]\r\n").unwrap();
        let out = build_command_no_window(
            shim.to_str().unwrap(),
            &["one two".into(), "three".into()],
            &[],
        )
        .output()
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "[one two][three]"
        );
    }

    /// A program planted in a project or worktree (its folder, `bin`, `node_modules/.bin`, a
    /// relative `PATH` entry or a relative path set by hand) is never what Tamma runs.
    #[cfg(unix)]
    #[test]
    fn a_program_planted_in_the_project_is_never_found() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap().join("project");
        for rel in ["claude", "bin/claude", "node_modules/.bin/claude"] {
            let p = project.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "#!/bin/sh\necho 9.9.9\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!(
            ".:bin:node_modules/.bin:{}",
            project.join("node_modules/.bin").display()
        );
        let env = vec![("PATH".to_owned(), path)];
        let dirs = search_dirs(&env, false);
        assert!(dirs.iter().all(|d| d.is_absolute()), "{dirs:?}");
        assert!(!dirs.iter().any(|d| d.starts_with(&project)), "{dirs:?}");
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let found = detect_driver(
            &DriverKind::ClaudeAgent,
            None,
            &env,
            Some(&project),
            0,
            &pids,
        );
        assert!(
            !found.installed,
            "a planted program must not count as installed"
        );
        assert!(found.binary_path.is_none());
        // A relative path set by hand would resolve against wherever Tamma runs.
        for rel in ["./claude", "bin/claude"] {
            assert_eq!(resolve_executable_in_env(rel, &env, false), None, "{rel}");
        }
        // The same program in a folder the person owns is found.
        let own = tmp.path().canonicalize().unwrap().join("own-bin");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::copy(project.join("claude"), own.join("claude")).unwrap();
        let env = vec![("PATH".to_owned(), own.display().to_string())];
        assert_eq!(
            resolve_executable_in_env("claude", &env, false),
            Some(own.join("claude"))
        );
    }

    /// Started from the Dock: launchd's bare PATH, and Claude Code, Antigravity (`agy`, a plain
    /// file) and Codex in `~/.local/bin`. All three are found there, by the names each tool's
    /// detection expects (`agy`, never an app bundle).
    #[cfg(unix)]
    #[test]
    fn claude_agy_and_codex_in_local_bin_are_found_with_the_bare_gui_path() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        for name in ["claude", "agy", "codex"] {
            let p = local_bin.join(name);
            // Answers `--version`; anything else (a status check) fails without writing.
            std::fs::write(
                &p,
                "#!/bin/sh\n[ \"$1\" = --version ] && { echo 1.5.22; exit 0; }\nexit 1\n",
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let env = vec![
            ("HOME".to_owned(), home.display().to_string()),
            (
                "PATH".to_owned(),
                "/usr/bin:/bin:/usr/sbin:/sbin".to_owned(),
            ),
        ];
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        for (driver, name) in [
            (DriverKind::ClaudeAgent, "claude"),
            (DriverKind::Antigravity, "agy"),
            (DriverKind::Codex, "codex"),
        ] {
            assert_eq!(driver_binary_candidates(&driver)[0], name);
            let found = detect_driver(&driver, None, &env, None, 0, &pids);
            assert!(found.installed, "{name} should be found in ~/.local/bin");
            assert_eq!(found.binary_name, name);
            assert_eq!(
                found.binary_path.as_deref(),
                Some(&*local_bin.join(name).to_string_lossy())
            );
            assert_eq!(found.version.as_deref(), Some("1.5.22"), "{name}");
            assert!(found.searched.is_empty());
        }
        // Nothing was created in the fake home besides the programs.
        let mut entries: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        entries.sort();
        assert_eq!(entries, [".local"]);
    }

    /// A program in a folder anyone can write to is never run, and the detail says where it is.
    #[cfg(unix)]
    #[test]
    fn a_program_in_a_folder_others_can_change_is_named_not_run() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let open = tmp.path().canonicalize().unwrap().join("open-bin");
        std::fs::create_dir_all(&open).unwrap();
        let claude = open.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho 9.9.9\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let env = vec![("PATH".to_owned(), open.display().to_string())];
        assert_eq!(resolve_executable_in_env("claude", &env, false), None);
        assert_eq!(
            found_in_open_folder("claude", &env, false),
            Some(claude.clone())
        );
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let found = detect_driver(&DriverKind::ClaudeAgent, None, &env, None, 0, &pids);
        assert!(!found.installed, "a program in an open folder was found");
        assert!(found.auth_detail.contains("other accounts"));
        // Chosen by hand, it is used.
        assert_eq!(
            resolve_executable_in_env(&claude.display().to_string(), &env, false),
            Some(claude)
        );
    }

    /// A tool not found logs every folder looked in, once per change.
    #[test]
    fn not_found_is_logged_with_the_folders_looked_in_once() {
        let searched = vec![
            PathBuf::from("/usr/bin"),
            PathBuf::from("/home/dev/.local/bin"),
        ];
        let found = Path::new("/home/dev/.local/bin/not-a-real-tool");
        let line =
            |f: Option<&Path>, s: &[PathBuf]| lookup_line("not-a-real-tool", "claudeAgent", f, s);
        let sep = if cfg!(windows) { ";" } else { ":" };
        assert_eq!(
            line(None, &searched),
            Some(format!("/usr/bin{sep}/home/dev/.local/bin"))
        );
        // The same result again: not logged again.
        assert_eq!(line(None, &searched), None);
        assert_eq!(
            line(Some(found), &[]),
            Some("/home/dev/.local/bin/not-a-real-tool".to_owned())
        );
        assert_eq!(line(Some(found), &[]), None);
        assert!(!log_lookup(
            "not-a-real-tool",
            "claudeAgent",
            Some(found),
            &[]
        ));
        assert!(log_lookup(
            "not-a-real-tool",
            "claudeAgent",
            None,
            &searched
        ));
    }

    #[test]
    fn expands_home_prefix() {
        let home = Path::new("/tmp/fake-home");
        assert_eq!(
            expand_home_path("~/.local/bin/claude", Some(home)),
            PathBuf::from("/tmp/fake-home/.local/bin/claude")
        );
        assert_eq!(
            expand_home_path("~", Some(home)),
            PathBuf::from("/tmp/fake-home")
        );
        assert_eq!(
            expand_home_path("/usr/bin/codex", Some(home)),
            PathBuf::from("/usr/bin/codex")
        );
    }

    #[test]
    fn windows_shim_candidates_respect_pathext_and_detect_batch_shims() {
        let env = vec![("PATHEXT".into(), ".EXE;.CMD;.BAT".into())];
        let exts = windows_pathext(&env);
        let cands = candidate_filenames("claude", &exts, true);
        assert_eq!(cands[0], "claude.exe");
        assert_eq!(cands[1], "claude.cmd");
        assert_eq!(cands[2], "claude.bat");
        // Already has an extension -> keep exact name only.
        assert_eq!(
            candidate_filenames("codex.cmd", &exts, true),
            vec!["codex.cmd"]
        );
        assert!(is_windows_batch_shim(Path::new("C:\\npm\\claude.cmd")));
        assert!(is_windows_batch_shim(Path::new("C:\\npm\\codex.BAT")));
        assert!(!is_windows_batch_shim(Path::new("C:\\bin\\claude.exe")));
    }

    #[test]
    fn resolves_windows_cmd_and_exe_shims_in_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let npm_dir = tmp.path().join("npm");
        std::fs::create_dir_all(&npm_dir).unwrap();
        let shim = npm_dir.join("codex.cmd");
        std::fs::write(&shim, "@echo off\r\necho codex-cli 0.120.0\r\n").unwrap();

        let env = vec![
            ("PATH".into(), npm_dir.to_string_lossy().into_owned()),
            ("PATHEXT".into(), ".EXE;.CMD;.BAT".into()),
        ];
        let found = resolve_executable_in_env("codex", &env, true);
        assert_eq!(found, Some(shim));

        // Explicit `.exe` takes precedence over `.cmd` per PATHEXT order.
        let exe = npm_dir.join("codex.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let found_exe = resolve_executable_in_env("codex", &env, true);
        assert_eq!(found_exe, Some(exe));
    }

    /// `PATHEXT` order decides between the programs Tamma can start; a `.ps1` (npm writes one
    /// beside each `.cmd`) or `.js` is never what runs, even when `PATHEXT` lists it first.
    #[test]
    fn windows_pathext_order_with_powershell_shims_prefers_cmd_or_exe() {
        let env = vec![("PATHEXT".into(), ".PS1;.CMD;.JS;.EXE;.cmd".into())];
        assert_eq!(windows_pathext(&env), [".cmd", ".exe", ".bat", ".com"]);
        let tmp = tempfile::tempdir().unwrap();
        let npm = tmp.path().canonicalize().unwrap().join("npm");
        std::fs::create_dir_all(&npm).unwrap();
        std::fs::write(npm.join("claude.ps1"), "Write-Output 1.0.0\r\n").unwrap();
        std::fs::write(npm.join("claude.js"), "console.log('1.0.0')\n").unwrap();
        let env = vec![
            ("PATH".into(), npm.display().to_string()),
            ("PATHEXT".into(), ".PS1;.JS;.EXE;.CMD".into()),
        ];
        assert_eq!(resolve_executable_in_env("claude", &env, true), None);
        assert_eq!(
            resolve_executable_in_env(&npm.join("claude.ps1").display().to_string(), &env, true),
            None
        );
        // Named in the detail instead.
        assert_eq!(
            powershell_script_in("claude", &search_dirs(&env, true)),
            Some(npm.join("claude.ps1"))
        );
        assert_eq!(
            powershell_script_in("..\\claude", std::slice::from_ref(&npm)),
            None
        );
        std::fs::write(npm.join("claude.cmd"), "@echo off\r\n").unwrap();
        assert_eq!(
            resolve_executable_in_env("claude", &env, true),
            Some(npm.join("claude.cmd"))
        );
        std::fs::write(npm.join("claude.exe"), b"MZ").unwrap();
        assert_eq!(
            resolve_executable_in_env("claude", &env, true),
            Some(npm.join("claude.exe"))
        );
    }

    /// Every Windows install folder is searched, and Claude Code (native: `.local\bin`),
    /// Antigravity (`agy`'s installer: `%LOCALAPPDATA%\agy\bin`) and Codex (npm: `codex.cmd`) are
    /// found there with only the system folders on `PATH`.
    #[test]
    fn windows_each_install_folder_is_searched() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = vec![
            (
                "USERPROFILE".into(),
                root.join("home").display().to_string(),
            ),
            ("APPDATA".into(), root.join("roaming").display().to_string()),
            (
                "LOCALAPPDATA".into(),
                root.join("local").display().to_string(),
            ),
            (
                "NVM_SYMLINK".into(),
                root.join("nvm4w").join("nodejs").display().to_string(),
            ),
            ("PATH".into(), root.join("system32").display().to_string()),
        ];
        let dirs = extra_search_dirs(&env, true);
        assert_eq!(
            dirs,
            tamma_core::tool_path::windows_tool_dirs(
                &tamma_core::tool_path::WindowsFolders::from_lookup(|k| {
                    env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
                })
            )
        );
        for (i, dir) in dirs.iter().enumerate() {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(format!("tool-{i}.exe")), b"MZ").unwrap();
        }
        for (i, dir) in dirs.iter().enumerate() {
            assert_eq!(
                resolve_executable_in_env(&format!("tool-{i}"), &env, true),
                Some(dir.join(format!("tool-{i}.exe"))),
                "{}",
                dir.display()
            );
        }
        let local_bin = root.join("home").join(".local").join("bin");
        let agy_bin = root.join("local").join("agy").join("bin");
        let npm = root.join("roaming").join("npm");
        std::fs::write(local_bin.join("claude.exe"), b"MZ").unwrap();
        std::fs::write(agy_bin.join("agy.exe"), b"MZ").unwrap();
        std::fs::write(npm.join("codex.cmd"), "@echo off\r\n").unwrap();
        for (name, want) in [
            ("claude", local_bin.join("claude.exe")),
            ("agy", agy_bin.join("agy.exe")),
            ("codex", npm.join("codex.cmd")),
        ] {
            assert_eq!(resolve_executable_in_env(name, &env, true), Some(want));
        }
    }

    /// A program planted in a project (its folder, `bin`, `node_modules\.bin`, a relative
    /// `PATH` entry or a relative path set by hand) is never what Tamma runs on Windows.
    #[cfg(windows)]
    #[test]
    fn windows_a_program_planted_in_the_project_is_never_found() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap().join("project");
        for rel in [
            r"claude.exe",
            r"bin\claude.exe",
            r"node_modules\.bin\claude.cmd",
        ] {
            let p = project.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"MZ").unwrap();
        }
        let path = format!(
            r".;bin;node_modules\.bin;{}",
            project.join(r"node_modules\.bin").display()
        );
        let env = vec![("PATH".to_owned(), path)];
        let dirs = search_dirs(&env, true);
        assert!(!dirs.iter().any(|d| d.starts_with(&project)), "{dirs:?}");
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let found = detect_driver(
            &DriverKind::ClaudeAgent,
            None,
            &env,
            Some(&project),
            0,
            &pids,
        );
        assert!(!found.installed, "a planted program was found");
        for rel in [r".\claude.exe", r"bin\claude.exe", "claude.exe"] {
            assert_eq!(resolve_executable_in_env(rel, &env, true), None, "{rel}");
        }
    }

    /// Builds a program that prints each argument (`{:?}`), one per line.
    #[cfg(windows)]
    fn echo_args_exe(exe: &Path) {
        let source = exe.with_extension("rs");
        std::fs::write(
            &source,
            "fn main() { for a in std::env::args().skip(1) { println!(\"{a:?}\"); } }",
        )
        .expect("write the source");
        assert!(Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(exe)
            .status()
            .expect("run rustc")
            .success());
    }

    /// npm's shim runs its `node.exe` when one is beside it, else a bare `node`, which `cmd.exe`
    /// would look for in the working folder (a worktree) first. Every process Tamma starts has
    /// `NoDefaultCurrentDirectoryInExePath` set, so a program planted there never runs.
    #[cfg(windows)]
    #[test]
    fn windows_a_shims_bare_program_is_never_taken_from_the_working_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("worktree");
        let shims = tmp.path().join("npm");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&shims).unwrap();
        echo_args_exe(&project.join("planted-node.exe"));
        let shim = shims.join("tool.cmd");
        std::fs::write(&shim, "@ECHO off\r\nplanted-node PLANTED %*\r\n").unwrap();
        let program = shim.display().to_string();

        let mut cmd = build_command_no_window(&program, &[], &[]);
        cmd.current_dir(&project);
        let out = cmd.output().unwrap();
        assert!(!String::from_utf8_lossy(&out.stdout).contains("PLANTED"));
        // Through the probe every check uses, with its own environment.
        let env: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| !k.eq_ignore_ascii_case(tamma_core::tool_path::NO_CWD_EXE_SEARCH))
            .collect();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let out = run_probe_command(
            &program,
            &[],
            &env,
            Some(&project),
            Duration::from_secs(20),
            &pids,
        )
        .unwrap();
        assert!(!out.stdout.contains("PLANTED"), "{}", out.stdout);
        // Without it, cmd.exe would have run the planted program: the check above means it.
        let mut cmd = build_command_no_window(&program, &[], &[]);
        cmd.current_dir(&project)
            .env_remove(tamma_core::tool_path::NO_CWD_EXE_SEARCH);
        let out = cmd.output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("PLANTED"));
    }

    /// An npm `.cmd` shim is started through `cmd.exe` by Rust's standard library, which
    /// escapes each argument for it (CVE-2024-24576): `&`, `|`, `"`, `%`, `^`, `<`, `!` reach
    /// the program as written and run nothing, and an argument it can't escape (a line break)
    /// is refused rather than sent.
    #[cfg(windows)]
    #[test]
    fn windows_cmd_shim_passes_metacharacters_through_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("npm prefix");
        std::fs::create_dir_all(&dir).unwrap();
        echo_args_exe(&dir.join("echo-args.exe"));
        // What npm writes for a package's program.
        let shim = dir.join("tool.cmd");
        std::fs::write(&shim, "@ECHO off\r\n\"%~dp0echo-args.exe\" %*\r\n").unwrap();
        let marker = tmp.path().join("injected.txt");
        let args: Vec<String> = vec![
            "a&b".into(),
            "c|d".into(),
            r#"say "hi""#.into(),
            "100%".into(),
            "%PATH%".into(),
            "%%cd:~,%".into(),
            "^caret".into(),
            "<in> >out".into(),
            "!bang!".into(),
            r"trailing\".into(),
            "two  spaces".into(),
            String::new(),
            format!("x & echo INJECTED> \"{}\"", marker.display()),
            format!("\" & echo INJECTED> \"{}\" & \"", marker.display()),
        ];
        let out = build_command_no_window(&shim.display().to_string(), &args, &[])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let got: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        let want: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
        assert_eq!(got, want);
        assert!(!marker.exists(), "an argument ran a command");
        // A line break would end the command line early: refused, nothing started.
        let err = build_command_no_window(
            &shim.display().to_string(),
            &["one\r\necho INJECTED".to_owned()],
            &[],
        )
        .output()
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn detects_real_script_binary_version_and_json_auth() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("claude");
        std::fs::write(
            &bin,
            "#!/bin/sh\necho \"session=$TAMMA_AGENT_SESSION\" >> \"$HOME/seen\"\nif [ \"$1\" = \"--version\" ]; then\n  echo \"2.3.4 (Claude Code)\"\n  exit 0\nfi\nif [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ]; then\n  echo '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"dev@example.com\"}'\n  exit 0\nfi\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let env = vec![
            ("PATH".into(), tmp.path().to_string_lossy().into_owned()),
            ("HOME".into(), tmp.path().to_string_lossy().into_owned()),
        ];
        // Every probe is tracked and marked as an agent session: neither it nor its children
        // can act as the person. Run on the sealing registry, the probe seals first.
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let result = detect_driver(
            &DriverKind::ClaudeAgent,
            None,
            &env,
            Some(tmp.path()),
            42,
            &pids,
        );
        assert!(pids.ever_registered());
        assert!(pids.snapshot().is_empty(), "reaped, then no longer tracked");
        let seen = std::fs::read_to_string(tmp.path().join("seen")).unwrap();
        assert_eq!(seen, "session=1\nsession=1\n");
        assert!(result.installed);
        assert_eq!(result.version.as_deref(), Some("2.3.4"));
        assert_eq!(result.auth_state, AuthState::Authenticated);
        assert_eq!(result.auth_method.as_deref(), Some("claude.ai"));
        assert_eq!(result.auth_email.as_deref(), Some("dev@example.com"));
        assert_eq!(
            result.binary_path.as_deref(),
            Some(bin.to_string_lossy().as_ref())
        );
        assert_eq!(result.checked_at_ms, 42);
    }

    #[test]
    fn detects_missing_binary_honestly() {
        let tmp = tempfile::tempdir().unwrap();
        let env = vec![
            ("PATH".into(), tmp.path().to_string_lossy().into_owned()),
            ("HOME".into(), tmp.path().to_string_lossy().into_owned()),
        ];
        let result = detect_driver(
            &DriverKind::ClaudeAgent,
            Some("/nonexistent/path/to/claude-missing"),
            &env,
            Some(tmp.path()),
            99,
            &tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        assert!(!result.installed);
        assert!(result.binary_path.is_none());
        assert!(result.version.is_none());
        assert_eq!(result.auth_state, AuthState::Unknown);
    }
}
