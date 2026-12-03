//! Add project: "New project" and "Clone" (a Git URL, or a repository from a connected host).
//!
//! Both make a folder under the projects root, a Settings value kept in Tamma Desktop's own
//! config folder, and hand the folder's path back to the UI, which then adds it exactly like a
//! typed path (`project_add`), so every option ends in the same checks.
//!
//! - A project name is one folder name: no separators, no `..`, no hidden or option-like name,
//!   no reserved Windows name, and no folder that already exists. The folder is made with
//!   `create_dir`, which fails rather than reuse an existing one, so nothing is overwritten or
//!   merged into.
//! - A Git URL is https or ssh (`ssh://` or `user@host:path`) only. `file://`, `ext::` and other
//!   transport helpers, local paths, a leading `-` and a password in the URL are refused. The
//!   URL is passed to git after `--`.
//! - git is the trusted binary the app resolves tools with (absolute, not anyone-writable, not
//!   in Tamma's data folder or the projects root). It runs with no templates or hooks, only the
//!   https and ssh protocols, no terminal or GUI credential prompts, and the person's own git
//!   credentials. Tamma never reads or passes a token.
//! - No path, URL or repository name is logged, put in an event or repeated in an error.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[cfg(not(unix))]
use command_group::{CommandGroup, GroupChild};
use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime, State};

use crate::ipc::{self, CommandError, ShellEvent};

/// The projects root's file in Tamma Desktop's own config folder.
const ROOT_FILE: &str = "projects-root";
/// The projects root when the person hasn't chosen one: `~/Projects`.
const DEFAULT_ROOT_NAME: &str = "Projects";
const MAX_NAME: usize = 100;
const MAX_URL: usize = 2048;
const MAX_ROOT: usize = 1024;
const MAX_REQUEST_ID: usize = 64;
/// The last lines of git's output kept to classify a failure (never shown or logged).
const STDERR_TAIL: usize = 4096;
/// A clone is stopped when git prints nothing for this long ...
const CLONE_STALL: std::time::Duration = std::time::Duration::from_secs(180);
/// ... or when it runs longer than this in all.
const CLONE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

fn err(code: &str, message: &str) -> CommandError {
    CommandError::new(code, message)
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

const WINDOWS_RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

fn windows_reserved(name: &str) -> bool {
    // `NUL.txt` and `com1 ` are reserved too: the part before the first dot, trimmed.
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if WINDOWS_RESERVED.contains(&upper.as_str()) || upper == "CONIN$" || upper == "CONOUT$" {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            if matches!(rest, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
                || matches!(rest, "¹" | "²" | "³")
            {
                return true;
            }
        }
    }
    false
}

/// Checks a project name typed in "New project" (or taken from a URL) and returns it trimmed.
pub fn validate_name(raw: &str) -> Result<String, CommandError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(err("PROJECT.NAME_EMPTY", "Type a name for the project"));
    }
    if name.contains(['/', '\\']) {
        return Err(err(
            "PROJECT.NAME_SEPARATOR",
            "A project name can't contain / or \\",
        ));
    }
    if name == "." || name.contains("..") {
        return Err(err("PROJECT.NAME_DOTS", "A project name can't contain .."));
    }
    if windows_reserved(name) {
        return Err(err(
            "PROJECT.NAME_RESERVED",
            "That name is reserved on Windows; choose another",
        ));
    }
    let invalid = name.chars().count() > MAX_NAME
        || name.starts_with(['.', '-'])
        || name.ends_with('.')
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'));
    if invalid {
        return Err(err("PROJECT.NAME_INVALID", "That project name isn't valid"));
    }
    Ok(name.to_owned())
}

// ---------------------------------------------------------------------------
// Git URLs
// ---------------------------------------------------------------------------

/// A Git URL that passed [`validate_git_url`]. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct GitUrl {
    url: String,
    /// The folder name the clone gets: the last path segment without `.git`.
    name: String,
}

impl std::fmt::Debug for GitUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitUrl([REDACTED])")
    }
}

impl GitUrl {
    pub fn as_str(&self) -> &str {
        &self.url
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

fn url_invalid() -> CommandError {
    err("PROJECT.URL_INVALID", "Paste an https or ssh Git URL")
}

fn local_path() -> CommandError {
    err(
        "PROJECT.URL_LOCAL",
        "That's a folder path, not a Git URL; use Local folder instead",
    )
}

fn credentials_in_url() -> CommandError {
    err(
        "PROJECT.URL_CREDENTIALS",
        "Remove the password or token from the URL; Tamma uses your own git sign-in",
    )
}

fn host_ok(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['-', '.'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn user_ok(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 128
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~'))
}

fn path_ok(path: &str) -> bool {
    let p = path.trim_start_matches('/');
    !p.is_empty()
        && !p.starts_with('-')
        && !p.split('/').any(|seg| seg == "..")
        && !p.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The clone's folder name: the URL path's last segment, without a trailing `/` or `.git`.
fn name_from_path(path: &str) -> Result<String, CommandError> {
    let last = path
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or_default();
    let last = last.strip_suffix(".git").unwrap_or(last);
    validate_name(last).map_err(|_| {
        err(
            "PROJECT.URL_NAME",
            "Tamma couldn't take a folder name from that URL",
        )
    })
}

/// Checks a pasted Git URL: https, `ssh://` or scp-style `user@host:path` only.
pub fn validate_git_url(raw: &str) -> Result<GitUrl, CommandError> {
    let url = raw.trim();
    if url.is_empty() {
        return Err(err("PROJECT.URL_EMPTY", "Paste a Git URL"));
    }
    if url.len() > MAX_URL || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(url_invalid());
    }
    if url.starts_with('-') {
        return Err(url_invalid());
    }
    // git doesn't read `\` as a separator, but URL parsers do: `https://github.com\@evil/…`
    // would pass as github.com and connect to evil. A drive path is a folder, not a URL.
    if url.contains('\\') {
        let drive = url.as_bytes().get(1) == Some(&b':') && url.as_bytes()[0].is_ascii_alphabetic();
        return Err(if drive || url.starts_with("\\\\") {
            local_path()
        } else {
            url_invalid()
        });
    }
    // `<transport>::<address>` runs a remote helper (`ext::sh -c …`, `fd::…`).
    if let Some((scheme, _)) = url.split_once("::") {
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Err(err(
                "PROJECT.URL_TRANSPORT",
                "Only https and ssh Git URLs can be cloned",
            ));
        }
    }
    if let Some((scheme_raw, rest)) = url.split_once("://") {
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "https" && scheme != "ssh" {
            return Err(err(
                "PROJECT.URL_TRANSPORT",
                "Only https and ssh Git URLs can be cloned",
            ));
        }
        // The authority as typed, checked on its own so the parser can't read it differently
        // from git: ASCII only, no `@` for https (a user name there is a token), at most one
        // for ssh, and the parsed host and user must be exactly the typed ones.
        let authority = rest.split('/').next().unwrap_or_default();
        if !scheme_raw.is_ascii() || !authority.is_ascii() {
            return Err(url_invalid());
        }
        let ats = authority.matches('@').count();
        if scheme == "https" && ats > 0 {
            return Err(credentials_in_url());
        }
        if ats > 1 {
            return Err(url_invalid());
        }
        let (raw_user, host_port) = match authority.split_once('@') {
            Some((u, h)) => (u, h),
            None => ("", authority),
        };
        if raw_user.contains(':') {
            return Err(credentials_in_url());
        }
        let raw_host = match host_port.rsplit_once(':') {
            Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
            _ => host_port,
        };
        let parsed = url::Url::parse(url).map_err(|_| url_invalid())?;
        if parsed.password().is_some() {
            return Err(credentials_in_url());
        }
        let host = parsed.host_str().unwrap_or_default();
        let user = parsed.username();
        if !host_ok(host)
            || !host.eq_ignore_ascii_case(raw_host)
            || user != raw_user
            || (!user.is_empty() && !user_ok(user))
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !path_ok(parsed.path())
        {
            return Err(url_invalid());
        }
        let name = name_from_path(parsed.path())?;
        // git gets the parsed, normalised URL, never the typed text.
        return Ok(GitUrl {
            url: parsed.as_str().to_owned(),
            name,
        });
    }
    // scp-style `[user@]host:path`. Git reads it so only when the `:` comes before any `/`;
    // otherwise (and for a `C:` drive) it is a local path.
    let Some((left, path)) = url.split_once(':') else {
        return Err(local_path());
    };
    if left.contains('/') || left.len() == 1 {
        return Err(local_path());
    }
    let (user, host) = match left.split_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, left),
    };
    if !host_ok(host) || user.is_some_and(|u| !user_ok(u)) || !path_ok(path) {
        return Err(url_invalid());
    }
    let name = name_from_path(path)?;
    Ok(GitUrl {
        url: url.to_owned(),
        name,
    })
}

// ---------------------------------------------------------------------------
// Projects root
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectsRoot {
    pub path: PathBuf,
    pub is_default: bool,
}

/// `~/Projects`.
pub fn default_root(home: &Path) -> PathBuf {
    home.join(DEFAULT_ROOT_NAME)
}

/// `path` with its links resolved: the deepest part that exists, canonicalized, plus the
/// parts that don't exist yet.
fn resolved(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Absolute, no `.`/`..` or hidden part, and not the top of a drive.
fn root_parts_ok(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if !path.is_absolute() || text.len() > MAX_ROOT || text.chars().any(char::is_control) {
        return false;
    }
    let mut normal = 0;
    for c in path.components() {
        match c {
            Component::CurDir | Component::ParentDir => return false,
            Component::Normal(part) => {
                if part.to_string_lossy().starts_with('.') {
                    return false;
                }
                normal += 1;
            }
            Component::Prefix(_) | Component::RootDir => {}
        }
    }
    normal > 0
}

/// Checks a projects root: absolute, no `.`/`..` or hidden part (so never `~/.tamma`,
/// `~/.claude*` or another app's dot-folder), not the top of a drive, not in Tamma's data
/// folder, and a folder if it exists. Each check holds for the path as written and with its
/// links resolved, so a link to `~/.ssh` or `/` is refused too.
pub fn validate_root(path: &Path, tamma_home: Option<&Path>) -> Result<PathBuf, CommandError> {
    let bad = || {
        err(
            "PROJECT.ROOT_INVALID",
            "Choose a folder you own, not a hidden folder or the top of a drive",
        )
    };
    if !root_parts_ok(path) || !root_parts_ok(&resolved(path)) {
        return Err(bad());
    }
    if let Some(data) = tamma_home {
        let data = [data.to_path_buf(), resolved(data)];
        if tamma_core::tool_path::inside_any(path, &data)
            || tamma_core::tool_path::inside_any(&resolved(path), &data)
        {
            return Err(bad());
        }
    }
    if path.exists() && !path.is_dir() {
        return Err(bad());
    }
    Ok(path.to_path_buf())
}

fn user_home<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, CommandError> {
    app.path().home_dir().map_err(|_| {
        err(
            "PROJECT.ROOT_INVALID",
            "Tamma couldn't find your home folder",
        )
    })
}

fn data_folder(home: &Path) -> Option<PathBuf> {
    ipc::tamma_home(std::env::var("TAMMA_HOME").ok().as_deref(), Some(home))
}

fn root_file<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, CommandError> {
    app.path()
        .app_config_dir()
        .map(|d| d.join(ROOT_FILE))
        .map_err(|_| err("SETTINGS.PATH", "Cannot find settings"))
}

/// The saved root, or the default when none is saved (or the saved one is no longer valid).
pub fn read_root(saved: Option<&str>, home: &Path, tamma_home: Option<&Path>) -> ProjectsRoot {
    saved
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| validate_root(Path::new(s), tamma_home).ok())
        .map(|path| ProjectsRoot {
            path,
            is_default: false,
        })
        .unwrap_or_else(|| ProjectsRoot {
            path: default_root(home),
            is_default: true,
        })
}

fn current_root<R: Runtime>(app: &AppHandle<R>) -> Result<ProjectsRoot, CommandError> {
    let home = user_home(app)?;
    let saved = root_file(app)
        .ok()
        .and_then(|f| std::fs::read_to_string(f).ok());
    Ok(read_root(
        saved.as_deref(),
        &home,
        data_folder(&home).as_deref(),
    ))
}

fn save_root<R: Runtime>(
    app: &AppHandle<R>,
    path: Option<&Path>,
) -> Result<ProjectsRoot, CommandError> {
    let file = root_file(app)?;
    let write_failed = |_| err("SETTINGS.WRITE", "Cannot save settings");
    match path {
        Some(p) => {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).map_err(write_failed)?;
            }
            std::fs::write(&file, p.to_string_lossy().as_bytes()).map_err(write_failed)?;
        }
        None => match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(write_failed(e)),
        },
    }
    current_root(app)
}

/// The projects root shown in Settings and used by New project and Clone.
#[tauri::command]
pub fn projects_root_get<R: Runtime>(app: AppHandle<R>) -> Result<ProjectsRoot, CommandError> {
    current_root(&app)
}

/// Saves a typed projects root (`~` is the home folder), or goes back to the default (`None`).
#[tauri::command]
pub fn projects_root_set<R: Runtime>(
    app: AppHandle<R>,
    path: Option<String>,
) -> Result<ProjectsRoot, CommandError> {
    let Some(raw) = path.filter(|p| !p.trim().is_empty()) else {
        return save_root(&app, None);
    };
    let home = user_home(&app)?;
    let typed = crate::daemon_ops::typed_folder(&raw, Some(&home))?;
    let root = validate_root(&typed, data_folder(&home).as_deref())?;
    save_root(&app, Some(&root))
}

/// Chooses the projects root in the folder dialog. `None` when the person cancels.
#[tauri::command]
pub async fn projects_root_pick(
    app: tauri::AppHandle,
) -> Result<Option<ProjectsRoot>, CommandError> {
    use tauri_plugin_dialog::DialogExt;
    let start = current_root(&app)?.path;
    let (send, recv) = tokio::sync::oneshot::channel();
    let mut dialog = app.dialog().file();
    if start.is_dir() {
        dialog = dialog.set_directory(start);
    }
    dialog.pick_folder(move |folder| {
        let _ = send.send(folder);
    });
    let Some(folder) = recv
        .await
        .map_err(|_| err("DIALOG.CLOSED", "The folder dialog closed"))?
    else {
        return Ok(None);
    };
    let picked = folder
        .into_path()
        .map_err(|_| err("DIALOG.PATH", "That folder can't be used"))?;
    let home = user_home(&app)?;
    let root = validate_root(&picked, data_folder(&home).as_deref())?;
    save_root(&app, Some(&root)).map(Some)
}

// ---------------------------------------------------------------------------
// Destinations
// ---------------------------------------------------------------------------

/// Where a project named `name` goes under `root`; refused when anything is already there.
pub fn destination(root: &Path, name: &str) -> Result<PathBuf, CommandError> {
    let dest = root.join(name);
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err(err(
            "PROJECT.EXISTS",
            "A folder with that name is already in your projects folder",
        ));
    }
    Ok(dest)
}

/// Makes the project's empty folder (and the root, if needed). `create_dir` fails when the
/// folder appeared in the meantime, so an existing folder is never reused. The root is checked
/// again with its links resolved, before and after, and the new folder must sit directly in
/// it; otherwise it is removed.
fn reserve(root: &Path, name: &str, tamma_home: Option<&Path>) -> Result<PathBuf, CommandError> {
    let unavailable = || {
        err(
            "PROJECT.ROOT_UNAVAILABLE",
            "Tamma couldn't make or open your projects folder",
        )
    };
    validate_root(root, tamma_home)?;
    std::fs::create_dir_all(root).map_err(|_| unavailable())?;
    let real_root = std::fs::canonicalize(root).map_err(|_| unavailable())?;
    validate_root(&real_root, tamma_home)?;
    let dest = destination(root, name)?;
    match std::fs::create_dir(&dest) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(err(
                "PROJECT.EXISTS",
                "A folder with that name is already in your projects folder",
            ))
        }
        Err(_) => {
            return Err(err(
                "PROJECT.ROOT_UNAVAILABLE",
                "Tamma couldn't make the project's folder",
            ))
        }
    }
    let inside = std::fs::canonicalize(&dest)
        .is_ok_and(|real| real.parent() == Some(real_root.as_path()))
        && validate_root(root, tamma_home).is_ok();
    if !inside {
        let _ = std::fs::remove_dir(&dest);
        return Err(err(
            "PROJECT.ROOT_INVALID",
            "Choose a folder you own, not a hidden folder or the top of a drive",
        ));
    }
    Ok(dest)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectTarget {
    pub path: PathBuf,
}

/// "Creates <path>": the folder New project would make, or why it can't.
#[tauri::command]
pub fn project_new_preview<R: Runtime>(
    app: AppHandle<R>,
    name: String,
) -> Result<ProjectTarget, CommandError> {
    let name = validate_name(&name)?;
    let root = current_root(&app)?.path;
    destination(&root, &name).map(|path| ProjectTarget { path })
}

/// "Clones into <path>": the folder a clone of `url` would make, or why it can't.
#[tauri::command]
pub fn project_clone_preview<R: Runtime>(
    app: AppHandle<R>,
    url: String,
) -> Result<ProjectTarget, CommandError> {
    let url = validate_git_url(&url)?;
    let root = current_root(&app)?.path;
    destination(&root, url.name()).map(|path| ProjectTarget { path })
}

// ---------------------------------------------------------------------------
// git
// ---------------------------------------------------------------------------

/// The git the app trusts: resolved like every tool (absolute `PATH` folders and the standard
/// install folders that nobody else can write to), and never from Tamma's data folder, the
/// projects root or a Windows batch shim.
pub fn resolve_git(env: &[(String, String)], excluded: &[PathBuf]) -> Option<PathBuf> {
    let is_windows = cfg!(windows);
    let mut found = crate::providers::resolve_executable_in_env("git", env, is_windows);
    if found.is_none() && is_windows {
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some((_, base)) = env.iter().find(|(k, _)| k.eq_ignore_ascii_case(var)) {
                let candidate = PathBuf::from(base).join("Git").join("cmd").join("git.exe");
                if candidate.is_file() {
                    found = Some(candidate);
                    break;
                }
            }
        }
    }
    found.filter(|git| {
        git.is_absolute()
            && !crate::providers::is_windows_batch_shim(git)
            && !tamma_core::tool_path::inside_any(git, excluded)
    })
}

/// The environment git runs with: the launch environment with a cleaned `PATH`, no tool
/// account-folder variables, no variables that point git at another repository, and every
/// credential prompt off (git, Git Credential Manager and ssh), so a missing sign-in fails
/// instead of waiting for input.
fn git_env() -> Vec<(String, String)> {
    let mut env = crate::account_env::launch_env();
    tamma_core::tool_path::apply_to_vars(&mut env);
    harden_git_env(env)
}

fn harden_git_env(mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    const DROP: [&str; 13] = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_TEMPLATE_DIR",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "GIT_EXEC_PATH",
        "GIT_PROXY_COMMAND",
        "GIT_ALLOW_PROTOCOL",
    ];
    env.retain(|(k, _)| {
        !DROP.iter().any(|d| k.eq_ignore_ascii_case(d))
            && !k.to_ascii_uppercase().starts_with("GIT_CONFIG_KEY_")
            && !k.to_ascii_uppercase().starts_with("GIT_CONFIG_VALUE_")
    });
    for (k, v) in [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
        ("SSH_ASKPASS_REQUIRE", "never"),
        ("GIT_PROTOCOL_FROM_USER", "0"),
        // Outranks every `protocol.*.allow` setting, the person's gitconfig included.
        ("GIT_ALLOW_PROTOCOL", "https:ssh"),
    ] {
        env.retain(|(key, _)| !key.eq_ignore_ascii_case(k));
        env.push((k.to_owned(), v.to_owned()));
    }
    env
}

/// No hooks run: the hooks folder is the null device.
const NULL_HOOKS: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// The `-c` settings every git run here starts with.
fn git_base_args() -> Vec<String> {
    vec![
        "-c".into(),
        format!("core.hooksPath={NULL_HOOKS}"),
        "-c".into(),
        "core.fsmonitor=false".into(),
        "-c".into(),
        "protocol.allow=never".into(),
        "-c".into(),
        "protocol.https.allow=always".into(),
        "-c".into(),
        "protocol.ssh.allow=always".into(),
        "-c".into(),
        "protocol.file.allow=never".into(),
        "-c".into(),
        "protocol.ext.allow=never".into(),
        "-c".into(),
        "protocol.fd.allow=never".into(),
    ]
}

fn git_command(git: &Path, env: &[(String, String)], args: &[String]) -> Command {
    let mut cmd = Command::new(git);
    cmd.env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .args(git_base_args())
        .args(args)
        .stdin(Stdio::null());
    crate::account_env::scrub(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::providers::WINDOWS_CREATE_NO_WINDOW);
    }
    cmd
}

fn find_git(root: &Path, env: &[(String, String)]) -> Result<PathBuf, CommandError> {
    let mut excluded = vec![root.to_path_buf()];
    if let Some(home) = env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(if cfg!(windows) { "USERPROFILE" } else { "HOME" }))
        .map(|(_, v)| PathBuf::from(v))
    {
        excluded.extend(data_folder(&home));
    }
    resolve_git(env, &excluded).ok_or_else(|| {
        err(
            "GIT.NOT_FOUND",
            "Tamma couldn't find git on this computer. Install git and try again",
        )
    })
}

/// Makes `root/name` and runs `git init` in it. The folder is removed again if git fails.
pub fn create_project(
    git: &Path,
    env: &[(String, String)],
    root: &Path,
    tamma_home: Option<&Path>,
    name: &str,
) -> Result<PathBuf, CommandError> {
    let name = validate_name(name)?;
    let dest = reserve(root, &name, tamma_home)?;
    let mut cmd = git_command(
        git,
        env,
        &["init".into(), "--quiet".into(), "--template=".into()],
    );
    cmd.current_dir(&dest);
    let ok =
        crate::connectors::run_command_with_timeout(&mut cmd, std::time::Duration::from_secs(30))
            .is_ok_and(|out| out.status.success());
    if !ok {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(err(
            "GIT.INIT_FAILED",
            "git couldn't start a repository in the new folder",
        ));
    }
    Ok(dest)
}

/// New project: makes the folder under the projects root and runs `git init`.
#[tauri::command]
pub async fn project_create(
    app: tauri::AppHandle,
    name: String,
) -> Result<ProjectTarget, CommandError> {
    let root = current_root(&app)?.path;
    let data = data_folder(&user_home(&app)?);
    tokio::task::spawn_blocking(move || {
        let env = git_env();
        let git = find_git(&root, &env)?;
        create_project(&git, &env, &root, data.as_deref(), &name).map(|path| ProjectTarget { path })
    })
    .await
    .map_err(|_| err("GIT.INIT_FAILED", "Tamma couldn't start the project"))?
}

// ---------------------------------------------------------------------------
// Clone
// ---------------------------------------------------------------------------

/// One clone's progress, read from git's `--progress` output. No path, URL or name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClonePhase {
    Connecting,
    Counting,
    Compressing,
    Receiving,
    Resolving,
    Checkout,
}

/// Reads one line of git's progress output.
pub fn parse_progress(line: &str) -> Option<(ClonePhase, Option<u8>)> {
    let line = line.trim().trim_start_matches("remote:").trim();
    let phase = if line.starts_with("Cloning into") {
        ClonePhase::Connecting
    } else if line.starts_with("Enumerating objects") || line.starts_with("Counting objects") {
        ClonePhase::Counting
    } else if line.starts_with("Compressing objects") {
        ClonePhase::Compressing
    } else if line.starts_with("Receiving objects") {
        ClonePhase::Receiving
    } else if line.starts_with("Resolving deltas") {
        ClonePhase::Resolving
    } else if line.starts_with("Updating files") || line.starts_with("Checking out files") {
        ClonePhase::Checkout
    } else {
        return None;
    };
    let percent = line
        .split_once(':')
        .and_then(|(_, rest)| rest.trim().split_once('%'))
        .and_then(|(n, _)| n.trim().parse::<u8>().ok())
        .filter(|n| *n <= 100);
    Some((phase, percent))
}

/// Why a clone failed, from git's output. Codes only: the output itself is never shown,
/// because it can repeat the URL.
pub fn classify_failure(stderr: &str) -> CommandError {
    let s = stderr.to_ascii_lowercase();
    if s.contains("authentication failed")
        || s.contains("could not read username")
        || s.contains("could not read password")
        || s.contains("terminal prompts disabled")
        || s.contains("permission denied (publickey")
        || s.contains("host key verification failed")
        || s.contains("returned error: 403")
        || s.contains("http 403")
    {
        err(
            "GIT.AUTH",
            "git couldn't sign in to that host. Sign in with git (or ssh) on this computer, then try again",
        )
    } else if s.contains("repository not found")
        || s.contains("does not appear to be a git repository")
        || s.contains("not found")
    {
        err(
            "GIT.REPO_NOT_FOUND",
            "That repository wasn't found, or your git sign-in can't see it",
        )
    } else if s.contains("could not resolve host")
        || s.contains("unable to access")
        || s.contains("connection timed out")
        || s.contains("connection refused")
        || s.contains("network is unreachable")
    {
        err(
            "GIT.NETWORK",
            "Tamma couldn't reach that host. Check your connection and try again",
        )
    } else {
        err("GIT.CLONE_FAILED", "git couldn't clone that repository")
    }
}

fn cancelled() -> CommandError {
    err("GIT.CLONE_CANCELLED", "The clone was cancelled")
}

fn timed_out() -> CommandError {
    err(
        "GIT.CLONE_TIMEOUT",
        "The clone took too long or stopped making progress",
    )
}

/// git's process. On unix it runs in its own session (`setsid`), with no controlling
/// terminal, so ssh can't wait on `/dev/tty`; the whole session is stopped together.
#[cfg(unix)]
type GitProcess = std::process::Child;
/// git's process in its own job, stopped together with what it started.
#[cfg(not(unix))]
type GitProcess = GroupChild;

#[cfg(unix)]
fn spawn_git(cmd: &mut Command) -> std::io::Result<GitProcess> {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setsid` is async-signal-safe and only detaches the child from our terminal.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
}

#[cfg(not(unix))]
fn spawn_git(cmd: &mut Command) -> std::io::Result<GitProcess> {
    cmd.group_spawn()
}

#[cfg(unix)]
fn take_stderr(child: &mut GitProcess) -> Option<std::process::ChildStderr> {
    child.stderr.take()
}

#[cfg(not(unix))]
fn take_stderr(child: &mut GitProcess) -> Option<std::process::ChildStderr> {
    child.inner().stderr.take()
}

#[cfg(unix)]
fn kill_git(child: &mut GitProcess) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: plain syscall; `setsid` made git's pid its process group id.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_git(child: &mut GitProcess) {
    let _ = child.kill();
}

/// The ssh command for a clone: the person's own one (`GIT_SSH_COMMAND`, else
/// `core.sshCommand`, else plain `ssh`) with `-o BatchMode=yes`, so ssh fails instead of asking
/// for a password or passphrase. `None` keeps `GIT_SSH` (a program, which takes no options).
#[cfg(unix)]
pub fn batch_ssh_command(
    env_command: Option<&str>,
    git_ssh: bool,
    configured: Option<&str>,
) -> Option<String> {
    let base = match (
        env_command.map(str::trim).filter(|c| !c.is_empty()),
        git_ssh,
    ) {
        (Some(c), _) => c.to_owned(),
        (None, true) => return None,
        (None, false) => configured
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .unwrap_or("ssh")
            .to_owned(),
    };
    Some(if base.contains("BatchMode") {
        base
    } else {
        format!("{base} -o BatchMode=yes")
    })
}

#[cfg(unix)]
fn with_ssh_batch_mode(git: &Path, root: &Path, env: &[(String, String)]) -> Vec<(String, String)> {
    let get = |key: &str| {
        env.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    };
    let configured = if get("GIT_SSH_COMMAND").is_none() && get("GIT_SSH").is_none() {
        let mut cmd = git_command(
            git,
            env,
            &["config".into(), "--get".into(), "core.sshCommand".into()],
        );
        cmd.current_dir(root);
        crate::connectors::run_command_with_timeout(&mut cmd, std::time::Duration::from_secs(5))
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        None
    };
    let mut env = env.to_vec();
    if let Some(command) = batch_ssh_command(
        get("GIT_SSH_COMMAND"),
        get("GIT_SSH").is_some(),
        configured.as_deref(),
    ) {
        env.retain(|(k, _)| k != "GIT_SSH_COMMAND");
        env.push(("GIT_SSH_COMMAND".to_owned(), command));
    }
    env
}

#[cfg(not(unix))]
fn with_ssh_batch_mode(
    _git: &Path,
    _root: &Path,
    env: &[(String, String)],
) -> Vec<(String, String)> {
    // No console is attached (CREATE_NO_WINDOW), so ssh has nowhere to ask.
    env.to_vec()
}

/// Running clones by request id, so Cancel can stop one.
#[derive(Default)]
pub struct CloneJobs {
    jobs: Mutex<HashMap<String, Arc<CloneJob>>>,
}

#[derive(Default)]
pub struct CloneJob {
    child: Mutex<Option<GitProcess>>,
    cancelled: std::sync::atomic::AtomicBool,
}

impl CloneJob {
    /// Stops git and everything it started (ssh, remote helpers).
    pub fn cancel(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.kill();
    }

    fn kill(&self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(child) = guard.as_mut() {
                kill_git(child);
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// How long a clone may run in all, and without printing anything.
#[derive(Debug, Clone, Copy)]
pub struct CloneLimits {
    pub deadline: std::time::Duration,
    pub stall: std::time::Duration,
}

impl Default for CloneLimits {
    fn default() -> Self {
        Self {
            deadline: CLONE_DEADLINE,
            stall: CLONE_STALL,
        }
    }
}

fn request_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_REQUEST_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Reads git's progress output: each line goes to `progress` (when it is a step) and to the
/// kept tail; `touch` marks activity for the stall timer.
fn read_progress(
    mut pipe: impl Read,
    touch: impl Fn(),
    progress: &mut impl FnMut(ClonePhase, Option<u8>),
) -> String {
    let mut tail = String::new();
    let mut buf = [0u8; 4096];
    let mut line = Vec::new();
    let mut last: Option<(ClonePhase, Option<u8>)> = None;
    let mut end_line = |line: &mut Vec<u8>, tail: &mut String| {
        let text = String::from_utf8_lossy(line).into_owned();
        if let Some(step) = parse_progress(&text) {
            if last != Some(step) {
                progress(step.0, step.1);
                last = Some(step);
            }
        }
        tail.push_str(&text);
        tail.push('\n');
        if tail.len() > STDERR_TAIL {
            let cut = tail.len() - STDERR_TAIL;
            let cut = (cut..tail.len())
                .find(|i| tail.is_char_boundary(*i))
                .unwrap_or(tail.len());
            tail.drain(..cut);
        }
        line.clear();
    };
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        touch();
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' {
                end_line(&mut line, &mut tail);
            } else if line.len() < 1024 {
                line.push(b);
            }
        }
    }
    // The last line often has no newline (`fatal: …`).
    if !line.is_empty() {
        end_line(&mut line, &mut tail);
    }
    tail
}

/// Clones `url` into a new folder `root/<name>`. `progress` gets each phase. git is stopped
/// when it runs past `limits`; the folder is removed again when git fails, times out or the
/// clone is cancelled.
#[allow(clippy::too_many_arguments)]
pub fn clone_project(
    git: &Path,
    env: &[(String, String)],
    root: &Path,
    tamma_home: Option<&Path>,
    url: &GitUrl,
    job: &CloneJob,
    limits: CloneLimits,
    mut progress: impl FnMut(ClonePhase, Option<u8>),
) -> Result<PathBuf, CommandError> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    if job.is_cancelled() {
        return Err(cancelled());
    }
    let dest = reserve(root, url.name(), tamma_home)?;
    let fail = |e: CommandError| {
        let _ = std::fs::remove_dir_all(&dest);
        Err(e)
    };
    let env = with_ssh_batch_mode(git, root, env);
    let mut cmd = git_command(
        git,
        &env,
        &[
            "clone".into(),
            "--progress".into(),
            "--template=".into(),
            "--no-recurse-submodules".into(),
            "--".into(),
            url.as_str().to_owned(),
            dest.to_string_lossy().into_owned(),
        ],
    );
    cmd.current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    progress(ClonePhase::Connecting, None);
    let Ok(mut child) = spawn_git(&mut cmd) else {
        return fail(err(
            "GIT.NOT_FOUND",
            "Tamma couldn't start git on this computer",
        ));
    };
    let stderr = take_stderr(&mut child);
    *job.child.lock().unwrap_or_else(|p| p.into_inner()) = Some(child);
    // Cancel may have come before git was stored.
    if job.is_cancelled() {
        job.cancel();
    }

    let start = std::time::Instant::now();
    let since_start = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let last_output = AtomicU64::new(0);
    let finished = AtomicBool::new(false);
    let expired = AtomicBool::new(false);
    let status = std::thread::scope(|scope| {
        // The watchdog: stops git past the deadline or after a silent stall.
        scope.spawn(|| {
            let stall = u64::try_from(limits.stall.as_millis()).unwrap_or(u64::MAX);
            let deadline = u64::try_from(limits.deadline.as_millis()).unwrap_or(u64::MAX);
            while !finished.load(Ordering::SeqCst) {
                let now = since_start();
                if now > deadline || now.saturating_sub(last_output.load(Ordering::SeqCst)) > stall
                {
                    expired.store(true, Ordering::SeqCst);
                    job.kill();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        let tail = stderr.map_or_else(String::new, |pipe| {
            read_progress(
                pipe,
                || last_output.store(since_start(), Ordering::SeqCst),
                &mut progress,
            )
        });
        // Wait without holding the lock, so Cancel and the watchdog can still stop git.
        let status = loop {
            let polled = {
                let mut guard = job.child.lock().unwrap_or_else(|p| p.into_inner());
                guard.as_mut().map(GitProcess::try_wait)
            };
            match polled {
                Some(Ok(Some(status))) => break Some(status),
                Some(Ok(None)) => std::thread::sleep(std::time::Duration::from_millis(50)),
                _ => break None,
            }
        };
        finished.store(true, Ordering::SeqCst);
        (status, tail)
    });
    *job.child.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let (status, tail) = status;
    if job.is_cancelled() {
        return fail(cancelled());
    }
    if expired.load(Ordering::SeqCst) {
        return fail(timed_out());
    }
    match status {
        Some(s) if s.success() => Ok(dest.clone()),
        _ => fail(classify_failure(&tail)),
    }
}

/// Clones a Git URL (pasted, or a connected host's repository) into the projects root.
/// Progress arrives as `shell.clone_progress` events with this request id.
#[tauri::command]
pub async fn project_clone(
    app: tauri::AppHandle,
    jobs: State<'_, CloneJobs>,
    url: String,
    request_id: String,
) -> Result<ProjectTarget, CommandError> {
    if !request_id_ok(&request_id) {
        return Err(err(
            "PROJECT.REQUEST_INVALID",
            "That clone request isn't valid",
        ));
    }
    let url = validate_git_url(&url)?;
    let root = current_root(&app)?.path;
    let data = data_folder(&user_home(&app)?);
    let job = Arc::new(CloneJob::default());
    {
        let mut map = jobs.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if map.contains_key(&request_id) {
            return Err(err(
                "PROJECT.REQUEST_INVALID",
                "That clone is already running",
            ));
        }
        map.insert(request_id.clone(), job.clone());
    }
    let emit_app = app.clone();
    let id = request_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let env = git_env();
        let git = find_git(&root, &env)?;
        clone_project(
            &git,
            &env,
            &root,
            data.as_deref(),
            &url,
            &job,
            CloneLimits::default(),
            |phase, percent| {
                ipc::emit(
                    &emit_app,
                    &ShellEvent::CloneProgress {
                        request_id: id.clone(),
                        phase,
                        percent,
                    },
                );
            },
        )
        .map(|path| ProjectTarget { path })
    })
    .await
    .unwrap_or_else(|_| {
        Err(err(
            "GIT.CLONE_FAILED",
            "git couldn't clone that repository",
        ))
    });
    jobs.jobs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&request_id);
    result
}

/// Cancels a running clone. `false` when none is running with that id.
#[tauri::command]
pub fn project_clone_cancel(jobs: State<'_, CloneJobs>, request_id: String) -> bool {
    let job = jobs
        .jobs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&request_id)
        .cloned();
    job.map(|j| j.cancel()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary folder whose name isn't hidden (`tempdir()` names start with `.tmp`).
    pub(super) fn tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("tamma-test")
            .tempdir()
            .unwrap()
    }

    #[test]
    fn names_are_one_plain_folder_name() {
        assert_eq!(validate_name("  shop-utils ").unwrap(), "shop-utils");
        assert_eq!(validate_name("My App 2").unwrap(), "My App 2");
        assert_eq!(validate_name("app.v2").unwrap(), "app.v2");
        assert_eq!(validate_name("مشروعي").unwrap(), "مشروعي");
        let cases = [
            ("", "PROJECT.NAME_EMPTY"),
            ("   ", "PROJECT.NAME_EMPTY"),
            ("a/b", "PROJECT.NAME_SEPARATOR"),
            ("a\\b", "PROJECT.NAME_SEPARATOR"),
            ("/abs", "PROJECT.NAME_SEPARATOR"),
            ("..", "PROJECT.NAME_DOTS"),
            (".", "PROJECT.NAME_DOTS"),
            ("a..b", "PROJECT.NAME_DOTS"),
            ("CON", "PROJECT.NAME_RESERVED"),
            ("nul", "PROJECT.NAME_RESERVED"),
            ("Com1", "PROJECT.NAME_RESERVED"),
            ("lpt9.txt", "PROJECT.NAME_RESERVED"),
            ("aux.tar.gz", "PROJECT.NAME_RESERVED"),
            (".hidden", "PROJECT.NAME_INVALID"),
            ("-rf", "PROJECT.NAME_INVALID"),
            ("trailing.", "PROJECT.NAME_INVALID"),
            ("what?", "PROJECT.NAME_INVALID"),
            ("a:b", "PROJECT.NAME_INVALID"),
            ("tab\tname", "PROJECT.NAME_INVALID"),
        ];
        for (raw, code) in cases {
            assert_eq!(validate_name(raw).unwrap_err().code, code, "{raw:?}");
        }
        assert!(validate_name(&"a".repeat(MAX_NAME + 1)).is_err());
        assert!(validate_name("console").is_ok());
        assert!(validate_name("com10").is_ok());
    }

    #[test]
    fn https_and_ssh_urls_are_accepted_and_named() {
        for (raw, name) in [
            ("https://github.com/owner/repo.git", "repo"),
            ("https://github.com/owner/repo", "repo"),
            ("  https://gitlab.com/group/sub/proj.git/  ", "proj"),
            ("HTTPS://example.com:8443/a/b.git", "b"),
            ("ssh://git@github.com/owner/repo.git", "repo"),
            ("ssh://git@host.example:2222/owner/repo", "repo"),
            ("ssh://git@Host.Example/owner/repo", "repo"),
            ("git@github.com:owner/repo.git", "repo"),
            ("github.com:owner/repo", "repo"),
        ] {
            let url = validate_git_url(raw).unwrap_or_else(|e| panic!("{raw:?}: {e:?}"));
            assert_eq!(url.name(), name, "{raw:?}");
            // git gets the parsed URL (scheme and host in lower case); scp-style is kept as typed.
            if raw.contains("://") {
                assert_eq!(url.as_str(), url::Url::parse(raw.trim()).unwrap().as_str());
            } else {
                assert_eq!(url.as_str(), raw.trim());
            }
        }
    }

    #[test]
    fn other_transports_local_paths_and_option_injection_are_refused() {
        let cases = [
            ("", "PROJECT.URL_EMPTY"),
            ("file:///etc/repo", "PROJECT.URL_TRANSPORT"),
            ("http://example.com/a/b.git", "PROJECT.URL_TRANSPORT"),
            ("git://example.com/a/b.git", "PROJECT.URL_TRANSPORT"),
            ("ftp://example.com/a/b.git", "PROJECT.URL_TRANSPORT"),
            ("ext::sh -c touch% /tmp/pwned", "PROJECT.URL_INVALID"),
            ("ext::ssh%20host", "PROJECT.URL_TRANSPORT"),
            ("fd::17", "PROJECT.URL_TRANSPORT"),
            ("http::example.com/a", "PROJECT.URL_TRANSPORT"),
            ("-uhttps://x/y", "PROJECT.URL_INVALID"),
            ("--upload-pack=touch /tmp/x", "PROJECT.URL_INVALID"),
            ("ssh://-oProxyCommand=evil/x/y", "PROJECT.URL_INVALID"),
            ("ssh://-oProxyCommand=evil@host/x/y", "PROJECT.URL_INVALID"),
            ("-oProxyCommand=evil:repo", "PROJECT.URL_INVALID"),
            ("git@-evil:repo", "PROJECT.URL_INVALID"),
            ("host:-repo", "PROJECT.URL_INVALID"),
            ("/home/dev/repo", "PROJECT.URL_LOCAL"),
            ("./repo", "PROJECT.URL_LOCAL"),
            ("../repo", "PROJECT.URL_LOCAL"),
            ("~/repo", "PROJECT.URL_LOCAL"),
            ("C:\\code\\repo", "PROJECT.URL_LOCAL"),
            ("\\\\server\\share\\repo", "PROJECT.URL_LOCAL"),
            // A backslash is a separator to URL parsers but not to git: the token would
            // become a user name and the host would really be evil.invalid.
            (
                "https://ghp_secret123\\@github.com/o/r.git",
                "PROJECT.URL_INVALID",
            ),
            (
                "https://user:1234\\@evil.invalid/o/r.git",
                "PROJECT.URL_INVALID",
            ),
            (
                "https://github.com\\@evil.invalid/o/r.git",
                "PROJECT.URL_INVALID",
            ),
            ("https://github.com/o\\r.git", "PROJECT.URL_INVALID"),
            ("git@github.com:o\\r.git", "PROJECT.URL_INVALID"),
            // No @ at all in an https authority, and no other script in the authority.
            (
                "https://github.com@evil.invalid/o/r.git",
                "PROJECT.URL_CREDENTIALS",
            ),
            ("https://gіthub.com/o/r.git", "PROJECT.URL_INVALID"),
            ("ssh://a@b@host/o/r.git", "PROJECT.URL_INVALID"),
            ("ssh://user:pw@host/o/r.git", "PROJECT.URL_CREDENTIALS"),
            ("C:/code/repo", "PROJECT.URL_LOCAL"),
            ("repo", "PROJECT.URL_LOCAL"),
            (
                "https://user:tok@github.com/o/r.git",
                "PROJECT.URL_CREDENTIALS",
            ),
            ("https://tok@github.com/o/r.git", "PROJECT.URL_CREDENTIALS"),
            ("https://github.com/o/r.git?x=1", "PROJECT.URL_INVALID"),
            ("https://github.com/", "PROJECT.URL_INVALID"),
            ("https://github.com/o/../..", "PROJECT.URL_INVALID"),
            ("https://github.com/o/r\n.git", "PROJECT.URL_INVALID"),
            ("https://github.com/o/..git", "PROJECT.URL_NAME"),
            ("https://github.com/o/CON.git", "PROJECT.URL_NAME"),
            ("https://github.com/o/.git", "PROJECT.URL_NAME"),
        ];
        for (raw, code) in cases {
            let e = validate_git_url(raw).unwrap_err();
            assert_eq!(e.code, code, "{raw:?}");
            assert!(raw.is_empty() || !e.message.contains(raw), "{raw:?}");
        }
        assert_eq!(
            format!("{:?}", validate_git_url("https://github.com/o/r").unwrap()),
            "GitUrl([REDACTED])"
        );
    }

    #[test]
    fn the_three_backslash_payloads_never_reach_git_as_typed() {
        for raw in [
            "https://ghp_secret123\\@github.com/o/r.git",
            "https://user:1234\\@evil.invalid/o/r.git",
            "https://github.com\\@evil.invalid/o/r.git",
        ] {
            let e = validate_git_url(raw).unwrap_err();
            assert_eq!(e.code, "PROJECT.URL_INVALID", "{raw}");
            assert!(!e.message.contains("secret") && !e.message.contains("evil"));
        }
        // What git does get is the normalised URL.
        let ok = validate_git_url("HTTPS://GitHub.com/o/r.git").unwrap();
        assert_eq!(ok.as_str(), "https://github.com/o/r.git");
    }

    #[test]
    fn the_projects_root_is_a_visible_folder_outside_tamma_data() {
        let dir = tmp();
        let home = dir.path();
        let data = home.join(".tamma");
        assert!(validate_root(&home.join("Projects"), Some(&data)).is_ok());
        assert!(validate_root(&home.join("code").join("work"), Some(&data)).is_ok());
        for bad in [
            data.join("projects"),
            home.join(".claude-work"),
            home.join(".t3").join("x"),
            home.join("a").join("..").join("b"),
            PathBuf::from("relative/root"),
        ] {
            assert_eq!(
                validate_root(&bad, Some(&data)).unwrap_err().code,
                "PROJECT.ROOT_INVALID",
                "{bad:?}"
            );
        }
        // A custom TAMMA_HOME that isn't hidden is refused too.
        let custom = home.join("tamma-data");
        assert!(validate_root(&custom.join("p"), Some(&custom)).is_err());
        // A file is not a folder.
        let file = home.join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(validate_root(&file, None).is_err());
        #[cfg(unix)]
        assert!(validate_root(Path::new("/"), None).is_err());
    }

    #[test]
    fn a_saved_root_falls_back_to_the_default_when_missing_or_invalid() {
        let home = Path::new(if cfg!(windows) {
            "C:\\Users\\dev"
        } else {
            "/home/dev"
        });
        let data = home.join(".tamma");
        assert_eq!(
            read_root(None, home, Some(&data)),
            ProjectsRoot {
                path: home.join("Projects"),
                is_default: true
            }
        );
        let custom = home.join("code");
        let saved = custom.to_string_lossy().into_owned();
        assert_eq!(
            read_root(Some(&saved), home, Some(&data)),
            ProjectsRoot {
                path: custom,
                is_default: false
            }
        );
        let hidden = data.join("x").to_string_lossy().into_owned();
        assert!(read_root(Some(&hidden), home, Some(&data)).is_default);
        assert!(read_root(Some("  "), home, Some(&data)).is_default);
    }

    #[test]
    fn an_existing_folder_or_file_is_never_reused() {
        let dir = tmp();
        let root = dir.path().join("Projects");
        // The root is made when it doesn't exist yet.
        let made = reserve(&root, "app", None).unwrap();
        assert!(made.is_dir());
        assert_eq!(
            destination(&root, "app").unwrap_err().code,
            "PROJECT.EXISTS"
        );
        assert_eq!(
            reserve(&root, "app", None).unwrap_err().code,
            "PROJECT.EXISTS"
        );
        std::fs::write(root.join("notes"), b"x").unwrap();
        assert_eq!(
            reserve(&root, "notes", None).unwrap_err().code,
            "PROJECT.EXISTS"
        );
        assert_eq!(destination(&root, "fresh").unwrap(), root.join("fresh"));
    }

    #[test]
    fn progress_lines_become_phases_without_text() {
        assert_eq!(
            parse_progress("Cloning into '/home/dev/Projects/repo'..."),
            Some((ClonePhase::Connecting, None))
        );
        assert_eq!(
            parse_progress("remote: Enumerating objects: 120, done."),
            Some((ClonePhase::Counting, None))
        );
        assert_eq!(
            parse_progress("remote: Compressing objects:  40% (4/10)"),
            Some((ClonePhase::Compressing, Some(40)))
        );
        assert_eq!(
            parse_progress("Receiving objects:  45% (54/120), 1.2 MiB | 2.0 MiB/s"),
            Some((ClonePhase::Receiving, Some(45)))
        );
        assert_eq!(
            parse_progress("Resolving deltas: 100% (30/30), done."),
            Some((ClonePhase::Resolving, Some(100)))
        );
        assert_eq!(
            parse_progress("Updating files:  12% (1/8)"),
            Some((ClonePhase::Checkout, Some(12)))
        );
        assert_eq!(parse_progress("fatal: repository not found"), None);
    }

    #[test]
    fn a_403_counts_as_sign_in_only_as_an_http_status() {
        assert_eq!(
            classify_failure("fatal: unable to access 'x': The requested URL returned error: 403")
                .code,
            "GIT.AUTH"
        );
        assert_eq!(
            classify_failure("remote: HTTP 403 Forbidden").code,
            "GIT.AUTH"
        );
        assert_eq!(
            classify_failure("fatal: repository 'https://h/o/r4031.git/' not found").code,
            "GIT.REPO_NOT_FOUND"
        );
    }

    #[test]
    fn the_last_line_without_a_newline_is_kept() {
        let mut steps = Vec::new();
        let tail = read_progress(
            &b"Receiving objects:  10% (1/10)\rfatal: Authentication failed"[..],
            || {},
            &mut |p, n| steps.push((p, n)),
        );
        assert_eq!(steps, [(ClonePhase::Receiving, Some(10))]);
        assert_eq!(classify_failure(&tail).code, "GIT.AUTH");
    }

    #[cfg(unix)]
    #[test]
    fn ssh_runs_in_batch_mode_without_replacing_the_persons_command() {
        assert_eq!(
            batch_ssh_command(None, false, None).as_deref(),
            Some("ssh -o BatchMode=yes")
        );
        assert_eq!(
            batch_ssh_command(None, false, Some("ssh -i ~/.ssh/work")).as_deref(),
            Some("ssh -i ~/.ssh/work -o BatchMode=yes")
        );
        assert_eq!(
            batch_ssh_command(Some("ssh -F cfg"), false, Some("ignored")).as_deref(),
            Some("ssh -F cfg -o BatchMode=yes")
        );
        assert_eq!(
            batch_ssh_command(Some("ssh -o BatchMode=yes"), false, None).as_deref(),
            Some("ssh -o BatchMode=yes")
        );
        // GIT_SSH names a program that takes no options: left alone.
        assert_eq!(batch_ssh_command(None, true, None), None);
    }

    #[test]
    fn failures_are_codes_that_never_repeat_git_output() {
        let url = "https://github.com/secret-owner/secret-repo.git";
        let cases = [
            (format!("fatal: Authentication failed for '{url}'"), "GIT.AUTH"),
            (
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
                    .to_owned(),
                "GIT.AUTH",
            ),
            ("git@github.com: Permission denied (publickey).".to_owned(), "GIT.AUTH"),
            ("remote: Repository not found.".to_owned(), "GIT.REPO_NOT_FOUND"),
            (
                format!("fatal: unable to access '{url}': Could not resolve host: github.com"),
                "GIT.NETWORK",
            ),
            ("something else".to_owned(), "GIT.CLONE_FAILED"),
        ];
        for (stderr, code) in cases {
            let e = classify_failure(&stderr);
            assert_eq!(e.code, code, "{stderr}");
            assert!(!e.message.contains("secret"));
        }
    }

    #[test]
    fn request_ids_are_short_tokens() {
        assert!(request_id_ok("0193b7a4-8c1e-7f00-a000-000000000001"));
        assert!(!request_id_ok(""));
        assert!(!request_id_ok("../x"));
        assert!(!request_id_ok(&"a".repeat(MAX_REQUEST_ID + 1)));
    }

    #[test]
    fn git_runs_without_prompts_hooks_or_another_repo() {
        let env = harden_git_env(vec![
            ("GIT_DIR".into(), "/elsewhere".into()),
            ("GIT_ASKPASS".into(), "/bin/askpass".into()),
            ("GIT_TERMINAL_PROMPT".into(), "1".into()),
            ("GIT_CONFIG_KEY_0".into(), "core.hooksPath".into()),
            ("PATH".into(), "/usr/bin".into()),
        ]);
        let get = |k: &str| {
            env.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("GIT_TERMINAL_PROMPT"), Some("0"));
        assert_eq!(get("GCM_INTERACTIVE"), Some("never"));
        assert_eq!(get("SSH_ASKPASS_REQUIRE"), Some("never"));
        assert_eq!(get("GIT_DIR"), None);
        assert_eq!(get("GIT_ASKPASS"), None);
        assert_eq!(get("GIT_CONFIG_KEY_0"), None);
        assert_eq!(get("PATH"), Some("/usr/bin"));
        assert_eq!(
            env.iter()
                .filter(|(k, _)| k == "GIT_TERMINAL_PROMPT")
                .count(),
            1
        );
        let args = git_base_args();
        assert!(args.contains(&format!("core.hooksPath={NULL_HOOKS}")));
        for never in [
            "protocol.allow=never",
            "protocol.file.allow=never",
            "protocol.ext.allow=never",
            "protocol.fd.allow=never",
        ] {
            assert!(args.contains(&never.to_owned()), "{never}");
        }
        // An inherited GIT_ALLOW_PROTOCOL is replaced: it outranks every protocol setting.
        let env = harden_git_env(vec![("GIT_ALLOW_PROTOCOL".into(), "file:ext".into())]);
        let allowed: Vec<_> = env
            .iter()
            .filter(|(k, _)| k == "GIT_ALLOW_PROTOCOL")
            .collect();
        assert_eq!(
            allowed,
            [&("GIT_ALLOW_PROTOCOL".to_owned(), "https:ssh".to_owned())]
        );
    }

    #[cfg(unix)]
    mod with_git {
        use super::super::*;
        use super::tmp;
        use std::os::unix::fs::PermissionsExt;

        fn real_git() -> Option<(PathBuf, Vec<(String, String)>)> {
            let env = git_env();
            resolve_git(&env, &[]).map(|g| (g, env))
        }

        #[test]
        fn git_is_never_taken_from_excluded_or_anyone_writable_folders() {
            let dir = tmp();
            let planted = dir.path().join("bin");
            std::fs::create_dir_all(&planted).unwrap();
            let fake = planted.join("git");
            std::fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let env = vec![
                ("PATH".to_owned(), planted.to_string_lossy().into_owned()),
                ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
            ];
            // Found when nothing excludes it ...
            let found = resolve_git(&env, &[]);
            assert!(found.is_some());
            // ... never from the projects root or Tamma's data folder ...
            if found.as_deref() == Some(fake.as_path()) {
                assert_eq!(resolve_git(&env, &[dir.path().to_path_buf()]), None);
            }
            // ... and never from a folder anyone can write to (a fresh folder: the tool lookup
            // caches what it read about each folder for a few seconds).
            let open = dir.path().join("open");
            std::fs::create_dir_all(&open).unwrap();
            let planted_open = open.join("git");
            std::fs::copy(&fake, &planted_open).unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
            let env = vec![
                ("PATH".to_owned(), open.to_string_lossy().into_owned()),
                ("HOME".to_owned(), dir.path().to_string_lossy().into_owned()),
            ];
            assert_ne!(
                resolve_git(&env, &[]).as_deref(),
                Some(planted_open.as_path())
            );
        }

        #[test]
        fn new_project_makes_a_repository_and_refuses_an_existing_folder() {
            let Some((git, env)) = real_git() else { return };
            let dir = tmp();
            let root = dir.path().join("Projects");
            let path = create_project(&git, &env, &root, None, "shop").unwrap();
            assert_eq!(path, root.join("shop"));
            assert!(path.join(".git").is_dir());
            // No hooks were copied from a template.
            assert!(!path.join(".git").join("hooks").exists());
            let e = create_project(&git, &env, &root, None, "shop").unwrap_err();
            assert_eq!(e.code, "PROJECT.EXISTS");
            assert_eq!(
                create_project(&git, &env, &root, None, "../x")
                    .unwrap_err()
                    .code,
                "PROJECT.NAME_SEPARATOR"
            );
        }

        #[test]
        fn a_failed_clone_leaves_nothing_behind() {
            let Some((git, env)) = real_git() else { return };
            let dir = tmp();
            let root = dir.path().join("Projects");
            let url = validate_git_url("ssh://git@localhost.invalid/owner/repo.git").unwrap();
            let job = CloneJob::default();
            let mut phases = Vec::new();
            let e = clone_project(
                &git,
                &env,
                &root,
                None,
                &url,
                &job,
                CloneLimits::default(),
                |p, _| phases.push(p),
            )
            .unwrap_err();
            assert!(e.code.starts_with("GIT."), "{e:?}");
            assert!(!root.join("repo").exists());
            assert_eq!(phases.first(), Some(&ClonePhase::Connecting));
        }

        #[test]
        fn a_cancelled_clone_leaves_nothing_behind() {
            let Some((git, env)) = real_git() else { return };
            let dir = tmp();
            let root = dir.path().join("Projects");
            let url = validate_git_url("https://example.invalid/owner/repo.git").unwrap();
            let job = CloneJob::default();
            job.cancel();
            let e = clone_project(
                &git,
                &env,
                &root,
                None,
                &url,
                &job,
                CloneLimits::default(),
                |_, _| {},
            )
            .unwrap_err();
            assert_eq!(e.code, "GIT.CLONE_CANCELLED");
            assert!(!root.join("repo").exists());
        }

        #[test]
        fn a_projects_root_linked_to_a_hidden_folder_or_the_top_is_refused() {
            let dir = tmp();
            let home = dir.path();
            let ssh = home.join(".ssh");
            std::fs::create_dir_all(&ssh).unwrap();
            let link = home.join("Projects");
            std::os::unix::fs::symlink(&ssh, &link).unwrap();
            assert_eq!(
                validate_root(&link, None).unwrap_err().code,
                "PROJECT.ROOT_INVALID"
            );
            let top = home.join("Everything");
            std::os::unix::fs::symlink("/", &top).unwrap();
            assert_eq!(
                validate_root(&top, None).unwrap_err().code,
                "PROJECT.ROOT_INVALID"
            );
            // A link into Tamma's data folder, with a part that doesn't exist yet.
            let data = home.join("tamma-data");
            std::fs::create_dir_all(&data).unwrap();
            let into = home.join("Code");
            std::os::unix::fs::symlink(&data, &into).unwrap();
            assert!(validate_root(&into.join("later"), Some(&data)).is_err());
            // Nothing was made through the link.
            assert_eq!(
                reserve(&link, "app", None).unwrap_err().code,
                "PROJECT.ROOT_INVALID"
            );
            assert!(!ssh.join("app").exists());
            // A link to a normal folder is fine.
            let real = home.join("work");
            std::fs::create_dir_all(&real).unwrap();
            let ok = home.join("Mine");
            std::os::unix::fs::symlink(&real, &ok).unwrap();
            assert!(reserve(&ok, "app", None).is_ok());
            assert!(real.join("app").is_dir());
        }

        #[test]
        fn git_init_never_runs_inside_a_root_swapped_for_a_link() {
            let Some((git, env)) = real_git() else { return };
            let dir = tmp();
            let ssh = dir.path().join(".ssh");
            std::fs::create_dir_all(&ssh).unwrap();
            let root = dir.path().join("Projects");
            std::os::unix::fs::symlink(&ssh, &root).unwrap();
            let e = create_project(&git, &env, &root, None, "app").unwrap_err();
            assert_eq!(e.code, "PROJECT.ROOT_INVALID");
            assert_eq!(std::fs::read_dir(&ssh).unwrap().count(), 0);
        }

        /// A git that prints nothing and never finishes.
        fn silent_git(dir: &Path) -> PathBuf {
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let fake = bin.join("git");
            std::fs::write(&fake, "#!/bin/sh\nsleep 30\n").unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            fake
        }

        #[test]
        fn a_stalled_clone_is_stopped_and_leaves_nothing_behind() {
            let dir = tmp();
            let git = silent_git(dir.path());
            let root = dir.path().join("Projects");
            let url = validate_git_url("https://example.invalid/owner/repo.git").unwrap();
            let job = CloneJob::default();
            let limits = CloneLimits {
                deadline: std::time::Duration::from_secs(60),
                stall: std::time::Duration::from_millis(300),
            };
            let started = std::time::Instant::now();
            let env = vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("GIT_SSH".to_owned(), "x".to_owned()),
            ];
            let e =
                clone_project(&git, &env, &root, None, &url, &job, limits, |_, _| {}).unwrap_err();
            assert_eq!(e.code, "GIT.CLONE_TIMEOUT");
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            assert!(!root.join("repo").exists());
        }

        #[test]
        fn a_clone_past_its_deadline_is_stopped() {
            let dir = tmp();
            let git = silent_git(dir.path());
            let root = dir.path().join("Projects");
            let url = validate_git_url("git@example.invalid:owner/repo.git").unwrap();
            let job = CloneJob::default();
            let limits = CloneLimits {
                deadline: std::time::Duration::from_millis(300),
                stall: std::time::Duration::from_secs(60),
            };
            let env = vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("GIT_SSH".to_owned(), "x".to_owned()),
            ];
            let e =
                clone_project(&git, &env, &root, None, &url, &job, limits, |_, _| {}).unwrap_err();
            assert_eq!(e.code, "GIT.CLONE_TIMEOUT");
            assert!(!root.join("repo").exists());
        }

        #[test]
        fn file_urls_stay_blocked_whatever_the_environment_or_gitconfig_allow() {
            let Some((git, _)) = real_git() else { return };
            let dir = tmp();
            // A local repository to try to clone with file://.
            let source = dir.path().join("source");
            std::fs::create_dir_all(&source).unwrap();
            let bare_ok = Command::new(&git)
                .args(["init", "--quiet", "--bare", "--template="])
                .arg(&source)
                .status()
                .unwrap()
                .success();
            assert!(bare_ok);
            // A temporary HOME and global gitconfig that allow every protocol; never the real one.
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let config = home.join("gitconfig");
            std::fs::write(
                &config,
                "[protocol \"file\"]\n\tallow = always\n[protocol]\n\tallow = always\n",
            )
            .unwrap();
            let inherited = vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("HOME".to_owned(), home.to_string_lossy().into_owned()),
                (
                    "GIT_CONFIG_GLOBAL".to_owned(),
                    config.to_string_lossy().into_owned(),
                ),
                ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
                ("GIT_ALLOW_PROTOCOL".to_owned(), "file:https:ssh".to_owned()),
            ];
            let env = harden_git_env(inherited);
            let dest = dir.path().join("copy");
            let mut cmd = git_command(
                &git,
                &env,
                &[
                    "clone".into(),
                    "--quiet".into(),
                    "--".into(),
                    format!("file://{}", source.display()),
                    dest.to_string_lossy().into_owned(),
                ],
            );
            let out = cmd.output().unwrap();
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("not allowed"), "{stderr}");
            assert!(!dest.join(".git").exists() && !dest.join("HEAD").exists());
        }
    }
}
