//! Real local CLI provider detection and cross-platform process execution.
//!
//! Resolves provider binaries across `PATH` (including Windows `.exe`/`.cmd`/`.bat` shims via
//! `PATHEXT` and common CLI install directories), runs bounded `--version` and quiet auth checks
//! with `MISE_OFFLINE=1`, and suppresses console window flashes on Windows (`CREATE_NO_WINDOW`).
//! Never fabricates status or reads/returns OAuth tokens.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tamma_core::process::Cmd;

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
    /// The tool wasn't found, but its desktop app is installed (Antigravity's app ships no
    /// command-line tool): the person installs the tool itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app_installed: bool,
    /// The program is another app's private copy ([`tamma_core::tool_path::other_apps_copy`]),
    /// chosen by hand: it may disappear when that app updates.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_app_copy: bool,
    pub checked_at_ms: i64,
}

/// The operating system a lookup is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Windows,
    MacOs,
    Linux,
}

impl HostOs {
    pub fn current() -> HostOs {
        if cfg!(windows) {
            HostOs::Windows
        } else if cfg!(target_os = "macos") {
            HostOs::MacOs
        } else {
            HostOs::Linux
        }
    }
}

/// A provider's desktop app, which can be installed without the command-line tool Tamma runs.
/// Only where its program is installed: never its data or sign-in folders.
struct DesktopApp {
    /// Names Windows lists it under ("Apps"), optionally followed by a version.
    windows_names: &'static [&'static str],
    /// Its program under `%LOCALAPPDATA%\Programs` (per-user installers).
    windows_programs: &'static [&'static str],
    /// Its bundle in `/Applications` or `~/Applications`.
    macos_bundles: &'static [&'static str],
    /// Its program on Linux.
    linux_programs: &'static [&'static str],
}

/// Google Antigravity's desktop app (2.x, Electron) and its IDE (2.x "Antigravity IDE", 1.x
/// "Antigravity"). Neither ships the `agy` command-line tool (checked in their official builds;
/// the IDE's `antigravity-ide` command opens the editor). Sources: the getting-started docs
/// (<https://antigravity.google/docs/getting-started>), the winget manifests
/// `Google.Antigravity` (per-user NSIS) and `Google.AntigravityIDE` (per-user Inno), and the
/// Homebrew casks `antigravity` and `antigravity-ide`. The Windows folders are those
/// installers' per-user defaults; the "Apps" list finds an install elsewhere.
const ANTIGRAVITY_APP: DesktopApp = DesktopApp {
    windows_names: &["Antigravity", "Antigravity IDE"],
    windows_programs: &[
        r"Antigravity\Antigravity.exe",
        r"Antigravity IDE\Antigravity IDE.exe",
    ],
    macos_bundles: &["Antigravity.app", "Antigravity IDE.app"],
    linux_programs: &[
        "/usr/share/antigravity/antigravity",
        "/usr/share/antigravity-ide/antigravity-ide",
    ],
};

fn desktop_app(driver: &DriverKind) -> Option<&'static DesktopApp> {
    match driver {
        DriverKind::Antigravity => Some(&ANTIGRAVITY_APP),
        _ => None,
    }
}

/// Whether `driver` has a desktop app that can be installed without its command-line tool.
pub fn has_desktop_app(driver: &DriverKind) -> bool {
    desktop_app(driver).is_some()
}

/// Where `driver`'s desktop app is installed, when it is: its program under
/// `%LOCALAPPDATA%\Programs` or a folder Windows lists it under (`apps`), its bundle on macOS,
/// or its program on Linux. Only whether the program or bundle is there is checked: nothing is
/// read from it, and no data or sign-in folder is looked at.
pub fn installed_desktop_app(
    driver: &DriverKind,
    env: &[(String, String)],
    os: HostOs,
    apps: &[tamma_core::tool_path::InstalledApp],
) -> Option<PathBuf> {
    let app = desktop_app(driver)?;
    match os {
        HostOs::Windows => {
            // Only a local folder: never a share or a relative path.
            let programs = env_lookup(env, "LOCALAPPDATA")
                .and_then(tamma_core::tool_path::local_folder)
                .map(|local| local.join("Programs"));
            programs
                .into_iter()
                .flat_map(|root| {
                    app.windows_programs
                        .iter()
                        .map(move |rel| rel.split('\\').fold(root.clone(), |p, c| p.join(c)))
                })
                .find(|p| p.is_file())
                .or_else(|| {
                    app.windows_names.iter().find_map(|name| {
                        tamma_core::tool_path::installed_app_folders(apps, name)
                            .into_iter()
                            .next()
                    })
                })
        }
        HostOs::MacOs => {
            let home = env_lookup(env, "HOME").and_then(tamma_core::tool_path::local_folder);
            [
                Some(PathBuf::from("/Applications")),
                home.map(|h| h.join("Applications")),
            ]
            .into_iter()
            .flatten()
            .flat_map(|root| app.macos_bundles.iter().map(move |b| root.join(b)))
            .find(|p| p.is_dir())
        }
        HostOs::Linux => app
            .linux_programs
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file()),
    }
}

/// [`installed_desktop_app`] for this computer: on Windows with the list of installed programs
/// the daemon reads ([`tamma_core::tool_path::app_registry`]), read only for a tool that has a
/// desktop app.
fn installed_desktop_app_here(driver: &DriverKind, env: &[(String, String)]) -> Option<PathBuf> {
    if !has_desktop_app(driver) {
        return None;
    }
    let os = HostOs::current();
    let apps = if os == HostOs::Windows {
        tamma_core::tool_path::app_registry()
            .map(|r| r.installed())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    installed_desktop_app(driver, env, os, &apps)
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
/// Only a plain name ([`tamma_core::tool_path::is_bare_program_name`]) is looked up; anything
/// else is a path, checked as one the person chose ([`resolve_chosen_program`]).
pub fn resolve_executable_in_env(
    program: &str,
    env: &[(String, String)],
    is_windows: bool,
) -> Option<PathBuf> {
    resolve_in(program, env, is_windows, &mut None)
}

pub use tamma_core::lookup_log::LookupStep;

/// [`resolve_executable_in_env`], adding each place tried, in order, to `steps`.
pub fn resolve_traced(
    program: &str,
    env: &[(String, String)],
    is_windows: bool,
    steps: &mut Vec<LookupStep>,
) -> Option<PathBuf> {
    resolve_in(program, env, is_windows, &mut Some(steps))
}

/// Adds a step when tracing; `result` is only worked out then (it may read the disk).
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
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let excluded = tamma_core::tool_path::excluded_roots();
    if !tamma_core::tool_path::is_bare_program_name(trimmed) {
        let chosen = resolve_chosen_program(trimmed, env, is_windows, &excluded);
        note(trace, trimmed, Path::new(trimmed), || match &chosen {
            Ok(_) => "found".to_owned(),
            Err(e) => format!("not usable: {}", e.message(is_windows)),
        });
        return chosen.ok();
    }
    let pathext = if is_windows {
        windows_pathext(env)
    } else {
        Vec::new()
    };
    let candidates = candidate_filenames(trimmed, &pathext, is_windows);
    let mut seen: Vec<PathBuf> = Vec::new();
    for dir in path_and_install_dirs(env, is_windows) {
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
            // A link into a worktree is the worktree's program.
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
                "{} is there but not usable: it leads into Tamma's folder, a project or another app's copy, or somewhere other accounts can change",
                p.file_name().unwrap_or_default().to_string_lossy()
            ),
            None if is_windows && dir.join(format!("{trimmed}.ps1")).is_file() => {
                format!("only {trimmed}.ps1, which Tamma can't start")
            }
            None => "not found".to_owned(),
        }
        });
    }
    None
}

/// `PATH`'s entries (quotes and spaces around each removed), then the install folders
/// ([`extra_search_dirs`]); nothing checked or removed.
fn path_and_install_dirs(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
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

/// Logs one detection ([`tamma_core::lookup_log`]): the provider, the outcome (`found;
/// version …`, `not found`, `spawn failed: …`, `found; \`--version\` exited …`) and each place
/// tried with what was there, as the `tried` array (the daemon's log writer turns the field
/// into JSON). A warning unless the program was found and its version read. Only the first
/// check of `key` (a driver, or one account) and each change after it is logged; a repeat is a
/// one-line debug entry. Returns whether the full entry was written.
pub fn log_detection(
    key: &str,
    driver: &str,
    steps: &[LookupStep],
    outcome: &str,
    ok: bool,
) -> bool {
    use tamma_core::lookup_log;
    if !lookup_log::first_or_changed(key, outcome, steps) {
        tracing::debug!(driver, outcome, "provider lookup unchanged");
        return false;
    }
    let tried = lookup_log::tried(steps).to_string();
    if ok {
        tracing::info!(driver, outcome, tried = %tried, "provider lookup");
    } else {
        tracing::warn!(driver, outcome, tried = %tried, "provider lookup");
    }
    true
}

/// What a person is told when a provider's program isn't found, by name or at the path set:
/// short, with how to choose it. Where Tamma looked is in the log ([`log_detection`]).
pub fn not_found_detail(program: &str) -> String {
    format!("`{program}` wasn't found on this computer. If it's installed, choose the file.")
}

/// Why a program chosen by path can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChosenProgramError {
    /// Not a full path on this computer: relative, on a network share, or a device.
    NotLocal,
    /// In Tamma's own folder or a task's worktree.
    InTammaFolder,
    /// Not there, or not a program Tamma can start (on Windows a `.ps1`, for one).
    NotRunnable,
}

impl ChosenProgramError {
    /// What the person is told, in English (the app shows it as is).
    pub fn message(self, is_windows: bool) -> &'static str {
        match self {
            Self::NotLocal => "Choose the program by its full path on this computer (not a relative path or a network share).",
            Self::InTammaFolder => "Tamma doesn't run programs from its own folder or a task's worktree. Choose the program where it is installed.",
            Self::NotRunnable if is_windows => "Choose a program Tamma can start: an .exe, .cmd or .bat file.",
            Self::NotRunnable => "Choose a program Tamma can start: a file that can be run.",
        }
    }
}

/// The one check for a program named by path (chosen with "Choose the file…", typed in
/// Settings, or set when adding an account): a local absolute path (`~` is the home folder),
/// without `.` or `..`, outside `excluded` (Tamma's folder and worktrees), to a program Tamma
/// can start: on Windows `.exe`, `.com`, `.cmd` or `.bat` (a name without an extension is tried
/// with each). Nothing is read from disk before the path passes the first check. Another
/// app's private copy is allowed here; the app warns about it.
pub fn resolve_chosen_program(
    raw: &str,
    env: &[(String, String)],
    is_windows: bool,
    excluded: &[PathBuf],
) -> Result<PathBuf, ChosenProgramError> {
    use std::path::Component;
    let home =
        home_from_env(env, is_windows).filter(|h| tamma_core::tool_path::is_local_absolute(h));
    let expanded = expand_home_path(raw.trim().trim_matches('"'), home.as_deref());
    if raw.contains('\0')
        || !tamma_core::tool_path::is_local_absolute(&expanded)
        || expanded
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(ChosenProgramError::NotLocal);
    }
    let pathext = if is_windows {
        windows_pathext(env)
    } else {
        Vec::new()
    };
    let mut candidates = vec![expanded.clone()];
    if is_windows && expanded.extension().is_none() {
        candidates.extend(pathext.iter().map(|ext| {
            let mut os = expanded.as_os_str().to_os_string();
            os.push(ext);
            PathBuf::from(os)
        }));
    }
    let found = candidates
        .into_iter()
        .find(|c| is_executable_file(c, is_windows, &pathext))
        .ok_or(ChosenProgramError::NotRunnable)?;
    // A program whose real path can't be read isn't run: where it leads is unknown.
    let real = std::fs::canonicalize(&found).map_err(|_| ChosenProgramError::NotRunnable)?;
    // A local link may lead to a network share (`\\?\UNC\…`): what it leads to must be local too.
    if !tamma_core::tool_path::is_local_absolute(&real) {
        return Err(ChosenProgramError::NotLocal);
    }
    if tamma_core::tool_path::inside_any_with(&found, Some(&real), excluded) {
        return Err(ChosenProgramError::InTammaFolder);
    }
    Ok(found)
}

/// The folders shown as "looked in" when a tool isn't found: those [`search_dirs`] would search,
/// including ones that aren't there yet. Read from the variables alone, nothing from disk.
pub fn looked_in(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in path_and_install_dirs(env, is_windows) {
        if tamma_core::tool_path::lexically_usable(&dir) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The folders a bare program name is looked for in, in order: `PATH`, then the standard
/// install folders ([`extra_search_dirs`]). Only absolute folders that aren't a project's own
/// (`node_modules`) or writable by anyone: a relative entry (`.`, `bin`) would resolve against
/// whatever folder Tamma runs in, so a program planted in a project or worktree is never found.
pub fn search_dirs(env: &[(String, String)], is_windows: bool) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let excluded = tamma_core::tool_path::excluded_roots();
    for dir in path_and_install_dirs(env, is_windows) {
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
    if !tamma_core::tool_path::is_bare_program_name(name) || name.starts_with('.') {
        return None;
    }
    let pathext = if is_windows {
        windows_pathext(env)
    } else {
        Vec::new()
    };
    let candidates = candidate_filenames(name, &pathext, is_windows);
    path_and_install_dirs(env, is_windows)
        .into_iter()
        .filter(|d| {
            tamma_core::tool_path::is_local_absolute(d)
                && tamma_core::tool_path::writable_by_others(d)
        })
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
    if !tamma_core::tool_path::is_bare_program_name(name) || name.starts_with('.') {
        return None;
    }
    dirs.iter()
        .filter(|d| tamma_core::tool_path::is_local_absolute(d))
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
    "gh",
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

/// Why a program is refused before it starts: on Windows, an argument with a line break can't
/// be passed through a `.cmd` or `.bat` file (`cmd.exe` would end the command there), and the
/// file isn't an npm shim Tamma can run with its Node directly.
pub const MULTILINE_THROUGH_BATCH: &str = "This tool is installed as a .cmd file, which can't be given a message with more than one line. Install its .exe version, or reinstall it with npm.";

/// Why an npm `.cmd` shim is refused ([`NpmShimTarget::Refused`]): it is written by npm, but
/// what it would run fails a check (outside its own `node_modules`, in a folder others can
/// change, in Tamma's folder, not on this computer, or no safe Node for it). It is then never
/// run through `cmd.exe` either.
pub const REFUSED_NPM_SHIM: &str = "This tool's npm .cmd file points at a program Tamma doesn't run (outside its own install folder, or somewhere other accounts can change). Reinstall it with npm, or choose its program.";

/// The error for a program [`launch_target`] refused to start, with its reason code when it
/// has one: an argument with a line break through a `.cmd` file
/// ([`MULTILINE_THROUGH_BATCH`]), or an npm shim whose target fails a check
/// ([`REFUSED_NPM_SHIM`]); a full disk, which is the typed `disk.full` outcome
/// ([`crate::driver::ErrorKind::DiskFull`]); `None` for any other failure.
pub fn refused_launch(e: &std::io::Error) -> Option<crate::driver::ProviderError> {
    if tamma_core::disk_full::is_no_space(e) {
        return Some(crate::driver::ProviderError::new(
            crate::driver::ErrorKind::DiskFull,
            "the disk is full: the agent could not start",
        ));
    }
    if e.kind() == std::io::ErrorKind::InvalidInput && e.to_string() == MULTILINE_THROUGH_BATCH {
        return Some(
            crate::driver::ProviderError::new(
                crate::driver::ErrorKind::CannotRun,
                MULTILINE_THROUGH_BATCH,
            )
            .with_code(crate::driver::ReasonCode::MultilineThroughBatchShim),
        );
    }
    (e.kind() == std::io::ErrorKind::PermissionDenied && e.to_string() == REFUSED_NPM_SHIM).then(
        || crate::driver::ProviderError::new(crate::driver::ErrorKind::CannotRun, REFUSED_NPM_SHIM),
    )
}

/// What Tamma starts for `program` with `args`: the program resolved like any other
/// ([`resolve_executable_in_env`]; never a bare name left for the system to look up), and on
/// Windows an npm `.cmd` shim is replaced by what it runs ([`npm_shim_target`]): the package's
/// own program, or Node with the package's script. So `cmd.exe` never sees the arguments. A
/// `.cmd` or `.bat` that isn't such a shim is refused when an argument has a line break
/// ([`MULTILINE_THROUGH_BATCH`], `InvalidInput`); an npm shim whose target fails a check is
/// always refused ([`REFUSED_NPM_SHIM`], `PermissionDenied`), never run through `cmd.exe`; one
/// that isn't found is `NotFound`.
pub fn launch_target(
    program: &str,
    args: &[String],
    env: &[(String, String)],
    is_windows: bool,
) -> std::io::Result<(PathBuf, Vec<std::ffi::OsString>)> {
    let resolved = resolve_executable_in_env(program, env, is_windows).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("`{}` was not found", program.trim()),
        )
    })?;
    let chosen_by_path = !tamma_core::tool_path::is_bare_program_name(program.trim());
    let args_os = || args.iter().map(std::ffi::OsString::from);
    if is_windows && is_windows_batch_shim(&resolved) {
        match npm_shim_target_with(&resolved, env, is_windows, chosen_by_path) {
            NpmShimTarget::Run(target, leading) => {
                return Ok((target, leading.into_iter().chain(args_os()).collect()));
            }
            NpmShimTarget::Refused => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    REFUSED_NPM_SHIM,
                ));
            }
            NpmShimTarget::NotNpmShim => {
                if let Some(target) = claude_known_shim_target(&resolved) {
                    return Ok((target, args_os().collect()));
                }
            }
        }
        if args.iter().any(|a| a.contains(['\n', '\r'])) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                MULTILINE_THROUGH_BATCH,
            ));
        }
    }
    Ok((resolved, args_os().collect()))
}

/// What an npm `.cmd` shim runs ([`parse_npm_cmd_shim`]), relative to the shim's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NpmShim {
    /// A script whose `#!` line names Node, run with Node:
    /// `"%_prog%"  "%dp0%\node_modules\…\index.js" %*`.
    Node(PathBuf),
    /// A file with no `#!` line, run itself: `"%dp0%\node_modules\…\claude.exe"   %*`. Claude
    /// Code's and OpenCode's npm packages install their `.exe` this way.
    Direct(PathBuf),
}

/// The lines every shim npm 7 and later writes (cmd-shim 4+) starts with.
const NPM_SHIM_HEAD: [&str; 8] = [
    "@ECHO off",
    "GOTO start",
    ":find_dp0",
    "SET dp0=%~dp0",
    "EXIT /b",
    ":start",
    "SETLOCAL",
    "CALL :find_dp0",
];

/// The lines that pick Node in a shim for a Node script.
const NPM_SHIM_NODE: [&str; 6] = [
    "IF EXIST \"%dp0%\\node.exe\" (",
    "  SET \"_prog=%dp0%\\node.exe\"",
    ") ELSE (",
    "  SET \"_prog=node\"",
    "  SET PATHEXT=%PATHEXT:;.JS;=;%",
    ")",
];

/// How a shim for a Node script starts Node.
const NPM_SHIM_NODE_RUN: &str =
    "endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"";

/// What an npm `.cmd` shim runs, read only from the exact text npm 7 and later (cmd-shim 4+)
/// writes: its fixed lines, then either `"%dp0%\<file>" %*` (the file run itself) or the Node
/// lines and `"%_prog%" "%dp0%\<script>" %*`. The file must be inside `node_modules`, named
/// with plain names (no `..`, no variables). Anything else (extra arguments or variables from
/// the package's `#!` line, an older npm's shim, a hand-written `.cmd`) is `None`.
pub fn parse_npm_cmd_shim(text: &str) -> Option<NpmShim> {
    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();
    let rest = lines.strip_prefix(&NPM_SHIM_HEAD[..])?;
    let (node, run) = match rest {
        [last] => (false, *last),
        [node_lines @ .., last] if node_lines == &NPM_SHIM_NODE[..] => {
            (true, last.strip_prefix(NPM_SHIM_NODE_RUN)?)
        }
        _ => return None,
    };
    let quoted = run.trim_start_matches(' ').strip_prefix("\"%dp0%\\")?;
    let (rel, tail) = quoted.split_once('"')?;
    if tail.trim_matches(' ') != "%*" {
        return None;
    }
    let path = plain_package_path(rel)?;
    Some(if node {
        NpmShim::Node(path)
    } else {
        NpmShim::Direct(path)
    })
}

/// `rel` (`node_modules\…`) as a path, when it is made of plain names only.
fn plain_package_path(rel: &str) -> Option<PathBuf> {
    use std::path::Component;
    if !rel.to_ascii_lowercase().starts_with("node_modules\\")
        || rel.contains(['%', '/', ':', '*', '?', '<', '>', '|', '"', '\0'])
        || rel
            .split('\\')
            .any(|n| n.trim_end_matches(['.', ' ']).is_empty())
    {
        return None;
    }
    let path: PathBuf = rel.split('\\').collect();
    path.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(path)
}

/// What [`npm_shim_target`] found in a `.cmd` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NpmShimTarget {
    /// Not a shim npm wrote (a hand-written `.cmd`): it runs as any other `.cmd`.
    NotNpmShim,
    /// Start this program with these arguments before the person's.
    Run(PathBuf, Vec<std::ffi::OsString>),
    /// A shim npm wrote (or one that can't be read), whose target fails a check: never run.
    Refused,
}

/// What to start in place of the npm shim `shim` ([`parse_npm_cmd_shim`]), with the arguments
/// that go before the person's. The file must be inside the shim's own `node_modules` (links
/// resolved; `node_modules` itself may not lead out of the shim's folder), on this computer,
/// outside Tamma's folders, and in a folder others can't change.
/// - A file run itself must be a program (`.exe` or `.com`); it is started directly.
/// - A Node script runs with the Node beside the shim (as the shim prefers; a version manager's
///   folder has it) when that folder is usable, else the one found by name like any tool.
///
/// [`NpmShimTarget::NotNpmShim`] for a hand-written `.cmd`; [`NpmShimTarget::Refused`] for an
/// npm shim that fails any check, or a `.cmd` that can't be read.
pub fn npm_shim_target(shim: &Path, env: &[(String, String)], is_windows: bool) -> NpmShimTarget {
    npm_shim_target_with(shim, env, is_windows, false)
}

fn npm_shim_target_with(
    shim: &Path,
    env: &[(String, String)],
    is_windows: bool,
    allow_open_folder: bool,
) -> NpmShimTarget {
    use NpmShimTarget::{NotNpmShim, Refused, Run};
    const MAX_SHIM: u64 = 64 * 1024;
    let Some(dir) = shim
        .parent()
        .filter(|d| tamma_core::tool_path::is_local_absolute(d))
    else {
        return Refused;
    };
    let Ok(meta) = std::fs::metadata(shim) else {
        return Refused;
    };
    // npm's shims are a few hundred bytes; a large `.cmd` is someone's own script.
    if meta.len() > MAX_SHIM {
        return NotNpmShim;
    }
    let Ok(bytes) = std::fs::read(shim) else {
        return Refused;
    };
    let Some(parsed) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(parse_npm_cmd_shim)
    else {
        return NotNpmShim;
    };
    npm_shim_checked_target(dir, parsed, env, is_windows, allow_open_folder)
        .map_or(Refused, |(p, a)| Run(p, a))
}

/// [`npm_shim_target`]'s checks for a shim npm wrote, in `dir`; `None` when one fails.
/// When `allow_open_folder` is true (the person explicitly chose this shim by full path, e.g.
/// inside a redirected `%APPDATA%` on a secondary Windows drive), `node_modules` containment,
/// local-absolute, and excluded-root checks stay strictly enforced while the open-folder ACL
/// check matches [`resolve_chosen_program`].
fn npm_shim_checked_target(
    dir: &Path,
    parsed: NpmShim,
    env: &[(String, String)],
    is_windows: bool,
    allow_open_folder: bool,
) -> Option<(PathBuf, Vec<std::ffi::OsString>)> {
    use tamma_core::tool_path::{
        inside_any_with, is_local_absolute, writable_by_others, writable_by_others_for_file,
    };
    let rel = match &parsed {
        NpmShim::Node(rel) | NpmShim::Direct(rel) => rel,
    };
    let file = dir.join(rel);
    let excluded = tamma_core::tool_path::excluded_roots();
    // `node_modules` itself may be a link or junction: it must stay inside the shim's folder.
    let real_dir = std::fs::canonicalize(dir).ok()?;
    let modules = std::fs::canonicalize(dir.join("node_modules")).ok()?;
    let real = std::fs::canonicalize(&file).ok()?;
    let allow_target_open = allow_open_folder && writable_by_others(dir);
    if !is_local_absolute(&real_dir)
        || !is_local_absolute(&modules)
        || !is_local_absolute(&real)
        || !modules.starts_with(&real_dir)
        || !real.starts_with(&modules)
        || !real.is_file()
        || inside_any_with(&file, Some(&real), &excluded)
        || (!allow_target_open
            && real
                .parent()
                .is_none_or(|parent| writable_by_others_for_file(parent, &real)))
    {
        return None;
    }
    match parsed {
        NpmShim::Direct(_) => {
            let program = file
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
            program.then_some((file, Vec::new()))
        }
        NpmShim::Node(_) => {
            // The Node beside the shim only in a folder others can't change (unless the person
            // explicitly chose this shim by path, in which case `beside` must still stay local
            // and outside Tamma's excluded folders); else the one found like any tool.
            let beside = dir.join(if is_windows { "node.exe" } else { "node" });
            let beside_ok = beside.is_file()
                && if allow_open_folder {
                    std::fs::canonicalize(&beside).is_ok_and(|real_node| {
                        is_local_absolute(&real_node)
                            && !inside_any_with(&beside, Some(&real_node), &excluded)
                    })
                } else {
                    tamma_core::tool_path::usable_entry(dir, &excluded)
                        && tamma_core::tool_path::usable_program(&beside)
                };
            let node = if beside_ok {
                beside
            } else {
                resolve_executable_in_env("node", env, is_windows)?
            };
            Some((node, vec![file.into_os_string()]))
        }
    }
}

/// Parses a simple single-command Windows `claude.cmd` / `claude.bat` forwarder (such as
/// WinGet's `Links\claude.cmd` or a minimal npm `.cmd` wrapper) that only runs a package's
/// `claude.exe` with `%*` and sets no custom env vars, flags, or extra commands.
///
/// Returns `Some(relative_path)` when the entire file consists solely of optional `@echo off` /
/// `rem` comment lines followed by a single quoted `"%~dp0<rel>" %*` invocation pointing to
/// `claude.exe`. Any custom wrapper (e.g. `SET ANTHROPIC_BASE_URL=...`, extra flags, multiple
/// commands) returns `None` so Tamma never silently bypasses user-configured wrappers.
fn parse_simple_claude_cmd_forwarder(text: &str) -> Option<&str> {
    let mut exec_line: Option<&str> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.eq_ignore_ascii_case("@echo off")
            || line.eq_ignore_ascii_case("echo off")
            || line.to_ascii_lowercase().starts_with("rem ")
            || line.starts_with("::")
        {
            continue;
        }
        if exec_line.is_some() {
            // Multiple commands (e.g. SET env var + invoke) — do not bypass custom wrapper.
            return None;
        }
        exec_line = Some(line);
    }
    let line = exec_line?;
    // Match `"%~dp0<rel>" %*` (optionally prefixed with `call ` or `@`).
    let line = line.strip_prefix('@').unwrap_or(line).trim_start();
    let rest = line.strip_prefix('"')?;
    let (target, tail) = rest.split_once('"')?;
    if tail.trim() != "%*" {
        return None;
    }
    // Accept `%~dp0\...` or `%~dp0...` (WinGet writes `%~dp0..\Packages\...\claude.exe`).
    let after_dp0 = if target.len() >= 5 && target[..5].eq_ignore_ascii_case("%~dp0") {
        &target[5..]
    } else {
        return None;
    };
    let rel = after_dp0.trim_start_matches('\\');
    if rel.is_empty() || rel.contains(['%', '/', ':', '*', '?', '<', '>', '|', '"', '\0']) {
        return None;
    }
    Some(rel)
}

/// Resolves a verified simple Windows `claude.cmd`/`claude.bat` forwarder to its canonical
/// `claude.exe` so `cmd.exe` never sees the arguments (preventing `MULTILINE_THROUGH_BATCH`):
///
/// 1. WinGet: `...\WinGet\Links\claude.cmd` whose body forwards directly to
///    `..\Packages\<package-dir>\claude.exe`.
/// 2. Minimal npm forwarder whose body forwards directly to
///    `node_modules\@anthropic-ai\claude-code\bin\claude.exe`.
///
/// Enforces strict lexical checks on `shim`, shim-file content verification (never bypassing
/// custom wrappers), canonical containment under `WinGet\Packages` or `node_modules`, exclusion
/// of Tamma's state/worktrees, and safe folder/file permissions on both `dir` and target.
pub fn claude_known_shim_target(shim: &Path) -> Option<PathBuf> {
    use tamma_core::tool_path::{
        inside_any_with, is_local_absolute, lexically_usable, writable_by_others,
        writable_by_others_for_file,
    };
    const MAX_SHIM: u64 = 64 * 1024;
    if !lexically_usable(shim) {
        return None;
    }
    let name = shim.file_name()?.to_str()?;
    if !(name.eq_ignore_ascii_case("claude.cmd") || name.eq_ignore_ascii_case("claude.bat")) {
        return None;
    }
    let dir = shim.parent().filter(|d| is_local_absolute(d))?;
    let real_dir = std::fs::canonicalize(dir).ok()?;
    if !is_local_absolute(&real_dir) || writable_by_others(dir) || writable_by_others(&real_dir) {
        return None;
    }
    let meta = std::fs::metadata(shim).ok()?;
    if !meta.is_file() || meta.len() > MAX_SHIM {
        return None;
    }
    let bytes = std::fs::read(shim).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let rel = parse_simple_claude_cmd_forwarder(text)?;

    let excluded = tamma_core::tool_path::excluded_roots();
    let validate = |file: PathBuf, expected_root: PathBuf| -> Option<PathBuf> {
        let real_root = std::fs::canonicalize(&expected_root).ok()?;
        let real = std::fs::canonicalize(&file).ok()?;
        if !is_local_absolute(&real_root)
            || !is_local_absolute(&real)
            || !real.starts_with(&real_root)
            || !real.is_file()
            || !real
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("claude.exe"))
            || inside_any_with(&file, Some(&real), &excluded)
            || file
                .parent()
                .is_none_or(|parent| writable_by_others_for_file(parent, &file))
            || real
                .parent()
                .is_none_or(|parent| writable_by_others_for_file(parent, &real))
        {
            return None;
        }
        Some(real)
    };

    // 1. Minimal npm forwarder pointing to `node_modules\@anthropic-ai\claude-code\bin\claude.exe`.
    if rel.eq_ignore_ascii_case(r"node_modules\@anthropic-ai\claude-code\bin\claude.exe") {
        let npm_modules = dir.join("node_modules");
        let real_modules = std::fs::canonicalize(&npm_modules).ok()?;
        if real_modules.starts_with(&real_dir) {
            let candidate = npm_modules
                .join("@anthropic-ai")
                .join("claude-code")
                .join("bin")
                .join("claude.exe");
            return validate(candidate, npm_modules);
        }
        return None;
    }

    // 2. WinGet `Links\claude.cmd` forwarding to `..\Packages\<plain-pkg-dir>\claude.exe`.
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("Links"))
    {
        let winget_dir = dir.parent()?;
        if winget_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("WinGet"))
        {
            let parts: Vec<&str> = rel.split('\\').collect();
            // Exactly `..\Packages\<pkg>\claude.exe` with a plain single package directory name.
            if parts.len() == 4
                && parts[0] == ".."
                && parts[1].eq_ignore_ascii_case("Packages")
                && !parts[2].trim_end_matches(['.', ' ']).is_empty()
                && parts[2] != "."
                && parts[2] != ".."
                && parts[3].eq_ignore_ascii_case("claude.exe")
            {
                let real_winget = std::fs::canonicalize(winget_dir).ok()?;
                if !real_dir.starts_with(&real_winget) {
                    return None;
                }
                let packages = winget_dir.join("Packages");
                let real_packages = std::fs::canonicalize(&packages).ok()?;
                if real_packages.starts_with(&real_winget) {
                    let candidate = packages.join(parts[2]).join("claude.exe");
                    return validate(candidate, packages);
                }
            }
        }
    }

    None
}

#[cfg(test)]
thread_local! {
    static GIT_SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static GIT_SPAWN_ARGS: std::cell::RefCell<Vec<Vec<String>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// How many `git` commands [`build_command_no_window`] has built on this thread (tests count
/// the processes an approval starts).
#[cfg(test)]
pub(crate) fn git_spawns() -> usize {
    GIT_SPAWNS.with(std::cell::Cell::get)
}

/// The arguments of every `git` command [`build_command_no_window`] has built on this thread,
/// in order (tests name which probes an approval starts).
#[cfg(test)]
pub(crate) fn git_spawn_args() -> Vec<Vec<String>> {
    GIT_SPAWN_ARGS.with(|a| a.borrow().clone())
}

/// Builds a `std::process::Command` for `program` ([`launch_target`]: resolved, and an npm
/// `.cmd` shim replaced by what it runs) and applies `CREATE_NO_WINDOW` on Windows so
/// background probes never flash a console window. Fails when the program isn't found, or
/// can't take these arguments ([`MULTILINE_THROUGH_BATCH`]).
pub fn build_command_no_window(
    program: &str,
    args: &[String],
    env: &[(String, String)],
) -> std::io::Result<Cmd> {
    #[cfg(test)]
    if program == "git" {
        GIT_SPAWNS.with(|n| n.set(n.get() + 1));
        GIT_SPAWN_ARGS.with(|a| a.borrow_mut().push(args.to_vec()));
    }
    let (resolved, args) = launch_target(program, args, env, cfg!(windows))?;
    // Rust's Windows launcher wraps .cmd/.bat with cmd /d /c and escapes the
    // entire command tail, including paths containing spaces.
    let mut cmd = Cmd::new(resolved);
    cmd.args(args);
    #[cfg(windows)]
    {
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        // A caller that clears the environment sets it again ([`run_probe_command`],
        // `LaunchEnv`).
        cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
    }
    Ok(cmd)
}

/// How long [`build_git_command_no_window`] keeps the `git` it found for one `PATH`.
const GIT_FOUND_AGE: std::time::Duration = std::time::Duration::from_secs(5);

/// The `git` last found ([`launch_target`]), with the `PATH` and `PATHEXT` it was found for
/// and when.
type GitFound = std::sync::Mutex<Option<(String, String, std::time::Instant, PathBuf)>>;

/// [`build_command_no_window`] for `git`, finding it on `PATH` at most once every
/// [`GIT_FOUND_AGE`] for the same `PATH` and `PATHEXT`. A check such as a clean checkout starts
/// several `git` processes in a row, and on Windows each search of `PATH` reads every folder's
/// long name, permissions and each `PATHEXT` spelling. The `git` kept is still checked as
/// usable each time ([`tamma_core::tool_path::usable_program`]); a `.cmd` or `.bat` `git` is
/// never kept.
pub fn build_git_command_no_window(
    args: &[String],
    env: &[(String, String)],
) -> std::io::Result<Cmd> {
    static FOUND: GitFound = std::sync::Mutex::new(None);
    git_command_in(args, env, &FOUND)
}

fn git_command_in(
    args: &[String],
    env: &[(String, String)],
    found: &GitFound,
) -> std::io::Result<Cmd> {
    let key = (
        env_lookup(env, "PATH").unwrap_or_default().to_owned(),
        env_lookup(env, "PATHEXT").unwrap_or_default().to_owned(),
    );
    let kept = found
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(path, ext, at, _)| {
            (path, ext) == (&key.0, &key.1) && at.elapsed() < GIT_FOUND_AGE
        })
        .map(|(.., git)| git.clone())
        .filter(|git| tamma_core::tool_path::usable_program(git));
    let found_now = || {
        let git = resolve_executable_in_env("git", env, cfg!(windows))
            .filter(|g| !is_windows_batch_shim(g))?;
        *found.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            key.0.clone(),
            key.1.clone(),
            std::time::Instant::now(),
            git.clone(),
        ));
        Some(git)
    };
    let Some(git) = kept.or_else(found_now) else {
        return build_command_no_window("git", args, env);
    };
    #[cfg(test)]
    {
        GIT_SPAWNS.with(|n| n.set(n.get() + 1));
        GIT_SPAWN_ARGS.with(|a| a.borrow_mut().push(args.to_vec()));
    }
    let mut cmd = Cmd::new(git);
    cmd.args(args);
    #[cfg(windows)]
    {
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
    }
    Ok(cmd)
}

fn env_lookup_os<'a>(
    env: &'a [(std::ffi::OsString, std::ffi::OsString)],
    key: &str,
    is_windows: bool,
) -> Option<&'a std::ffi::OsStr> {
    env.iter()
        .find(|(k, _)| {
            if is_windows {
                k.to_str().is_some_and(|s| s.eq_ignore_ascii_case(key))
            } else {
                k.as_os_str() == key
            }
        })
        .map(|(_, v)| v.as_os_str())
        .filter(|v| !v.is_empty())
}

/// Resolves a bare program name against a native `OsString` environment snapshot.
///
/// `PATH` is split natively via [`std::env::split_paths`] so a `PATH` containing non-UTF-8
/// entries is never dropped or truncated during UTF-8 conversion. If any resolution-critical
/// variable that must be represented as UTF-8 (`PATHEXT` on Windows, or an install-directory
/// variable consulted after `PATH`) contains non-UTF-8 data, returns `None` (fail closed)
/// rather than silently dropping it and selecting the wrong executable.
pub fn resolve_executable_in_os_env(
    program: &str,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    is_windows: bool,
) -> Option<PathBuf> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let excluded = tamma_core::tool_path::excluded_roots();
    if !tamma_core::tool_path::is_bare_program_name(trimmed) {
        // Explicit path: only `HOME`/`USERPROFILE` (`~` expansion) and `PATHEXT` (Windows) are
        // resolution-critical; fail closed if any of them is non-UTF-8.
        let mut critical_env: Vec<(String, String)> = Vec::new();
        for key in ["HOME", "USERPROFILE", "PATHEXT"] {
            if let Some(val) = env_lookup_os(env, key, is_windows) {
                critical_env.push((key.to_owned(), val.to_str()?.to_owned()));
            }
        }
        return resolve_chosen_program(trimmed, &critical_env, is_windows, &excluded).ok();
    }
    let pathext = if is_windows {
        let raw = match env_lookup_os(env, "PATHEXT", is_windows) {
            Some(v) => Some(v.to_str()?),
            None => None,
        };
        tamma_core::tool_path::launchable_pathext(raw)
    } else {
        Vec::new()
    };
    let candidates = candidate_filenames(trimmed, &pathext, is_windows);
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut try_dir = |dir: PathBuf| -> Option<PathBuf> {
        if dir.as_os_str().is_empty() || seen.contains(&dir) {
            return None;
        }
        seen.push(dir.clone());
        if tamma_core::tool_path::entry_skip_reason(&dir, &excluded).is_some() {
            return None;
        }
        for name in &candidates {
            let candidate = dir.join(name);
            if is_executable_file(&candidate, is_windows, &pathext)
                && tamma_core::tool_path::usable_program(&candidate)
            {
                return Some(candidate);
            }
        }
        None
    };

    // 1. Native `PATH` lookup first (preserves non-UTF-8 entries verbatim).
    if let Some(path_os) = env_lookup_os(env, "PATH", is_windows) {
        for dir in std::env::split_paths(path_os) {
            if let Some(found) = try_dir(dir) {
                return Some(found);
            }
        }
    }

    // 2. Fallback to standard install directories. If any consulted variable is present but
    //    cannot be represented as UTF-8, fail closed rather than silently dropping it.
    let unrepresentable = std::cell::Cell::new(false);
    let install = tamma_core::tool_path::install_dirs(
        &|k| match env_lookup_os(env, k, is_windows) {
            Some(v) => match v.to_str() {
                Some(s) => Some(s.to_owned()),
                None => {
                    unrepresentable.set(true);
                    None
                }
            },
            None => None,
        },
        is_windows,
    );
    if unrepresentable.get() {
        return None;
    }
    for dir in install {
        if let Some(found) = try_dir(dir) {
            return Some(found);
        }
    }
    None
}

/// Environment variables consulted during executable and Windows npm-shim resolution.
///
/// If any of these is present in a native `OsString` environment snapshot but cannot be
/// represented as UTF-8 when a UTF-8 shim lookup is required, resolution fails closed rather
/// than silently dropping the variable.
const RESOLUTION_CRITICAL_ENV_VARS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "NPM_CONFIG_PREFIX",
    "NVM_SYMLINK",
    "NVM_HOME",
    "FNM_DIR",
    "MISE_DATA_DIR",
    "XDG_DATA_HOME",
    "ASDF_DATA_DIR",
];

/// Native `OsString`-environment counterpart of [`build_command_no_window`].
///
/// Resolves `program` without converting `PATH` to UTF-8 (so a `PATH` containing non-UTF-8
/// entries is never dropped) and fails closed if any resolution-critical variable required for
/// Windows batch-shim or fallback lookup cannot be represented.
pub fn build_command_no_window_os(
    program: &str,
    args: &[String],
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> std::io::Result<Cmd> {
    #[cfg(test)]
    if program == "git" {
        GIT_SPAWNS.with(|n| n.set(n.get() + 1));
        GIT_SPAWN_ARGS.with(|a| a.borrow_mut().push(args.to_vec()));
    }
    let is_windows = cfg!(windows);
    let resolved = resolve_executable_in_os_env(program, env, is_windows).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("`{}` was not found", program.trim()),
        )
    })?;
    let chosen_by_path = !tamma_core::tool_path::is_bare_program_name(program.trim());
    let args_os = || args.iter().map(std::ffi::OsString::from);
    let (target, final_args): (PathBuf, Vec<std::ffi::OsString>) = if is_windows
        && is_windows_batch_shim(&resolved)
    {
        // Batch-shim inspection consults `PATH`, `PATHEXT`, and Windows/Unix install-folder
        // variables; fail closed if any critical variable cannot be represented as UTF-8.
        let mut shim_env: Vec<(String, String)> = Vec::new();
        for (k, v) in env {
            let Some(ks) = k.to_str() else {
                continue;
            };
            if RESOLUTION_CRITICAL_ENV_VARS
                .iter()
                .any(|critical| ks.eq_ignore_ascii_case(critical))
            {
                let Some(vs) = v.to_str() else {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("resolution-critical variable `{ks}` is not valid UTF-8"),
                    ));
                };
                shim_env.push((ks.to_owned(), vs.to_owned()));
            } else if let Some(vs) = v.to_str() {
                shim_env.push((ks.to_owned(), vs.to_owned()));
            }
        }
        match npm_shim_target_with(&resolved, &shim_env, is_windows, chosen_by_path) {
            NpmShimTarget::Run(t, leading) => (t, leading.into_iter().chain(args_os()).collect()),
            NpmShimTarget::Refused => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    REFUSED_NPM_SHIM,
                ));
            }
            NpmShimTarget::NotNpmShim => {
                if let Some(t) = claude_known_shim_target(&resolved) {
                    (t, args_os().collect())
                } else {
                    if args.iter().any(|a| a.contains(['\n', '\r'])) {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            MULTILINE_THROUGH_BATCH,
                        ));
                    }
                    (resolved, args_os().collect())
                }
            }
        }
    } else {
        (resolved, args_os().collect())
    };
    let mut cmd = Cmd::new(target);
    cmd.args(final_args);
    #[cfg(windows)]
    {
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        cmd.env(tamma_core::tool_path::NO_CWD_EXE_SEARCH, "1");
    }
    Ok(cmd)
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
    // A program in a Node version manager's folder runs with the Node beside it.
    for (key, value) in probe_env.iter_mut() {
        if key.eq_ignore_ascii_case("PATH") {
            *value = tamma_core::tool_path::with_own_node_first(
                value,
                Path::new(program),
                &tamma_core::tool_path::excluded_roots(),
            );
        }
    }
    let env_vec: Vec<(String, String)> = probe_env.into_iter().collect();

    let mut cmd = build_command_no_window(program, args, &env_vec)?;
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
    let mut child = cmd.spawn_retrying()?;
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

/// `program --version`, run again once with [`tamma_core::first_start::FIRST_START_TIMEOUT`]
/// when it ran out of [`VERSION_PROBE_TIMEOUT`] (a first start waiting for the antivirus
/// scan), once for each build of the program ([`tamma_core::first_start`]).
pub fn run_version_probe(
    program: &str,
    env: &[(String, String)],
    cwd: Option<&Path>,
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> std::io::Result<ProbeOutput> {
    let args = ["--version".to_owned()];
    retry_one_slow_start(
        Path::new(program),
        [
            VERSION_PROBE_TIMEOUT,
            tamma_core::first_start::FIRST_START_TIMEOUT,
        ],
        |limit| run_probe_command(program, &args, env, cwd, limit, agent_pids),
    )
}

/// Runs `probe` within `first`; when that times out, runs it once more within `cold` if
/// [`tamma_core::first_start::retry_slow_start`] allows it for this build of `program`.
fn retry_one_slow_start(
    program: &Path,
    [first, cold]: [Duration; 2],
    mut probe: impl FnMut(Duration) -> std::io::Result<ProbeOutput>,
) -> std::io::Result<ProbeOutput> {
    let out = probe(first)?;
    if !out.timed_out || !tamma_core::first_start::retry_slow_start(program) {
        return Ok(out);
    }
    probe(cold)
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
    // Only local folders: a network share is never opened (it would get the person's sign-in).
    let folder = env_lookup(env, "GEMINI_HOME")
        .and_then(tamma_core::tool_path::local_folder)
        .or_else(|| {
            home_from_env(env, cfg!(windows))
                .filter(|h| tamma_core::tool_path::is_local_absolute(h))
                .map(|h| h.join(".gemini"))
        });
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

    // Every place tried, logged with the outcome when it changed ([`log_detection`]). Each
    // account and environment is its own check ([`tamma_core::lookup_log::check_key`]).
    let mut steps: Vec<LookupStep> = Vec::new();
    let folder = own_folder
        .map(|f| f.display().to_string())
        .unwrap_or_default();
    let log_key = tamma_core::lookup_log::check_key(
        &driver.wire(),
        &[&folder, override_clean.unwrap_or_default()],
        env,
    );
    let (binary_name, resolved_path) = if let Some(ov) = override_clean {
        (
            ov.to_owned(),
            resolve_traced(ov, env, cfg!(windows), &mut steps),
        )
    } else {
        let found = candidates.iter().find_map(|cand| {
            resolve_traced(cand, env, cfg!(windows), &mut steps).map(|p| ((*cand).to_owned(), p))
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
        let path_override =
            override_clean.is_some_and(|ov| !tamma_core::tool_path::is_bare_program_name(ov));
        let chosen_error = override_clean.filter(|_| path_override).and_then(|ov| {
            resolve_chosen_program(
                ov,
                env,
                cfg!(windows),
                &tamma_core::tool_path::excluded_roots(),
            )
            .err()
        });
        let searched: Vec<PathBuf> = match override_clean {
            // Only a local path is named (and looked at) at all.
            Some(ov) if path_override => {
                let home = home_from_env(env, cfg!(windows))
                    .filter(|h| tamma_core::tool_path::is_local_absolute(h));
                let expanded = expand_home_path(ov, home.as_deref());
                tamma_core::tool_path::is_local_absolute(&expanded)
                    .then_some(expanded)
                    .into_iter()
                    .collect()
            }
            _ => looked_in(env, cfg!(windows)),
        };
        log_detection(&log_key, &driver_wire, &steps, "not found", false);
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
        // Its desktop app may be installed without it (Antigravity's app has no `agy`).
        let app_installed = !path_override && installed_desktop_app_here(driver, env).is_some();
        let detail = if binary_name.is_empty() {
            "No CLI binary configured for this driver.".to_owned()
        } else if let Some(script) = script {
            format!(
                "`{binary_name}` is installed only as a PowerShell script ({}), which Tamma can't start. Install its `.exe` or `.cmd` version.",
                script.display()
            )
        } else if path_override {
            match chosen_error {
                Some(ChosenProgramError::NotRunnable) | None => not_found_detail(&binary_name),
                Some(e) => e.message(cfg!(windows)).to_owned(),
            }
        } else if let Some(open) = found_in_open_folder(&binary_name, env, cfg!(windows)) {
            format!(
                "`{binary_name}` is at {}, in a folder other accounts on this computer can change, so Tamma doesn't run it from there. Choose the file to use it anyway, or install it in a folder only you can change.",
                open.display()
            )
        } else if app_installed {
            format!(
                "The desktop app is installed, but not its command-line tool `{binary_name}`, which Tamma runs. Install the command-line tool, then check again."
            )
        } else {
            not_found_detail(&binary_name)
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
            app_installed,
            other_app_copy: false,
            checked_at_ms: now_ms,
        };
    };

    // Chosen by hand from another app's private folder: it may disappear when that app updates.
    let other_app_copy = tamma_core::tool_path::other_apps_copy(&resolved)
        || std::fs::canonicalize(&resolved)
            .is_ok_and(|real| tamma_core::tool_path::other_apps_copy(&real));
    let resolved_str = resolved.to_string_lossy().into_owned();
    // The build the reading is for, stamped before it runs: a CLI that replaces itself while
    // it answers leaves a new build that this reading doesn't speak for.
    let (kept_file, kept_stamp) =
        CliVersions::key(&launch_file(resolved.clone(), env, cfg!(windows)));
    let version_out = run_version_probe(&resolved_str, env, cwd, agent_pids);
    let outcome = match &version_out {
        Ok(out) if out.timed_out => "spawn failed: `--version` timed out".to_owned(),
        Ok(out) if !out.success => format!("found; `--version` exited with {:?}", out.code),
        Ok(out) => format!(
            "found; version {}",
            parse_cli_version(&out.stdout, &out.stderr, true).unwrap_or_default()
        ),
        Err(e) => format!("spawn failed: {e}"),
    };
    log_detection(
        &log_key,
        &driver_wire,
        &steps,
        &outcome,
        version_out.as_ref().is_ok_and(|o| o.success),
    );
    let (version, version_err) = match version_out {
        Ok(out) => {
            let v = parse_cli_version(&out.stdout, &out.stderr, out.success);
            // Turns on this build of the program record it without asking again.
            CLI_VERSIONS.finish(kept_file, kept_stamp, v.clone());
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
        // Found a moment ago, gone when started: reported as not installed.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return DriverDetection {
                driver: driver.wire(),
                auth_detail: format!(
                    "`{binary_name}` was found but could not be started: it is no longer there."
                ),
                binary_name,
                binary_path: None,
                installed: false,
                version: None,
                auth_state: AuthState::Unknown,
                auth_method: None,
                auth_email: None,
                auth_reason: None,
                login_command,
                login_flow: None,
                app_installed: false,
                other_app_copy,
                checked_at_ms: now_ms,
            };
        }
        Err(e) => (
            None,
            Some(format!("Could not run `{binary_name}`: {}.", e.kind())),
        ),
    };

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
            installed: true,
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
            app_installed: false,
            other_app_copy,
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
        installed: true,
        version,
        auth_state: auth.state,
        auth_method: auth.method,
        auth_email,
        auth_detail: auth.detail,
        auth_reason: auth.code,
        login_command,
        login_flow: None,
        app_installed: false,
        other_app_copy,
        checked_at_ms: now_ms,
    }
}

/// The version a turn's CLI records when none has been read: never empty.
pub const UNKNOWN_CLI_VERSION: &str = "unknown";

/// How long a version reading stays current. A turn still records an older one, and it is read
/// again in the background: an upgrade behind a launcher that doesn't change (an npm script, a
/// version manager's shim) shows on a later turn.
pub const CLI_VERSION_MAX_AGE: Duration = Duration::from_secs(300);

/// The CLI a turn runs, as its `ACT.SESSION.STARTED` records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnCli {
    /// A program Tamma found: the driver's name for it, its version (the kept reading, or
    /// [`UNKNOWN_CLI_VERSION`]), and the file that runs (`None` when it wasn't found).
    Program {
        name: String,
        version: String,
        path: Option<PathBuf>,
    },
    /// The Claude Agent SDK's own bundled CLI, run when no program is chosen: not the `claude`
    /// on the PATH. Its version isn't read.
    Bundled,
    /// The account runs no CLI (an API account, or a local server such as Ollama or LM Studio).
    None,
}

/// The size and change time of a program file: a new build of it is read again at once.
type FileStamp = (u64, Option<std::time::SystemTime>);

#[derive(Debug)]
struct KeptVersion {
    stamp: FileStamp,
    version: Option<String>,
    read_at: Instant,
    reading: bool,
}

/// A version reading to run off the turn's path.
pub type VersionRead = Box<dyn FnOnce() + Send>;

/// Versions read by program file (symlinks followed). A turn only looks here: reading runs in
/// the background ([`VersionRead`]) or in detection.
#[derive(Debug)]
pub struct CliVersions {
    kept: std::sync::Mutex<std::collections::HashMap<PathBuf, KeptVersion>>,
    max_age: Duration,
}

/// This daemon's kept versions.
static CLI_VERSIONS: std::sync::LazyLock<std::sync::Arc<CliVersions>> =
    std::sync::LazyLock::new(|| CliVersions::new(CLI_VERSION_MAX_AGE));

impl CliVersions {
    pub fn new(max_age: Duration) -> std::sync::Arc<Self> {
        std::sync::Arc::new(CliVersions {
            kept: Default::default(),
            max_age,
        })
    }

    /// The program file a version is kept for (symlinks followed), and its stamp.
    fn key(program: &Path) -> (PathBuf, FileStamp) {
        let real = std::fs::canonicalize(program).unwrap_or_else(|_| program.to_owned());
        let meta = std::fs::metadata(&real).ok();
        let stamp = (
            meta.as_ref().map_or(0, std::fs::Metadata::len),
            meta.and_then(|m| m.modified().ok()),
        );
        (real, stamp)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<PathBuf, KeptVersion>> {
        self.kept.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Keeps `version` as the reading of the build of `real` stamped `stamp` (taken before the
    /// reading ran), current from now. A failed reading (`None`) of the build already kept
    /// leaves its good reading in place; either way it isn't asked again until it is stale.
    fn finish(&self, real: PathBuf, stamp: FileStamp, version: Option<String>) {
        // A reading of a build that is no longer the file's isn't kept over what is there: it
        // only ends the reading that was under way.
        // Looked at under the lock: a newer build's reading can't be kept between the look and
        // this one's.
        let mut kept = self.lock();
        let current = Self::key(&real).1 == stamp;
        if !current {
            if let Some(k) = kept.get_mut(&real).filter(|k| k.stamp == stamp) {
                k.reading = false;
            }
            return;
        }
        let version = version.or_else(|| {
            kept.get(&real)
                .filter(|k| k.stamp == stamp)
                .and_then(|k| k.version.clone())
        });
        kept.insert(
            real,
            KeptVersion {
                stamp,
                version,
                read_at: Instant::now(),
                reading: false,
            },
        );
    }

    /// The version kept for this build of `program`, and, when it is missing, stale or for
    /// another build and no reading is under way, the reading to run (`read` returns what
    /// `--version` printed). Nothing is run here.
    fn known(
        self: &std::sync::Arc<Self>,
        program: &Path,
        read: impl FnOnce() -> Option<String> + Send + 'static,
    ) -> (Option<String>, Option<VersionRead>) {
        // Stamped under the lock, as `finish` looks: a stamp taken before it can be older than
        // what the entry already holds, and would move the entry back to it.
        let mut kept = self.lock();
        let (real, stamp) = Self::key(program);
        let entry = kept.get_mut(&real);
        let version = entry
            .as_ref()
            .filter(|k| k.stamp == stamp)
            .and_then(|k| k.version.clone());
        let due = match entry {
            None => {
                kept.insert(
                    real.clone(),
                    KeptVersion {
                        stamp,
                        version: None,
                        read_at: Instant::now(),
                        reading: true,
                    },
                );
                true
            }
            Some(k) if !k.reading && (k.stamp != stamp || k.read_at.elapsed() >= self.max_age) => {
                // The entry belongs to the build being read, so its reading's end finds it.
                if k.stamp != stamp {
                    k.stamp = stamp;
                    k.version = None;
                }
                k.reading = true;
                true
            }
            Some(_) => false,
        };
        drop(kept);
        let job = due.then(|| {
            // Finished when dropped, run or not: with `None` if `read` panics or the reading is
            // never started.
            let reading = Reading {
                store: std::sync::Arc::clone(self),
                real,
                stamp,
                version: None,
            };
            Box::new(move || {
                let mut reading = reading;
                reading.version = read();
            }) as VersionRead
        });
        (version, job)
    }
}

/// A background reading, kept when it ends: its version, or a failed reading (`None`) when
/// `read` panicked, so the program isn't left marked as being read.
struct Reading {
    store: std::sync::Arc<CliVersions>,
    real: PathBuf,
    stamp: FileStamp,
    version: Option<String>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.store.finish(
            std::mem::take(&mut self.real),
            self.stamp,
            self.version.take(),
        );
    }
}

/// The file `program` runs: on Windows an npm `.cmd` shim is replaced by what
/// [`launch_target`] starts for it (the package's own program, or the script Node runs).
fn launch_file(program: PathBuf, env: &[(String, String)], is_windows: bool) -> PathBuf {
    if !(is_windows && is_windows_batch_shim(&program)) {
        return program;
    }
    match npm_shim_target(&program, env, is_windows) {
        NpmShimTarget::Run(target, leading) => leading.first().map_or(target, PathBuf::from),
        NpmShimTarget::NotNpmShim => claude_known_shim_target(&program).unwrap_or(program),
        NpmShimTarget::Refused => program,
    }
}

/// The CLI a turn of `driver` runs: `binary` (the account's chosen program) or the driver's
/// own program, found as detection finds it; `bundled` when the account runs the Claude Agent
/// SDK, whose own CLI runs when no program is chosen. Its version is the kept reading
/// ([`CLI_VERSION_MAX_AGE`]); a missing or stale one is read in the background, never on the
/// turn's path.
pub fn turn_cli(
    driver: &DriverKind,
    binary: Option<&str>,
    bundled: bool,
    env: &[(String, String)],
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> TurnCli {
    turn_cli_with(
        &CLI_VERSIONS,
        &|read| {
            std::thread::spawn(read);
        },
        cfg!(windows),
        driver,
        binary,
        bundled,
        env,
        agent_pids,
    )
}

/// [`turn_cli`] with its kept versions, how a reading is started, and the platform's rules.
#[allow(clippy::too_many_arguments)]
fn turn_cli_with(
    versions: &std::sync::Arc<CliVersions>,
    start_read: &dyn Fn(VersionRead),
    is_windows: bool,
    driver: &DriverKind,
    binary: Option<&str>,
    bundled: bool,
    env: &[(String, String)],
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> TurnCli {
    let candidates = driver_binary_candidates(driver);
    let binary = binary.map(str::trim).filter(|b| !b.is_empty());
    let found = match binary {
        Some(b) => resolve_executable_in_env(b, env, is_windows),
        None if bundled => return TurnCli::Bundled,
        None if candidates.is_empty() => return TurnCli::None,
        None => candidates
            .iter()
            .find_map(|c| resolve_executable_in_env(c, env, is_windows)),
    };
    let name = candidates
        .first()
        .map_or_else(|| driver.wire(), |c| (*c).to_owned());
    let Some(found) = found else {
        return TurnCli::Program {
            name,
            version: UNKNOWN_CLI_VERSION.to_owned(),
            path: None,
        };
    };
    let path = launch_file(found.clone(), env, is_windows);
    let mut env = env.to_vec();
    if *driver == DriverKind::Antigravity {
        crate::drivers::antigravity_layout::agy_env_pairs(&mut env);
    }
    let pids = agent_pids.clone();
    let (version, read) = versions.known(&path, move || {
        let out = run_version_probe(&found.to_string_lossy(), &env, None, &pids).ok()?;
        parse_cli_version(&out.stdout, &out.stderr, out.success)
    });
    if let Some(read) = read {
        start_read(read);
    }
    TurnCli::Program {
        name,
        version: version.unwrap_or_else(|| UNKNOWN_CLI_VERSION.to_owned()),
        path: Some(path),
    }
}

#[cfg(test)]
mod tests {
    /// One check's `git` processes find `git` once: the next one within the age is the same
    /// file, a `git` that is gone or a different `PATH` is looked up again.
    #[cfg(unix)]
    #[test]
    fn git_is_found_once_for_a_path_and_again_when_it_is_gone_or_the_path_changes() {
        use std::os::unix::fs::PermissionsExt;
        let dirs = tempfile::tempdir().unwrap();
        let dirs = tamma_core::paths::canonicalize(dirs.path()).unwrap();
        let git_in = |name: &str| {
            let dir = dirs.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let git = dir.join("git");
            std::fs::write(&git, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
            (dir, git)
        };
        let (a, a_git) = git_in("a");
        let env = |dirs: &[&std::path::Path]| {
            let path = std::env::join_paths(dirs).unwrap();
            vec![("PATH".to_owned(), path.into_string().unwrap())]
        };
        let found = super::GitFound::new(None);
        let program = |env: &[(String, String)]| {
            std::path::PathBuf::from(
                super::git_command_in(&[], env, &found)
                    .unwrap()
                    .get_program(),
            )
        };
        let first = dirs.join("first");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ab = env(&[&first, &a]);
        assert_eq!(program(&ab), a_git);
        // Kept: the same `PATH` gives the same `git` with no search, though one is now earlier.
        let (_, first_git) = git_in("first");
        assert_eq!(program(&ab), a_git);
        // Gone: looked up again.
        std::fs::remove_file(&a_git).unwrap();
        assert_eq!(program(&ab), first_git);
        // Another `PATH`: looked up for it.
        let (c, c_git) = git_in("c");
        assert_eq!(program(&env(&[&c, &first])), c_git);
    }

    #[test]
    fn a_launch_that_hits_a_full_disk_is_the_disk_full_kind() {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let e = super::refused_launch(&full).unwrap();
        assert_eq!(e.kind, crate::driver::ErrorKind::DiskFull);
        assert!(
            super::refused_launch(&std::io::Error::from(std::io::ErrorKind::NotFound)).is_none()
        );
    }

    use super::*;

    /// A temporary folder Tamma may search (never inside `~/.t3` or another app's folder).
    fn neutral_tempdir() -> std::io::Result<tempfile::TempDir> {
        let root = tamma_core::tool_path::neutral_temp_root().expect("a neutral temporary folder");
        tempfile::tempdir_in(root)
    }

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
        // An absolute folder on the system the test runs on.
        let root = PathBuf::from(if cfg!(windows) { r"C:\T" } else { "/t" });
        let env = ["HOME", "USERPROFILE", "LOCALAPPDATA", "NPM_CONFIG_PREFIX"]
            .map(|k| (k.to_owned(), root.join(k).display().to_string()));
        let windows = extra_search_dirs(&env, true);
        assert!(windows.contains(&root.join("LOCALAPPDATA").join("Programs/OpenAI/Codex/bin")));
        assert!(windows.contains(&root.join("USERPROFILE").join(".opencode/bin")));
        assert!(windows.contains(&root.join("NPM_CONFIG_PREFIX")));
        assert!(extra_search_dirs(&env, false).contains(&root.join("HOME").join(".opencode/bin")));
        // A relative folder in a variable is ignored, never searched from the working folder.
        let relative = ["HOME", "USERPROFILE", "LOCALAPPDATA", "NPM_CONFIG_PREFIX"]
            .map(|k| (k.to_owned(), k.to_owned()));
        for windows in [true, false] {
            let dirs = extra_search_dirs(&relative, windows);
            // Each from the root: the macOS and Linux folders (`/usr/local/bin`) start at `/`,
            // which has no drive (so is not "absolute") when this test runs on Windows.
            assert!(
                dirs.iter().all(|d| d.is_absolute() || d.has_root()),
                "{dirs:?}"
            );
            for (k, _) in &relative {
                assert!(!dirs.iter().any(|d| d.starts_with(k)), "{k}: {dirs:?}");
            }
        }
        assert_eq!(driver_binary_candidates(&DriverKind::Antigravity)[0], "agy");
    }

    /// The shims npm 10 (cmd-shim 7) writes for Claude Code's and OpenCode's packages, whose
    /// `bin` is an `.exe` (no `#!` line: run itself), and for Gemini's, a Node script.
    const CLAUDE_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n";
    const OPENCODE_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\"   %*\r\n";
    const GEMINI_SHIM: &str = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@google\\gemini-cli\\dist\\index.js\" %*\r\n";

    fn package_path(parts: &[&str]) -> PathBuf {
        std::iter::once("node_modules")
            .chain(parts.iter().copied())
            .collect()
    }

    #[test]
    fn what_an_npm_shim_runs_is_read_from_it() {
        assert_eq!(
            parse_npm_cmd_shim(CLAUDE_SHIM),
            Some(NpmShim::Direct(package_path(&[
                "@anthropic-ai",
                "claude-code",
                "bin",
                "claude.exe"
            ])))
        );
        assert_eq!(
            parse_npm_cmd_shim(OPENCODE_SHIM),
            Some(NpmShim::Direct(package_path(&[
                "opencode-ai",
                "bin",
                "opencode.exe"
            ])))
        );
        assert_eq!(
            parse_npm_cmd_shim(GEMINI_SHIM),
            Some(NpmShim::Node(package_path(&[
                "@google",
                "gemini-cli",
                "dist",
                "index.js"
            ])))
        );
        // Line endings don't matter.
        assert!(parse_npm_cmd_shim(&CLAUDE_SHIM.replace("\r\n", "\n")).is_some());
        let head = CLAUDE_SHIM.rsplit_once("\"%dp0%").unwrap().0;
        let node_head = GEMINI_SHIM.rsplit_once("\"%_prog%\"").unwrap().0;
        // Anything else is not a shim Tamma runs itself.
        for text in [
            // A hand-written one.
            "@ECHO off\r\n\"%~dp0echo-args.exe\" %*\r\n".to_owned(),
            // An older npm's.
            "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\node_modules\\a\\cli.js\" %*\r\n) ELSE (\r\n  node  \"%~dp0\\node_modules\\a\\cli.js\" %*\r\n)".to_owned(),
            // Outside `node_modules`, `..`, variables, odd names.
            format!("{head}\"%dp0%\\..\\elsewhere\\a.exe\" %*"),
            format!("{head}\"%dp0%\\node_modules\\..\\..\\a.exe\" %*"),
            format!("{head}\"%dp0%\\node_modules\\%OTHER%\\a.exe\" %*"),
            format!("{head}\"%dp0%\\node_modules\\C:\\a.exe\" %*"),
            format!("{head}\"%dp0%\\node_modules\\a\\\\a.exe\" %*"),
            format!("{head}\"%dp0%\\node_modules\\. \\a.exe\" %*"),
            // Something more on the line, or another line.
            format!("{head}\"%dp0%\\node_modules\\a\\a.exe\" --flag %*"),
            format!("{head}\"%dp0%\\node_modules\\a\\a.exe\" %* & calc.exe"),
            format!("{head}calc.exe\r\n\"%dp0%\\node_modules\\a\\a.exe\" %*"),
            // Arguments or variables from the package's `#!` line.
            format!("{node_head}\"%_prog%\" --inspect \"%dp0%\\node_modules\\a\\cli.js\" %*"),
            format!("SET X=1\r\n{node_head}\"%_prog%\"  \"%dp0%\\node_modules\\a\\cli.js\" %*"),
            String::new(),
        ] {
            assert_eq!(parse_npm_cmd_shim(&text), None, "{text}");
        }
    }

    /// A folder like `%APPDATA%\npm` (or a version manager's) holding the npm shim `shim` and
    /// the package file it names, and optionally Node beside it.
    fn npm_folder(root: &Path, shim_text: &str, node_beside: bool) -> (PathBuf, PathBuf) {
        let dir = root.join("npm");
        let rel = match parse_npm_cmd_shim(shim_text).unwrap() {
            NpmShim::Node(rel) | NpmShim::Direct(rel) => rel,
        };
        let file = dir.join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"MZ").unwrap();
        let shim = dir.join("tool.cmd");
        std::fs::write(&shim, shim_text).unwrap();
        if node_beside {
            std::fs::write(dir.join("node.exe"), b"MZ").unwrap();
        }
        (shim, file)
    }

    /// The main path: `claude.cmd` and `opencode.cmd` from a global npm install run their
    /// package's `.exe` directly, with every argument as is. (Built with Windows' rules on
    /// every system: nothing is started.)
    #[test]
    fn claude_and_opencode_from_npm_run_their_own_program() {
        let env = vec![("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned())];
        for text in [CLAUDE_SHIM, OPENCODE_SHIM] {
            let tmp = neutral_tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let (shim, exe) = npm_folder(&root, text, false);
            let args = vec!["--version".to_owned(), "line one\nline two".to_owned()];
            let (program, got) =
                launch_target(&shim.display().to_string(), &args, &env, true).unwrap();
            assert_eq!(program, exe);
            assert_eq!(
                got,
                args.iter()
                    .map(std::ffi::OsString::from)
                    .collect::<Vec<_>>()
            );
            // A package file that isn't a program is not started this way.
            let tmp = neutral_tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let script = text.replace(".exe\"", ".js\"");
            let (shim, _) = npm_folder(&root, &script, false);
            assert_eq!(npm_shim_target(&shim, &env, true), NpmShimTarget::Refused);
            assert_refused(&shim, &env);
        }
    }

    /// On Windows a message with a line break never goes through `cmd.exe`: an npm shim for a
    /// Node script runs as its own Node with its script, and any other `.cmd` is refused with a
    /// reason code.
    #[test]
    fn a_multi_line_message_never_goes_through_a_cmd_file() {
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (shim, script) = npm_folder(&root, GEMINI_SHIM, true);
        let env = vec![("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned())];
        let args = vec!["--prompt=line one\nline two".to_owned()];
        let (program, got) = launch_target(&shim.display().to_string(), &args, &env, true).unwrap();
        assert_eq!(program, shim.parent().unwrap().join("node.exe"));
        assert_eq!(got, vec![script.into_os_string(), args[0].clone().into()]);

        // A hand-written `.cmd`: one-line arguments go through it, a line break is refused.
        let other = root.join("tools").join("gemini.cmd");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "@ECHO off\r\nreal-gemini.exe %*\r\n").unwrap();
        let one_line = vec!["--prompt=hello".to_owned()];
        let (program, got) =
            launch_target(&other.display().to_string(), &one_line, &env, true).unwrap();
        assert_eq!(program, other);
        assert_eq!(got, vec![std::ffi::OsString::from("--prompt=hello")]);
        let err = launch_target(&other.display().to_string(), &args, &env, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        let refused = refused_launch(&err).unwrap();
        assert_eq!(
            refused.code,
            Some(crate::driver::ReasonCode::MultilineThroughBatchShim)
        );
        assert_eq!(refused.kind, crate::driver::ErrorKind::CannotRun);
        // Not found: `NotFound`, never a bare name left for the system to look up.
        let err = launch_target("no-such-tool", &one_line, &env, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert!(refused_launch(&err).is_none());
    }

    /// The shim's file must be in its own `node_modules`; without Node beside it, Node is found
    /// like any tool, and without one at all the shim isn't run this way.
    #[test]
    fn an_npm_shim_runs_only_its_own_file_with_a_node_found_safely() {
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (shim, script) = npm_folder(&root, GEMINI_SHIM, false);
        let pathext = ("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned());
        // No Node anywhere.
        assert_eq!(
            npm_shim_target(&shim, std::slice::from_ref(&pathext), true),
            NpmShimTarget::Refused
        );
        // Node installed in its own folder, on `PATH`.
        let node_dir = root.join("nodejs");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::write(node_dir.join("node.exe"), b"MZ").unwrap();
        let env = vec![
            pathext.clone(),
            ("PATH".to_owned(), node_dir.display().to_string()),
        ];
        assert_eq!(
            npm_shim_target(&shim, &env, true),
            NpmShimTarget::Run(
                node_dir.join("node.exe"),
                vec![script.clone().into_os_string()]
            )
        );
        // A package folder that is a link out of `node_modules` is not followed.
        #[cfg(unix)]
        {
            let outside = root.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("index.js"), "x").unwrap();
            let package = script.parent().unwrap();
            std::fs::remove_dir_all(package).unwrap();
            std::os::unix::fs::symlink(&outside, package).unwrap();
            assert_eq!(npm_shim_target(&shim, &env, true), NpmShimTarget::Refused);
            // Refused outright: not run through `cmd.exe` even for a one-line `--version`.
            assert_refused(&shim, &env);
        }
    }

    /// The shim's `node_modules` may not itself be a link or junction that leads out of the
    /// shim's folder, even when the package inside it looks right.
    #[test]
    fn an_npm_shim_whose_node_modules_leads_elsewhere_is_not_followed() {
        let env = vec![("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned())];
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (shim, exe) = npm_folder(&root, CLAUDE_SHIM, false);
        assert_eq!(
            npm_shim_target(&shim, &env, true),
            NpmShimTarget::Run(exe, Vec::new())
        );
        let modules = shim.parent().unwrap().join("node_modules");
        let elsewhere = root.join("elsewhere").join("node_modules");
        std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        std::fs::rename(&modules, &elsewhere).unwrap();
        link_folder(&elsewhere, &modules);
        assert_eq!(npm_shim_target(&shim, &env, true), NpmShimTarget::Refused);
        // Refused outright: not run through `cmd.exe` even for a one-line `--version`.
        assert_refused(&shim, &env);
        unlink_folder(&modules);
    }

    /// Node beside a shim in a folder anyone can change isn't used: Node is found like any tool.
    #[cfg(unix)]
    #[test]
    fn node_beside_a_shim_in_an_open_folder_is_not_used() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (shim, script) = npm_folder(&root, GEMINI_SHIM, true);
        let dir = shim.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let pathext = ("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned());
        assert_eq!(
            npm_shim_target(&shim, std::slice::from_ref(&pathext), true),
            NpmShimTarget::Refused
        );
        let node_dir = root.join("nodejs");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::write(node_dir.join("node.exe"), b"MZ").unwrap();
        let env = vec![pathext, ("PATH".to_owned(), node_dir.display().to_string())];
        assert_eq!(
            npm_shim_target(&shim, &env, true),
            NpmShimTarget::Run(node_dir.join("node.exe"), vec![script.into_os_string()])
        );
    }

    /// A person who explicitly chooses an npm `.cmd` shim in an open folder (such as a redirected
    /// `%APPDATA%\fnm` on a secondary Windows drive) can still run its in-folder package and
    /// beside `node.exe`, while `npm_shim_target` for automatic discovery stays strict.
    #[cfg(unix)]
    #[test]
    fn chosen_npm_shim_in_open_folder_runs_package_and_beside_node() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (shim, script) = npm_folder(&root, GEMINI_SHIM, true);
        let dir = shim.parent().unwrap().to_path_buf();
        let pkg_dir = script.parent().unwrap().to_path_buf();
        let beside_node = dir.join("node.exe");
        std::fs::write(&beside_node, b"MZ").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::fs::set_permissions(&pkg_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let env = vec![("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned())];
        // Automatic discovery stays strict.
        assert_eq!(npm_shim_target(&shim, &env, true), NpmShimTarget::Refused);
        // Explicit path chosen by the person succeeds using the shim's own package and Node.
        let (prog, args) = launch_target(
            &shim.display().to_string(),
            &["--version".to_owned()],
            &env,
            true,
        )
        .expect("chosen shim in open folder should launch");
        assert_eq!(prog, beside_node);
        assert_eq!(
            args,
            vec![
                script.into_os_string(),
                std::ffi::OsString::from("--version")
            ]
        );
        let _ = std::fs::set_permissions(&pkg_dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755));
    }

    /// `launch_target` refuses the npm shim `shim` for a one-line `--version` too, with
    /// [`REFUSED_NPM_SHIM`]: a rejected shim never falls back to `cmd.exe`.
    fn assert_refused(shim: &Path, env: &[(String, String)]) {
        let err = launch_target(
            &shim.display().to_string(),
            &["--version".to_owned()],
            env,
            true,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        let refused = refused_launch(&err).unwrap();
        assert_eq!(refused.kind, crate::driver::ErrorKind::CannotRun);
        assert_eq!(refused.code, None);
    }

    /// Makes `link` a link to the folder `target`, as fnm's `aliases\default` is (a junction on
    /// Windows).
    fn link_folder(target: &Path, link: &Path) {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let made = tamma_core::process::Cmd::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                // `cmd.exe` reads a `/` in a path as a switch.
                .arg(link.to_string_lossy().replace('/', "\\"))
                .arg(target.to_string_lossy().replace('/', "\\"))
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }
    }

    /// Removes the link [`link_folder`] made, not what it points at.
    fn unlink_folder(link: &Path) {
        #[cfg(unix)]
        std::fs::remove_file(link).unwrap();
        #[cfg(windows)]
        std::fs::remove_dir(link).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn batch_command_preserves_arguments_through_a_path_with_spaces() {
        let dir = neutral_tempdir().unwrap();
        let shim = dir.path().join("provider shim.cmd");
        std::fs::write(&shim, "@echo off\r\necho [%~1][%~2]\r\n").unwrap();
        let out = build_command_no_window(
            shim.to_str().unwrap(),
            &["one two".into(), "three".into()],
            &[],
        )
        .unwrap()
        .output()
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "[one two][three]"
        );
    }

    /// What a probe returns: timed out, or answered with `stdout`.
    fn probe_output(answer: Option<&str>) -> ProbeOutput {
        ProbeOutput {
            success: answer.is_some(),
            code: answer.map(|_| 0),
            stdout: answer.unwrap_or_default().to_owned(),
            stderr: String::new(),
            timed_out: answer.is_none(),
        }
    }

    const FIRST: Duration = Duration::from_secs(1);
    const COLD: Duration = Duration::from_secs(2);

    /// A program whose first start waits (as for the antivirus scan of a fresh download) longer
    /// than the first try allows: run again once with the longer limit, its version is read.
    #[test]
    fn a_version_check_that_times_out_on_a_first_start_is_tried_again_once() {
        let tmp = tempfile::tempdir().unwrap();
        let cold = tmp.path().join("cold");
        std::fs::write(&cold, "one build").unwrap();
        let mut limits = Vec::new();
        // The first start waits; the next ones answer at once.
        let mut probe = |limit| {
            limits.push(limit);
            Ok(probe_output((limits.len() > 1).then_some("1.2.3\n")))
        };
        let out = retry_one_slow_start(&cold, [FIRST, COLD], &mut probe).unwrap();
        assert!(!out.timed_out, "{out:?}");
        assert_eq!(
            parse_cli_version(&out.stdout, &out.stderr, out.success).as_deref(),
            Some("1.2.3")
        );
        // Started quickly, it is run once.
        retry_one_slow_start(&cold, [FIRST, COLD], &mut probe).unwrap();
        assert_eq!(limits, [FIRST, COLD, FIRST]);
    }

    /// A program that never answers gets the longer try only on its first check: the next
    /// check of the same build gives up after the first limit.
    #[test]
    fn a_program_that_never_answers_is_tried_again_only_once_per_build() {
        let tmp = tempfile::tempdir().unwrap();
        let stuck = tmp.path().join("stuck");
        std::fs::write(&stuck, "one build").unwrap();
        let mut limits = Vec::new();
        let mut check = || {
            retry_one_slow_start(&stuck, [FIRST, COLD], |limit| {
                limits.push(limit);
                Ok(probe_output(None))
            })
            .unwrap()
        };
        assert!(check().timed_out, "tried again once");
        assert!(check().timed_out, "the same build is not tried again");
        // A new build (an update) gets its own retry.
        std::fs::write(&stuck, "an updated build").unwrap();
        assert!(check().timed_out);
        assert_eq!(limits, [FIRST, COLD, FIRST, FIRST, COLD]);
    }

    /// A probe that could not start is not tried again: the error is returned as it is.
    #[test]
    fn a_probe_that_fails_to_start_is_not_tried_again() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let mut tries = 0;
        let err = retry_one_slow_start(&missing, [FIRST, COLD], |_| {
            tries += 1;
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(tries, 1);
    }

    /// A program planted in a project or worktree (its folder, `bin`, `node_modules/.bin`, a
    /// relative `PATH` entry or a relative path set by hand) is never what Tamma runs.
    #[cfg(unix)]
    #[test]
    fn a_program_planted_in_the_project_is_never_found() {
        let tmp = neutral_tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap().join("project");
        for rel in ["claude", "bin/claude", "node_modules/.bin/claude"] {
            let p = project.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            tamma_core::spawn_retry::write_executable(&p, "#!/bin/sh\necho 9.9.9\n").unwrap();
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
        let tmp = neutral_tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        for name in ["claude", "agy", "codex"] {
            let p = local_bin.join(name);
            // Answers `--version`; anything else (a status check) fails without writing.
            tamma_core::spawn_retry::write_executable(
                &p,
                "#!/bin/sh\n[ \"$1\" = --version ] && { echo 1.5.22; exit 0; }\nexit 1\n",
            )
            .unwrap();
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
        let tmp = neutral_tempdir().unwrap();
        let open = tmp.path().canonicalize().unwrap().join("open-bin");
        std::fs::create_dir_all(&open).unwrap();
        let claude = open.join("claude");
        tamma_core::spawn_retry::write_executable(&claude, "#!/bin/sh\necho 9.9.9\n").unwrap();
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
        let tmp = neutral_tempdir().unwrap();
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
        let tmp = neutral_tempdir().unwrap();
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
        let tmp = neutral_tempdir().unwrap();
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
        let tmp = neutral_tempdir().unwrap();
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
        assert!(tamma_core::process::Cmd::new("rustc")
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
        let tmp = neutral_tempdir().unwrap();
        let project = tmp.path().join("worktree");
        let shims = tmp.path().join("npm");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&shims).unwrap();
        echo_args_exe(&project.join("planted-node.exe"));
        let shim = shims.join("tool.cmd");
        std::fs::write(&shim, "@ECHO off\r\nplanted-node PLANTED %*\r\n").unwrap();
        let program = shim.display().to_string();

        let mut cmd = build_command_no_window(&program, &[], &[]).unwrap();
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
        let mut cmd = build_command_no_window(&program, &[], &[]).unwrap();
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
        let tmp = neutral_tempdir().unwrap();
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
            .unwrap()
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
        // A line break would end the command line early: refused (this isn't an npm shim Tamma
        // can run with Node directly), nothing started.
        let err = build_command_no_window(
            &shim.display().to_string(),
            &["one\r\necho INJECTED".to_owned()],
            &[],
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(
            refused_launch(&err).and_then(|e| e.code),
            Some(crate::driver::ReasonCode::MultilineThroughBatchShim)
        );
    }

    #[cfg(unix)]
    #[test]
    fn detects_real_script_binary_version_and_json_auth() {
        let tmp = neutral_tempdir().unwrap();
        let bin = tmp.path().join("claude");
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\necho \"session=$TAMMA_AGENT_SESSION\" >> \"$HOME/seen\"\nif [ \"$1\" = \"--version\" ]; then\n  echo \"2.3.4 (Claude Code)\"\n  exit 0\nfi\nif [ \"$1\" = \"auth\" ] && [ \"$2\" = \"status\" ]; then\n  echo '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"dev@example.com\"}'\n  exit 0\nfi\nexit 1\n",
        )
        .unwrap();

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
        let tmp = neutral_tempdir().unwrap();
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

    /// Every program name Tamma looks for: each built-in provider's candidates and each
    /// reviewed ACP recipe's program.
    fn every_provider_program() -> Vec<String> {
        let mut names: Vec<String> = [
            DriverKind::ClaudeAgent,
            DriverKind::Codex,
            DriverKind::Gemini,
            DriverKind::Cursor,
            DriverKind::OpenCode,
            DriverKind::Pi,
            DriverKind::Antigravity,
        ]
        .iter()
        .flat_map(driver_binary_candidates)
        .map(|n| (*n).to_owned())
        .collect();
        for agent in crate::acp_catalog::bundled() {
            if let Some(bin) = &agent.binary {
                // A recipe may name `agent.exe`: the name is what is looked up.
                let lower = bin.to_ascii_lowercase();
                let stem = [".exe", ".cmd", ".bat", ".com"]
                    .iter()
                    .find_map(|e| lower.strip_suffix(e).map(|_| &bin[..bin.len() - e.len()]))
                    .unwrap_or(bin);
                if !names.iter().any(|n| n == stem) {
                    names.push(stem.to_owned());
                }
            }
        }
        assert!(names.len() > 10, "{names:?}");
        names
    }

    /// A Windows environment as a GUI app gets it, under `root`: only the system folder on
    /// `PATH`.
    fn windows_env(root: &Path) -> Vec<(String, String)> {
        vec![
            (
                "USERPROFILE".into(),
                root.join("home").display().to_string(),
            ),
            ("APPDATA".into(), root.join("roaming").display().to_string()),
            (
                "LOCALAPPDATA".into(),
                root.join("local").display().to_string(),
            ),
            ("PATHEXT".into(), ".COM;.EXE;.BAT;.CMD;.VBS;.JS;.PS1".into()),
            ("PATH".into(), root.join("system32").display().to_string()),
        ]
    }

    /// Where each kind of install puts a provider's program on Windows, relative to the
    /// environment from [`windows_env`], and whether it is an npm-style shim (`name`,
    /// `name.cmd`, `name.ps1`) or a program (`name.exe`).
    fn windows_locations() -> Vec<(&'static str, &'static str, bool)> {
        vec![
            ("native installer", r"home\.local\bin", false),
            ("agy installer", r"local\agy\bin", false),
            ("npm global", r"roaming\npm", true),
            ("WinGet links", r"local\Microsoft\WinGet\Links", false),
            ("Scoop shims", r"home\scoop\shims", false),
            ("pnpm", r"local\pnpm", true),
            ("pnpm 11", r"local\pnpm\bin", true),
            ("Bun", r"home\.bun\bin", false),
            ("Volta", r"local\Volta\bin", false),
            ("nvm-windows", r"roaming\nvm\v22.11.0", true),
            ("fnm (default alias)", r"roaming\fnm\aliases\default", true),
            (
                "fnm (newest version)",
                r"local\fnm\node-versions\v22.11.0\installation",
                true,
            ),
            ("mise shims", r"local\mise\shims", false),
            ("per-user Node", r"local\Programs\nodejs", true),
            ("Codex installer", r"local\Programs\OpenAI\Codex\bin", false),
            ("OpenCode installer", r"home\.opencode\bin", false),
            ("Cargo", r"home\.cargo\bin", false),
        ]
    }

    /// Each provider's program is found in each Windows install location on its own, with a
    /// stale `PATH` (only the system folder): the native installer, npm (the `.cmd`, never the
    /// extensionless shim or the `.ps1`), WinGet, Scoop, pnpm, Bun, Volta, nvm-windows, fnm,
    /// mise and the vendors' own installers.
    #[test]
    fn windows_every_provider_is_found_in_every_install_location() {
        let names = every_provider_program();
        for (what, rel, npm_style) in windows_locations() {
            let tmp = neutral_tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let env = windows_env(&root);
            let dir = rel.split('\\').fold(root.clone(), |p, part| p.join(part));
            if dir.ends_with(Path::new("aliases").join("default")) {
                // fnm's default alias is a link to a version in `node-versions`.
                let version = dir
                    .parent()
                    .and_then(Path::parent)
                    .unwrap()
                    .join("node-versions")
                    .join("v22.11.0")
                    .join("installation");
                std::fs::create_dir_all(&version).unwrap();
                link_folder(&version, &dir);
            }
            std::fs::create_dir_all(&dir).unwrap();
            for name in &names {
                let want = if npm_style {
                    std::fs::write(dir.join(name), "#!/bin/sh\n").unwrap();
                    std::fs::write(dir.join(format!("{name}.ps1")), "#!/usr/bin/env pwsh\n")
                        .unwrap();
                    dir.join(format!("{name}.cmd"))
                } else {
                    dir.join(format!("{name}.exe"))
                };
                std::fs::write(&want, b"MZ").unwrap();
                assert_eq!(
                    resolve_executable_in_env(name, &env, true),
                    Some(want),
                    "{name} in {what}"
                );
            }
        }
    }

    /// The owner's machine: Claude Code installed with npm under fnm. The only `PATH` entry
    /// with it is the shell's `fnm_multishells\<id>` folder, which a GUI app never has (and
    /// which is skipped even when inherited); fnm's default alias is what is found.
    #[test]
    fn windows_claude_under_fnm_is_found_and_the_shells_folder_is_skipped() {
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let fnm = root.join("roaming").join("fnm");
        let version = fnm
            .join("node-versions")
            .join("v22.11.0")
            .join("installation");
        let alias = fnm.join("aliases").join("default");
        let multishell = root
            .join("local")
            .join("fnm_multishells")
            .join("120312_1796352851489");
        // fnm's default alias: a link to the version (a junction on Windows).
        std::fs::create_dir_all(&version).unwrap();
        link_folder(&version, &alias);
        for dir in [&version, &multishell] {
            std::fs::create_dir_all(dir).unwrap();
            for file in ["claude", "claude.cmd", "claude.ps1", "node.exe"] {
                std::fs::write(dir.join(file), b"x").unwrap();
            }
        }
        let mut env = windows_env(&root);
        // Started from a shell that ran `fnm env`: its folder is first on the inherited PATH.
        env.retain(|(k, _)| k != "PATH");
        env.push((
            "PATH".into(),
            format!(
                "{};{}",
                multishell.display(),
                root.join("system32").display()
            ),
        ));
        assert!(!search_dirs(&env, true).contains(&multishell));
        assert_eq!(
            resolve_executable_in_env("claude", &env, true),
            Some(alias.join("claude.cmd"))
        );
        // No default alias: the newest installed version.
        unlink_folder(&alias);
        std::fs::create_dir_all(
            fnm.join("node-versions")
                .join("v20.1.0")
                .join("installation"),
        )
        .unwrap();
        assert_eq!(
            resolve_executable_in_env("claude", &env, true),
            Some(version.join("claude.cmd"))
        );
        // `%FNM_DIR%` moves fnm's folder.
        let moved = root.join("fnm-elsewhere");
        let moved_alias = moved.join("aliases").join("default");
        let moved_version = moved
            .join("node-versions")
            .join("v18.0.0")
            .join("installation");
        std::fs::create_dir_all(&moved_version).unwrap();
        link_folder(&moved_version, &moved_alias);
        std::fs::write(moved_alias.join("claude.cmd"), b"x").unwrap();
        env.push(("FNM_DIR".into(), moved.display().to_string()));
        assert_eq!(
            resolve_executable_in_env("claude", &env, true),
            Some(moved_alias.join("claude.cmd"))
        );
    }

    /// Another app's private copy of a tool (T3 Code's `~\.t3\tools\…\versions\<hash>\agy.exe`)
    /// is never found by name, even on `PATH`; the person may still choose it by hand.
    #[test]
    fn windows_another_apps_copy_of_agy_is_never_found_automatically() {
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let copy = root
            .join("home")
            .join(".t3")
            .join("tools")
            .join("antigravity-acp")
            .join("win32-x64")
            .join("versions")
            .join("ab".repeat(32));
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(copy.join("agy.exe"), b"MZ").unwrap();
        let mut env = windows_env(&root);
        env.retain(|(k, _)| k != "PATH");
        env.push(("PATH".into(), copy.display().to_string()));
        assert_eq!(resolve_executable_in_env("agy", &env, true), None);
        assert!(!search_dirs(&env, true).contains(&copy));
        // Chosen by hand: found, and named as another app's copy.
        let chosen = copy.join("agy.exe");
        assert_eq!(
            resolve_executable_in_env(&chosen.display().to_string(), &env, true),
            Some(chosen.clone())
        );
        assert!(tamma_core::tool_path::other_apps_copy(&chosen));
    }

    /// Antigravity's desktop app (or IDE) installed without `agy`: found by its program in
    /// `%LOCALAPPDATA%\Programs`, or by the folder Windows lists it under in "Apps" (with a
    /// version after the name, as its installer writes it). Nothing else is looked at.
    #[test]
    fn windows_antigravity_app_without_its_cli_is_told_apart() {
        use tamma_core::tool_path::InstalledApp;
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = windows_env(&root);
        let app = |apps: &[InstalledApp]| {
            installed_desktop_app(&DriverKind::Antigravity, &env, HostOs::Windows, apps)
        };
        assert_eq!(app(&[]), None);
        // Other tools have no desktop app to look for.
        assert!(!has_desktop_app(&DriverKind::ClaudeAgent));
        assert_eq!(
            installed_desktop_app(&DriverKind::ClaudeAgent, &env, HostOs::Windows, &[]),
            None
        );

        // Listed in "Apps", installed somewhere else.
        let elsewhere = root.join("D-drive").join("Antigravity");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let listed = |name: &str, folder: &Path| InstalledApp {
            name: name.to_owned(),
            folder: folder.to_path_buf(),
        };
        assert_eq!(
            app(&[listed("Antigravity 2.37.0", &elsewhere)]),
            Some(elsewhere.clone())
        );
        assert_eq!(
            app(&[listed("Antigravity IDE", &elsewhere)]),
            Some(elsewhere.clone())
        );
        // Another program whose name only starts the same way, or a folder that's gone.
        assert_eq!(app(&[listed("Antigravity Helper", &elsewhere)]), None);
        assert_eq!(app(&[listed("Antigravityx 2.0", &elsewhere)]), None);
        assert_eq!(
            app(&[listed("Antigravity 2.37.0", &root.join("removed"))]),
            None
        );

        // The per-user installer's default folder.
        let programs = root.join("local").join("Programs").join("Antigravity");
        std::fs::create_dir_all(&programs).unwrap();
        std::fs::write(programs.join("Antigravity.exe"), b"MZ").unwrap();
        assert_eq!(app(&[]), Some(programs.join("Antigravity.exe")));
        // Its CLI is still not found there: the app ships none.
        assert_eq!(resolve_executable_in_env("agy", &env, true), None);
    }

    /// The bundle in `~/Applications` on macOS.
    #[test]
    fn antigravity_app_bundle_is_found_on_macos() {
        let tmp = neutral_tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let bundle = home.join("Applications").join("Antigravity IDE.app");
        std::fs::create_dir_all(&bundle).unwrap();
        let env = vec![("HOME".to_owned(), home.display().to_string())];
        let found = installed_desktop_app(&DriverKind::Antigravity, &env, HostOs::MacOs, &[]);
        // `/Applications` comes first and may hold a real one on a developer's Mac.
        assert!(found.is_some_and(|p| p == bundle || p.starts_with("/Applications")));
    }

    /// Detection on Windows: the app is installed but `agy` isn't, so the result says so (not
    /// "not found"). Before the app is there it is the short not-found message: where Tamma
    /// looked goes to the log, not the detail.
    #[cfg(windows)]
    #[test]
    fn windows_detection_says_the_antigravity_app_is_installed_without_agy() {
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let env = windows_env(&root);
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let before = detect_driver(&DriverKind::Antigravity, None, &env, None, 0, &pids);
        assert!(!before.installed && !before.app_installed);
        assert_eq!(
            before.auth_detail,
            "`agy` wasn't found on this computer. If it's installed, choose the file."
        );
        let programs = root.join("local").join("Programs").join("Antigravity");
        std::fs::create_dir_all(&programs).unwrap();
        std::fs::write(programs.join("Antigravity.exe"), b"MZ").unwrap();
        let after = detect_driver(&DriverKind::Antigravity, None, &env, None, 0, &pids);
        assert!(!after.installed);
        assert!(after.app_installed);
        assert!(
            after.auth_detail.contains("desktop app is installed"),
            "{}",
            after.auth_detail
        );
    }

    /// The readings a turn asked for, held until the test runs them.
    #[derive(Default)]
    struct Reads(std::sync::Mutex<Vec<VersionRead>>);

    impl Reads {
        fn start(&self) -> impl Fn(VersionRead) + '_ {
            |read| self.0.lock().unwrap().push(read)
        }
        /// Runs every held reading; how many there were.
        fn run(&self) -> usize {
            let held: Vec<VersionRead> = std::mem::take(&mut *self.0.lock().unwrap());
            let n = held.len();
            held.into_iter().for_each(|r| r());
            n
        }
    }

    /// A folder on `PATH` and as `HOME`, with an environment naming it.
    fn tool_folder() -> (tempfile::TempDir, Vec<(String, String)>) {
        let tmp = neutral_tempdir().unwrap();
        let dir = tmp.path().to_string_lossy().into_owned();
        let env = vec![("PATH".into(), dir.clone()), ("HOME".into(), dir)];
        (tmp, env)
    }

    /// How many times programs in `dir` were run (each appends a line to `$HOME/calls`).
    fn calls(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// Codex installed by npm without its native package (npm skips an optional dependency it
    /// couldn't fetch, without an error): the launcher is found, and `--version` fails at once
    /// with Node's report. The detail says why, not only the exit code.
    #[cfg(unix)]
    #[test]
    fn a_failing_version_check_says_the_clis_reason() {
        let (tmp, env) = tool_folder();
        tamma_core::spawn_retry::write_executable(
            &tmp.path().join("codex"),
            "#!/bin/sh\n\
             echo 'file:///npm/node_modules/@openai/codex/bin/codex.js:108' >&2\n\
             echo '  throw new Error(' >&2\n\
             echo '' >&2\n\
             echo 'Error: Missing optional dependency @openai/codex-darwin-arm64. Reinstall Codex: npm install -g @openai/codex@latest' >&2\n\
             echo '    at findCodexExecutable (file:///npm/codex.js:108:9)' >&2\n\
             exit 1\n",
        )
        .unwrap();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let found = detect_driver(&DriverKind::Codex, None, &env, None, 0, &pids);
        assert!(found.installed);
        assert_eq!(found.version, None);
        assert_eq!(found.auth_state, AuthState::Unknown);
        assert_eq!(
            found.auth_detail,
            "`--version` failed (exit code 1): Error: Missing optional dependency @openai/codex-darwin-arm64. Reinstall Codex: npm install -g @openai/codex@latest"
        );
    }

    /// A program that counts its runs and prints `version` for `--version` (exit 3 if `None`).
    #[cfg(unix)]
    fn counting_tool(path: &Path, version: Option<&str>) {
        let answer = version.map_or_else(
            || "exit 3".to_owned(),
            |v| format!("echo \"{v} (Claude Code)\""),
        );
        tamma_core::spawn_retry::write_executable(
            path,
            format!("#!/bin/sh\necho x >> \"$HOME/calls\"\n{answer}\n"),
        )
        .unwrap();
    }

    fn version_of(cli: &TurnCli) -> &str {
        match cli {
            TurnCli::Program { version, .. } => version,
            other => panic!("not a program: {other:?}"),
        }
    }

    /// A version that can't be read is asked once, in the background: turns never run
    /// `--version`, and later turns take the kept answer (unknown) until it is stale.
    #[cfg(unix)]
    #[test]
    fn rev586_an_unreadable_version_is_asked_once() {
        let (tmp, env) = tool_folder();
        counting_tool(&tmp.path().join("codex"), None);
        let versions = CliVersions::new(CLI_VERSION_MAX_AGE);
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let turn = || {
            turn_cli_with(
                &versions,
                &reads.start(),
                false,
                &DriverKind::Codex,
                None,
                false,
                &env,
                &pids,
            )
        };
        let first = turn();
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(calls(tmp.path()), 0, "the turns ran nothing");
        assert_eq!(
            first,
            TurnCli::Program {
                name: "codex".into(),
                version: UNKNOWN_CLI_VERSION.into(),
                path: Some(tmp.path().join("codex")),
            }
        );
        assert_eq!(reads.run(), 1, "one reading for both turns");
        for _ in 0..2 {
            assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        }
        assert_eq!(
            reads.run(),
            0,
            "no turn asks again while the answer is current"
        );
        assert_eq!(calls(tmp.path()), 1);
    }

    /// A launcher that doesn't change (it runs the real program) hides an upgrade: the kept
    /// reading goes stale and is read again in the background, so a later turn sees it.
    #[cfg(unix)]
    #[test]
    fn rev586_an_upgrade_behind_an_unchanged_launcher_is_seen() {
        let (tmp, env) = tool_folder();
        let vendor = tmp.path().join("vendor-codex");
        counting_tool(&vendor, Some("1.0.0"));
        tamma_core::spawn_retry::write_executable(
            &tmp.path().join("codex"),
            format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", vendor.display()),
        )
        .unwrap();
        let versions = CliVersions::new(Duration::ZERO);
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let turn = || {
            turn_cli_with(
                &versions,
                &reads.start(),
                false,
                &DriverKind::Codex,
                None,
                false,
                &env,
                &pids,
            )
        };
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(reads.run(), 1, "one first reading for both turns");
        assert_eq!(version_of(&turn()), "1.0.0");
        // Stale at once here: a second turn while it is read again asks nothing more.
        assert_eq!(version_of(&turn()), "1.0.0");
        counting_tool(&vendor, Some("2.0.0"));
        assert_eq!(reads.run(), 1);
        assert_eq!(version_of(&turn()), "2.0.0");
    }

    /// Detection's reading is the turns': kept for this build of the program. A new build is
    /// unknown until it is read again, never the old build's version.
    #[cfg(unix)]
    #[test]
    fn a_turn_takes_detection_s_reading_for_the_same_build_only() {
        let (tmp, env) = tool_folder();
        let bin = tmp.path().join("claude");
        counting_tool(&bin, Some("2.1.337"));
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let turn = || {
            turn_cli_with(
                &CLI_VERSIONS,
                &reads.start(),
                false,
                &DriverKind::ClaudeAgent,
                None,
                false,
                &env,
                &pids,
            )
        };
        let found = detect_driver(&DriverKind::ClaudeAgent, None, &env, None, 0, &pids);
        assert_eq!(found.version.as_deref(), Some("2.1.337"));
        let before = calls(tmp.path());
        assert_eq!(version_of(&turn()), "2.1.337");
        assert_eq!(reads.run(), 0);
        counting_tool(&bin, Some("2.2.0-beta.1"));
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(reads.run(), 1);
        assert_eq!(version_of(&turn()), "2.2.0-beta.1");
        assert_eq!(calls(tmp.path()), before + 1);
    }

    /// The CLI's name is the driver's, never the file's (a versioned install names its file
    /// after the version); an API account runs none, and the Agent SDK without a chosen program
    /// runs its own.
    #[cfg(unix)]
    #[test]
    fn rev586_a_versioned_file_name_is_not_the_cli_name() {
        let (tmp, env) = tool_folder();
        let versioned = tmp.path().join("versions").join("2.1.337");
        std::fs::create_dir_all(versioned.parent().unwrap()).unwrap();
        counting_tool(&versioned, Some("2.1.337"));
        let chosen = versioned.to_string_lossy().into_owned();
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let versions = CliVersions::new(CLI_VERSION_MAX_AGE);
        let turn = |driver: &DriverKind, binary: Option<&str>, bundled: bool| {
            turn_cli_with(
                &versions,
                &reads.start(),
                false,
                driver,
                binary,
                bundled,
                &env,
                &pids,
            )
        };
        let TurnCli::Program { name, path, .. } =
            turn(&DriverKind::ClaudeAgent, Some(&chosen), false)
        else {
            panic!("a program");
        };
        assert_eq!((name.as_str(), path), ("claude", Some(versioned.clone())));
        // A chosen program on the Agent SDK is passed to it: that program runs.
        assert!(matches!(
            turn(&DriverKind::ClaudeAgent, Some(&chosen), true),
            TurnCli::Program { .. }
        ));
        assert_eq!(turn(&DriverKind::ClaudeAgent, None, true), TurnCli::Bundled);
        assert_eq!(turn(&DriverKind::AnthropicApi, None, false), TurnCli::None);
        let acp = DriverKind::AcpRegistry("kimi-code".into());
        let TurnCli::Program { name, .. } = turn(&acp, Some(&chosen), false) else {
            panic!("a program");
        };
        assert_eq!(name, acp.wire());
        assert_eq!(
            turn(&DriverKind::Gemini, None, false),
            TurnCli::Program {
                name: "gemini".into(),
                version: UNKNOWN_CLI_VERSION.into(),
                path: None,
            }
        );
    }

    /// REVIEW: detection stamps the file AFTER `--version` has run. A CLI that replaces itself
    /// while it answers (Claude Code updates in place) is recorded as the new build's version.
    #[cfg(unix)]
    #[test]
    fn review586r_a_build_replaced_during_detection_is_not_recorded_as_the_old_version() {
        let (tmp, env) = tool_folder();
        let bin = tmp.path().join("claude");
        let next = tmp.path().join("claude-next");
        counting_tool(&next, Some("2.0.0"));
        // Prints the old version, then swaps in the new build (as an in-place updater does).
        tamma_core::spawn_retry::write_executable(
            &bin,
            format!(
                "#!/bin/sh\necho \"1.0.0 (Claude Code)\"\n/bin/mv \"{}\" \"$0\"\n",
                next.display()
            ),
        )
        .unwrap();
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let found = detect_driver(&DriverKind::ClaudeAgent, None, &env, None, 0, &pids);
        assert_eq!(found.version.as_deref(), Some("1.0.0"));
        let cli = turn_cli_with(
            &CLI_VERSIONS,
            &reads.start(),
            false,
            &DriverKind::ClaudeAgent,
            None,
            false,
            &env,
            &pids,
        );
        // The file on disk is now the 2.0.0 build, which nothing has read.
        assert_eq!(
            version_of(&cli),
            UNKNOWN_CLI_VERSION,
            "the old build's reading was kept for the new build"
        );
    }

    /// REVIEW: a failed re-reading of an unchanged file replaces a good reading with `None`,
    /// so the turns record `unknown` for the next 5 minutes.
    #[cfg(unix)]
    #[test]
    fn review586r_a_failed_rereading_of_an_unchanged_file_keeps_the_good_reading() {
        let (tmp, env) = tool_folder();
        let bin = tmp.path().join("codex");
        // Answers once, then fails (same file, so same size and change time).
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\nif [ -e \"$HOME/answered\" ]; then exit 3; fi\n: > \"$HOME/answered\"\necho \"1.0.0 (Claude Code)\"\n",
        )
        .unwrap();
        let versions = CliVersions::new(Duration::ZERO);
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let turn = || {
            turn_cli_with(
                &versions,
                &reads.start(),
                false,
                &DriverKind::Codex,
                None,
                false,
                &env,
                &pids,
            )
        };
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(reads.run(), 1);
        assert_eq!(version_of(&turn()), "1.0.0");
        assert_eq!(reads.run(), 1, "stale at once: read again, and it fails");
        assert_eq!(
            version_of(&turn()),
            "1.0.0",
            "the file did not change: the last good reading still stands"
        );
    }

    /// A failed reading keeps only the same build's good reading: a new build that can't be
    /// read is `unknown`, never the old build's version.
    #[cfg(unix)]
    #[test]
    fn rev586_a_new_build_that_fails_to_read_does_not_take_the_old_version() {
        let (tmp, env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::ZERO);
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let turn = || {
            turn_cli_with(
                &versions,
                &reads.start(),
                false,
                &DriverKind::Codex,
                None,
                false,
                &env,
                &pids,
            )
        };
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(reads.run(), 1);
        assert_eq!(version_of(&turn()), "1.0.0");
        reads.run();
        // A new build (another size) whose `--version` fails.
        tamma_core::spawn_retry::write_executable(&bin, "#!/bin/sh\n# a broken build\nexit 3\n")
            .unwrap();
        assert_eq!(version_of(&turn()), UNKNOWN_CLI_VERSION);
        assert_eq!(reads.run(), 1, "the new build is read, and it fails");
        assert_eq!(
            version_of(&turn()),
            UNKNOWN_CLI_VERSION,
            "the old build's reading was kept for the new build"
        );
    }

    /// A reading that panics is over all the same: the program isn't left marked as being read,
    /// so a later turn asks again.
    #[cfg(unix)]
    #[test]
    fn rev586_a_reading_that_panics_does_not_stop_later_readings() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::ZERO);
        let (_, job) = versions.known(&bin, || panic!("the reading broke"));
        let job = job.expect("a first reading is due");
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err());
        let (_, again) = versions.known(&bin, || Some("1.0.0".into()));
        assert!(
            again.is_some(),
            "a reading that panicked left the program marked as being read"
        );
    }

    /// REVIEW: a reading handed out but never run (the thread couldn't start, `start_read` dropped
    /// it) leaves the program marked as being read for good: the guard only exists once the
    /// closure runs, so nothing ever asks again and the old version stands as current.
    #[cfg(unix)]
    #[test]
    fn rev586r2_a_reading_that_is_dropped_unrun_does_not_stop_later_readings() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::ZERO);
        let (_, job) = versions.known(&bin, || Some("1.0.0".into()));
        drop(job.expect("a first reading is due"));
        let (_, again) = versions.known(&bin, || Some("1.0.0".into()));
        assert!(
            again.is_some(),
            "a reading dropped without running left the program marked as being read"
        );
    }

    /// A reading that ends after the file changed under it, with nothing else read since, keeps
    /// nothing but ends the reading, so the new build is read next time.
    #[cfg(unix)]
    #[test]
    fn a_reading_that_outlives_its_build_lets_the_new_build_be_read() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::from_secs(3600));
        let (_, old) = versions.known(&bin, || Some("1.0.0".into()));
        let old = old.expect("a first reading is due");
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\n# the new build, a longer file\necho 2.0.0\n",
        )
        .unwrap();
        old();
        let (version, next) = versions.known(&bin, || Some("2.0.0".into()));
        assert_eq!(
            version, None,
            "the old build's reading was kept for the new build"
        );
        assert!(next.is_some(), "the new build is never read");
    }

    /// REVIEW: a background reading started for an older build ends after detection kept the new
    /// build's reading, and replaces it: the new build is `unknown` until read yet again.
    #[cfg(unix)]
    #[test]
    fn rev586r2_a_late_reading_of_an_old_build_does_not_replace_the_new_builds() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::from_secs(3600));
        let (_, old) = versions.known(&bin, || Some("1.0.0".into()));
        let old = old.expect("a first reading is due");
        // A new build lands, and detection reads and keeps it (as `detect_account` does).
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\n# the new build, a longer file\necho 2.0.0\n",
        )
        .unwrap();
        let (real, stamp) = CliVersions::key(&bin);
        versions.finish(real, stamp, Some("2.0.0".into()));
        old();
        let (version, _) = versions.known(&bin, || Some("2.0.0".into()));
        assert_eq!(
            version.as_deref(),
            Some("2.0.0"),
            "the old build's late reading replaced the new build's kept one"
        );
    }

    /// REVIEW: a reading handed out for a new build (the entry still holds the old build's stamp)
    /// ends after the file changed again: `finish` only clears the flag on an entry whose stamp
    /// matches the reading's, so the flag stays set and no later build is ever read.
    #[cfg(unix)]
    #[test]
    fn rev586r3_a_reading_of_a_second_new_build_that_goes_stale_does_not_stop_later_readings() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::from_secs(3600));
        let (_, first) = versions.known(&bin, || Some("1.0.0".into()));
        first.expect("a first reading is due")();
        // A second build lands: its reading is handed out against the entry of the first.
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\n# second build, longer\necho 2\n",
        )
        .unwrap();
        let (_, second) = versions.known(&bin, || Some("2.0.0".into()));
        let second = second.expect("the second build is read");
        // A third build lands before that reading ends.
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\n# third build, longer still than the second\necho 3\n",
        )
        .unwrap();
        second();
        let (_, third) = versions.known(&bin, || Some("3.0.0".into()));
        assert!(
            third.is_some(),
            "the third build is never read: the second reading left the program marked as read"
        );
    }

    /// REVIEW: `finish` re-stats the file before it takes the lock. A reading of the old build
    /// that passes the re-stat, then waits on the lock while a new build lands and its reading is
    /// kept, replaces the new build's reading when it gets the lock.
    #[cfg(unix)]
    #[test]
    fn rev586r3_a_reading_that_waits_on_the_lock_does_not_replace_a_newer_builds() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::from_secs(3600));
        let (real, old_stamp) = CliVersions::key(&bin);
        let guard = versions.lock();
        let late = {
            let versions = std::sync::Arc::clone(&versions);
            let real = real.clone();
            std::thread::spawn(move || versions.finish(real, old_stamp, Some("1.0.0".into())))
        };
        // Time for the thread to re-stat (the old build still stands) and wait on the lock.
        std::thread::sleep(Duration::from_millis(500));
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\n# the new build, a longer file\necho 2.0.0\n",
        )
        .unwrap();
        let (_, new_stamp) = CliVersions::key(&bin);
        let mut guard = guard;
        guard.insert(
            real.clone(),
            KeptVersion {
                stamp: new_stamp,
                version: Some("2.0.0".into()),
                read_at: Instant::now(),
                reading: false,
            },
        );
        drop(guard);
        late.join().unwrap();
        let (version, _) = versions.known(&bin, || Some("2.0.0".into()));
        assert_eq!(
            version.as_deref(),
            Some("2.0.0"),
            "the old build's reading replaced the new build's kept one"
        );
    }

    /// REVIEW: `known` stats the file before it takes the lock. A turn that stamped the old build,
    /// then waits on the lock while a new build lands and its reading is kept, moves the entry back
    /// to the old stamp and drops the new build's kept version: the new build records `unknown`
    /// until it is read yet again.
    #[cfg(unix)]
    #[test]
    fn rev586r4_a_turn_that_stamped_an_older_build_does_not_drop_a_newer_builds_reading() {
        let (tmp, _env) = tool_folder();
        let bin = tmp.path().join("codex");
        counting_tool(&bin, Some("1.0.0"));
        let versions = CliVersions::new(Duration::from_secs(3600));
        let (real, _) = CliVersions::key(&bin);
        let guard = versions.lock();
        let stale = {
            let versions = std::sync::Arc::clone(&versions);
            let bin = bin.clone();
            std::thread::spawn(move || versions.known(&bin, || Some("1.0.0".into())).1)
        };
        // Time for the thread to stamp the old build and wait on the lock.
        std::thread::sleep(Duration::from_millis(500));
        tamma_core::spawn_retry::write_executable(
            &bin,
            "#!/bin/sh\n# the new build, a longer file\necho 2.0.0\n",
        )
        .unwrap();
        let (_, new_stamp) = CliVersions::key(&bin);
        let mut guard = guard;
        guard.insert(
            real,
            KeptVersion {
                stamp: new_stamp,
                version: Some("2.0.0".into()),
                read_at: Instant::now(),
                reading: false,
            },
        );
        drop(guard);
        if let Some(job) = stale.join().unwrap() {
            job();
        }
        let (version, _) = versions.known(&bin, || Some("2.0.0".into()));
        assert_eq!(
            version.as_deref(),
            Some("2.0.0"),
            "a turn that stamped the old build dropped the new build's kept version"
        );
    }

    /// On Windows the recorded file is what [`launch_target`] starts for an npm shim: the
    /// package's program, or the script Node runs; a shim Tamma refuses, or any other file, is
    /// itself. (Built with Windows' rules on every system: nothing is started.)
    #[test]
    fn rev586_on_windows_the_cli_is_the_file_an_npm_shim_runs() {
        let tmp = neutral_tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let pathext = ("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned());
        let env = vec![pathext];
        let reads = Reads::default();
        let pids = tamma_core::agent_pids::AgentPidRegistry::new();
        let versions = CliVersions::new(CLI_VERSION_MAX_AGE);
        let path_of = |program: &Path| match turn_cli_with(
            &versions,
            &reads.start(),
            true,
            &DriverKind::ClaudeAgent,
            Some(&program.to_string_lossy()),
            false,
            &env,
            &pids,
        ) {
            TurnCli::Program { path, .. } => path,
            other => panic!("{other:?}"),
        };
        let (shim, exe) = npm_folder(&root.join("direct"), CLAUDE_SHIM, false);
        assert_eq!(path_of(&shim), Some(exe.clone()));
        let (shim, script) = npm_folder(&root.join("node"), GEMINI_SHIM, true);
        assert_eq!(path_of(&shim), Some(script));
        let (shim, _) = npm_folder(
            &root.join("refused"),
            &CLAUDE_SHIM.replace(".exe\"", ".js\""),
            false,
        );
        assert_eq!(path_of(&shim), Some(shim.clone()));
        assert_eq!(path_of(&exe), Some(exe));
    }

    #[test]
    fn resolves_winget_and_native_npm_claude_cmd_shims_for_multiline_launches() {
        let tmp = neutral_tempdir().unwrap();
        // 1. WinGet Links\claude.cmd -> ..\Packages\Anthropic.ClaudeCode_...\claude.exe
        let winget = tmp.path().join("Microsoft").join("WinGet");
        let links = winget.join("Links");
        let pkg = winget
            .join("Packages")
            .join("Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe");
        std::fs::create_dir_all(&links).unwrap();
        std::fs::create_dir_all(&pkg).unwrap();
        let shim = links.join("claude.cmd");
        let exe = pkg.join("claude.exe");
        std::fs::write(&shim, "@echo off\r\n\"%~dp0..\\Packages\\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\\claude.exe\" %*\r\n").unwrap();
        std::fs::write(&exe, b"MZ").unwrap();
        let canonical_exe = std::fs::canonicalize(&exe).unwrap();

        assert_eq!(claude_known_shim_target(&shim), Some(canonical_exe.clone()));
        let env = vec![("PATHEXT".to_owned(), ".EXE;.CMD;.BAT".to_owned())];
        let (target, args) = launch_target(
            &shim.to_string_lossy(),
            &["line1\nline2".to_owned()],
            &env,
            true,
        )
        .expect("WinGet claude.cmd unwraps to claude.exe and accepts multi-line args");
        assert_eq!(target, canonical_exe);
        assert_eq!(args, vec![std::ffi::OsString::from("line1\nline2")]);

        // 2. Minimal npm forwarder beside node_modules\@anthropic-ai\claude-code\bin\claude.exe
        let npm_dir = tmp.path().join("npm");
        let npm_bin = npm_dir
            .join("node_modules")
            .join("@anthropic-ai")
            .join("claude-code")
            .join("bin");
        std::fs::create_dir_all(&npm_bin).unwrap();
        let npm_shim = npm_dir.join("claude.cmd");
        let npm_exe = npm_bin.join("claude.exe");
        std::fs::write(
            &npm_shim,
            "@echo off\r\n\"%~dp0\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\" %*\r\n",
        )
        .unwrap();
        std::fs::write(&npm_exe, b"MZ").unwrap();
        assert_eq!(
            claude_known_shim_target(&npm_shim),
            Some(std::fs::canonicalize(&npm_exe).unwrap())
        );

        // 3. A user-customized wrapper setting env vars or extra flags is NEVER bypassed
        std::fs::write(
            &npm_shim,
            "@echo off\r\nSET ANTHROPIC_BASE_URL=https://proxy.example\r\n\"%~dp0\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\" %*\r\n",
        )
        .unwrap();
        assert_eq!(claude_known_shim_target(&npm_shim), None);

        // 4. Unrelated .cmd name is ignored
        let other = links.join("other.cmd");
        std::fs::write(&other, "@echo off\r\n").unwrap();
        assert_eq!(claude_known_shim_target(&other), None);
    }
}
