//! Where a person's command-line tools are when Tamma was started from the Dock or Finder.
//!
//! An app started from the GUI on macOS gets launchd's bare `PATH`
//! (`/usr/bin:/bin:/usr/sbin:/sbin`): no Homebrew, no `~/.local/bin` (where Claude Code's
//! installer puts `claude`), no npm, pnpm, Bun or Volta global folders and no nvm. Tamma then
//! can't find the coding tools, and the project checks it runs can't find `node` or `npm`.
//!
//! [`Resolver`] builds the `PATH` the daemon, and everything it starts, uses: the person's
//! login-shell `PATH` (with a timeout, keeping only that one value), then the `PATH` Tamma was
//! started with, then the fixed install folders ([`known_tool_dirs`]) that exist.
//! [`ToolPathCache`] keeps the latest one and reads it again when asked (Settings, the window
//! coming back to the front, a missing tool, a change in an install folder), at most every few
//! seconds, so a tool installed or moved later is found without restarting Tamma. Every entry is
//! absolute, and none is inside Tamma's data folder, a `node_modules` folder or a folder anyone
//! can write to ([`usable_entry`]): a program planted in a project or a worktree is never picked
//! up.
//!
//! On Windows the `PATH` Tamma was started with is Explorer's, from when the person signed in:
//! a tool whose installer added its folder to the user `Path` since (Claude Code's installer,
//! npm, WinGet, Scoop) is missing from it until they sign out. There the first part of the
//! merge is the live `PATH` from the registry instead of a login shell ([`registry_path`]: the
//! system `Path`, then the user's, with `%VARS%` expanded), read again on every refresh, and the
//! fixed folders are the Windows install folders ([`windows_tool_dirs`]).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long the login shell may take to print its `PATH`.
pub const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);

/// Output kept from the login shell; a `PATH` is far smaller.
#[cfg(unix)]
const SHELL_OUTPUT_LIMIT: u64 = 64 * 1024;

#[cfg(unix)]
const BEGIN: &str = "__TAMMA_PATH_BEGIN__";
#[cfg(unix)]
const END: &str = "__TAMMA_PATH_END__";

/// What reading the person's own `PATH` gave: from the login shell on macOS, from the registry
/// on Windows ([`Resolver::source`]). Never holds anything but the `PATH` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginShell {
    /// The shell printed its `PATH`.
    Found(String),
    /// Not read: `PATH` was not the bare GUI one, or this system doesn't need it.
    Skipped,
    /// The shell didn't finish within the timeout; it was stopped.
    TimedOut,
    /// No usable shell, it failed, or it printed no `PATH`. The reason holds no values.
    Failed(&'static str),
}

impl LoginShell {
    /// A short word for the log.
    pub fn outcome(&self) -> &'static str {
        match self {
            LoginShell::Found(_) => "found",
            LoginShell::Skipped => "skipped",
            LoginShell::TimedOut => "timed_out",
            LoginShell::Failed(_) => "failed",
        }
    }
}

/// The `PATH` built for this process, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPath {
    pub entries: Vec<PathBuf>,
    pub login_shell: LoginShell,
}

impl ToolPath {
    /// The entries joined as a `PATH` value.
    pub fn joined(&self) -> Option<String> {
        std::env::join_paths(&self.entries)
            .ok()
            .and_then(|s| s.into_string().ok())
    }
}

/// The fixed folders tools are installed in on macOS and Linux, in the order they are searched.
/// Only these, built from the home folder (and `NPM_CONFIG_PREFIX`, the person's npm global
/// folder): never a folder from a project. Includes nvm's default Node (`~/.nvm/alias/default`).
pub fn known_tool_dirs(home: Option<&Path>, npm_prefix: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(prefix) = npm_prefix.map(str::trim).filter(|p| !p.is_empty()) {
        dirs.push(PathBuf::from(prefix).join("bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    if let Some(home) = home {
        for rel in [
            ".local/bin",
            ".claude/local",
            ".npm-global/bin",
            if cfg!(target_os = "macos") {
                "Library/pnpm"
            } else {
                ".local/share/pnpm"
            },
            ".bun/bin",
            ".volta/bin",
            ".cargo/bin",
            ".opencode/bin",
            ".kimi-code/bin",
            ".nvm/current/bin",
        ] {
            dirs.push(home.join(rel));
        }
        if let Some(node) = nvm_default_bin(home) {
            dirs.push(node);
        }
    }
    dirs
}

/// The folders that make a Windows install-folder list ([`windows_tool_dirs`]), from the
/// environment: `%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%`, the npm prefix and nvm-windows'
/// `%NVM_SYMLINK%`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsFolders {
    pub user_profile: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub npm_prefix: Option<PathBuf>,
    pub nvm_symlink: Option<PathBuf>,
}

impl WindowsFolders {
    /// From variables looked up by name (empty values are unset).
    pub fn from_lookup(var: impl Fn(&str) -> Option<String>) -> Self {
        let get = |k: &str| {
            var(k)
                .map(|v| v.trim().trim_matches('"').to_owned())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        WindowsFolders {
            user_profile: get("USERPROFILE"),
            app_data: get("APPDATA"),
            local_app_data: get("LOCALAPPDATA"),
            npm_prefix: get("NPM_CONFIG_PREFIX"),
            nvm_symlink: get("NVM_SYMLINK"),
        }
    }
}

/// The fixed folders tools are installed in on Windows, in the order they are searched. Only
/// these, built from the person's own folders: never a folder from a project.
///
/// - `%USERPROFILE%\.local\bin`: Claude Code's native installer (`claude.exe`), which doesn't
///   add it to `PATH` itself.
/// - `%LOCALAPPDATA%\agy\bin`: Antigravity's `agy` installer (`agy.exe`).
/// - `%APPDATA%\npm`: npm's global folder (`claude.cmd`, `codex.cmd`, `gemini.cmd`), or the
///   npm prefix the person set.
/// - `%LOCALAPPDATA%\Microsoft\WinGet\Links`: WinGet's links (`claude.exe`, `codex.exe`,
///   `agy.exe` from their WinGet packages).
/// - `%USERPROFILE%\scoop\shims`: Scoop.
/// - `%LOCALAPPDATA%\pnpm` (and its `bin`, pnpm 11), `%USERPROFILE%\.bun\bin`,
///   `%LOCALAPPDATA%\Volta\bin` and `%NVM_SYMLINK%` (nvm-windows' active Node).
/// - Per-user installs under `%LOCALAPPDATA%\Programs`: Node, and Codex's installer
///   (`OpenAI\Codex\bin\codex.exe`).
/// - `%USERPROFILE%\.opencode\bin`, `%USERPROFILE%\.cargo\bin`.
pub fn windows_tool_dirs(folders: &WindowsFolders) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(prefix) = &folders.npm_prefix {
        // On Windows npm puts its shims in the prefix itself, not in `bin`.
        dirs.push(prefix.clone());
    }
    let home = folders.user_profile.as_deref();
    let local = folders.local_app_data.as_deref();
    if let Some(home) = home {
        dirs.push(home.join(".local").join("bin"));
    }
    if let Some(local) = local {
        dirs.push(local.join("agy").join("bin"));
    }
    if let Some(app_data) = &folders.app_data {
        dirs.push(app_data.join("npm"));
    }
    if let Some(local) = local {
        dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
    }
    if let Some(home) = home {
        dirs.push(home.join("scoop").join("shims"));
    }
    if let Some(local) = local {
        dirs.push(local.join("pnpm"));
        dirs.push(local.join("pnpm").join("bin"));
    }
    if let Some(home) = home {
        dirs.push(home.join(".bun").join("bin"));
    }
    if let Some(local) = local {
        dirs.push(local.join("Volta").join("bin"));
    }
    if let Some(nvm) = &folders.nvm_symlink {
        dirs.push(nvm.clone());
    }
    if let Some(local) = local {
        let programs = local.join("Programs");
        dirs.push(programs.join("nodejs"));
        dirs.push(programs.join("OpenAI").join("Codex").join("bin"));
        dirs.push(programs);
    }
    if let Some(home) = home {
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
    }
    dirs
}

/// The fixed install folders for an environment (`var` looks a variable up by name): the
/// Windows ones ([`windows_tool_dirs`]) when `is_windows`, else [`known_tool_dirs`]. The home
/// folder is `USERPROFILE` on Windows and `HOME` elsewhere, each falling back to the other.
pub fn install_dirs(var: &dyn Fn(&str) -> Option<String>, is_windows: bool) -> Vec<PathBuf> {
    let get = |k: &str| var(k).filter(|v| !v.trim().is_empty());
    let (first, second) = if is_windows {
        ("USERPROFILE", "HOME")
    } else {
        ("HOME", "USERPROFILE")
    };
    let home = get(first).or_else(|| get(second));
    if is_windows {
        return windows_tool_dirs(&WindowsFolders::from_lookup(|k| {
            if k == "USERPROFILE" {
                home.clone()
            } else {
                get(k)
            }
        }));
    }
    known_tool_dirs(
        home.as_deref().map(Path::new),
        get("NPM_CONFIG_PREFIX").as_deref(),
    )
}

/// What Tamma can start on Windows: programs and the batch files Rust runs through `cmd.exe`
/// with its arguments escaped. A PowerShell (`.ps1`), VBScript or JScript file in `PATHEXT` is
/// not: Windows itself only opens those, it doesn't run them.
pub const LAUNCHABLE_EXTS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The extensions from a `PATHEXT` value that Tamma can start ([`LAUNCHABLE_EXTS`]), in its
/// order, lowercase with a leading dot; any missing one is added after.
pub fn launchable_pathext(pathext: Option<&str>) -> Vec<String> {
    let raw = pathext
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    let mut exts: Vec<String> = Vec::new();
    for ext in raw
        .split(';')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| LAUNCHABLE_EXTS.contains(&s.as_str()))
    {
        if !exts.contains(&ext) {
            exts.push(ext);
        }
    }
    for fallback in [".exe", ".cmd", ".bat", ".com"] {
        if !exts.iter().any(|e| e == fallback) {
            exts.push(fallback.to_owned());
        }
    }
    exts
}

/// One environment variable as Windows keeps it in the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegValue {
    pub value: String,
    /// `REG_EXPAND_SZ`: `%VARS%` in it are expanded when it is read.
    pub expand: bool,
}

/// Which environment in the registry: the machine's or the person's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnvScope {
    /// `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`.
    System,
    /// `HKCU\Environment`.
    User,
}

/// Reads the environment Windows keeps in the registry. The daemon reads the real registry;
/// tests use their own, so nothing is ever written to the person's.
pub trait EnvRegistry: Send + Sync + std::fmt::Debug {
    /// The named variable (case is ignored), or `None` when it isn't set.
    fn get(&self, scope: EnvScope, name: &str) -> Option<RegValue>;
}

/// An environment held in memory: for tests, which must never write the person's registry.
#[derive(Debug, Default)]
pub struct MemoryRegistry {
    values: std::sync::Mutex<std::collections::HashMap<(EnvScope, String), RegValue>>,
}

impl MemoryRegistry {
    /// Sets `name` in `scope` (`expand`: stored as `REG_EXPAND_SZ`).
    pub fn set(&self, scope: EnvScope, name: &str, value: &str, expand: bool) {
        self.values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                (scope, name.to_ascii_lowercase()),
                RegValue {
                    value: value.to_owned(),
                    expand,
                },
            );
    }

    /// Removes `name` from `scope`.
    pub fn remove(&self, scope: EnvScope, name: &str) {
        self.values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(scope, name.to_ascii_lowercase()));
    }
}

impl EnvRegistry for MemoryRegistry {
    fn get(&self, scope: EnvScope, name: &str) -> Option<RegValue> {
        self.values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(scope, name.to_ascii_lowercase()))
            .cloned()
    }
}

/// Expands each `%NAME%` that `lookup` knows, as `ExpandEnvironmentStrings` does; an unknown
/// one is kept as written.
pub fn expand_env_strings(raw: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(len) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..len];
        match (!name.is_empty()).then(|| lookup(name)).flatten() {
            Some(value) => {
                out.push_str(&value);
                rest = &after[len + 1..];
            }
            None => {
                // The closing `%` may open the next name.
                out.push('%');
                out.push_str(name);
                rest = &after[len..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A variable as a program started now would see it: the person's, else the machine's (each
/// expanded once), else this process's.
pub fn registry_var(
    reg: &dyn EnvRegistry,
    name: &str,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    scoped_var(reg, name, &[EnvScope::User, EnvScope::System], process_env)
}

/// `name` from the first of `scopes` that sets it (expanded once), else this process's.
fn scoped_var(
    reg: &dyn EnvRegistry,
    name: &str,
    scopes: &[EnvScope],
    process_env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    scopes
        .iter()
        .find_map(|scope| reg.get(*scope, name))
        .map(|v| {
            if v.expand {
                expand_env_strings(&v.value, process_env)
            } else {
                v.value
            }
        })
        .or_else(|| process_env(name))
}

/// The `PATH` a program started now would get, as Windows builds it: the system `Path`, then
/// the user's, each with its `%VARS%` expanded in Windows' stages (the system `Path` with the
/// machine's variables, the user's with the person's then the machine's; then this process's;
/// `%PATH%` is this process's). A value with a NUL in it is ignored. `None` when neither is set.
pub fn registry_path(
    reg: &dyn EnvRegistry,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let expand_in = |scope: EnvScope, v: RegValue| {
        if !v.expand {
            return v.value;
        }
        let scopes: &[EnvScope] = match scope {
            EnvScope::System => &[EnvScope::System],
            EnvScope::User => &[EnvScope::User, EnvScope::System],
        };
        let lookup = |name: &str| {
            if name.eq_ignore_ascii_case("PATH") {
                process_env(name)
            } else {
                scoped_var(reg, name, scopes, process_env)
            }
        };
        expand_env_strings(&v.value, &lookup)
    };
    let parts: Vec<String> = [EnvScope::System, EnvScope::User]
        .into_iter()
        .filter_map(|scope| Some((scope, reg.get(scope, "Path")?)))
        .map(|(scope, v)| expand_in(scope, v))
        .filter(|v| !v.contains('\0'))
        .map(|v| v.trim().trim_matches(';').to_owned())
        .filter(|v| !v.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(";"))
}

/// The `bin` folder of nvm's default Node (`~/.nvm/alias/default`: `v22.1.0`, `22`, `lts/*`, …),
/// else the newest installed one. nvm keeps no `current` link unless asked to.
pub fn nvm_default_bin(home: &Path) -> Option<PathBuf> {
    let nvm = home.join(".nvm");
    let versions = nvm.join("versions").join("node");
    let mut installed: Vec<(Vec<u64>, String)> = std::fs::read_dir(&versions)
        .ok()?
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some((parse_version(&name)?, name))
        })
        .collect();
    installed.sort();
    let alias = read_alias(&nvm, "default").map(|a| {
        // `lts/iron` names another alias file; follow it once.
        if parse_version(&a).is_none() && a.contains('/') {
            read_alias(&nvm, &a).unwrap_or(a)
        } else {
            a
        }
    });
    let wanted = alias.as_deref().and_then(parse_version);
    let pick = wanted
        .and_then(|w| {
            installed
                .iter()
                .rev()
                .find(|(v, _)| v.starts_with(&w))
                .map(|(_, n)| n.clone())
        })
        .or_else(|| installed.last().map(|(_, n)| n.clone()))?;
    let bin = versions.join(pick).join("bin");
    bin.is_dir().then_some(bin)
}

/// `v22.1.0` / `22.1` / `22` as numbers; anything else is not a version.
fn parse_version(raw: &str) -> Option<Vec<u64>> {
    let digits = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let parts: Option<Vec<u64>> = digits.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty() && p.len() <= 3)
}

/// One nvm alias file: a short line naming a version or another alias.
fn read_alias(nvm: &Path, name: &str) -> Option<String> {
    let safe = !name.is_empty()
        && name.len() <= 64
        && name
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains('\\'));
    if !safe {
        return None;
    }
    use std::io::Read;
    let path = nvm.join("alias").join(name);
    // A plain file only: never a link (it could point at any file) or a pipe (it would block).
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
        return None;
    }
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = open.open(&path).ok()?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut raw = String::new();
    file.take(128).read_to_string(&mut raw).ok()?;
    let line = raw.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// Whether a `PATH` entry may be searched for tools: absolute, not under any of `excluded`
/// (Tamma's data folder with its worktrees), no `node_modules` folder (a project's own
/// programs), and not a folder anyone can write to (such as `/tmp`).
pub fn usable_entry(entry: &Path, excluded: &[PathBuf]) -> bool {
    if !entry.is_absolute()
        || in_node_modules(entry)
        || entry
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    let facts = folder_facts(entry);
    !facts.real.as_deref().is_some_and(in_node_modules)
        && !inside_any_with(entry, facts.real.as_deref(), excluded)
        && !facts.writable_by_others
}

/// How long what [`folder_facts`] found about a folder is reused. Every lookup and every
/// process Tamma starts checks each `PATH` folder; on Windows each check opens the folder
/// twice (its real path, its access list).
const FOLDER_FACTS_AGE: Duration = Duration::from_secs(10);

/// What the checks in [`usable_entry`] read from the file system about one folder.
#[derive(Debug, Clone)]
struct FolderFacts {
    real: Option<PathBuf>,
    writable_by_others: bool,
}

/// [`FolderFacts`] for `dir`, read again when older than [`FOLDER_FACTS_AGE`].
fn folder_facts(dir: &Path) -> FolderFacts {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<HashMap<PathBuf, (Instant, FolderFacts)>>> = Mutex::new(None);
    if let Some((at, facts)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|c| c.get(dir))
    {
        if at.elapsed() < FOLDER_FACTS_AGE {
            return facts.clone();
        }
    }
    // Read without the lock: a slow folder never holds up the others.
    let facts = FolderFacts {
        real: std::fs::canonicalize(dir).ok(),
        writable_by_others: anyone_can_write(dir),
    };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    if cache.len() >= 4096 {
        cache.retain(|_, (at, _)| at.elapsed() < FOLDER_FACTS_AGE);
        if cache.len() >= 4096 {
            cache.clear();
        }
    }
    cache.insert(dir.to_path_buf(), (Instant::now(), facts.clone()));
    facts
}

/// Whether `path` has a `node_modules` folder in it (case ignored: Windows and macOS ignore it).
fn in_node_modules(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(c, Component::Normal(n) if n.to_str().is_some_and(|n| n.eq_ignore_ascii_case("node_modules")))
    })
}

/// Whether another account on this computer could add a program to `dir` (it is world-writable,
/// or on Windows its access list lets Everyone, Users or Authenticated Users add files): such a
/// folder is never searched ([`usable_entry`]).
pub fn writable_by_others(dir: &Path) -> bool {
    folder_facts(dir).writable_by_others
}

/// Whether `path`, as written or with its links resolved, is inside one of `roots` (each also
/// taken as written and resolved): a link into a worktree counts as the worktree.
pub fn inside_any(path: &Path, roots: &[PathBuf]) -> bool {
    if roots.is_empty() {
        return false;
    }
    inside_any_with(path, std::fs::canonicalize(path).ok().as_deref(), roots)
}

/// [`inside_any`] with `path`'s real path already read (the roots' come from [`folder_facts`]).
fn inside_any_with(path: &Path, real: Option<&Path>, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        let real_root = folder_facts(root).real;
        [Some(path), real]
            .into_iter()
            .flatten()
            .any(|p| p.starts_with(root) || real_root.as_ref().is_some_and(|r| p.starts_with(r)))
    })
}

/// A program found by name may be run: neither it nor where its link points is inside the
/// folders no tool comes from (Tamma's data folder, with its worktrees).
pub fn usable_program(path: &Path) -> bool {
    !inside_any(path, &excluded_roots())
}

/// The folders no tool comes from, for this process (empty when no cache was installed).
pub fn excluded_roots() -> Vec<PathBuf> {
    global()
        .map(|c| c.resolver.excluded.clone())
        .unwrap_or_default()
}

/// Set in the environment of every process Tamma starts on Windows: `cmd.exe` (which runs a
/// `.cmd` shim) and `CreateProcess` then never look in the working folder (a worktree) for a
/// program named without a path, such as the bare `node` an npm shim falls back to.
pub const NO_CWD_EXE_SEARCH: &str = "NoDefaultCurrentDirectoryInExePath";

/// A `PATH` value for a process Tamma starts, with only [`usable_entry`] entries: a relative
/// entry would otherwise be looked up from the process's working folder (a worktree).
pub fn sanitize(path: &str) -> String {
    let excluded = excluded_roots();
    let kept: Vec<PathBuf> = split(path)
        .into_iter()
        .filter(|p| usable_entry(p, &excluded))
        .collect();
    std::env::join_paths(kept)
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_default()
}

#[cfg(unix)]
fn anyone_can_write(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(dir).is_ok_and(|m| m.permissions().mode() & 0o002 != 0)
}

/// Whether the folder's access list lets Everyone, Users or Authenticated Users add a file to
/// it (or write to it, or change its access or owner): any account on this computer could put
/// a program there. Deny entries are not subtracted, so a folder that allows such a group and
/// denies it again is still skipped. A folder that isn't there has nothing to check; one that
/// is there but whose access list can't be read is not trusted (counts as writable).
#[cfg(windows)]
fn anyone_can_write(dir: &Path) -> bool {
    use windows_permissions::constants::{
        AccessRights, AceFlags, AceType, SeObjectType::SE_FILE_OBJECT, SecurityInformation,
    };
    use windows_permissions::{wrappers, LocalBox, Sid};
    let Ok(sd) =
        wrappers::GetNamedSecurityInfo(dir.as_os_str(), SE_FILE_OBJECT, SecurityInformation::Dacl)
    else {
        return std::fs::symlink_metadata(dir).is_ok();
    };
    // Everyone, Users, Authenticated Users.
    let broad: Vec<LocalBox<Sid>> = ["S-1-1-0", "S-1-5-32-545", "S-1-5-11"]
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    // `FILE_ADD_FILE` (bit 1) puts a new program in the folder.
    let write = AccessRights::Bit1
        | AccessRights::GenericWrite
        | AccessRights::GenericAll
        | AccessRights::WriteDac
        | AccessRights::WriteOwner;
    // The wrapper panics on an entry type it doesn't know; such a folder is not trusted.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // No access list at all: everyone has full access.
        let Some(acl) = sd.dacl() else {
            return true;
        };
        (0..acl.len()).filter_map(|i| acl.get_ace(i)).any(|ace| {
            matches!(
                ace.ace_type(),
                AceType::ACCESS_ALLOWED_ACE_TYPE
                    | AceType::ACCESS_ALLOWED_CALLBACK_ACE_TYPE
                    | AceType::ACCESS_ALLOWED_OBJECT_ACE_TYPE
                    | AceType::ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE
            ) && !ace.flags().contains(AceFlags::InheritOnly)
                && ace.mask().intersects(write)
                && ace
                    .sid()
                    .is_some_and(|sid| broad.iter().any(|b| **b == *sid))
        })
    }))
    .unwrap_or(true)
}

#[cfg(not(any(unix, windows)))]
fn anyone_can_write(_dir: &Path) -> bool {
    false
}

/// Splits a `PATH` value into its entries (empty ones dropped).
pub fn split(path: &str) -> Vec<PathBuf> {
    std::env::split_paths(path)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

/// The merged `PATH`: the login shell's entries first (the person's own order), then the
/// inherited ones, then the known folders that exist. Each entry once, and only
/// [`usable_entry`] ones.
pub fn merge(
    login: Option<&str>,
    inherited: Option<&str>,
    known: &[PathBuf],
    excluded: &[PathBuf],
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if usable_entry(&p, excluded) && !out.contains(&p) {
            out.push(p);
        }
    };
    for p in login.map(split).unwrap_or_default() {
        add(p);
    }
    for p in inherited.map(split).unwrap_or_default() {
        add(p);
    }
    for p in known {
        if p.is_dir() {
            add(p.clone());
        }
    }
    out
}

/// Whether `PATH` holds only the system's own folders, as a GUI launch on macOS gives.
pub fn looks_like_gui_launch(path: Option<&str>) -> bool {
    path.map(split).unwrap_or_default().iter().all(|p| {
        let s = p.to_string_lossy();
        matches!(
            s.as_ref(),
            "/usr/bin" | "/bin" | "/usr/sbin" | "/sbin" | "/usr/libexec"
        ) || [
            "/System/",
            "/Library/Apple/",
            "/var/run/com.apple",
            "/private/var/run/",
        ]
        .iter()
        .any(|pre| s.starts_with(pre))
    })
}

/// Readers left waiting after their [`login_shell_path`] call returned, on a pipe a program the
/// shell started (one that left the process group) keeps open. At most one: no new shell while
/// one is. A left reader stops after [`LEFT_READER_LIMIT`], so this always drops back to 0.
#[cfg(unix)]
static LEFT_READERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A login shell's output reader: still reading for its call, finished, or still reading
/// after its call returned without the output.
#[cfg(unix)]
const RUNNING: u8 = 0;
#[cfg(unix)]
const DONE: u8 = 1;
#[cfg(unix)]
const LEFT: u8 = 2;

/// Reads `PATH` from the person's login shell: `shell -l -c` printing only `PATH` between
/// markers, run from the home folder with a minimal environment, stdin closed and stderr
/// dropped. Stopped (with everything it started) after `timeout`. Only the `PATH` value is
/// kept; nothing else the shell prints is.
#[cfg(unix)]
pub fn login_shell_path(
    shell: &Path,
    home: &Path,
    base_env: &[(&str, String)],
    timeout: Duration,
) -> LoginShell {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;
    if !shell.is_absolute() || !shell.is_file() {
        return LoginShell::Failed("no usable login shell");
    }
    if LEFT_READERS.load(Ordering::SeqCst) > 0 {
        return LoginShell::Failed("an earlier login shell is still running");
    }
    let script = format!("printf '\\n%s%s%s\\n' '{BEGIN}' \"$PATH\" '{END}'");
    let mut cmd = Command::new(shell);
    cmd.args(["-l", "-c", &script])
        .env_clear()
        .envs(base_env.iter().map(|(k, v)| (*k, v.as_str())))
        .env("HOME", home)
        .env("SHELL", shell)
        .env("TERM", "dumb")
        // Anything Tamma's own commands see from this shell is not the person.
        .env(crate::AGENT_SESSION_ENV, "1")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let Ok(mut child) = cmd.spawn() else {
        return LoginShell::Failed("the login shell could not start");
    };
    let (send, recv) = std::sync::mpsc::channel();
    let reader = Arc::new(AtomicU8::new(DONE));
    if let Some(stdout) = child.stdout.take() {
        reader.store(RUNNING, Ordering::SeqCst);
        let state = reader.clone();
        let spawned = std::thread::Builder::new()
            .name("login-shell-path".into())
            .spawn(move || {
                let buf = read_shell_output(stdout, &state);
                // Done before the output is handed over: the caller, woken by it, must not
                // count this reader as left behind.
                if state.swap(DONE, Ordering::SeqCst) == LEFT {
                    LEFT_READERS.fetch_sub(1, Ordering::SeqCst);
                }
                let _ = send.send(buf);
            });
        if spawned.is_err() {
            reader.store(DONE, Ordering::SeqCst);
        }
    }
    // However this call ends: a reader still waiting is counted until it finishes. Counted
    // before it is marked left, so a reader finishing at that moment never takes away a count
    // that was not added yet.
    let leave = |reader: &AtomicU8| {
        LEFT_READERS.fetch_add(1, Ordering::SeqCst);
        if reader
            .compare_exchange(RUNNING, LEFT, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            LEFT_READERS.fetch_sub(1, Ordering::SeqCst);
        }
    };
    // The shell is watched without being reaped: until `stop_group` reaps it, its pid (its
    // process group's id) cannot be given to another process, so signalling the group only
    // ever reaches what this shell started.
    let deadline = Instant::now() + timeout;
    let exited = loop {
        match exited_unreaped(&child) {
            Some(false) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => break other,
        }
    };
    match exited {
        Some(true) => {}
        stopped => {
            stop_group(&mut child);
            // Killing the group closes the pipe unless a program left it.
            let _ = recv.recv_timeout(Duration::from_millis(200));
            leave(&reader);
            return match stopped {
                Some(_) => LoginShell::TimedOut,
                None => LoginShell::Failed("the login shell could not be watched"),
            };
        }
    }
    // The shell has exited; a program it left running may still hold the pipe.
    let out = recv
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();
    // Stops what the shell left running in its group, then reaps the shell.
    let status = stop_group(&mut child);
    leave(&reader);
    if !status.is_some_and(|s| s.success()) {
        return LoginShell::Failed("the login shell exited with an error");
    }
    match parse_marked_path(&String::from_utf8_lossy(&out)) {
        Some(path) => LoginShell::Found(path),
        None => LoginShell::Failed("the login shell printed no PATH"),
    }
}

/// How long a reader keeps waiting after its call returned without the output (a program the
/// shell started left the process group and keeps the pipe open). It then stops, so such a
/// program blocks later reads of the login shell for this long at most.
#[cfg(unix)]
const LEFT_READER_LIMIT: Duration = if cfg!(test) {
    // Long enough that a slow CI machine stalling for a moment cannot end a left reader
    // before a test has checked that it is still running.
    Duration::from_secs(2)
} else {
    Duration::from_secs(10)
};

/// Reads the shell's output until end-of-file or [`SHELL_OUTPUT_LIMIT`] bytes, or until the
/// call it reads for has left (`state` is `LEFT`) for [`LEFT_READER_LIMIT`].
#[cfg(unix)]
fn read_shell_output(
    mut stdout: std::process::ChildStdout,
    state: &std::sync::atomic::AtomicU8,
) -> Vec<u8> {
    use nix::errno::Errno;
    use nix::poll::{poll, PollFd, PollFlags};
    use std::io::Read;
    use std::os::fd::AsFd;
    let limit = usize::try_from(SHELL_OUTPUT_LIMIT).unwrap_or(usize::MAX);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut left_at: Option<std::time::Instant> = None;
    while buf.len() < limit {
        if state.load(std::sync::atomic::Ordering::SeqCst) == LEFT
            && left_at
                .get_or_insert_with(std::time::Instant::now)
                .elapsed()
                >= LEFT_READER_LIMIT
        {
            break;
        }
        let mut fds = [PollFd::new(stdout.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 100u16) {
            Ok(0) | Err(Errno::EINTR) => continue,
            Ok(_) => {}
            Err(_) => break,
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n.min(limit - buf.len())]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    buf
}

/// Whether the shell has exited, leaving it unreaped (`WNOWAIT`) so its pid stays reserved.
/// `None` when it cannot be told.
#[cfg(unix)]
fn exited_unreaped(child: &std::process::Child) -> Option<bool> {
    use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
    let pid = Pid::from_raw(i32::try_from(child.id()).ok()?)?;
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(pid), options) {
            Ok(status) => return Some(status.is_some()),
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
}

/// Kills the shell's process group, then reaps the shell. Called only while the shell is
/// unreaped, so the group id is still the shell's.
#[cfg(unix)]
fn stop_group(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::Pid;
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    }
    // The shell itself, should the group signal have failed (still unreaped, so still ours).
    let _ = child.kill();
    child.wait().ok()
}

/// The `PATH` between the markers (the last pair, so a profile that prints first can't fake it).
#[cfg(unix)]
fn parse_marked_path(out: &str) -> Option<String> {
    let start = out.rfind(BEGIN)? + BEGIN.len();
    let len = out[start..].find(END)?;
    let path = out[start..start + len].trim();
    (!path.is_empty() && !path.contains('\0') && !path.contains('\n')).then(|| path.to_owned())
}

/// How long a resolved `PATH` is reused before the login shell is read again, so a burst of
/// checks (Settings checks every tool at once) reads it once.
pub const CACHE_AGE: Duration = Duration::from_secs(5);

/// The shortest time between two login-shell reads, even when asked to read it again now.
const MIN_REREAD: Duration = Duration::from_secs(1);

/// What a `PATH` is built from. [`Resolver::from_process`] on macOS and Windows; tests build
/// their own.
#[derive(Debug, Clone)]
pub struct Resolver {
    /// The `PATH` Tamma was started with.
    pub inherited: Option<String>,
    pub home: Option<PathBuf>,
    /// The login shell, when the inherited `PATH` is launchd's bare one; else it is not read.
    pub shell: Option<PathBuf>,
    pub npm_prefix: Option<String>,
    /// Folders no entry may be in (Tamma's data folder, with its worktrees).
    pub excluded: Vec<PathBuf>,
    pub shell_env: Vec<(&'static str, String)>,
    pub timeout: Duration,
    /// Windows: the environment in the registry, read for the live `PATH` (in place of a login
    /// shell) on every refresh.
    pub registry: Option<Arc<dyn EnvRegistry>>,
    /// Windows: the folders the install-folder list is built from ([`windows_tool_dirs`]); in
    /// place of `home` and `npm_prefix`.
    pub windows: Option<WindowsFolders>,
}

impl Resolver {
    /// For this process on macOS (the login shell) and Windows (`registry`: the environment
    /// in the registry). `None` on Linux, which keeps the `PATH` it was started with (detection
    /// still searches the known folders there), and on Windows without a registry.
    pub fn from_process(
        excluded: &[PathBuf],
        registry: Option<Arc<dyn EnvRegistry>>,
    ) -> Option<Resolver> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let inherited = var("PATH");
        if cfg!(windows) {
            return registry.map(|registry| Resolver {
                home: var("USERPROFILE").map(PathBuf::from),
                shell: None,
                npm_prefix: var("NPM_CONFIG_PREFIX"),
                excluded: excluded.to_vec(),
                shell_env: Vec::new(),
                inherited,
                timeout: LOGIN_SHELL_TIMEOUT,
                registry: Some(registry),
                windows: Some(WindowsFolders::from_lookup(var)),
            });
        }
        if !cfg!(target_os = "macos") {
            return None;
        }
        let shell = looks_like_gui_launch(inherited.as_deref())
            .then(|| PathBuf::from(var("SHELL").unwrap_or_else(|| "/bin/zsh".to_owned())));
        Some(Resolver {
            home: var("HOME").map(PathBuf::from),
            shell,
            npm_prefix: var("NPM_CONFIG_PREFIX"),
            excluded: excluded.to_vec(),
            shell_env: ["USER", "LOGNAME", "LANG", "TMPDIR", "PATH"]
                .into_iter()
                .filter_map(|k| Some((k, var(k)?)))
                .collect(),
            inherited,
            timeout: LOGIN_SHELL_TIMEOUT,
            registry: None,
            windows: None,
        })
    }

    /// Where the person's own `PATH` comes from, for the log: `registry` or `login_shell`.
    pub fn source(&self) -> &'static str {
        if self.registry.is_some() {
            "registry"
        } else {
            "login_shell"
        }
    }

    /// The known install folders: the Windows ones when [`Self::windows`] is set (with
    /// `%NVM_SYMLINK%` read from the registry, so an nvm-windows installed since counts), else
    /// those for this home.
    pub fn known_dirs(&self) -> Vec<PathBuf> {
        if let Some(folders) = &self.windows {
            let mut folders = folders.clone();
            if let Some(reg) = &self.registry {
                // Only the registry's: this process's is already in `folders`.
                let set = [EnvScope::User, EnvScope::System]
                    .into_iter()
                    .find_map(|scope| reg.get(scope, "NVM_SYMLINK"))
                    .map(|v| {
                        if v.expand {
                            expand_env_strings(&v.value, &process_var)
                        } else {
                            v.value
                        }
                    });
                if let Some(nvm) = set
                    .map(|v| v.trim().trim_matches('"').to_owned())
                    .filter(|v| !v.is_empty())
                {
                    folders.nvm_symlink = Some(PathBuf::from(nvm));
                }
            }
            return windows_tool_dirs(&folders);
        }
        known_tool_dirs(self.home.as_deref(), self.npm_prefix.as_deref())
    }

    /// Reads the person's own `PATH`: the registry's when there is one, else the login
    /// shell's (when there is one to read).
    fn read_live(&self) -> LoginShell {
        if let Some(reg) = &self.registry {
            return match registry_path(reg.as_ref(), &process_var) {
                Some(path) => LoginShell::Found(path),
                None => LoginShell::Failed("no Path in the registry"),
            };
        }
        match (&self.shell, &self.home) {
            (Some(shell), Some(home)) => {
                read_login_shell(shell, home, &self.shell_env, self.timeout)
            }
            (Some(_), None) => LoginShell::Failed("no home folder"),
            (None, _) => LoginShell::Skipped,
        }
    }

    fn merged(&self, live: &LoginShell) -> Vec<PathBuf> {
        let login = match live {
            LoginShell::Found(p) => Some(p.as_str()),
            _ => None,
        };
        merge(
            login,
            self.inherited.as_deref(),
            &self.known_dirs(),
            &self.excluded,
        )
    }

    /// Reads the person's own `PATH` (login shell or registry) and merges.
    pub fn resolve(&self) -> ToolPath {
        let login_shell = self.read_live();
        ToolPath {
            entries: self.merged(&login_shell),
            login_shell,
        }
    }
}

/// A variable of this process, unset when empty.
fn process_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[cfg(unix)]
fn read_login_shell(
    shell: &Path,
    home: &Path,
    env: &[(&str, String)],
    timeout: Duration,
) -> LoginShell {
    login_shell_path(shell, home, env, timeout)
}

#[cfg(not(unix))]
fn read_login_shell(_: &Path, _: &Path, _: &[(&str, String)], _: Duration) -> LoginShell {
    LoginShell::Skipped
}

/// The latest resolved `PATH`, read again when asked and older than the given age.
#[derive(Debug)]
pub struct ToolPathCache {
    resolver: Resolver,
    // Held while resolving, so two callers never read the login shell at once.
    last: std::sync::Mutex<Option<(std::time::Instant, ToolPath)>>,
    current: std::sync::RwLock<Option<String>>,
}

/// One refresh's result.
#[derive(Debug, Clone)]
pub struct Refreshed {
    pub path: ToolPath,
    /// Whether the `PATH` differs from the one before (false the first time).
    pub changed: bool,
    /// Whether this call read it (false when the cached one was young enough).
    pub fresh: bool,
}

impl ToolPathCache {
    pub fn new(resolver: Resolver) -> Self {
        ToolPathCache {
            resolver,
            last: std::sync::Mutex::new(None),
            current: std::sync::RwLock::new(None),
        }
    }

    pub fn resolver(&self) -> &Resolver {
        &self.resolver
    }

    /// The `PATH` processes started now get.
    pub fn current(&self) -> Option<String> {
        self.current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Reads the `PATH` again unless the last read is younger than `max_age` (never more than
    /// once a second).
    pub fn refresh(&self, max_age: Duration) -> Refreshed {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, path)) = last.as_ref() {
            if at.elapsed() < max_age.max(MIN_REREAD) {
                return Refreshed {
                    path: path.clone(),
                    changed: false,
                    fresh: false,
                };
            }
        }
        let path = self.resolver.resolve();
        let changed = last
            .as_ref()
            .is_some_and(|(_, old)| old.entries != path.entries);
        if let Some(joined) = path.joined() {
            *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(joined);
        }
        *last = Some((std::time::Instant::now(), path.clone()));
        Refreshed {
            path,
            changed,
            fresh: true,
        }
    }

    /// Merges again with the last login-shell (or registry) `PATH`, without reading it again:
    /// picks up an install folder created since, at once. The registry is read by
    /// [`Self::refresh`] (Settings, Check again, `WM_SETTINGCHANGE`, and in the background after
    /// this). Never waits: when a read is in progress, does nothing. Returns whether the `PATH`
    /// changed.
    pub fn quick_refresh(&self) -> bool {
        let Ok(mut last) = self.last.try_lock() else {
            return false;
        };
        let Some((at, old)) = last.as_ref() else {
            return false;
        };
        let live = old.login_shell.clone();
        let entries = self.resolver.merged(&live);
        if entries == old.entries {
            return false;
        }
        let path = ToolPath {
            entries,
            login_shell: live,
        };
        if let Some(joined) = path.joined() {
            *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(joined);
        }
        *last = Some((*at, path));
        true
    }

    /// The known install folders that exist now: the ones watched for new tools.
    pub fn watched_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for d in self.resolver.known_dirs() {
            if d.is_dir() && usable_entry(&d, &self.resolver.excluded) && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        dirs
    }
}

static GLOBAL: std::sync::OnceLock<ToolPathCache> = std::sync::OnceLock::new();

/// Makes `cache` this process's tool `PATH` (the daemon, once at start). Later calls are ignored.
pub fn install(cache: ToolPathCache) -> &'static ToolPathCache {
    GLOBAL.get_or_init(|| cache)
}

/// This process's tool `PATH` cache, when one was installed.
pub fn global() -> Option<&'static ToolPathCache> {
    GLOBAL.get()
}

/// Refreshes the installed cache (see [`ToolPathCache::refresh`]); `None` when there is none.
pub fn refresh(max_age: Duration) -> Option<Refreshed> {
    global().map(|c| c.refresh(max_age))
}

/// For a caller that must not wait (it may hold a lock): merges again at once
/// ([`ToolPathCache::quick_refresh`]) and reads the login shell again on another thread (one at
/// a time), for the next caller. Returns whether the `PATH` changed now.
pub fn refresh_without_waiting() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static READING: AtomicBool = AtomicBool::new(false);
    let Some(cache) = global() else {
        return false;
    };
    let changed = cache.quick_refresh();
    if !READING.swap(true, Ordering::SeqCst) {
        let spawned = std::thread::Builder::new()
            .name("tool-path-refresh".into())
            .spawn(move || {
                cache.refresh(CACHE_AGE);
                READING.store(false, Ordering::SeqCst);
            });
        if spawned.is_err() {
            READING.store(false, Ordering::SeqCst);
        }
    }
    changed
}

/// An inherited variable for a process Tamma starts: `PATH` is the latest resolved one, when
/// there is one; anything else is this process's own.
pub fn var_os(key: &str) -> Option<std::ffi::OsString> {
    if key.eq_ignore_ascii_case("PATH") {
        if let Some(path) = global().and_then(ToolPathCache::current) {
            return Some(path.into());
        }
    }
    std::env::var_os(key)
}

/// The latest resolved `PATH`, when this process has one.
pub fn current_path() -> Option<String> {
    global().and_then(ToolPathCache::current)
}

/// Replaces `PATH` in an inherited environment with the latest resolved one, when there is one,
/// and keeps only [`usable_entry`] entries ([`sanitize`]).
pub fn apply_to_vars(vars: &mut Vec<(String, String)>) {
    let path = current_path().or_else(|| {
        vars.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v.clone())
    });
    if let Some(path) = path {
        vars.retain(|(k, _)| !k.eq_ignore_ascii_case("PATH"));
        vars.push(("PATH".to_owned(), sanitize(&path)));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Tests that run a login shell take turns: a shell whose reader is still finishing makes
    /// the next one refuse to start ("an earlier login shell is still running"), so each test
    /// starts only once the one before it has let go of its reader.
    fn one_login_shell_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        use std::sync::atomic::Ordering;
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A left reader stops by itself within `LEFT_READER_LIMIT` (2 s in tests).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while LEFT_READERS.load(Ordering::SeqCst) > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "an earlier test's login shell reader never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        turn
    }

    fn write_exec(path: &Path, body: &str) {
        let dir = path.parent().expect("a parent folder");
        std::fs::create_dir_all(dir).expect("create the folder");
        std::fs::write(path, body).expect("write the program");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("make it runnable");
    }

    #[test]
    fn merge_puts_login_first_then_inherited_then_existing_known_dirs_once() {
        let tmp = tempfile::tempdir().unwrap();
        let known_a = tmp.path().join("known-a");
        let missing = tmp.path().join("missing");
        std::fs::create_dir_all(&known_a).unwrap();
        let merged = merge(
            Some("/home/dev/.nvm/versions/node/v22.1.0/bin:/opt/homebrew/bin:/usr/bin"),
            Some("/usr/bin:/bin:/usr/sbin:/sbin"),
            &[known_a.clone(), missing, PathBuf::from("/opt/homebrew/bin")],
            &[],
        );
        assert_eq!(
            merged,
            vec![
                PathBuf::from("/home/dev/.nvm/versions/node/v22.1.0/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/usr/sbin"),
                PathBuf::from("/sbin"),
                known_a,
            ]
        );
    }

    #[test]
    fn merge_drops_relative_project_and_tamma_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let open = tmp.path().join("open");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let tamma = PathBuf::from("/home/dev/.tamma");
        let login = format!(
            ".:bin:node_modules/.bin:/home/dev/app/node_modules/.bin:/home/dev/app/Node_Modules/.bin:/home/dev/.tamma/worktrees/x/bin:/home/dev/../dev/bin:{}:/usr/bin",
            open.display()
        );
        let merged = merge(Some(&login), None, &[], &[tamma]);
        assert_eq!(merged, vec![PathBuf::from("/usr/bin")]);
    }

    #[test]
    fn known_dirs_cover_every_install_location() {
        let home = Path::new("/home/dev");
        let dirs = known_tool_dirs(Some(home), Some("/home/dev/.npm-prefix"));
        for want in [
            "/home/dev/.npm-prefix/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/home/dev/.local/bin",
            "/home/dev/.claude/local",
            "/home/dev/.npm-global/bin",
            "/home/dev/.bun/bin",
            "/home/dev/.volta/bin",
            "/home/dev/.opencode/bin",
            "/home/dev/.kimi-code/bin",
            "/home/dev/.nvm/current/bin",
        ] {
            assert!(dirs.contains(&PathBuf::from(want)), "{want} not probed");
        }
        let pnpm = if cfg!(target_os = "macos") {
            "/home/dev/Library/pnpm"
        } else {
            "/home/dev/.local/share/pnpm"
        };
        assert!(dirs.contains(&PathBuf::from(pnpm)));
        // Nothing relative, nothing from a working folder.
        assert!(dirs.iter().all(|d| d.is_absolute()));
        assert_eq!(known_tool_dirs(None, None).len(), 2);
    }

    #[test]
    fn nvm_default_alias_picks_the_matching_installed_node() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let versions = home.join(".nvm/versions/node");
        for v in ["v20.11.0", "v22.1.0", "v22.3.0", "v25.2.1"] {
            std::fs::create_dir_all(versions.join(v).join("bin")).unwrap();
        }
        // No alias: the newest.
        assert_eq!(nvm_default_bin(home), Some(versions.join("v25.2.1/bin")));
        std::fs::create_dir_all(home.join(".nvm/alias/lts")).unwrap();
        std::fs::write(home.join(".nvm/alias/default"), "22\n").unwrap();
        assert_eq!(nvm_default_bin(home), Some(versions.join("v22.3.0/bin")));
        std::fs::write(home.join(".nvm/alias/default"), "v20.11.0").unwrap();
        assert_eq!(nvm_default_bin(home), Some(versions.join("v20.11.0/bin")));
        std::fs::write(home.join(".nvm/alias/default"), "lts/iron").unwrap();
        std::fs::write(home.join(".nvm/alias/lts/iron"), "v20.11.0").unwrap();
        assert_eq!(nvm_default_bin(home), Some(versions.join("v20.11.0/bin")));
        // An alias can't leave nvm's folder.
        std::fs::write(home.join(".nvm/alias/default"), "../../../etc/x").unwrap();
        assert_eq!(nvm_default_bin(home), Some(versions.join("v25.2.1/bin")));
        assert!(known_tool_dirs(Some(home), None).contains(&versions.join("v25.2.1/bin")));
    }

    #[test]
    fn gui_launch_path_is_only_system_folders() {
        assert!(looks_like_gui_launch(Some("/usr/bin:/bin:/usr/sbin:/sbin")));
        assert!(looks_like_gui_launch(None));
        assert!(looks_like_gui_launch(Some(
            "/usr/bin:/bin:/System/Cryptexes/App/usr/bin"
        )));
        assert!(!looks_like_gui_launch(Some("/opt/homebrew/bin:/usr/bin")));
        assert!(!looks_like_gui_launch(Some(
            "/home/dev/.local/bin:/usr/bin"
        )));
    }

    #[test]
    fn marked_path_ignores_what_profiles_print() {
        let out = format!("welcome!\n{BEGIN}fake{END}\nnoise\n{BEGIN}/a:/b{END}\n");
        assert_eq!(parse_marked_path(&out).as_deref(), Some("/a:/b"));
        assert_eq!(parse_marked_path("no markers"), None);
        assert_eq!(parse_marked_path(&format!("{BEGIN}{END}")), None);
    }

    #[test]
    fn login_shell_path_reads_only_path() {
        let _turn = one_login_shell_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let shell = tmp.path().join("fake-shell");
        // A stand-in for `$SHELL -l -c <script>`: a profile that prints, then the script.
        write_exec(
            &shell,
            "#!/bin/sh\necho 'profile says hi'\nPATH=/home/dev/.local/bin:/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
        );
        let got = login_shell_path(&shell, tmp.path(), &[], Duration::from_secs(5));
        assert_eq!(
            got,
            LoginShell::Found("/home/dev/.local/bin:/usr/bin".into())
        );
    }

    #[test]
    fn login_shell_that_hangs_is_stopped_at_the_timeout() {
        let _turn = one_login_shell_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let shell = tmp.path().join("slow-shell");
        write_exec(
            &shell,
            "#!/bin/sh\n/bin/sleep 30 &\necho $! > \"$HOME/background.pid\"\n/bin/sleep 30\n",
        );
        let started = std::time::Instant::now();
        // Long enough for the shell to write `background.pid` even on a slow machine.
        let got = login_shell_path(&shell, tmp.path(), &[], Duration::from_secs(1));
        assert_eq!(got, LoginShell::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
        let returned = std::time::Instant::now();
        // Stopping the group ended the background `sleep 30` too ...
        let pid: i32 = std::fs::read_to_string(tmp.path().join("background.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = returned + Duration::from_secs(5);
        while nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "the shell's background program kept running"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // ... so the pipe closed and the reader finished at once, not at its own limit. Timed
        // from when the program is gone, so a slow teardown does not count against the reader.
        let gone = std::time::Instant::now();
        while LEFT_READERS.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            assert!(
                gone.elapsed() < LEFT_READER_LIMIT / 2,
                "the reader waited for its limit, not the end of the output"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A program the shell started that leaves its process group survives the group being
    /// stopped and keeps the output pipe open. Reading the login shell is refused only until
    /// the reader left on that pipe stops, then works again.
    #[test]
    fn a_program_that_left_the_shells_group_blocks_later_reads_only_for_a_while() {
        let _turn = one_login_shell_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let holder_pid = tmp.path().join("holder.pid");
        /// Ends the program that left the group, however the test ends.
        struct Holder(std::path::PathBuf);
        impl Drop for Holder {
            fn drop(&mut self) {
                if let Some(pid) = std::fs::read_to_string(&self.0)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
            }
        }
        let _holder = Holder(holder_pid.clone());
        let leaving = tmp.path().join("leaving-shell");
        // `perl -e 'setpgrp'` puts the program in a process group of its own; it inherits the
        // shell's output, so the pipe stays open after the shell is gone. The program writes
        // `holder.pid` only once it has left the group, and the shell waits for that file:
        // otherwise a slow machine can stop the group while the program is still in it, the
        // pipe closes, and the reader ends at once instead of at its limit.
        write_exec(
            &leaving,
            "#!/bin/sh\n/usr/bin/perl -e 'setpgrp(0, 0); my $f = \"$ENV{HOME}/holder.pid\"; open(my $o, \">\", \"$f.tmp\") or die; print $o $$; close($o); rename(\"$f.tmp\", $f) or die; exec @ARGV or die' /bin/sleep 30 &\nwhile [ ! -f \"$HOME/holder.pid\" ]; do /bin/sleep 0.01; done\nexec /bin/sh -c \"$3\"\n",
        );
        // Written first, so no file work runs while the left reader's limit is counting.
        let good = tmp.path().join("good-shell");
        write_exec(
            &good,
            "#!/bin/sh\nPATH=/home/dev/bin:/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
        );
        // The reader is marked left at the end of `login_shell_path`, so it cannot stop before
        // `called_at + LEFT_READER_LIMIT`. Timing from after the call returns would also count
        // the scheduling delay between that mark and the return against the reader.
        let called_at = std::time::Instant::now();
        let got = login_shell_path(&leaving, tmp.path(), &[], Duration::from_secs(5));
        assert_eq!(got, LoginShell::Failed("the login shell printed no PATH"));
        assert!(holder_pid.is_file(), "the program never started");
        let left_at = std::time::Instant::now();
        // While the left reader waits, a new read is refused ...
        assert_eq!(
            login_shell_path(&good, tmp.path(), &[], Duration::from_secs(5)),
            LoginShell::Failed("an earlier login shell is still running")
        );
        // ... and once it has stopped (`LEFT_READER_LIMIT`), reading works again.
        let deadline = left_at + LEFT_READER_LIMIT + Duration::from_secs(5);
        while LEFT_READERS.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the left reader never stopped"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let took = called_at.elapsed();
        assert!(
            took >= LEFT_READER_LIMIT,
            "the left reader stopped early: {took:?}"
        );
        assert_eq!(
            login_shell_path(&good, tmp.path(), &[], Duration::from_secs(5)),
            LoginShell::Found("/home/dev/bin:/usr/bin".into())
        );
    }

    #[test]
    fn a_left_reader_stops_even_if_a_program_keeps_the_pipe_open() {
        use std::sync::atomic::{AtomicU8, Ordering};
        // A program that left the shell's process group survives the group being stopped and
        // keeps the pipe open: the reader must not wait for it for ever, or no later login
        // shell could start.
        let mut holder = std::process::Command::new("/bin/sleep")
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("start a program holding the pipe");
        let stdout = holder.stdout.take().expect("its output pipe");
        let state = AtomicU8::new(LEFT);
        let started = std::time::Instant::now();
        let out = read_shell_output(stdout, &state);
        let took = started.elapsed();
        let _ = holder.kill();
        let _ = holder.wait();
        assert!(out.is_empty());
        assert!(took >= LEFT_READER_LIMIT, "stopped early: {took:?}");
        assert!(
            took < LEFT_READER_LIMIT + Duration::from_secs(5),
            "stopped late: {took:?}"
        );
        // A reader whose call is still waiting keeps reading to the end.
        let mut talker = std::process::Command::new("/bin/sh")
            .args(["-c", "/bin/sleep 3; echo late"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("start a slow program");
        let stdout = talker.stdout.take().expect("its output pipe");
        let state = AtomicU8::new(RUNNING);
        let out = read_shell_output(stdout, &state);
        let _ = talker.wait();
        assert_eq!(out, b"late\n");
        assert_eq!(state.load(Ordering::SeqCst), RUNNING);
    }

    #[test]
    fn login_shell_failure_falls_back_cleanly() {
        let _turn = one_login_shell_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let failing = tmp.path().join("failing-shell");
        write_exec(&failing, "#!/bin/sh\nexit 3\n");
        assert!(matches!(
            login_shell_path(&failing, tmp.path(), &[], Duration::from_secs(5)),
            LoginShell::Failed(_)
        ));
        let silent = tmp.path().join("silent-shell");
        write_exec(&silent, "#!/bin/sh\necho nothing useful\n");
        assert!(matches!(
            login_shell_path(&silent, tmp.path(), &[], Duration::from_secs(5)),
            LoginShell::Failed(_)
        ));
        assert!(matches!(
            login_shell_path(
                Path::new("relative-shell"),
                tmp.path(),
                &[],
                LOGIN_SHELL_TIMEOUT
            ),
            LoginShell::Failed(_)
        ));
        assert!(matches!(
            login_shell_path(
                &tmp.path().join("nope"),
                tmp.path(),
                &[],
                LOGIN_SHELL_TIMEOUT
            ),
            LoginShell::Failed(_)
        ));
        // With nothing from the shell, the inherited PATH and known folders still make a PATH.
        let known = tmp.path().join("known");
        std::fs::create_dir_all(&known).unwrap();
        assert_eq!(
            merge(
                None,
                Some("/usr/bin:/bin"),
                std::slice::from_ref(&known),
                &[]
            ),
            vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin"), known]
        );
    }

    fn test_resolver(home: &Path, shell: Option<PathBuf>) -> Resolver {
        Resolver {
            inherited: Some("/usr/bin:/bin".into()),
            home: Some(home.to_path_buf()),
            shell,
            npm_prefix: None,
            excluded: vec![],
            shell_env: vec![],
            timeout: Duration::from_secs(5),
            registry: None,
            windows: None,
        }
    }

    #[test]
    fn a_tool_folder_created_after_start_joins_the_path_on_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = ToolPathCache::new(test_resolver(tmp.path(), None));
        let first = cache.refresh(Duration::ZERO);
        let bun = tmp.path().join(".bun/bin");
        assert!(!first.path.entries.contains(&bun));
        assert!(!cache.watched_dirs().contains(&bun));
        std::fs::create_dir_all(&bun).unwrap();
        // Within the cache age: the same PATH.
        assert!(!cache.refresh(Duration::from_secs(60)).fresh);
        std::thread::sleep(MIN_REREAD);
        let again = cache.refresh(Duration::ZERO);
        assert!(again.fresh && again.changed);
        assert!(again.path.entries.contains(&bun));
        assert!(cache.current().unwrap().contains(&*bun.to_string_lossy()));
        assert!(cache.watched_dirs().contains(&bun));
    }

    #[test]
    fn a_changed_login_shell_path_is_picked_up_when_checked_again() {
        let _turn = one_login_shell_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let shell = tmp.path().join("fake-shell");
        let set = |dir: &str| {
            write_exec(
                &shell,
                &format!("#!/bin/sh\nPATH={dir}:/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n"),
            )
        };
        set("/home/dev/old/bin");
        let cache = ToolPathCache::new(test_resolver(tmp.path(), Some(shell.clone())));
        let first = cache.refresh(CACHE_AGE);
        assert_eq!(first.path.login_shell.outcome(), "found");
        assert!(first
            .path
            .entries
            .contains(&PathBuf::from("/home/dev/old/bin")));
        set("/home/dev/new/bin");
        // A burst of checks shares one read.
        assert!(!cache.refresh(CACHE_AGE).fresh);
        // "Check again" asks for a fresh read.
        std::thread::sleep(MIN_REREAD);
        let again = cache.refresh(Duration::ZERO);
        assert!(again.changed);
        assert_eq!(
            again.path.entries[0],
            PathBuf::from("/home/dev/new/bin"),
            "the login shell's order comes first"
        );
        assert!(!again
            .path
            .entries
            .contains(&PathBuf::from("/home/dev/old/bin")));
    }

    #[test]
    fn quick_refresh_adds_a_new_folder_without_reading_the_shell_again() {
        let _turn = one_login_shell_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let shell = tmp.path().join("counting-shell");
        let count = tmp.path().join("count");
        write_exec(
            &shell,
            &format!(
                "#!/bin/sh\necho x >> '{}'\nPATH=/home/dev/login/bin:/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
                count.display()
            ),
        );
        let cache = ToolPathCache::new(test_resolver(tmp.path(), Some(shell)));
        // Nothing read yet: nothing to merge with.
        assert!(!cache.quick_refresh());
        cache.refresh(Duration::ZERO);
        assert!(!cache.quick_refresh());
        let local = tmp.path().join(".local/bin");
        std::fs::create_dir_all(&local).unwrap();
        assert!(cache.quick_refresh());
        let current = cache.current().unwrap();
        assert!(current.starts_with("/home/dev/login/bin:"), "{current}");
        assert!(current.contains(&*local.to_string_lossy()));
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);
    }

    #[test]
    fn an_nvm_alias_that_is_a_link_or_a_pipe_is_never_read() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let versions = home.join(".nvm/versions/node");
        for v in ["v20.11.0", "v22.1.0"] {
            std::fs::create_dir_all(versions.join(v).join("bin")).unwrap();
        }
        std::fs::create_dir_all(home.join(".nvm/alias")).unwrap();
        let elsewhere = home.join("secret");
        std::fs::write(&elsewhere, "v20.11.0").unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join(".nvm/alias/default")).unwrap();
        // The link is ignored: the newest installed one.
        assert_eq!(nvm_default_bin(home), Some(versions.join("v22.1.0/bin")));
        std::fs::remove_file(home.join(".nvm/alias/default")).unwrap();
        nix::unistd::mkfifo(
            &home.join(".nvm/alias/default"),
            nix::sys::stat::Mode::from_bits_truncate(0o600),
        )
        .unwrap();
        let started = std::time::Instant::now();
        assert_eq!(nvm_default_bin(home), Some(versions.join("v22.1.0/bin")));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_link_into_an_excluded_folder_counts_as_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("tamma/worktrees/w1/bin");
        std::fs::create_dir_all(&worktree).unwrap();
        let link = tmp.path().join("innocent-bin");
        std::os::unix::fs::symlink(&worktree, &link).unwrap();
        let excluded = vec![tmp.path().join("tamma")];
        assert!(inside_any(&link, &excluded));
        assert!(!usable_entry(&link, &excluded));
        assert!(inside_any(&link.join("claude"), &excluded) || !link.join("claude").exists());
        let mine = tmp.path().join("mine");
        std::fs::create_dir_all(&mine).unwrap();
        assert!(!inside_any(&mine, &excluded));
        assert!(!inside_any(&mine, &[]));
    }

    #[test]
    fn a_child_path_keeps_only_usable_entries() {
        assert_eq!(
            sanitize(".:bin:/usr/bin:node_modules/.bin:/home/dev/app/node_modules/.bin:/bin"),
            "/usr/bin:/bin"
        );
    }
}

/// The registry `PATH` and its `%VARS%`, on any system (nothing here touches a real registry).
#[cfg(test)]
mod registry_tests {
    use super::*;

    fn env(name: &str) -> Option<String> {
        match name.to_ascii_uppercase().as_str() {
            "USERPROFILE" => Some(r"C:\Users\dev".into()),
            "SYSTEMROOT" => Some(r"C:\Windows".into()),
            "PATH" => Some(r"C:\inherited".into()),
            _ => None,
        }
    }

    #[test]
    fn expands_known_variables_and_keeps_unknown_ones() {
        let lookup = |n: &str| env(n);
        assert_eq!(
            expand_env_strings(r"%USERPROFILE%\.local\bin", &lookup),
            r"C:\Users\dev\.local\bin"
        );
        assert_eq!(
            expand_env_strings(r"%systemroot%\system32;%NOPE%\x;100%;%%", &lookup),
            r"C:\Windows\system32;%NOPE%\x;100%;%%"
        );
        // An unknown name's closing `%` can open the next one.
        assert_eq!(
            expand_env_strings(r"%NOPE%USERPROFILE%", &lookup),
            r"%NOPEC:\Users\dev"
        );
        assert_eq!(expand_env_strings("no vars", &lookup), "no vars");
    }

    #[test]
    fn registry_path_is_system_then_user_with_variables_expanded() {
        let reg = MemoryRegistry::default();
        assert_eq!(registry_path(&reg, &env), None);
        reg.set(
            EnvScope::System,
            "Path",
            r"%SystemRoot%\system32;C:\Program Files\Git\cmd;",
            true,
        );
        // nvm-windows: its variables live in the registry too, and may be newer than Tamma.
        reg.set(EnvScope::User, "NVM_SYMLINK", r"C:\nvm4w\nodejs", false);
        reg.set(
            EnvScope::User,
            "PATH",
            r"%USERPROFILE%\.local\bin;%NVM_SYMLINK%;%PATH%",
            true,
        );
        assert_eq!(
            registry_path(&reg, &env).as_deref(),
            Some(
                r"C:\Windows\system32;C:\Program Files\Git\cmd;C:\Users\dev\.local\bin;C:\nvm4w\nodejs;C:\inherited"
            )
        );
        // REG_SZ is taken as written.
        reg.set(EnvScope::User, "Path", r"%USERPROFILE%\bin", false);
        assert!(registry_path(&reg, &env)
            .unwrap()
            .ends_with(r";%USERPROFILE%\bin"));
        reg.remove(EnvScope::System, "Path");
        assert_eq!(
            registry_path(&reg, &env).as_deref(),
            Some(r"%USERPROFILE%\bin")
        );
        // The machine's Path uses the machine's variables, even when the person has their own.
        reg.set(EnvScope::System, "TOOLS", r"C:\machine", false);
        reg.set(EnvScope::User, "TOOLS", r"C:\mine", false);
        reg.set(EnvScope::System, "Path", r"%TOOLS%\bin", true);
        reg.set(EnvScope::User, "Path", r"%TOOLS%\bin;%NUL%", true);
        reg.set(EnvScope::User, "NUL", "C:\\a\0b", false);
        // The user's Path has a NUL in it once expanded: ignored.
        assert_eq!(
            registry_path(&reg, &env).as_deref(),
            Some(r"C:\machine\bin")
        );
        reg.set(EnvScope::User, "Path", r"%TOOLS%\bin", true);
        assert_eq!(
            registry_path(&reg, &env).as_deref(),
            Some(r"C:\machine\bin;C:\mine\bin")
        );
        reg.remove(EnvScope::System, "TOOLS");
        reg.remove(EnvScope::User, "TOOLS");
        reg.remove(EnvScope::System, "Path");
        reg.remove(EnvScope::User, "Path");
        // The person's variable wins over the machine's, then this process's.
        reg.set(EnvScope::System, "TOOLS", r"C:\machine", false);
        assert_eq!(
            registry_var(&reg, "TOOLS", &env).as_deref(),
            Some(r"C:\machine")
        );
        reg.set(EnvScope::User, "tools", r"%USERPROFILE%\mine", true);
        assert_eq!(
            registry_var(&reg, "TOOLS", &env).as_deref(),
            Some(r"C:\Users\dev\mine")
        );
        assert_eq!(
            registry_var(&reg, "USERPROFILE", &env).as_deref(),
            Some(r"C:\Users\dev")
        );
    }

    #[test]
    fn windows_folders_come_from_the_environment() {
        let folders = WindowsFolders::from_lookup(|k| match k {
            "USERPROFILE" => Some(r"C:\Users\dev".into()),
            "APPDATA" => Some(" ".into()),
            "NVM_SYMLINK" => Some(r#""C:\nvm4w\nodejs""#.into()),
            _ => None,
        });
        assert_eq!(folders.user_profile, Some(PathBuf::from(r"C:\Users\dev")));
        assert_eq!(folders.app_data, None);
        assert_eq!(folders.nvm_symlink, Some(PathBuf::from(r"C:\nvm4w\nodejs")));
        assert!(windows_tool_dirs(&WindowsFolders::default()).is_empty());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn folders(root: &Path) -> WindowsFolders {
        WindowsFolders {
            user_profile: Some(root.join("home")),
            app_data: Some(root.join("roaming")),
            local_app_data: Some(root.join("local")),
            npm_prefix: Some(root.join("npm-prefix")),
            nvm_symlink: Some(root.join("nvm4w").join("nodejs")),
        }
    }

    fn resolver(root: &Path, registry: Arc<MemoryRegistry>) -> Resolver {
        Resolver {
            inherited: None,
            home: None,
            shell: None,
            npm_prefix: None,
            excluded: vec![],
            shell_env: vec![],
            timeout: Duration::from_secs(1),
            registry: Some(registry),
            windows: Some(folders(root)),
        }
    }

    #[test]
    fn windows_every_install_location_is_searched() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (home, roaming, local) = (root.join("home"), root.join("roaming"), root.join("local"));
        let want = [
            root.join("npm-prefix"),
            home.join(r".local\bin"),
            local.join(r"agy\bin"),
            roaming.join("npm"),
            local.join(r"Microsoft\WinGet\Links"),
            home.join(r"scoop\shims"),
            local.join("pnpm"),
            local.join(r"pnpm\bin"),
            home.join(r".bun\bin"),
            local.join(r"Volta\bin"),
            root.join(r"nvm4w\nodejs"),
            local.join(r"Programs\nodejs"),
            local.join(r"Programs\OpenAI\Codex\bin"),
            local.join("Programs"),
            home.join(r".opencode\bin"),
            home.join(r".cargo\bin"),
        ];
        assert_eq!(windows_tool_dirs(&folders(&root)), want);
        let cache = ToolPathCache::new(resolver(&root, Arc::default()));
        // Only folders that exist are searched.
        assert!(cache.refresh(Duration::ZERO).path.entries.is_empty());
        for dir in &want {
            std::fs::create_dir_all(dir).unwrap();
        }
        assert!(cache.quick_refresh());
        assert_eq!(cache.refresh(CACHE_AGE).path.entries, want);
        assert_eq!(cache.watched_dirs(), want);
    }

    #[test]
    fn windows_a_registry_path_changed_after_start_is_picked_up() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (system, old, new) = (
            root.join("system"),
            root.join(r"old\bin"),
            root.join(r"new\bin"),
        );
        let reg = Arc::new(MemoryRegistry::default());
        reg.set(
            EnvScope::System,
            "Path",
            &system.display().to_string(),
            false,
        );
        reg.set(
            EnvScope::User,
            "TAMMA_TEST_TOOLS",
            &root.join("old").display().to_string(),
            false,
        );
        reg.set(EnvScope::User, "Path", r"%TAMMA_TEST_TOOLS%\bin", true);
        let cache = ToolPathCache::new(resolver(&root, reg.clone()));
        let first = cache.refresh(Duration::ZERO);
        assert_eq!(first.path.login_shell.outcome(), "found");
        assert_eq!(cache.resolver().source(), "registry");
        assert_eq!(first.path.entries[..2], [system.clone(), old.clone()]);

        // An installer adds its folder to the user Path (and broadcasts WM_SETTINGCHANGE).
        reg.set(
            EnvScope::User,
            "Path",
            &format!(r"%TAMMA_TEST_TOOLS%\bin;{}", new.display()),
            true,
        );
        // A burst of checks shares one read; "Check again" reads it again.
        assert!(!cache.refresh(CACHE_AGE).fresh);
        std::thread::sleep(MIN_REREAD);
        let again = cache.refresh(Duration::ZERO);
        assert!(again.fresh && again.changed);
        assert_eq!(
            again.path.entries[..3],
            [system.clone(), old.clone(), new.clone()]
        );
        assert!(cache
            .current()
            .unwrap()
            .contains(&*new.display().to_string()));

        // A missing tool merges again without reading the registry; the next refresh reads it.
        reg.set(
            EnvScope::User,
            "TAMMA_TEST_TOOLS",
            &root.join("moved").display().to_string(),
            false,
        );
        assert!(!cache.quick_refresh());
        std::thread::sleep(MIN_REREAD);
        assert!(cache.refresh(Duration::ZERO).changed);
        assert!(cache
            .current()
            .unwrap()
            .contains(&*root.join(r"moved\bin").display().to_string()));
    }

    fn with_acl(dir: &Path, sddl: &str) {
        use windows_permissions::constants::{SeObjectType::SE_FILE_OBJECT, SecurityInformation};
        use windows_permissions::{wrappers, LocalBox, SecurityDescriptor};
        std::fs::create_dir_all(dir).expect("create the folder");
        let sd: LocalBox<SecurityDescriptor> = sddl.parse().expect("a valid SDDL");
        wrappers::SetNamedSecurityInfo(
            dir.as_os_str(),
            SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            Some(sd.dacl().expect("an access list")),
            None,
        )
        .expect("set the access list");
    }

    #[test]
    fn windows_a_folder_any_account_can_add_files_to_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        // The owner keeps full access, so the folders can be removed.
        let owner = "(A;OICI;FA;;;OW)";
        for (name, extra, skipped) in [
            ("everyone", "(A;OICI;FA;;;WD)", true),
            ("users-add-file", "(A;OICI;0x2;;;BU)", true),
            ("authenticated-modify", "(A;OICI;0x1301bf;;;AU)", true),
            ("users-generic-write", "(A;;GW;;;BU)", true),
            ("users-change-access", "(A;;WD;;;BU)", true),
            ("users-read", "(A;OICI;0x1200a9;;;BU)", false),
            // Like C:\ itself: a group may make folders, not files.
            ("authenticated-add-folder", "(A;;0x4;;;AU)", false),
            // Only for what is created inside, not the folder.
            ("authenticated-inherit-only", "(A;OICIIO;FA;;;AU)", false),
            ("owner-only", "", false),
        ] {
            let dir = root.join(name);
            with_acl(&dir, &format!("D:P{owner}{extra}"));
            assert_eq!(anyone_can_write(&dir), skipped, "{name}");
            assert_eq!(usable_entry(&dir, &[]), !skipped, "{name}");
        }
        // A folder that isn't there has no access list to read.
        assert!(!anyone_can_write(&root.join("missing")));
        assert_eq!(
            merge(
                Some(&format!(
                    "{};{}",
                    root.join("everyone").display(),
                    root.join("owner-only").display()
                )),
                None,
                &[],
                &[],
            ),
            vec![root.join("owner-only")]
        );
    }

    #[test]
    fn windows_relative_project_and_tamma_entries_are_dropped() {
        let tamma = PathBuf::from(r"C:\Users\dev\.tamma");
        let login = r".;bin;node_modules\.bin;C:\Users\dev\app\node_modules\.bin;C:\Users\dev\app\NODE_MODULES\.bin;C:\Users\dev\.tamma\worktrees\x\bin;\rooted;C:relative;C:\Users\dev\..\dev\bin;C:\Tools\bin";
        assert_eq!(
            merge(Some(login), None, &[], &[tamma]),
            vec![PathBuf::from(r"C:\Tools\bin")]
        );
        assert_eq!(
            sanitize(r".;bin;C:\Tools\bin;C:\Users\dev\app\node_modules\.bin;C:\Other"),
            r"C:\Tools\bin;C:\Other"
        );
    }
}
