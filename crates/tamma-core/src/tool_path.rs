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

use std::borrow::Cow;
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
/// folder): never a folder from a project. Includes nvm's default Node (`~/.nvm/alias/default`)
/// and the other Node version managers' folders ([`known_tool_dirs_with`], with no variables).
pub fn known_tool_dirs(home: Option<&Path>, npm_prefix: Option<&str>) -> Vec<PathBuf> {
    known_tool_dirs_with(home, npm_prefix, &|_| None)
}

/// [`known_tool_dirs`], with the version managers' own folder variables looked up by `var`
/// (`FNM_DIR`, `XDG_DATA_HOME`, `ASDF_DATA_DIR`, `MISE_DATA_DIR`). After the fixed folders:
///
/// - nvm: `~/.nvm/versions/node/<default>/bin` ([`nvm_default_bin`]);
/// - fnm: `aliases/default/bin` in its folder, else the newest `node-versions/*/installation/bin`
///   ([`fnm_node_dir`]). Its folder is `$FNM_DIR`, else `$XDG_DATA_HOME/fnm`,
///   `~/.local/share/fnm`, `~/Library/Application Support/fnm` (macOS) and `~/.fnm`. Never a
///   `fnm_multishells` folder ([`usable_entry`]);
/// - asdf: `$ASDF_DATA_DIR/shims`, else `~/.asdf/shims`;
/// - mise: `$MISE_DATA_DIR/shims`, else `$XDG_DATA_HOME/mise/shims`, else
///   `~/.local/share/mise/shims`.
pub fn known_tool_dirs_with(
    home: Option<&Path>,
    npm_prefix: Option<&str>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    let var = |k: &str| local_folder(&var(k)?);
    let mut dirs = Vec::new();
    if let Some(prefix) = npm_prefix.and_then(local_folder) {
        dirs.push(prefix.join("bin"));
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
    let xdg_data = var("XDG_DATA_HOME");
    let mut fnm_bases: Vec<PathBuf> = var("FNM_DIR").into_iter().collect();
    fnm_bases.extend(xdg_data.as_ref().map(|d| d.join("fnm")));
    if let Some(home) = home {
        fnm_bases.push(home.join(".local/share/fnm"));
        if cfg!(target_os = "macos") {
            fnm_bases.push(home.join("Library/Application Support/fnm"));
        }
        fnm_bases.push(home.join(".fnm"));
    }
    for base in fnm_bases {
        for dir in fnm_node_dirs(&base, false) {
            push_once(&mut dirs, dir);
        }
    }
    if let Some(asdf) = var("ASDF_DATA_DIR").or_else(|| home.map(|h| h.join(".asdf"))) {
        dirs.push(asdf.join("shims"));
    }
    let mise = var("MISE_DATA_DIR")
        .or_else(|| xdg_data.map(|d| d.join("mise")))
        .or_else(|| home.map(|h| h.join(".local/share/mise")));
    if let Some(mise) = mise {
        dirs.push(mise.join("shims"));
    }
    dirs
}

fn push_once(dirs: &mut Vec<PathBuf>, dir: PathBuf) {
    if !dirs.contains(&dir) {
        dirs.push(dir);
    }
}

/// All installed Node program folders under fnm's `base`: `aliases/default` first (only when it
/// leads into fnm's own `node-versions`), followed by every installed version in
/// `node-versions/<v>/installation` from newest to oldest (capped at 16, deduped against the
/// default alias). Does not filter out folders other accounts can write to: `merge`, `resolve_in`,
/// and `watched_dirs` still apply `usable_entry`, while lookup logs and `found_in_open_folder`
/// can report tools installed in an open folder (such as a redirected `%APPDATA%` on a secondary
/// Windows drive) instead of silently omitting them.
pub fn fnm_node_dirs(base: &Path, windows: bool) -> Vec<PathBuf> {
    if !is_local_absolute(base) {
        return Vec::new();
    }
    let programs = |root: PathBuf| if windows { root } else { root.join("bin") };
    let versions = base.join("node-versions");
    let Ok(real_versions) = std::fs::canonicalize(&versions) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen_real: Vec<PathBuf> = Vec::new();
    let alias_root = base.join("aliases").join("default");
    if let Ok(real_alias_root) = std::fs::canonicalize(&alias_root) {
        if real_alias_root.starts_with(&real_versions) {
            let alias = programs(alias_root);
            if alias.is_dir() {
                if let Ok(real_alias) = std::fs::canonicalize(&alias) {
                    seen_real.push(real_alias);
                }
                out.push(alias);
            }
        }
    }
    for name in versions_newest_first(&versions).into_iter().take(16) {
        let dir = programs(versions.join(name).join("installation"));
        if !dir.is_dir() {
            continue;
        }
        if let Ok(real_dir) = std::fs::canonicalize(&dir) {
            if seen_real.iter().any(|r| r == &real_dir) {
                continue;
            }
            seen_real.push(real_dir);
        }
        push_once(&mut out, dir);
    }
    out
}

/// The folder fnm's Node keeps its programs in, for fnm's folder `base`: its default alias
/// (`aliases/default`), else the newest installed version (`node-versions/<v>/installation`).
/// On Windows npm puts global programs (`claude.cmd`) beside `node.exe` at that root; elsewhere
/// in its `bin`. `None` when fnm has no Node there.
///
/// Never a `fnm_multishells` folder: `fnm env` makes one per shell, it is deleted later, and
/// a GUI app or service never has it.
///
/// The alias is used only when it leads into fnm's own `node-versions` folder and may be
/// searched ([`usable_entry`]); else the versions are tried from the highest down, and the
/// first that may be searched is used.
pub fn fnm_node_dir(base: &Path, windows: bool) -> Option<PathBuf> {
    let excluded = excluded_roots();
    fnm_node_dirs(base, windows)
        .into_iter()
        .find(|dir| usable_entry(dir, &excluded))
}

/// All installed nvm-windows version folders under `nvm_home`: the version `%NVM_SYMLINK%`
/// points at (`nvm use`) first, followed by all other version folders newest-first (capped at 16).
/// Open-folder filtering happens later in `merge`/`resolve_in` so lookup logs and
/// `found_in_open_folder` still see tools installed on secondary drives.
pub fn nvm_windows_dirs(nvm_home: &Path, symlink: Option<&Path>) -> Vec<PathBuf> {
    if !is_local_absolute(nvm_home) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(current) = symlink
        .filter(|s| is_local_absolute(s))
        .and_then(|s| std::fs::read_link(s).ok())
        .and_then(|target| target.file_name().map(|n| n.to_os_string()))
        .filter(|name| name.to_str().and_then(parse_version).is_some())
        .map(|name| nvm_home.join(name))
        .filter(|dir| dir.is_dir())
    {
        out.push(current);
    }
    for name in versions_newest_first(nvm_home).into_iter().take(16) {
        push_once(&mut out, nvm_home.join(name));
    }
    out
}

/// nvm-windows' Node in its folder `nvm_home` (`%NVM_HOME%`, `v22.1.0` folders): the version
/// `%NVM_SYMLINK%` points at (`nvm use`), else the newest one. The version's own folder, so it
/// is found even when the link is in a folder others can change (`C:\nvm4w\nodejs`).
/// Only a version folder that may be searched ([`usable_entry`]) is used.
pub fn nvm_windows_dir(nvm_home: &Path, symlink: Option<&Path>) -> Option<PathBuf> {
    let excluded = excluded_roots();
    nvm_windows_dirs(nvm_home, symlink)
        .into_iter()
        .find(|dir| usable_entry(dir, &excluded))
}

/// The folder in `dir` named for the highest version (`v22.11.0`, `22.1`): versions compare as
/// numbers, so `v10` is newer than `v9`. Only folders.
pub fn newest_version_in(dir: &Path) -> Option<String> {
    versions_newest_first(dir).into_iter().next()
}

/// The folders in `dir` named for a version, highest first (at most 256 are read).
fn versions_newest_first(dir: &Path) -> Vec<String> {
    if !is_local_absolute(dir) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(Vec<u64>, String)> = entries
        .take(256)
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().into_string().ok()?;
            let version = parse_version(&name)?;
            e.path().is_dir().then_some((version, name))
        })
        .collect();
    found.sort();
    found.into_iter().rev().map(|(_, name)| name).collect()
}

/// The folders that make a Windows install-folder list ([`windows_tool_dirs`]), from the
/// environment: `%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%`, the npm prefix, nvm-windows'
/// `%NVM_SYMLINK%` and `%NVM_HOME%`, fnm's `%FNM_DIR%` and mise's `%MISE_DATA_DIR%`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsFolders {
    pub user_profile: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub npm_prefix: Option<PathBuf>,
    pub nvm_symlink: Option<PathBuf>,
    pub nvm_home: Option<PathBuf>,
    pub fnm_dir: Option<PathBuf>,
    pub mise_data_dir: Option<PathBuf>,
}

/// The variables [`WindowsFolders`] reads that an installer sets in the registry: read there too,
/// so a version manager installed since Tamma started is found ([`Resolver::known_dirs`]).
pub const WINDOWS_MANAGER_VARS: [&str; 4] = ["NVM_SYMLINK", "NVM_HOME", "FNM_DIR", "MISE_DATA_DIR"];

impl WindowsFolders {
    /// From variables looked up by name. Empty values are unset, and so is any value that isn't
    /// a local absolute path ([`is_local_absolute`]): a relative one, or a network share, which
    /// is never touched.
    pub fn from_lookup(var: impl Fn(&str) -> Option<String>) -> Self {
        let get = |k: &str| local_folder(&var(k)?);
        WindowsFolders::from_paths(get)
    }

    fn from_paths(get: impl Fn(&str) -> Option<PathBuf>) -> Self {
        WindowsFolders {
            user_profile: get("USERPROFILE"),
            app_data: get("APPDATA"),
            local_app_data: get("LOCALAPPDATA"),
            npm_prefix: get("NPM_CONFIG_PREFIX"),
            nvm_symlink: get("NVM_SYMLINK"),
            nvm_home: get("NVM_HOME"),
            fnm_dir: get("FNM_DIR"),
            mise_data_dir: get("MISE_DATA_DIR"),
        }
    }

    /// The same folders, keeping only local absolute paths.
    fn local_only(&self) -> Self {
        let keep = |p: &Option<PathBuf>| p.clone().filter(|p| is_local_absolute(p));
        WindowsFolders {
            user_profile: keep(&self.user_profile),
            app_data: keep(&self.app_data),
            local_app_data: keep(&self.local_app_data),
            npm_prefix: keep(&self.npm_prefix),
            nvm_symlink: keep(&self.nvm_symlink),
            nvm_home: keep(&self.nvm_home),
            fnm_dir: keep(&self.fnm_dir),
            mise_data_dir: keep(&self.mise_data_dir),
        }
    }

    /// Sets the variable `name` (one of [`WINDOWS_MANAGER_VARS`]) to `value`.
    fn set_manager_var(&mut self, name: &str, value: PathBuf) {
        match name {
            "NVM_SYMLINK" => self.nvm_symlink = Some(value),
            "NVM_HOME" => self.nvm_home = Some(value),
            "FNM_DIR" => self.fnm_dir = Some(value),
            "MISE_DATA_DIR" => self.mise_data_dir = Some(value),
            _ => {}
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
/// - Node version managers' own folders, where npm puts global programs (`claude.cmd`) beside
///   that version's `node.exe`: nvm-windows' version in `%NVM_HOME%` (default
///   `%APPDATA%\nvm`, [`nvm_windows_dir`]); fnm's default alias, else its newest version, in
///   `%FNM_DIR%`, `%APPDATA%\fnm`, `%LOCALAPPDATA%\fnm` or `%USERPROFILE%\.fnm`
///   ([`fnm_node_dir`]; never `fnm_multishells`); mise's shims (`%MISE_DATA_DIR%\shims`, default
///   `%LOCALAPPDATA%\mise\shims`).
/// - Per-user installs under `%LOCALAPPDATA%\Programs`: Node, and Codex's installer
///   (`OpenAI\Codex\bin\codex.exe`).
/// - `%USERPROFILE%\.opencode\bin`, `%USERPROFILE%\.kimi-code\bin` (Kimi Code's installer,
///   `kimi.exe`; it adds the folder to the person's `PATH`, which a running Tamma doesn't see
///   until the registry is read again), `%USERPROFILE%\.cargo\bin`.
pub fn windows_tool_dirs(folders: &WindowsFolders) -> Vec<PathBuf> {
    let folders = &folders.local_only();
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
    let nvm_home =
        (folders.nvm_home.clone()).or_else(|| folders.app_data.as_ref().map(|d| d.join("nvm")));
    if let Some(h) = nvm_home.as_deref() {
        for dir in nvm_windows_dirs(h, folders.nvm_symlink.as_deref()) {
            push_once(&mut dirs, dir);
        }
    }
    let fnm_bases = [
        folders.fnm_dir.clone(),
        folders.app_data.as_ref().map(|d| d.join("fnm")),
        local.map(|d| d.join("fnm")),
        home.map(|h| h.join(".fnm")),
    ];
    for base in fnm_bases.into_iter().flatten() {
        for dir in fnm_node_dirs(&base, true) {
            push_once(&mut dirs, dir);
        }
    }
    let mise = (folders.mise_data_dir.clone()).or_else(|| local.map(|d| d.join("mise")));
    if let Some(mise) = mise {
        dirs.push(mise.join("shims"));
    }
    if let Some(local) = local {
        let programs = local.join("Programs");
        dirs.push(programs.join("nodejs"));
        dirs.push(programs.join("OpenAI").join("Codex").join("bin"));
        dirs.push(programs);
    }
    if let Some(home) = home {
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join(".kimi-code").join("bin"));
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
    // Only a local absolute folder: a relative one would be searched from the working folder.
    let home = get(first)
        .or_else(|| get(second))
        .filter(|h| local_folder(h).is_some());
    if is_windows {
        return windows_tool_dirs(&WindowsFolders::from_lookup(|k| {
            if k == "USERPROFILE" {
                home.clone()
            } else {
                get(k)
            }
        }));
    }
    known_tool_dirs_with(
        home.as_deref().map(Path::new),
        get("NPM_CONFIG_PREFIX").as_deref(),
        &get,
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

/// The environment Windows keeps in the registry, read-only: `HKCU\Environment` and
/// `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`, raw (a
/// `REG_EXPAND_SZ` value's `%VARS%` are expanded by [`registry_path`] and [`registry_var`]).
/// Both the daemon and the app read it, so a program installed after the app started (its
/// folder added to `Path`, which Explorer's copy may not have yet) is found by both.
#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRegistry;

#[cfg(windows)]
impl EnvRegistry for SystemRegistry {
    fn get(&self, scope: EnvScope, name: &str) -> Option<RegValue> {
        use winreg::enums::{RegType, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
        if name.is_empty() || name.contains('\0') {
            return None;
        }
        let (root, subkey) = match scope {
            EnvScope::User => (HKEY_CURRENT_USER, "Environment"),
            EnvScope::System => (
                HKEY_LOCAL_MACHINE,
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            ),
        };
        // `get_raw_value` asks again with a larger buffer while Windows answers
        // `ERROR_MORE_DATA` (winreg 0.56, `RegKey::get_raw_value`), so a value an installer
        // makes longer between the size query and the read is read whole, not lost.
        let raw = winreg::RegKey::predef(root)
            .open_subkey_with_flags(subkey, KEY_READ)
            .ok()?
            .get_raw_value(name)
            .ok()?;
        let expand = match raw.vtype {
            RegType::REG_SZ => false,
            RegType::REG_EXPAND_SZ => true,
            _ => return None,
        };
        reg_string(&raw.bytes).map(|value| RegValue { value, expand })
    }
}

/// A registry string's UTF-16 bytes as text, its terminating NULs dropped; `None` for one with
/// a NUL inside (it would cut the value short, and can't go in an environment) or over 1 MiB.
pub fn reg_string(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 2 << 20 {
        return None;
    }
    let mut units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    (!units.contains(&0)).then(|| String::from_utf16_lossy(&units))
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

/// One installed program as Windows lists it under "Apps" (the `Uninstall` keys in `HKCU` and
/// `HKLM`, and `WOW6432Node`): its name and install folder. Nothing else is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    /// `DisplayName`, such as `Antigravity 2.37.0`.
    pub name: String,
    /// `InstallLocation`, else the folder of `DisplayIcon`'s program.
    pub folder: PathBuf,
}

/// The programs Windows lists as installed. The daemon reads the real registry, read-only;
/// tests use [`MemoryApps`]. Used only to tell "the app is installed but its command-line tool
/// isn't" from "nothing is installed".
pub trait AppRegistry: Send + Sync + std::fmt::Debug {
    fn installed(&self) -> Vec<InstalledApp>;
}

/// Installed programs held in memory, for tests.
#[derive(Debug, Default)]
pub struct MemoryApps(pub Vec<InstalledApp>);

impl AppRegistry for MemoryApps {
    fn installed(&self) -> Vec<InstalledApp> {
        self.0.clone()
    }
}

static APPS: std::sync::OnceLock<Arc<dyn AppRegistry>> = std::sync::OnceLock::new();

/// Makes `apps` this process's list of installed programs (the daemon on Windows, once at
/// start). Later calls are ignored.
pub fn install_app_registry(apps: Arc<dyn AppRegistry>) {
    let _ = APPS.set(apps);
}

/// This process's list of installed programs, when one was installed.
pub fn app_registry() -> Option<&'static Arc<dyn AppRegistry>> {
    APPS.get()
}

/// The install folders of the programs in `apps` named `name` (case ignored), or `name`
/// followed by a version (`Antigravity 2.37.0`, as electron-builder names it), that exist.
pub fn installed_app_folders(apps: &[InstalledApp], name: &str) -> Vec<PathBuf> {
    apps.iter()
        .filter(|app| {
            let display = app.name.trim();
            display.eq_ignore_ascii_case(name)
                || display
                    .get(..name.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(name))
                    && display[name.len()..]
                        .strip_prefix(' ')
                        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .map(|app| app.folder.clone())
        .filter(|folder| is_local_absolute(folder) && folder.is_dir())
        .collect()
}

/// The folder an "Apps" entry names: its `InstallLocation`, else the folder of the program its
/// `DisplayIcon` names (`"C:\…\App.exe",0`). Only a local absolute folder
/// ([`is_local_absolute`]); `None` otherwise (`msiexec.exe,0` names no folder).
pub fn app_folder(location: Option<&str>, icon: Option<&str>) -> Option<PathBuf> {
    if let Some(folder) = location.and_then(local_folder) {
        return Some(folder);
    }
    let raw = icon?.trim();
    let program = match raw.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => raw.rsplit_once(',').map_or(raw, |(p, _)| p),
    };
    let parent = Path::new(program.trim()).parent()?;
    (!parent.as_os_str().is_empty() && is_local_absolute(parent)).then(|| parent.to_path_buf())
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

/// A value from `scope` with its `%VARS%` expanded as Windows does when it builds a program's
/// environment: a system value with the machine's variables, a user value with the person's
/// then the machine's, then this process's (`%PATH%` is this process's).
fn expand_registry_value(
    reg: &dyn EnvRegistry,
    scope: EnvScope,
    v: RegValue,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> String {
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
}

/// The `PATH` a program started now would get, as Windows builds it: the system `Path`, then
/// the user's, each with its `%VARS%` expanded in Windows' stages (the system `Path` with the
/// machine's variables, the user's with the person's then the machine's; then this process's;
/// `%PATH%` is this process's). A value with a NUL in it is ignored. `None` when neither is set.
pub fn registry_path(
    reg: &dyn EnvRegistry,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let expand_in =
        |scope: EnvScope, v: RegValue| expand_registry_value(reg, scope, v, process_env);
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
/// programs), not a folder that belongs to one shell or another app ([`not_the_persons`]), and
/// not a folder anyone can write to (such as `/tmp`).
///
/// A path that isn't local ([`is_local_absolute`]: a network share or a device) is refused
/// before anything on disk is read. The checks hold for the path as written, with Windows'
/// short (8.3) names expanded ([`long_form`]), and with its links resolved; a folder that is
/// gone (or can't be expanded or resolved) is dropped.
pub fn usable_entry(entry: &Path, excluded: &[PathBuf]) -> bool {
    entry_skip_reason(entry, excluded).is_none()
}

/// Why [`usable_entry`] refuses `entry`, written as the log reads it (`folder missing`, or
/// `skipped: …` naming the check that failed), or `None` when it may be searched. These are
/// [`usable_entry`]'s checks, in its order: the reason is always the one that refused it.
pub fn entry_skip_reason(entry: &Path, excluded: &[PathBuf]) -> Option<Cow<'static, str>> {
    if let Some(why) = lexical_skip_reason(entry) {
        return Some(format!("skipped: {why}").into());
    }
    let Some(long) = long_form(entry) else {
        return Some(
            "skipped: its short (8.3) name can't be expanded, or leads through a link".into(),
        );
    };
    if let Some(why) = lexical_skip_reason(&long) {
        return Some(format!("skipped: its long name is {why}").into());
    }
    let facts = folder_facts(entry);
    let Some(real) = facts.real.as_deref() else {
        return Some("folder missing".into());
    };
    if let Some(why) = lexical_skip_reason(real) {
        return Some(format!("skipped: it leads to {}, which is {why}", real.display()).into());
    }
    if inside_any_with(entry, Some(real), excluded) {
        return Some("skipped: Tamma's own folder or a task's worktree".into());
    }
    if facts.writable_by_others {
        return Some("skipped: other accounts on this computer can change this folder".into());
    }
    None
}

/// The checks in [`usable_entry`] that read nothing from disk: local and absolute, no `.` or
/// `..`, no `node_modules`, and not a folder of one shell or another app.
pub fn lexically_usable(path: &Path) -> bool {
    lexical_skip_reason(path).is_none()
}

/// Which of [`lexically_usable`]'s checks `path` fails, in its order, or `None`.
pub fn lexical_skip_reason(path: &Path) -> Option<&'static str> {
    if !is_local_absolute(path) {
        Some("not a full path on this computer (relative, a network share or a device)")
    } else if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        Some("a path with `.` or `..` in it")
    } else if in_node_modules(path) {
        Some("inside a project's node_modules")
    } else if not_the_persons(path) {
        Some("not the person's own install (a shell session's folder or another app's copy)")
    } else {
        None
    }
}

/// Whether `path` is absolute and on this computer. On Windows only a drive path (`C:\…`, or
/// `\\?\C:\…`) counts: a network share (`\\host\share`, `//host/share`, `\\?\UNC\…`), a
/// device (`\\.\…`) or a drive-relative path (`C:x`) is not, and is never opened, since
/// opening a share sends the person's sign-in to it and may run a program from it.
pub fn is_local_absolute(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        match path.components().next() {
            Some(Component::Prefix(p)) => {
                matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) && path.has_root()
            }
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

/// A folder from a variable or the registry, when it is a local absolute path (quotes and
/// spaces around it removed); `None` for anything else.
pub fn local_folder(raw: &str) -> Option<PathBuf> {
    let value = raw.trim().trim_matches('"').trim();
    let path = PathBuf::from(value);
    (!value.is_empty() && !value.contains('\0') && is_local_absolute(&path)).then_some(path)
}

/// Whether `value` is a program name to look up (one plain name, such as `claude`), rather
/// than a path. Anything with a folder separator, a `:` (`C:claude.exe` would be found in the
/// working folder of drive C), a leading `~`, or that isn't a single name is a path.
pub fn is_bare_program_name(value: &str) -> bool {
    let mut parts = Path::new(value).components();
    !value.is_empty()
        && !value.contains([':', '/', '\\', '\0'])
        && !value.starts_with('~')
        && matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        )
}

/// Expands Windows' short (8.3) names in a path (`PROGRA~1`). The daemon installs one that
/// uses `GetLongPathNameW`; `None` when the path can't be expanded (it is gone).
pub type LongPathExpander = fn(&Path) -> Option<PathBuf>;

static LONG_PATHS: std::sync::OnceLock<LongPathExpander> = std::sync::OnceLock::new();

/// Makes `expand` this process's short-name expander (once; later calls are ignored).
pub fn install_long_path_expander(expand: LongPathExpander) {
    let _ = LONG_PATHS.set(expand);
}

/// `path` with Windows' short (8.3) names expanded, so `FNM_MU~1` is checked as
/// `fnm_multishells`. Elsewhere, and for a path with no `~` in a name, `path` itself (nothing
/// is read). Without an expander installed, each name with a `~` is expanded by resolving the
/// path up to it ([`std::fs::canonicalize`] gives long names); a name that is itself a link or junction
/// can't be expanded that way, and a path that can't be expanded is `None`: it is dropped
/// rather than trusted.
pub fn long_form(path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) || !component_names(path).any(|n| n.contains('~')) {
        return Some(path.to_path_buf());
    }
    note_disk_read();
    if let Some(expand) = LONG_PATHS.get() {
        return expand(path);
    }
    let mut out = PathBuf::new();
    for part in path.components() {
        out.push(part);
        if let Component::Normal(name) = part {
            if name.to_string_lossy().contains('~') {
                let meta = std::fs::symlink_metadata(&out).ok()?;
                if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                    return None;
                }
                out = std::fs::canonicalize(&out).ok()?;
            }
        }
    }
    Some(out)
}

/// Whether `meta` is of a Windows reparse point: a junction or other link that
/// `is_symlink` doesn't report.
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

#[cfg(test)]
thread_local! {
    static DISK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts reads from disk on this thread, for tests that check a path is refused first.
fn note_disk_read() {
    #[cfg(test)]
    DISK_READS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn disk_reads() -> usize {
    DISK_READS.with(std::cell::Cell::get)
}

/// Folders a tool is never looked for in, even when they are on the `PATH` Tamma inherited:
///
/// - fnm's `fnm_multishells\<id>`: a link `fnm env` makes for one shell. A GUI app or service
///   never has it, fnm deletes it later, and a stale one could be replaced;
/// - another app's private copies of tools: anything in a `.t3` folder (T3 Code's
///   `~/.t3/tools/…`), and any `tools\…\versions\<hash>` folder an app manages for itself.
///   They change and are removed when that app updates, and they aren't the person's install.
///
/// The person may still choose such a program by hand ([`other_apps_copy`] names it).
pub fn not_the_persons(path: &Path) -> bool {
    temporary_shell_folder(path) || other_apps_copy(path)
}

/// Each name in `path` as Windows compares it: case aside, without the dots and spaces it
/// drops from the end of a name (`fnm_multishells.` is `fnm_multishells`).
fn component_names(path: &Path) -> impl Iterator<Item = String> + '_ {
    path.components().filter_map(|c| match c {
        Component::Normal(n) => Some(n.to_string_lossy().trim_end_matches(['.', ' ']).to_owned()),
        _ => None,
    })
}

/// Whether `path` is in fnm's per-shell folder (`fnm_multishells`, case ignored).
fn temporary_shell_folder(path: &Path) -> bool {
    component_names(path).any(|n| n.eq_ignore_ascii_case("fnm_multishells"))
}

/// Whether `path` is in another app's private tool folder: a `.t3` folder, or a
/// `tools\…\versions\<hash>` folder (a hash: 32 or more hexadecimal characters).
pub fn other_apps_copy(path: &Path) -> bool {
    let names: Vec<String> = component_names(path).collect();
    let hash = |n: &str| n.len() >= 32 && n.bytes().all(|b| b.is_ascii_hexdigit());
    names.iter().any(|n| n.eq_ignore_ascii_case(".t3"))
        || names.iter().enumerate().any(|(i, n)| {
            n.eq_ignore_ascii_case("versions")
                && names.get(i + 1).is_some_and(|next| hash(next))
                && names[..i].iter().any(|t| t.eq_ignore_ascii_case("tools"))
        })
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
    /// True on Windows when the folder's only broad write ACE(s) are Windows' default NTFS
    /// volume-root inherited `Authenticated Users` (`S-1-5-11`) / `Users` (`S-1-5-32-545`)
    /// write ACEs on a trusted-owner directory. Callers checking an executable inside such a
    /// folder also verify that the executable itself has a trusted owner.
    inherited_volume_write: bool,
}

type FolderFactsCache =
    std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (std::time::Instant, FolderFacts)>>>;

/// [`FolderFacts`] for `dir`, read again when older than [`FOLDER_FACTS_AGE`].
fn folder_facts(dir: &Path) -> FolderFacts {
    static CACHE: FolderFactsCache = std::sync::Mutex::new(None);
    folder_facts_in(dir, &CACHE)
}

fn folder_facts_in(dir: &Path, cache: &FolderFactsCache) -> FolderFacts {
    use std::collections::HashMap;
    use std::time::Instant;
    if let Some((at, facts)) = cache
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
    note_disk_read();
    let (writable_by_others, inherited_volume_write) = folder_write_status(dir);
    let facts = FolderFacts {
        real: std::fs::canonicalize(dir).ok(),
        writable_by_others,
        inherited_volume_write,
    };
    // A folder that isn't there is read again next time: it may be created any moment.
    if facts.real.is_none() {
        return facts;
    }
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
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
    component_names(path).any(|n| n.eq_ignore_ascii_case("node_modules"))
}

/// Whether another account on this computer could add a program to `dir` (it is world-writable,
/// or on Windows its access list lets Everyone, INTERACTIVE, BATCH, SERVICE, ANONYMOUS LOGON,
/// or an explicit/elevated/untrusted-owner Users or Authenticated Users entry add files): such a
/// folder is never searched ([`usable_entry`]).
///
/// On Windows, default NTFS volume-root inheritance (`Authenticated Users` Modify or `Users`
/// WriteData inherited all the way from `C:\`, `D:\`, `E:\`, … without `WriteDac`/`WriteOwner`/
/// `GenericAll`) is accepted on directories owned by the current user, Administrators, SYSTEM, or
/// TrustedInstaller; [`writable_by_others_for_file`] and [`usable_program`] additionally require
/// that executables inside such folders have a trusted owner.
pub fn writable_by_others(dir: &Path) -> bool {
    folder_facts(dir).writable_by_others
}

/// Like [`writable_by_others`], and when `dir` only passed via Windows' default volume-root
/// inherited `Authenticated Users` / `Users` write ACE, also rejects `file` unless `file` itself
/// is owned by the current user, Administrators, SYSTEM, or TrustedInstaller.
pub fn writable_by_others_for_file(dir: &Path, file: &Path) -> bool {
    let facts = folder_facts(dir);
    facts.writable_by_others || (facts.inherited_volume_write && !has_trusted_owner(file))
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
/// A caller that must refuse a path it can't resolve reads `real` itself and refuses on
/// failure, rather than passing `None`.
pub fn inside_any_with(path: &Path, real: Option<&Path>, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| {
        let real_root = folder_facts(root).real;
        [Some(path), real]
            .into_iter()
            .flatten()
            .any(|p| p.starts_with(root) || real_root.as_ref().is_some_and(|r| p.starts_with(r)))
    })
}

/// A program found by name may be run:
///
/// - the path as written (and with short names expanded) passes [`lexically_usable`]: so a
///   program straight in a project's `node_modules/.bin` is never run;
/// - where its link points is local, isn't a folder that isn't the person's
///   ([`not_the_persons`]), isn't inside the folders no tool comes from (Tamma's data folder,
///   with its worktrees);
/// - neither the folder it is in nor the folder its link leads to can be changed by other
///   accounts.
///
/// Where the link points may be inside `node_modules`: every `npm install -g` program is a link
/// such as `bin/claude -> ../lib/node_modules/@anthropic-ai/claude-code/cli.js`.
pub fn usable_program(path: &Path) -> bool {
    if !lexically_usable(path) {
        return false;
    }
    let (Some(long), Ok(real)) = (long_form(path), std::fs::canonicalize(path)) else {
        return false;
    };
    lexically_usable(&long)
        && is_local_absolute(&real)
        && !not_the_persons(&real)
        && !inside_any_with(path, Some(&real), &excluded_roots())
        && path
            .parent()
            .is_some_and(|dir| !writable_by_others_for_file(dir, path))
        && real
            .parent()
            .is_some_and(|dir| !writable_by_others_for_file(dir, &real))
}

static EXCLUDED: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();

/// Makes `roots` (Tamma's data folder, with its worktrees) the folders no tool comes from in
/// this process, on every system, whether or not a tool `PATH` cache is installed. Once; later
/// calls are ignored.
pub fn set_excluded_roots(roots: Vec<PathBuf>) {
    let _ = EXCLUDED.set(roots);
}

/// The folders no tool comes from, for this process: those set with [`set_excluded_roots`],
/// and the installed cache's.
pub fn excluded_roots() -> Vec<PathBuf> {
    let mut roots = EXCLUDED.get().cloned().unwrap_or_default();
    for root in global()
        .map(|c| c.resolver.excluded.clone())
        .unwrap_or_default()
    {
        push_once(&mut roots, root);
    }
    roots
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

/// Broad Windows SIDs that are never forgiven as NTFS volume-root defaults:
/// Everyone, INTERACTIVE (`C:\Users\Public`), BATCH, SERVICE, ANONYMOUS LOGON.
#[cfg(any(windows, test))]
const WINDOWS_ALWAYS_BROAD_SIDS: &[&str] = &["S-1-1-0", "S-1-5-4", "S-1-5-3", "S-1-5-6", "S-1-5-7"];

/// Windows SIDs that default NTFS volume roots (`C:\`, `D:\`, `E:\`, …) propagate via
/// inheritance to user-created subdirectories (`Authenticated Users` Modify, `Users` WriteData).
#[cfg(any(windows, test))]
const WINDOWS_VOLUME_DEFAULT_SIDS: &[&str] = &["S-1-5-11", "S-1-5-32-545"];

/// Simplified, platform-independent view of a single Windows allow ACE used by
/// [`classify_windows_dacl_records`] so the volume-root inheritance logic is tested on every OS.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsAllowAce {
    sid: String,
    inherit_only: bool,
    inherited: bool,
    container_inherit: bool,
    /// `FILE_ADD_FILE` (bit 1), `GenericWrite`, `GenericAll`, `WriteDac`, or `WriteOwner`.
    has_write: bool,
    /// `GenericAll`, `WriteDac`, or `WriteOwner` (never forgiven as a benign volume default).
    has_elevated: bool,
}

/// Classification of one directory's DACL under [`classify_windows_dacl_records`].
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowsDaclClass {
    /// No broad write ACEs at all.
    Clean,
    /// Only inherited, non-elevated `Authenticated Users` / `Users` write ACEs (bitmask of
    /// `[has_au, has_users]`). Safe only when the folder has a trusted owner and every ancestor
    /// up to the volume root confirms the ACE came from the volume root's default inheritance.
    InheritedVolumeCandidate { au: bool, users: bool },
    /// Truly broad, explicit, or elevated write access.
    WritableByOthers,
}

#[cfg(any(windows, test))]
fn classify_windows_dacl_records(aces: &[WindowsAllowAce]) -> WindowsDaclClass {
    let mut au = false;
    let mut users = false;
    for ace in aces {
        if ace.inherit_only || !ace.has_write {
            continue;
        }
        if WINDOWS_ALWAYS_BROAD_SIDS.contains(&ace.sid.as_str()) {
            return WindowsDaclClass::WritableByOthers;
        }
        if WINDOWS_VOLUME_DEFAULT_SIDS.contains(&ace.sid.as_str()) {
            if !ace.inherited || ace.has_elevated {
                return WindowsDaclClass::WritableByOthers;
            }
            if ace.sid == "S-1-5-11" {
                au = true;
            } else {
                users = true;
            }
        }
    }
    if au || users {
        WindowsDaclClass::InheritedVolumeCandidate { au, users }
    } else {
        WindowsDaclClass::Clean
    }
}

/// Checks an ancestor chain (from immediate parent up to volume root, where the last slice is
/// the volume root) to prove that `au` / `users` inherited write ACEs came from the volume root
/// rather than an explicit grant on an intermediate shared folder.
///
/// Security note: Windows' default secondary-drive NTFS ACL (`Authenticated Users:(OI)(CI)(M)`)
/// grants Object Inherit + Modify on `D:`/`E:` volumes (on a multi-user Windows host another
/// authenticated account could overwrite an existing file in place while preserving its owner).
/// On personal single-user Windows hosts where `%APPDATA%` or tools live on `D:`/`E:` or
/// `C:\<tool>`, requiring volume-root provenance + trusted directory/ancestor/file ownership +
/// rejecting any explicit/elevated/broad intermediate ACEs preserves protection against public
/// folders, explicit shares, and untrusted-owner drops without breaking standard Windows setups.
#[cfg(any(windows, test))]
fn ancestors_confirm_volume_default(
    ancestors: &[Vec<WindowsAllowAce>],
    need_au: bool,
    need_users: bool,
) -> bool {
    let Some((root, intermediates)) = ancestors.split_last() else {
        return false;
    };
    // Reject any intermediate ancestor carrying an explicit or broad write/delete ACE
    // (Everyone, INTERACTIVE, BATCH, SERVICE, ANONYMOUS LOGON), even if non-inheriting.
    for level in intermediates {
        for ace in level {
            if !ace.inherit_only
                && ace.has_write
                && WINDOWS_ALWAYS_BROAD_SIDS.contains(&ace.sid.as_str())
            {
                return false;
            }
        }
    }
    let check_sid = |sid: &str| -> bool {
        // Every intermediate ancestor may only carry this SID's write ACE as an inherited,
        // non-elevated ACE — an explicit (non-inherited) grant on an intermediate folder like
        // `C:\Users\Alice\Shared` fails closed.
        for level in intermediates {
            for ace in level {
                if ace.sid == sid && ace.has_write && (!ace.inherited || ace.has_elevated) {
                    return false;
                }
            }
        }
        // The volume root itself must carry a ContainerInherit non-elevated write ACE for this
        // SID (`InheritOnly` is allowed on the root: `C:\` uses `(OI)(CI)(IO)(M)` / `(CI)(IO)(WD)`).
        root.iter().any(|ace| {
            ace.sid == sid && ace.container_inherit && ace.has_write && !ace.has_elevated
        })
    };
    (!need_au || check_sid("S-1-5-11")) && (!need_users || check_sid("S-1-5-32-545"))
}

#[cfg(unix)]
fn folder_write_status(dir: &Path) -> (bool, bool) {
    use std::os::unix::fs::PermissionsExt;
    let writable = std::fs::metadata(dir).is_ok_and(|m| m.permissions().mode() & 0o002 != 0);
    (writable, false)
}

#[cfg(not(windows))]
fn has_trusted_owner(_path: &Path) -> bool {
    true
}

#[cfg(windows)]
fn is_trusted_owner_sid(owner: &windows_permissions::Sid) -> bool {
    use windows_permissions::{utilities, LocalBox, Sid};
    static CURRENT_USER_SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let owner_str = owner.to_string();
    if matches!(
        owner_str.as_str(),
        // BUILTIN\Administrators, NT AUTHORITY\SYSTEM, NT SERVICE\TrustedInstaller
        "S-1-5-32-544"
            | "S-1-5-18"
            | "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
    ) {
        return true;
    }
    let current = CURRENT_USER_SID
        .get_or_init(|| utilities::current_process_sid().ok().map(|s| s.to_string()));
    if let Some(cur) = current.as_deref() {
        if owner_str == cur {
            return true;
        }
        if let Ok(cur_sid) = cur.parse::<LocalBox<Sid>>() {
            return *owner == *cur_sid;
        }
    }
    false
}

#[cfg(windows)]
fn has_trusted_owner(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_permissions::constants::{SeObjectType::SE_FILE_OBJECT, SecurityInformation};
    use windows_permissions::wrappers;
    // `GetNamedSecurityInfoW` follows symlinks/reparse points; reject them first so another user
    // cannot point a symlink at a SYSTEM- or victim-owned file to pass the owner check.
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    {
        return false;
    }
    let Ok(sd) = wrappers::GetNamedSecurityInfo(
        path.as_os_str(),
        SE_FILE_OBJECT,
        SecurityInformation::Owner,
    ) else {
        return false;
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sd.owner().is_some_and(is_trusted_owner_sid)
    }))
    .unwrap_or(false)
}

#[cfg(windows)]
fn read_windows_allow_aces(
    sd: &windows_permissions::SecurityDescriptor,
) -> Option<Vec<WindowsAllowAce>> {
    use windows_permissions::constants::{AccessRights, AceFlags, AceType};
    let acl = sd.dacl()?;
    let write = AccessRights::Bit1
        | AccessRights::GenericWrite
        | AccessRights::GenericAll
        | AccessRights::WriteDac
        | AccessRights::WriteOwner;
    let elevated = AccessRights::GenericAll | AccessRights::WriteDac | AccessRights::WriteOwner;
    let mut out = Vec::new();
    for i in 0..acl.len() {
        let Some(ace) = acl.get_ace(i) else {
            continue;
        };
        if !matches!(
            ace.ace_type(),
            AceType::ACCESS_ALLOWED_ACE_TYPE
                | AceType::ACCESS_ALLOWED_CALLBACK_ACE_TYPE
                | AceType::ACCESS_ALLOWED_OBJECT_ACE_TYPE
                | AceType::ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE
        ) {
            continue;
        }
        let Some(sid) = ace.sid() else {
            continue;
        };
        let mask = ace.mask();
        let flags = ace.flags();
        out.push(WindowsAllowAce {
            sid: sid.to_string(),
            inherit_only: flags.contains(AceFlags::InheritOnly),
            inherited: flags.contains(AceFlags::Inherited),
            container_inherit: flags.contains(AceFlags::ContainerInherit),
            has_write: mask.intersects(write),
            has_elevated: mask.intersects(elevated),
        });
    }
    Some(out)
}

#[cfg(windows)]
fn came_from_volume_root(dir: &Path, need_au: bool, need_users: bool) -> bool {
    use windows_permissions::constants::{SeObjectType::SE_FILE_OBJECT, SecurityInformation};
    use windows_permissions::wrappers;
    let Ok(real) = std::fs::canonicalize(dir) else {
        return false;
    };
    let mut ancestors = Vec::new();
    for ancestor in real.ancestors().skip(1) {
        let is_root = ancestor.parent().is_none();
        let info = if is_root {
            SecurityInformation::Dacl
        } else {
            SecurityInformation::Dacl | SecurityInformation::Owner
        };
        let Ok(sd) = wrappers::GetNamedSecurityInfo(ancestor.as_os_str(), SE_FILE_OBJECT, info)
        else {
            return false;
        };
        let Ok(Some(aces)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !is_root && !sd.owner().is_some_and(is_trusted_owner_sid) {
                return None;
            }
            read_windows_allow_aces(&sd)
        })) else {
            return false;
        };
        ancestors.push(aces);
    }
    ancestors_confirm_volume_default(&ancestors, need_au, need_users)
}

/// Whether the folder's access list lets a broad group (Everyone, INTERACTIVE, BATCH, SERVICE,
/// ANONYMOUS LOGON, or an explicit/elevated/untrusted-owner Users or Authenticated Users entry)
/// add a file to it (or write to it, or change its access or owner).
///
/// Returns `(writable_by_others, inherited_volume_write)`. Deny entries are not subtracted, so a
/// folder that allows such a group and denies it again is still skipped. A folder that isn't
/// there has nothing to check; one that is there but whose access list can't be read is not
/// trusted (counts as writable).
#[cfg(windows)]
fn folder_write_status(dir: &Path) -> (bool, bool) {
    use windows_permissions::constants::{SeObjectType::SE_FILE_OBJECT, SecurityInformation};
    use windows_permissions::wrappers;
    let Ok(sd) = wrappers::GetNamedSecurityInfo(
        dir.as_os_str(),
        SE_FILE_OBJECT,
        SecurityInformation::Dacl | SecurityInformation::Owner,
    ) else {
        return (std::fs::symlink_metadata(dir).is_ok(), false);
    };
    // The wrapper panics on an entry type it doesn't know; such a folder is not trusted.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // No access list at all: everyone has full access.
        let Some(aces) = read_windows_allow_aces(&sd) else {
            return (true, false);
        };
        match classify_windows_dacl_records(&aces) {
            WindowsDaclClass::Clean => (false, false),
            WindowsDaclClass::WritableByOthers => (true, false),
            WindowsDaclClass::InheritedVolumeCandidate { au, users } => {
                if sd.owner().is_some_and(is_trusted_owner_sid)
                    && came_from_volume_root(dir, au, users)
                {
                    (false, true)
                } else {
                    (true, false)
                }
            }
        }
    }))
    .unwrap_or((true, false))
}

#[cfg(not(any(unix, windows)))]
fn folder_write_status(_dir: &Path) -> (bool, bool) {
    (false, false)
}

#[cfg(all(test, windows))]
fn anyone_can_write(dir: &Path) -> bool {
    folder_write_status(dir).0
}

/// `path` with the folder of `program` first when that folder has its own Node (`node.exe` on
/// Windows, `node` elsewhere): a program npm installed in a Node version manager's folder (or
/// beside a per-user Node) then runs with that Node, never with one found elsewhere on `PATH`.
/// Unchanged when the folder has no Node or may not be searched ([`usable_entry`]).
pub fn with_own_node_first(path: &str, program: &Path, excluded: &[PathBuf]) -> String {
    let Some(dir) = program.parent().filter(|d| is_local_absolute(d)) else {
        return path.to_owned();
    };
    let node = if cfg!(windows) { "node.exe" } else { "node" };
    let node_path = dir.join(node);
    if !node_path.is_file()
        || !usable_entry(dir, excluded)
        || writable_by_others_for_file(dir, &node_path)
    {
        return path.to_owned();
    }
    let mut entries = vec![dir.to_path_buf()];
    entries.extend(split(path).into_iter().filter(|p| p != dir));
    std::env::join_paths(entries)
        .ok()
        .and_then(|s| s.into_string().ok())
        .unwrap_or_else(|| path.to_owned())
}

/// Splits a `PATH` value into its entries (empty ones dropped).
pub fn split(path: &str) -> Vec<PathBuf> {
    std::env::split_paths(path)
        .filter(|p| !p.as_os_str().is_empty())
        .collect()
}

/// One spelling for a `PATH` folder: separators at the end removed (the root of a drive or of
/// the file system kept as it is), so `C:\Program Files\dotnet\` from the registry and
/// `C:\Program Files\dotnet` from the inherited `PATH` are one entry. A name that isn't
/// Unicode is kept as written.
pub fn normalized_entry(entry: &Path) -> PathBuf {
    match entry.to_str() {
        Some(text) => PathBuf::from(trim_end_separators(text, cfg!(windows))),
        None => entry.to_path_buf(),
    }
}

/// Whether two [`normalized_entry`] folders are the same `PATH` entry: on Windows regardless
/// of letter case, as Windows compares names.
pub fn same_entry(a: &Path, b: &Path) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => same_entry_text(a, b, cfg!(windows)),
        _ => a == b,
    }
}

fn trim_end_separators(text: &str, windows: bool) -> &str {
    let separators: &[char] = if windows { &['\\', '/'] } else { &['/'] };
    let trimmed = text.trim_end_matches(separators);
    if trimmed.is_empty() {
        // `/` (or `\`): the root itself.
        return &text[..text.len().min(1)];
    }
    if windows && trimmed.len() == 2 && trimmed.ends_with(':') && text.len() > 2 {
        // `C:\`: a drive's root (`C:` alone means that drive's current folder).
        return &text[..3];
    }
    trimmed
}

fn same_entry_text(a: &str, b: &str, windows: bool) -> bool {
    if windows {
        a == b || a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// The merged `PATH`: the login shell's entries first (the person's own order), then the
/// inherited ones, then the known folders that exist. Each folder once, however it is written
/// ([`normalized_entry`], [`same_entry`]: the first spelling is kept), and only
/// [`usable_entry`] ones.
pub fn merge(
    login: Option<&str>,
    inherited: Option<&str>,
    known: &[PathBuf],
    excluded: &[PathBuf],
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        let p = normalized_entry(&p);
        if !out.iter().any(|o| same_entry(o, &p)) && usable_entry(&p, excluded) {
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
        // Only folders that exist are kept ([`usable_entry`] drops one that is gone).
        add(p.clone());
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
    use crate::process::Cmd;
    use std::process::Stdio;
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
    let mut cmd = Cmd::new(shell);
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
    // A shell just installed or replaced can briefly be "busy" on Linux (ETXTBSY): a process
    // another thread forked while the file was open for writing holds it until its own exec.
    let Ok(mut child) = cmd.spawn_retrying() else {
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
    /// macOS and Linux: the version managers' folder variables ([`UNIX_MANAGER_VARS`]) Tamma
    /// was started with, for [`known_tool_dirs_with`].
    pub manager_vars: Vec<(&'static str, String)>,
}

/// The variables that move a Node version manager's folder on macOS and Linux.
pub const UNIX_MANAGER_VARS: [&str; 4] =
    ["FNM_DIR", "XDG_DATA_HOME", "ASDF_DATA_DIR", "MISE_DATA_DIR"];

impl Resolver {
    /// For this process on macOS (the login shell) and Windows (`registry`: the environment
    /// in the registry). `None` on Linux, which keeps the `PATH` it was started with (detection
    /// still searches the known folders there), and on Windows without a registry.
    pub fn from_process(
        excluded: &[PathBuf],
        registry: Option<Arc<dyn EnvRegistry>>,
    ) -> Option<Resolver> {
        Self::from_vars(process_var, excluded, registry)
    }

    /// [`Self::from_process`] with the variables read by `var` (unset when empty) instead of
    /// this process's: a check that the registry, not the `PATH` a process was started with,
    /// supplies a folder.
    pub fn from_vars(
        var: impl Fn(&str) -> Option<String>,
        excluded: &[PathBuf],
        registry: Option<Arc<dyn EnvRegistry>>,
    ) -> Option<Resolver> {
        let var = |k: &str| var(k).filter(|v| !v.is_empty());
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
                manager_vars: Vec::new(),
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
            manager_vars: UNIX_MANAGER_VARS
                .into_iter()
                .filter_map(|k| Some((k, var(k)?)))
                .collect(),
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

    /// The known install folders: the Windows ones when [`Self::windows`] is set (with the
    /// version managers' variables, [`WINDOWS_MANAGER_VARS`], read from the registry, so an
    /// nvm-windows or fnm installed since counts), else those for this home.
    pub fn known_dirs(&self) -> Vec<PathBuf> {
        if let Some(folders) = &self.windows {
            let mut folders = folders.clone();
            if let Some(reg) = &self.registry {
                for name in WINDOWS_MANAGER_VARS {
                    // Only the registry's: this process's is already in `folders`. Expanded
                    // as Windows would; a relative value or a network share is ignored, so
                    // the default folder still applies.
                    let set = [EnvScope::User, EnvScope::System]
                        .into_iter()
                        .find_map(|scope| Some((scope, reg.get(scope, name)?)))
                        .filter(|(_, v)| !v.value.contains('\0'))
                        .map(|(scope, v)| {
                            expand_registry_value(reg.as_ref(), scope, v, &process_var)
                        });
                    if let Some(folder) = set.as_deref().and_then(local_folder) {
                        folders.set_manager_var(name, folder);
                    }
                }
            }
            if folders.fnm_dir.is_none() && !has_default_windows_fnm(&folders) {
                if let Some(dir) = probe_windows_powershell_fnm_dir() {
                    folders.fnm_dir = Some(dir);
                }
            }
            return windows_tool_dirs(&folders);
        }
        let var = |k: &str| {
            self.manager_vars
                .iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| v.clone())
        };
        known_tool_dirs_with(self.home.as_deref(), self.npm_prefix.as_deref(), &var)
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

#[cfg(any(windows, test))]
const PS_FNM_BEGIN: &str = "__TAMMA_PS_FNM_DIR_BEGIN__";
#[cfg(any(windows, test))]
const PS_FNM_END: &str = "__TAMMA_PS_FNM_DIR_END__";

/// Whether any of fnm's default Windows folders already contains a `node-versions` directory.
fn has_default_windows_fnm(folders: &WindowsFolders) -> bool {
    [
        folders.app_data.as_ref().map(|d| d.join("fnm")),
        folders.local_app_data.as_ref().map(|d| d.join("fnm")),
        folders.user_profile.as_ref().map(|h| h.join(".fnm")),
    ]
    .into_iter()
    .flatten()
    .any(|base| is_local_absolute(&base) && base.join("node-versions").is_dir())
}

/// Extracts a validated local absolute `FNM_DIR` printed by the PowerShell profile probe.
/// Uses the last marker pair so noisy profile output cannot shadow our line, and never accepts
/// `fnm_multishells`, `.`/`..` components, UNC paths, relative paths, or NUL bytes.
#[cfg(any(windows, test))]
fn extract_powershell_fnm_dir(output: &str) -> Option<PathBuf> {
    let end = output.rfind(PS_FNM_END)?;
    let before_end = &output[..end];
    let start = before_end.rfind(PS_FNM_BEGIN)? + PS_FNM_BEGIN.len();
    let raw = before_end[start..].trim();
    if raw.is_empty() || raw.contains(['\0', '\r', '\n']) {
        return None;
    }
    let dir = local_folder(raw)?;
    if !lexically_usable(&dir) || temporary_shell_folder(&dir) {
        return None;
    }
    Some(dir)
}

#[cfg(all(windows, not(test)))]
fn probe_windows_powershell_fnm_dir() -> Option<PathBuf> {
    use crate::process::Cmd;
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::OnceLock;
    use std::time::Instant;

    static CACHED: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            const MAX_OUT: u64 = 64 * 1024;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            // Force UTF-8 stdout on Windows PowerShell 5.1 so non-ASCII usernames or Oh-My-Posh /
            // Starship prompt glyphs never corrupt `FNM_DIR` in OEM codepage output.
            let script = format!(
                "$ErrorActionPreference='SilentlyContinue'; \
                 [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); \
                 $v = $env:FNM_DIR; \
                 if ($v) {{ Write-Output ('{PS_FNM_BEGIN}' + $v + '{PS_FNM_END}') }}"
            );
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Some(pf) = process_var("ProgramFiles").and_then(|v| local_folder(&v)) {
                let pwsh = pf.join("PowerShell").join("7").join("pwsh.exe");
                if pwsh.is_file() {
                    candidates.push(pwsh);
                }
            }
            if let Some(root) = process_var("SystemRoot").and_then(|v| local_folder(&v)) {
                let ps = root
                    .join("System32")
                    .join("WindowsPowerShell")
                    .join("v1.0")
                    .join("powershell.exe");
                if ps.is_file() {
                    candidates.push(ps);
                }
            }
            let home = process_var("USERPROFILE").and_then(|v| local_folder(&v));
            for shell in candidates {
                let mut cmd = Cmd::new(&shell);
                cmd.args(["-NoLogo", "-NonInteractive", "-Command", &script])
                    .env(crate::AGENT_SESSION_ENV, "1")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW);
                if let Some(home) = home.as_deref().filter(|h| h.is_dir()) {
                    cmd.current_dir(home);
                }
                let Ok(mut child) = cmd.spawn() else {
                    continue;
                };
                let (tx, rx) = std::sync::mpsc::channel();
                if let Some(stdout) = child.stdout.take() {
                    let _ = std::thread::Builder::new()
                        .name("windows-ps-fnm-dir".into())
                        .spawn(move || {
                            let mut buf = Vec::new();
                            let _ = stdout.take(MAX_OUT).read_to_end(&mut buf);
                            let _ = tx.send(buf);
                        });
                }
                let deadline = Instant::now() + LOGIN_SHELL_TIMEOUT;
                let exited = loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break true,
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(15));
                        }
                        _ => break false,
                    }
                };
                if !exited {
                    let _ = child.kill();
                    let _ = child.wait();
                    continue;
                }
                if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(200)) {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Some(dir) = extract_powershell_fnm_dir(&text) {
                        return Some(dir);
                    }
                }
            }
            None
        })
        .clone()
}

#[cfg(not(all(windows, not(test))))]
fn probe_windows_powershell_fnm_dir() -> Option<PathBuf> {
    None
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
            if usable_entry(&d, &self.resolver.excluded) && d.is_dir() && !dirs.contains(&d) {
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

/// A folder for temporary files that is never one Tamma refuses to search: the system's
/// temporary folder, unless it sits inside another app's folder (`~/.t3/...`), a project's
/// `node_modules` or Tamma's own folder; then `/tmp` or `/var/tmp` elsewhere than Windows.
/// For tests that put programs in a temporary folder and look them up.
pub fn neutral_temp_root() -> Option<PathBuf> {
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.extend([PathBuf::from("/tmp"), PathBuf::from("/var/tmp")]);
    }
    let neutral =
        |p: &Path| lexically_usable(p) && !p.components().any(|c| c.as_os_str() == ".tamma");
    roots
        .into_iter()
        .find(|root| neutral(root) && std::fs::canonicalize(root).is_ok_and(|real| neutral(&real)))
}

/// A temporary folder for tests in [`neutral_temp_root`].
#[cfg(test)]
pub(crate) fn neutral_tempdir() -> tempfile::TempDir {
    let root = neutral_temp_root().expect("a temporary folder outside other apps' folders");
    tempfile::tempdir_in(root).expect("make a temporary folder")
}

/// Makes `link` a link to the folder `target`, as fnm's `aliases/default` is (a junction on
/// Windows).
#[cfg(test)]
pub(crate) fn link_folder(target: &Path, link: &Path) -> PathBuf {
    std::fs::create_dir_all(link.parent().expect("a parent")).expect("make the parent");
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("make the link");
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            // `cmd.exe` reads a `/` in a path as a switch.
            .arg(link.to_string_lossy().replace('/', "\\"))
            .arg(target.to_string_lossy().replace('/', "\\"))
            .output()
            .expect("run mklink");
        assert!(made.status.success(), "mklink /J failed: {made:?}");
    }
    link.to_path_buf()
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

    /// Written by a short-lived process ([`crate::spawn_retry::write_executable`]), so no child
    /// another test forks can inherit a write descriptor and make the program "busy" (ETXTBSY).
    fn write_exec(path: &Path, body: &str) {
        let dir = path.parent().expect("a parent folder");
        std::fs::create_dir_all(dir).expect("create the folder");
        crate::spawn_retry::write_executable(path, body).expect("write the program");
    }

    #[test]
    fn merge_puts_login_first_then_inherited_then_existing_known_dirs_once() {
        let tmp = neutral_tempdir();
        let [login_node, brew, usr, bin, known_a] =
            ["node/v22.1.0/bin", "brew/bin", "usr/bin", "bin", "known-a"].map(|d| {
                let dir = tmp.path().join(d);
                std::fs::create_dir_all(&dir).unwrap();
                dir
            });
        let missing = tmp.path().join("missing");
        let join = |dirs: &[&PathBuf]| std::env::join_paths(dirs).unwrap().into_string().unwrap();
        let merged = merge(
            Some(&join(&[&login_node, &brew, &usr])),
            Some(&join(&[&usr, &bin, &missing])),
            &[known_a.clone(), missing.clone(), brew.clone()],
            &[],
        );
        // A folder that isn't there is never searched.
        assert_eq!(merged, vec![login_node, brew, usr, bin, known_a]);
    }

    #[test]
    fn merge_keeps_each_folder_once_whatever_its_trailing_separator() {
        let tmp = tempfile::tempdir_in(neutral_temp_root().unwrap()).unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let tools = dir.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let with_slash = format!("{}/", tools.display());
        let merged = merge(
            Some(&with_slash),
            Some(&format!("{}:{with_slash}", tools.display())),
            std::slice::from_ref(&tools),
            &[],
        );
        assert_eq!(merged, vec![tools.clone()]);
    }

    #[test]
    fn merge_drops_relative_project_and_tamma_folders() {
        let tmp = neutral_tempdir();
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
        let tmp = neutral_tempdir();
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
        let tmp = neutral_tempdir();
        let shell = tmp.path().join("fake-shell");
        // A stand-in for `$SHELL -l -c <script>`: a profile that prints, then the script.
        write_exec(
            &shell,
            "#!/bin/sh\necho 'profile says hi'\nPATH=\"$FIXTURE_TOOLS\":/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
        );
        let got = login_shell_path(
            &shell,
            tmp.path(),
            &[("FIXTURE_TOOLS", "/home/dev/.local/bin".into())],
            Duration::from_secs(5),
        );
        assert_eq!(
            got,
            LoginShell::Found("/home/dev/.local/bin:/usr/bin".into())
        );
    }

    #[test]
    fn login_shell_that_hangs_is_stopped_at_the_timeout() {
        let _turn = one_login_shell_at_a_time();
        let tmp = neutral_tempdir();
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
        let tmp = neutral_tempdir();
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

    /// A login shell that is still held open for writing when Tamma reads it (Linux refuses to
    /// run it: ETXTBSY) is read once the writer closes it, instead of counting as failed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_login_shell_busy_being_written_is_read_once_it_is_closed() {
        use std::io::Write as _;
        let _turn = one_login_shell_at_a_time();
        let tmp = neutral_tempdir();
        let shell = tmp.path().join("busy-shell");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let mut file = std::fs::File::create(&shell).unwrap();
        write!(
            file,
            "#!/bin/sh\nPATH='{}':/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
            bin.display()
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Still open for writing when the read starts; closed during the retry's first waits.
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(file);
        });
        let got = login_shell_path(&shell, tmp.path(), &[], Duration::from_secs(5));
        closer.join().unwrap();
        match got {
            LoginShell::Found(path) => {
                assert!(path.starts_with(&bin.display().to_string()), "{path}")
            }
            other => panic!("the busy login shell was not read: {other:?}"),
        }
    }

    #[test]
    fn login_shell_failure_falls_back_cleanly() {
        let _turn = one_login_shell_at_a_time();
        let tmp = neutral_tempdir();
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
            manager_vars: vec![],
        }
    }

    #[test]
    fn a_tool_folder_created_after_start_joins_the_path_on_refresh() {
        let tmp = neutral_tempdir();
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
        let tmp = neutral_tempdir();
        let shell = tmp.path().join("fake-shell");
        let (old_bin, new_bin) = (tmp.path().join("old/bin"), tmp.path().join("new/bin"));
        std::fs::create_dir_all(&old_bin).unwrap();
        std::fs::create_dir_all(&new_bin).unwrap();
        let set = |dir: &Path| {
            write_exec(
                &shell,
                &format!(
                    "#!/bin/sh\nPATH='{}':/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
                    dir.display()
                ),
            )
        };
        set(&old_bin);
        let cache = ToolPathCache::new(test_resolver(tmp.path(), Some(shell.clone())));
        let first = cache.refresh(CACHE_AGE);
        assert_eq!(
            first.path.login_shell.outcome(),
            "found",
            "{:?}",
            first.path.login_shell
        );
        assert!(first.path.entries.contains(&old_bin));
        set(&new_bin);
        // A burst of checks shares one read.
        assert!(!cache.refresh(CACHE_AGE).fresh);
        // "Check again" asks for a fresh read.
        std::thread::sleep(MIN_REREAD);
        let again = cache.refresh(Duration::ZERO);
        assert!(again.changed);
        assert_eq!(
            again.path.entries[0], new_bin,
            "the login shell's order comes first"
        );
        assert!(!again.path.entries.contains(&old_bin));
    }

    #[test]
    fn quick_refresh_adds_a_new_folder_without_reading_the_shell_again() {
        let _turn = one_login_shell_at_a_time();
        let tmp = neutral_tempdir();
        let shell = tmp.path().join("counting-shell");
        let count = tmp.path().join("count");
        let login = tmp.path().join("login/bin");
        std::fs::create_dir_all(&login).unwrap();
        write_exec(
            &shell,
            &format!(
                "#!/bin/sh\necho x >> '{}'\nPATH='{}':/usr/bin\nexport PATH\nexec /bin/sh -c \"$3\"\n",
                count.display(),
                login.display()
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
        assert!(
            current.starts_with(&format!("{}:", login.display())),
            "{current}"
        );
        assert!(current.contains(&*local.to_string_lossy()));
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);
    }

    #[test]
    fn an_nvm_alias_that_is_a_link_or_a_pipe_is_never_read() {
        let tmp = neutral_tempdir();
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
        let tmp = neutral_tempdir();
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

    #[test]
    fn a_folder_written_two_ways_is_one_path_entry() {
        // Windows: a separator at the end and letter case don't make another folder.
        assert_eq!(
            trim_end_separators(r"C:\Program Files\dotnet\", true),
            r"C:\Program Files\dotnet"
        );
        assert_eq!(trim_end_separators(r"C:\Tools//", true), r"C:\Tools");
        assert_eq!(trim_end_separators(r"C:\", true), r"C:\");
        assert_eq!(trim_end_separators(r"C:\\", true), r"C:\");
        assert_eq!(trim_end_separators(r"C:", true), r"C:");
        assert!(same_entry_text(
            r"c:\program files\dotnet",
            r"C:\Program Files\DotNet",
            true
        ));
        assert!(same_entry_text(r"C:\Ünïcode\BIN", r"c:\ünïcode\bin", true));
        assert!(!same_entry_text(r"C:\Tools", r"C:\Tools2", true));
        // Elsewhere case matters, and `/` is the root.
        assert_eq!(
            trim_end_separators("/usr/local/bin/", false),
            "/usr/local/bin"
        );
        assert_eq!(trim_end_separators("/", false), "/");
        assert_eq!(trim_end_separators("//", false), "/");
        assert!(!same_entry_text("/opt/Bin", "/opt/bin", false));
    }

    /// On Windows a folder written with another letter case or a separator at the end is the
    /// same `PATH` entry: kept once, in the spelling seen first.
    #[cfg(windows)]
    #[test]
    fn merge_keeps_a_windows_folder_once_whatever_its_case_or_trailing_separator() {
        let tmp = tempfile::tempdir_in(neutral_temp_root().unwrap()).unwrap();
        let tools = dunce::canonicalize(tmp.path()).unwrap().join("Tools");
        std::fs::create_dir_all(&tools).unwrap();
        let written = tools.display().to_string();
        let upper_with_slash = format!("{}\\", written.to_uppercase());
        let lower_with_slashes = format!("{}//", written.to_lowercase());
        let merged = merge(
            Some(&upper_with_slash),
            Some(&format!("{written};{lower_with_slashes}")),
            std::slice::from_ref(&tools),
            &[],
        );
        assert_eq!(merged.len(), 1, "{merged:?}");
        assert_eq!(merged[0], PathBuf::from(written.to_uppercase()));
    }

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
    fn registry_strings_are_read_as_utf16_without_their_terminator() {
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        assert_eq!(
            reg_string(&utf16("C:\\Tools;%USERPROFILE%\\bin\0\0")).as_deref(),
            Some("C:\\Tools;%USERPROFILE%\\bin")
        );
        assert_eq!(
            reg_string(&utf16("caf\u{e9}")).as_deref(),
            Some("caf\u{e9}")
        );
        assert_eq!(reg_string(&[]).as_deref(), Some(""));
        // A NUL inside would cut the value short.
        assert_eq!(reg_string(&utf16("C:\\a\0C:\\b")), None);
        assert_eq!(reg_string(&vec![b'a'; (2 << 20) + 2]), None);
    }

    /// Read-only: the machine's `Path` is always set, and the person's own variables are read.
    #[cfg(windows)]
    #[test]
    fn the_registry_environment_reads() {
        let system = SystemRegistry.get(EnvScope::System, "Path").unwrap();
        assert!(
            system.value.to_ascii_lowercase().contains("system32"),
            "{system:?}"
        );
        assert_eq!(
            SystemRegistry.get(EnvScope::User, "TAMMA_NO_SUCH_VARIABLE"),
            None
        );
        assert_eq!(SystemRegistry.get(EnvScope::User, ""), None);
        let path = registry_path(&SystemRegistry, &process_var).unwrap();
        assert!(path.to_ascii_lowercase().contains("system32"), "{path}");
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
        // A local absolute path on the system the test runs on.
        let (home, nvm) = if cfg!(windows) {
            (r"C:\Users\dev", r"C:\nvm4w\nodejs")
        } else {
            ("/home/dev", "/opt/nvm4w/nodejs")
        };
        let folders = WindowsFolders::from_lookup(|k| match k {
            "USERPROFILE" => Some(home.into()),
            "APPDATA" => Some(" ".into()),
            "NVM_SYMLINK" => Some(format!("\"{nvm}\"")),
            // Relative, drive-relative and network values are unset.
            "LOCALAPPDATA" => Some(r"AppData\Local".into()),
            "FNM_DIR" => Some(r"C:fnm".into()),
            "NVM_HOME" => Some(r"\\host\share\nvm".into()),
            "MISE_DATA_DIR" => Some("relative/mise".into()),
            _ => None,
        });
        assert_eq!(folders.user_profile, Some(PathBuf::from(home)));
        assert_eq!(folders.app_data, None);
        assert_eq!(folders.nvm_symlink, Some(PathBuf::from(nvm)));
        assert_eq!(folders.local_app_data, None);
        assert_eq!(folders.fnm_dir, None);
        assert_eq!(folders.nvm_home, None);
        assert_eq!(folders.mise_data_dir, None);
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
            ..WindowsFolders::default()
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
            manager_vars: vec![],
        }
    }

    #[test]
    fn windows_every_install_location_is_searched() {
        let tmp = neutral_tempdir();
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
            local.join(r"mise\shims"),
            local.join(r"Programs\nodejs"),
            local.join(r"Programs\OpenAI\Codex\bin"),
            local.join("Programs"),
            home.join(r".opencode\bin"),
            home.join(r".kimi-code\bin"),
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
        let tmp = neutral_tempdir();
        let root = tmp.path().canonicalize().unwrap();
        let (system, old, new) = (
            root.join("system"),
            root.join(r"old\bin"),
            root.join(r"new\bin"),
        );
        // Only folders that are there are searched.
        for dir in [&system, &old, &new, &root.join(r"moved\bin")] {
            std::fs::create_dir_all(dir).unwrap();
        }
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
        let tmp = neutral_tempdir();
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
        let tmp = neutral_tempdir();
        let tools = tmp.path().join("Tools").join("bin");
        let other = tmp.path().join("Other");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let tamma = PathBuf::from(r"C:\Users\dev\.tamma");
        let login = format!(
            r".;bin;node_modules\.bin;C:\Users\dev\app\node_modules\.bin;C:\Users\dev\app\NODE_MODULES\.bin;C:\Users\dev\.tamma\worktrees\x\bin;\rooted;C:relative;C:\Users\dev\..\dev\bin;\\host\share\bin;{}",
            tools.display()
        );
        assert_eq!(
            merge(Some(&login), None, &[], &[tamma]),
            vec![tools.clone()]
        );
        assert_eq!(
            sanitize(&format!(
                r".;bin;{};C:\Users\dev\app\node_modules\.bin;{}",
                tools.display(),
                other.display()
            )),
            format!("{};{}", tools.display(), other.display())
        );
    }
}

/// Node version managers' folders and the folders that are never searched. These build paths
/// and read only temporary folders, so they run on every system.
#[cfg(test)]
mod manager_tests {
    use super::*;

    fn dir(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path).unwrap();
        path.to_path_buf()
    }

    fn file(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
        path.to_path_buf()
    }

    #[test]
    fn versions_compare_as_numbers_and_only_folders_count() {
        let tmp = neutral_tempdir();
        for name in ["v9.11.2", "v10.0.0", "v22.1.0", "v22.11.0", "lts", "system"] {
            dir(&tmp.path().join(name));
        }
        file(&tmp.path().join("v99.0.0"));
        assert_eq!(newest_version_in(tmp.path()).as_deref(), Some("v22.11.0"));
        assert_eq!(newest_version_in(&tmp.path().join("missing")), None);
    }

    #[test]
    fn fnm_takes_the_default_alias_then_the_newest_version() {
        let tmp = neutral_tempdir();
        let base = tmp.path().join("fnm");
        let versions = base.join("node-versions");
        // Windows: the programs sit at the version's root, beside node.exe.
        dir(&versions.join("v20.1.0").join("installation"));
        dir(&versions.join("v22.11.0").join("installation"));
        assert_eq!(
            fnm_node_dir(&base, true),
            Some(versions.join("v22.11.0").join("installation"))
        );
        // Elsewhere: in its `bin`, which must exist.
        assert_eq!(fnm_node_dir(&base, false), None);
        dir(&versions.join("v22.11.0").join("installation").join("bin"));
        assert_eq!(
            fnm_node_dir(&base, false),
            Some(versions.join("v22.11.0").join("installation").join("bin"))
        );
        // The default alias, a link into `node-versions`, wins over a newer version.
        let alias = link_folder(
            &versions.join("v20.1.0").join("installation"),
            &base.join("aliases").join("default"),
        );
        assert_eq!(fnm_node_dir(&base, true), Some(alias.clone()));
        dir(&versions.join("v20.1.0").join("installation").join("bin"));
        assert_eq!(fnm_node_dir(&base, false), Some(alias.join("bin")));
        assert_eq!(fnm_node_dir(&tmp.path().join("no-fnm"), true), None);

        // An alias that leads out of `node-versions`, or is a plain folder, is not followed.
        let other = tmp.path().join("other-fnm");
        let other_versions = other.join("node-versions");
        let newest = dir(&other_versions.join("v22.11.0").join("installation"));
        let elsewhere = dir(&tmp.path().join("elsewhere"));
        link_folder(&elsewhere, &other.join("aliases").join("default"));
        assert_eq!(fnm_node_dir(&other, true), Some(newest.clone()));
        let plain = tmp.path().join("plain-fnm");
        let plain_newest = dir(&plain
            .join("node-versions")
            .join("v18.0.0")
            .join("installation"));
        dir(&plain.join("aliases").join("default"));
        assert_eq!(fnm_node_dir(&plain, true), Some(plain_newest));
        // A relative or network folder is never read.
        assert_eq!(fnm_node_dir(Path::new("fnm"), true), None);
    }

    #[test]
    fn fnm_node_dirs_lists_default_then_all_other_versions_without_duplicating() {
        let tmp = neutral_tempdir();
        let base = tmp.path().join("fnm");
        let versions = base.join("node-versions");
        let v18 = dir(&versions.join("v18.20.0").join("installation"));
        let v20 = dir(&versions.join("v20.11.0").join("installation"));
        let v22 = dir(&versions.join("v22.12.0").join("installation"));
        let alias = link_folder(&v20, &base.join("aliases").join("default"));
        assert_eq!(fnm_node_dirs(&base, true), vec![alias, v22, v18]);
    }

    #[cfg(unix)]
    #[test]
    fn windows_tool_dirs_keeps_open_fnm_folders_visible_for_diagnostics() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = neutral_tempdir();
        let roaming = tmp.path().join("roaming");
        let install = dir(&roaming
            .join("fnm")
            .join("node-versions")
            .join("v22.12.0")
            .join("installation"));
        std::fs::set_permissions(&install, std::fs::Permissions::from_mode(0o777)).unwrap();
        let folders = WindowsFolders {
            app_data: Some(roaming),
            ..WindowsFolders::default()
        };
        let dirs = windows_tool_dirs(&folders);
        assert!(
            dirs.contains(&install),
            "open fnm folder must remain in windows_tool_dirs so lookup logs and found_in_open_folder can report it"
        );
        // Automatic merge still skips the open folder.
        assert!(!merge(None, None, &dirs, &[]).contains(&install));
        let _ = std::fs::set_permissions(&install, std::fs::Permissions::from_mode(0o755));
    }

    #[test]
    fn nvm_windows_takes_the_newest_version_in_its_home() {
        let tmp = neutral_tempdir();
        let home = tmp.path().join("nvm");
        dir(&home.join("v18.20.0"));
        dir(&home.join("v22.11.0"));
        assert_eq!(nvm_windows_dir(&home, None), Some(home.join("v22.11.0")));
        // A link that isn't there (or isn't a link) doesn't change it.
        let missing = tmp.path().join("nodejs");
        assert_eq!(
            nvm_windows_dir(&home, Some(&missing)),
            Some(home.join("v22.11.0"))
        );
    }

    /// `nvm use 18` points `%NVM_SYMLINK%` at `v18…`: that version's folder is used.
    #[cfg(unix)]
    #[test]
    fn nvm_windows_follows_the_link_to_the_version_in_use() {
        let tmp = neutral_tempdir();
        let home = tmp.path().join("nvm");
        let v18 = dir(&home.join("v18.20.0"));
        dir(&home.join("v22.11.0"));
        let link = tmp.path().join("nodejs");
        std::os::unix::fs::symlink(&v18, &link).unwrap();
        assert_eq!(nvm_windows_dir(&home, Some(&link)), Some(v18));
    }

    #[test]
    fn windows_version_manager_folders_come_after_nvm_symlink_in_order() {
        let tmp = neutral_tempdir();
        let root = tmp.path().to_path_buf();
        let (home, roaming, local) = (root.join("home"), root.join("roaming"), root.join("local"));
        let folders = WindowsFolders {
            user_profile: Some(home.clone()),
            app_data: Some(roaming.clone()),
            local_app_data: Some(local.clone()),
            nvm_symlink: Some(root.join("nvm4w").join("nodejs")),
            ..WindowsFolders::default()
        };
        // nvm-windows' default home, and fnm in both default folders.
        let nvm = dir(&roaming.join("nvm").join("v22.11.0"));
        let fnm_roaming = link_folder(
            &dir(&roaming
                .join("fnm")
                .join("node-versions")
                .join("v22.11.0")
                .join("installation")),
            &roaming.join("fnm").join("aliases").join("default"),
        );
        let fnm_local = dir(&local
            .join("fnm")
            .join("node-versions")
            .join("v20.1.0")
            .join("installation"));
        let dirs = windows_tool_dirs(&folders);
        let at = |p: &Path| dirs.iter().position(|d| d == p).unwrap();
        let symlink = at(&root.join("nvm4w").join("nodejs"));
        assert_eq!(at(&nvm), symlink + 1);
        assert_eq!(at(&fnm_roaming), symlink + 2);
        assert_eq!(at(&fnm_local), symlink + 3);
        assert_eq!(at(&local.join("mise").join("shims")), symlink + 4);
        assert!(at(&local.join("Volta").join("bin")) < symlink);

        // `%FNM_DIR%` and `%NVM_HOME%` move them, and come first.
        let fnm_dir = root.join("custom-fnm");
        let fnm_custom = link_folder(
            &dir(&fnm_dir
                .join("node-versions")
                .join("v23.0.0")
                .join("installation")),
            &fnm_dir.join("aliases").join("default"),
        );
        let nvm_home = root.join("custom-nvm");
        let nvm_custom = dir(&nvm_home.join("v23.0.0"));
        let moved = windows_tool_dirs(&WindowsFolders {
            fnm_dir: Some(fnm_dir),
            nvm_home: Some(nvm_home),
            mise_data_dir: Some(root.join("mise-data")),
            ..folders
        });
        let at = |p: &Path| moved.iter().position(|d| d == p);
        assert_eq!(at(&nvm_custom), Some(symlink + 1));
        assert_eq!(at(&fnm_custom), Some(symlink + 2));
        assert_eq!(at(&nvm), None);
        assert!(at(&root.join("mise-data").join("shims")).is_some());
    }

    /// The folders on macOS and Linux (built from the variables, so checked on every system).
    #[test]
    fn version_manager_folders_on_macos_and_linux_are_searched() {
        let tmp = neutral_tempdir();
        let home = tmp.path().join("home");
        let fnm_base = home.join(".local/share/fnm");
        let installation = dir(&fnm_base.join("node-versions/v22.1.0/installation/bin"));
        let fnm = link_folder(
            installation.parent().unwrap(),
            &fnm_base.join("aliases/default"),
        )
        .join("bin");
        let none = known_tool_dirs_with(Some(&home), None, &|_| None);
        assert!(none.contains(&fnm), "{none:?}");
        assert!(none.contains(&home.join(".asdf/shims")));
        assert!(none.contains(&home.join(".local/share/mise/shims")));
        assert!(none.contains(&home.join(".volta/bin")));

        // `$FNM_DIR`, `$ASDF_DATA_DIR` and `$MISE_DATA_DIR` move them; a relative value is
        // ignored.
        let custom = tmp.path().join("fnm-dir");
        let custom_bin = dir(&custom.join("node-versions/v22.11.0/installation/bin"));
        let vars = |k: &str| match k {
            "FNM_DIR" => Some(custom.display().to_string()),
            "ASDF_DATA_DIR" => Some(tmp.path().join("asdf").display().to_string()),
            "MISE_DATA_DIR" => Some("relative/mise".to_owned()),
            _ => None,
        };
        let dirs = known_tool_dirs_with(Some(&home), None, &vars);
        let at = |p: &Path| dirs.iter().position(|d| d == p);
        assert!(at(&custom_bin).unwrap() < at(&fnm).unwrap());
        assert!(at(&tmp.path().join("asdf/shims")).is_some());
        assert_eq!(at(&home.join(".asdf/shims")), None);
        assert!(at(&home.join(".local/share/mise/shims")).is_some());
        assert!(!dirs.iter().any(|d| d.starts_with("relative")));
    }

    /// nvm on macOS and Linux: the version `~/.nvm/alias/default` names, else the newest.
    #[test]
    fn unix_nvm_takes_the_default_alias_then_the_newest() {
        let tmp = neutral_tempdir();
        let home = tmp.path();
        let versions = home.join(".nvm/versions/node");
        let v20 = dir(&versions.join("v20.1.0/bin"));
        let v22 = dir(&versions.join("v22.11.0/bin"));
        assert_eq!(nvm_default_bin(home), Some(v22));
        file(&home.join(".nvm/alias/default"));
        std::fs::write(home.join(".nvm/alias/default"), "20\n").unwrap();
        assert_eq!(nvm_default_bin(home), Some(v20.clone()));
        assert!(known_tool_dirs(Some(home), None).contains(&v20));
    }

    #[test]
    fn folders_of_one_shell_or_another_app_are_never_searched() {
        let tmp = neutral_tempdir();
        let root = tmp.path().canonicalize().unwrap();
        let hash = "0f".repeat(32);
        let never = [
            root.join("local")
                .join("fnm_multishells")
                .join("120312_1796352851489"),
            root.join("state")
                .join("FNM_MULTISHELLS")
                .join("1_2")
                .join("bin"),
            root.join(".t3").join("tools").join("antigravity-acp"),
            root.join("app")
                .join("tools")
                .join("agy")
                .join("win32-x64")
                .join("versions")
                .join(&hash),
        ];
        for d in &never {
            dir(d);
            assert!(not_the_persons(d), "{}", d.display());
            assert!(!usable_entry(d, &[]), "{}", d.display());
        }
        assert!(other_apps_copy(&never[2]));
        assert!(other_apps_copy(&never[3]));
        assert!(!other_apps_copy(&never[0]));
        // Ordinary install folders are kept: `versions` without a hash or a `tools` folder.
        for ok in [
            root.join("fnm")
                .join("node-versions")
                .join("v22.11.0")
                .join("installation"),
            root.join("tools").join("versions").join("v22"),
            root.join("versions").join(&hash),
            root.join("t3").join("bin"),
        ] {
            dir(&ok);
            assert!(!not_the_persons(&ok), "{}", ok.display());
            assert!(usable_entry(&ok, &[]), "{}", ok.display());
        }
        // A stale per-shell folder on the inherited PATH is dropped from the merge.
        let fnm = dir(&root.join("fnm").join("aliases").join("default"));
        let inherited = std::env::join_paths([&never[0], &fnm])
            .unwrap()
            .into_string()
            .unwrap();
        assert_eq!(merge(None, Some(&inherited), &[], &[]), vec![fnm]);
    }

    /// A link in an ordinary folder that points into another app's copy isn't run either.
    #[cfg(unix)]
    #[test]
    fn a_link_into_another_apps_copy_is_not_a_usable_program() {
        let tmp = neutral_tempdir();
        let root = tmp.path().canonicalize().unwrap();
        let copy = file(&root.join(".t3/tools/antigravity-acp/agy"));
        let bin = dir(&root.join("bin"));
        std::os::unix::fs::symlink(&copy, bin.join("agy")).unwrap();
        assert!(!usable_program(&bin.join("agy")));
        assert!(usable_program(&file(&bin.join("claude"))));
    }

    /// `npm install -g` (Homebrew, `/usr/local`, nvm, fnm, `~/.npm-global`) puts a link in
    /// `bin` that points into `lib/node_modules`: it is the person's program and runs. A program
    /// straight in a `node_modules` folder (a project's `.bin`) still doesn't, nor a link whose
    /// target's folder anyone can change.
    #[cfg(unix)]
    #[test]
    fn an_npm_global_link_into_node_modules_is_a_usable_program() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = neutral_tempdir();
        let root = tmp.path().canonicalize().unwrap();
        file(&root.join("lib/node_modules/@pkg/cli/cli.js"));
        let bin = dir(&root.join("bin"));
        std::os::unix::fs::symlink("../lib/node_modules/@pkg/cli/cli.js", bin.join("claude"))
            .unwrap();
        assert!(usable_program(&bin.join("claude")));

        let project_bin = dir(&root.join("project/node_modules/.bin"));
        assert!(!usable_program(&file(&project_bin.join("claude"))));

        let open = dir(&root.join("open"));
        file(&open.join("cli.js"));
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        std::os::unix::fs::symlink(open.join("cli.js"), bin.join("opencode")).unwrap();
        assert!(!usable_program(&bin.join("opencode")));

        // A link to a safe program, but in a folder anyone can change, isn't run either.
        std::os::unix::fs::symlink(
            root.join("lib/node_modules/@pkg/cli/cli.js"),
            open.join("claude"),
        )
        .unwrap();
        assert!(!usable_program(&open.join("claude")));
    }

    #[test]
    fn a_program_beside_its_own_node_runs_with_that_node() {
        let tmp = neutral_tempdir();
        let root = tmp.path().canonicalize().unwrap();
        let node = if cfg!(windows) { "node.exe" } else { "node" };
        let version = dir(&root.join("fnm").join("aliases").join("default"));
        let other = dir(&root.join("other"));
        let path = std::env::join_paths([&other, &version])
            .unwrap()
            .into_string()
            .unwrap();
        let program = version.join("claude.cmd");
        // No Node beside it: unchanged.
        assert_eq!(with_own_node_first(&path, &program, &[]), path);
        file(&version.join(node));
        let first = std::env::join_paths([&version, &other])
            .unwrap()
            .into_string()
            .unwrap();
        assert_eq!(with_own_node_first(&path, &program, &[]), first);
        // Never a folder that may not be searched, nor a relative program.
        let multishell = dir(&root.join("fnm_multishells").join("1"));
        file(&multishell.join(node));
        assert_eq!(
            with_own_node_first(&path, &multishell.join("claude.cmd"), &[]),
            path
        );
        assert_eq!(
            with_own_node_first(&path, Path::new("claude.cmd"), &[]),
            path
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_node_folder_containing_the_path_separator_leaves_the_callers_path_intact() {
        let tmp = neutral_tempdir();
        let folder = dir(&tmp.path().canonicalize().unwrap().join("node:tools"));
        file(&folder.join("node"));
        let inherited = "/usr/bin:/bin";
        assert_eq!(
            with_own_node_first(inherited, &folder.join("tool"), &[]),
            inherited
        );
    }

    /// The app (or the daemon) was started before fnm or nvm-windows was installed: their
    /// folders are read from the registry, never from this process alone.
    #[test]
    fn windows_version_manager_variables_come_from_the_registry_too() {
        let tmp = neutral_tempdir();
        let root = tmp.path().to_path_buf();
        let fnm = link_folder(
            &dir(&root
                .join("custom-fnm")
                .join("node-versions")
                .join("v22.11.0")
                .join("installation")),
            &root.join("custom-fnm").join("aliases").join("default"),
        );
        let nvm = dir(&root.join("custom-nvm").join("v22.11.0"));
        let registry = Arc::new(MemoryRegistry::default());
        let resolver = Resolver {
            inherited: None,
            home: None,
            shell: None,
            npm_prefix: None,
            excluded: vec![],
            shell_env: vec![],
            timeout: Duration::from_secs(1),
            registry: Some(registry.clone()),
            windows: Some(WindowsFolders {
                user_profile: Some(root.join("home")),
                ..WindowsFolders::default()
            }),
            manager_vars: vec![],
        };
        assert!(!resolver.known_dirs().contains(&fnm));
        registry.set(
            EnvScope::User,
            "FNM_DIR",
            &root.join("custom-fnm").display().to_string(),
            false,
        );
        registry.set(
            EnvScope::User,
            "NVM_HOME",
            &root.join("custom-nvm").display().to_string(),
            false,
        );
        let dirs = resolver.known_dirs();
        assert!(dirs.contains(&fnm), "{dirs:?}");
        assert!(dirs.contains(&nvm), "{dirs:?}");
    }
}

/// What is refused before anything is read from disk, and what is a name rather than a path.
#[cfg(test)]
mod safety_tests {
    use super::*;

    #[test]
    fn only_a_plain_name_is_looked_up_by_name() {
        for name in ["claude", "claude.exe", "agy", "opencode-cli"] {
            assert!(is_bare_program_name(name), "{name}");
        }
        for path in [
            "",
            ".",
            "..",
            "~",
            "~/bin/claude",
            "C:claude.exe",
            "C:",
            r"bin\claude",
            "bin/claude",
            "/usr/bin/claude",
            r"\\host\share\claude.exe",
            "claude\0",
        ] {
            assert!(!is_bare_program_name(path), "{path:?}");
        }
    }

    #[test]
    fn a_relative_folder_is_refused_without_reading_the_disk() {
        let before = disk_reads();
        for raw in ["bin", "./bin", "relative/mise", "C:fnm", "~/bin"] {
            let path = Path::new(raw);
            assert!(!usable_entry(path, &[]), "{raw}");
            assert!(!usable_program(&path.join("claude")), "{raw}");
            assert_eq!(fnm_node_dir(path, true), None, "{raw}");
            assert_eq!(nvm_windows_dir(path, None), None, "{raw}");
            assert_eq!(local_folder(raw), None, "{raw}");
        }
        assert_eq!(disk_reads(), before);
    }

    #[test]
    fn trailing_dots_and_spaces_do_not_hide_a_folder_that_is_never_searched() {
        let tmp = neutral_tempdir();
        for name in [
            "node_modules.",
            "node_modules ",
            ".t3. ",
            "fnm_multishells..",
        ] {
            let path = tmp.path().join(name).join("bin");
            assert!(!lexically_usable(&path), "{}", path.display());
        }
    }

    #[test]
    fn an_uninstall_entry_gives_a_local_install_folder_or_nothing() {
        let (folder, program) = if cfg!(windows) {
            (
                r"D:\Apps\Antigravity",
                r"D:\Apps\Antigravity\Antigravity.exe",
            )
        } else {
            ("/opt/antigravity", "/opt/antigravity/antigravity")
        };
        assert_eq!(app_folder(Some(folder), None), Some(PathBuf::from(folder)));
        assert_eq!(
            app_folder(Some(&format!("\"{folder}\"")), None),
            Some(PathBuf::from(folder))
        );
        assert_eq!(
            app_folder(None, Some(&format!("\"{program}\",0"))),
            Some(PathBuf::from(folder))
        );
        assert_eq!(
            app_folder(Some(" "), Some(&format!("{program},0"))),
            Some(PathBuf::from(folder))
        );
        // An icon that is only a program name, a relative or a network location: nothing.
        for icon in [
            "msiexec.exe,0",
            "msiexec.exe",
            "",
            ",0",
            r"Apps\a.exe",
            r"\\host\share\a.exe",
        ] {
            assert_eq!(app_folder(None, Some(icon)), None, "{icon:?}");
        }
        assert_eq!(app_folder(Some("Apps"), None), None);
        assert_eq!(app_folder(None, None), None);
    }

    /// Tamma's own folder is never a tool's, even where no tool `PATH` cache is installed.
    #[test]
    fn a_program_in_tammas_folder_is_refused_without_a_cache() {
        let tmp = neutral_tempdir();
        let state = tmp.path().join("tamma-state");
        let bin = state.join("worktrees").join("w1");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("claude");
        std::fs::write(&program, b"x").unwrap();
        set_excluded_roots(vec![state.clone()]);
        assert!(excluded_roots().contains(&state));
        assert!(!usable_program(&program));
        assert!(!usable_entry(&bin, &excluded_roots()));
    }
}

/// Windows paths that are never read: network shares, devices, short names that can't be
/// expanded, and folders that broad groups can change.
#[cfg(all(test, windows))]
mod windows_safety_tests {
    use super::*;

    #[test]
    fn network_and_device_paths_are_refused_without_reading_the_disk() {
        let before = disk_reads();
        for raw in [
            r"\\host\share",
            r"\\host\share\bin",
            "//host/share/bin",
            r"\\?\UNC\host\share\bin",
            r"\\.\C:\Tools",
            r"\\.\pipe\bin",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\bin",
            r"\Tools\bin",
            r"C:Tools\bin",
        ] {
            let path = Path::new(raw);
            assert!(!is_local_absolute(path), "{raw}");
            assert!(!usable_entry(path, &[]), "{raw}");
            assert!(!usable_program(&path.join("claude.exe")), "{raw}");
            assert_eq!(fnm_node_dir(path, true), None, "{raw}");
            assert_eq!(nvm_windows_dir(path, Some(path)), None, "{raw}");
            assert_eq!(local_folder(raw), None, "{raw}");
            assert_eq!(
                app_folder(Some(raw), Some(&format!("{raw}\\a.exe,0"))),
                None
            );
        }
        let folders = WindowsFolders::from_lookup(|_| Some(r"\\host\share\profile".into()));
        assert!(windows_tool_dirs(&folders).is_empty());
        assert_eq!(disk_reads(), before);
        assert!(is_local_absolute(Path::new(r"C:\Tools")));
        assert!(is_local_absolute(Path::new(r"\\?\C:\Tools")));
    }

    #[test]
    fn a_short_name_is_expanded_before_a_folder_is_checked() {
        // Gone: it can't be expanded, so it is dropped.
        assert_eq!(long_form(Path::new(r"C:\no-such-folder\FNM_MU~1\1")), None);
        // No `~`: nothing to expand, nothing read.
        let before = disk_reads();
        assert_eq!(
            long_form(Path::new(r"C:\Tools\bin")),
            Some(PathBuf::from(r"C:\Tools\bin"))
        );
        assert_eq!(disk_reads(), before);
        // fnm's per-shell folder named by its short name is still never searched (when the
        // test machine's volume has short names).
        let tmp = neutral_tempdir();
        let shell = tmp.path().join("fnm_multishells").join("1_2");
        std::fs::create_dir_all(&shell).unwrap();
        // `cmd.exe` parses its own command line: passed as written.
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("cmd")
            .raw_arg(format!(
                "/d /c for %I in (\"{}\") do @echo %~sI",
                shell.display()
            ))
            .output()
            .expect("run cmd");
        let short = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if short.to_string_lossy().contains("FNM_MU~") {
            let long = long_form(&short).expect("expands");
            assert!(temporary_shell_folder(&long), "{}", long.display());
            assert!(!usable_entry(&short, &[]), "{}", short.display());
        }
    }

    /// Like `C:\Users\Public`: INTERACTIVE (any signed-in account) may change files there.
    #[test]
    fn a_folder_any_signed_in_account_can_change_is_never_searched() {
        for sid in ["S-1-5-4", "S-1-5-11", "S-1-5-3", "S-1-5-6", "S-1-5-7"] {
            let tmp = neutral_tempdir();
            let dir = tmp.path().join("shared");
            std::fs::create_dir_all(&dir).unwrap();
            assert!(usable_entry(&dir, &[]), "{}", dir.display());
            let shared = tmp.path().join("public");
            std::fs::create_dir_all(&shared).unwrap();
            let granted = std::process::Command::new("icacls")
                .arg(&shared)
                .args(["/grant", &format!("*{sid}:(OI)(CI)M")])
                .output()
                .expect("run icacls");
            assert!(granted.status.success(), "{granted:?}");
            assert!(!usable_entry(&shared, &[]), "{sid}");
        }
    }

    /// An intermediate folder explicitly granted `Authenticated Users: Modify` under `%TEMP%`
    /// (whose parent `C:\Users\<user>` broke volume-root inheritance) must still reject its
    /// children, even though the child's ACE carries `AceFlags::Inherited`.
    #[test]
    fn inherited_authenticated_users_from_an_explicit_intermediate_share_is_still_rejected() {
        let tmp = neutral_tempdir();
        let parent_share = tmp.path().join("explicit-share");
        let child = parent_share.join("bin");
        std::fs::create_dir_all(&child).unwrap();
        let granted = std::process::Command::new("icacls")
            .arg(&parent_share)
            .args(["/grant", "*S-1-5-11:(OI)(CI)M"])
            .output()
            .expect("run icacls");
        assert!(granted.status.success(), "{granted:?}");
        assert!(!usable_entry(&parent_share, &[]));
        assert!(!usable_entry(&child, &[]));
    }
}

#[cfg(test)]
mod windows_dacl_and_ps_probe_tests {
    use super::*;

    fn ace(
        sid: &str,
        inherited: bool,
        inherit_only: bool,
        container_inherit: bool,
        has_write: bool,
        has_elevated: bool,
    ) -> WindowsAllowAce {
        WindowsAllowAce {
            sid: sid.to_owned(),
            inherited,
            inherit_only,
            container_inherit,
            has_write,
            has_elevated,
        }
    }

    #[test]
    fn classifies_volume_default_inherited_au_and_users_vs_truly_open_acls() {
        // Inherited Authenticated Users Modify (secondary NTFS drive E:\user\Roaming\npm)
        assert_eq!(
            classify_windows_dacl_records(&[ace("S-1-5-11", true, false, true, true, false)]),
            WindowsDaclClass::InheritedVolumeCandidate {
                au: true,
                users: false
            }
        );
        // Inherited Users WriteData (subfolder under C:\)
        assert_eq!(
            classify_windows_dacl_records(&[ace("S-1-5-32-545", true, false, true, true, false)]),
            WindowsDaclClass::InheritedVolumeCandidate {
                au: false,
                users: true
            }
        );
        // Explicit (non-inherited) Authenticated Users Modify is still rejected
        assert_eq!(
            classify_windows_dacl_records(&[ace("S-1-5-11", false, false, true, true, false)]),
            WindowsDaclClass::WritableByOthers
        );
        // Inherited Authenticated Users Full Control (WriteDac/WriteOwner/GenericAll) is rejected
        assert_eq!(
            classify_windows_dacl_records(&[ace("S-1-5-11", true, false, true, true, true)]),
            WindowsDaclClass::WritableByOthers
        );
        // Everyone, INTERACTIVE, BATCH, SERVICE, ANONYMOUS are always rejected even if inherited
        for sid in ["S-1-1-0", "S-1-5-4", "S-1-5-3", "S-1-5-6", "S-1-5-7"] {
            assert_eq!(
                classify_windows_dacl_records(&[ace(sid, true, false, true, true, false)]),
                WindowsDaclClass::WritableByOthers,
                "{sid}"
            );
        }
        // Read-only and InheritOnly ACEs are clean
        assert_eq!(
            classify_windows_dacl_records(&[
                ace("S-1-5-32-545", true, false, true, false, false),
                ace("S-1-5-11", false, true, true, true, false),
            ]),
            WindowsDaclClass::Clean
        );
    }

    #[test]
    fn ancestors_distinguish_volume_root_default_from_intermediate_explicit_share() {
        // E:\user\Roaming\npm -> ancestors: [E:\user\Roaming, E:\user, E:\]
        let volume_chain = vec![
            vec![ace("S-1-5-11", true, false, true, true, false)],
            vec![ace("S-1-5-11", true, false, true, true, false)],
            // Volume root E:\ has explicit ContainerInherit Modify for AU
            vec![ace("S-1-5-11", false, false, true, true, false)],
        ];
        assert!(ancestors_confirm_volume_default(&volume_chain, true, false));

        // C:\nvm4w\nodejs -> C:\ uses InheritOnly ContainerInherit for Users WD
        let c_drive_chain = vec![
            vec![ace("S-1-5-32-545", true, false, true, true, false)],
            vec![ace("S-1-5-32-545", false, true, true, true, false)],
        ];
        assert!(ancestors_confirm_volume_default(
            &c_drive_chain,
            false,
            true
        ));

        // Intermediate explicit share C:\Users\Alice\Shared\bin -> rejected!
        let intermediate_share = vec![
            vec![ace("S-1-5-11", false, false, true, true, false)], // explicit on Shared!
            vec![],                                                 // C:\Users\Alice
            vec![ace("S-1-5-11", false, true, true, true, false)],  // C:\
        ];
        assert!(!ancestors_confirm_volume_default(
            &intermediate_share,
            true,
            false
        ));

        // Intermediate ancestor with non-inheriting Everyone write -> rejected!
        let intermediate_everyone = vec![
            vec![
                ace("S-1-5-11", true, false, true, true, false),
                ace("S-1-1-0", false, false, false, true, false),
            ],
            vec![ace("S-1-5-11", false, false, true, true, false)],
        ];
        assert!(!ancestors_confirm_volume_default(
            &intermediate_everyone,
            true,
            false
        ));

        // Empty ancestors (volume root itself) -> rejected!
        assert!(!ancestors_confirm_volume_default(&[], true, false));
    }

    #[test]
    fn extracts_validated_fnm_dir_from_powershell_profile_output() {
        let valid = if cfg!(windows) {
            r"E:\Tools\fnm"
        } else {
            "/opt/tools/fnm"
        };
        let noisy = format!(
            "Welcome\r\n{PS_FNM_BEGIN}bogus{PS_FNM_END}\r\n{PS_FNM_BEGIN}{valid}{PS_FNM_END}\r\nDone\r\n"
        );
        assert_eq!(
            extract_powershell_fnm_dir(&noisy),
            Some(PathBuf::from(valid))
        );
        // Rejects volatile fnm_multishells, dot segments, UNC, relative, and empty values
        let multishell = if cfg!(windows) {
            r"C:\Users\dev\AppData\Local\fnm_multishells\123_456"
        } else {
            "/opt/dev/fnm_multishells/123_456"
        };
        let dot_path = if cfg!(windows) {
            r"E:\Tools\..\fnm"
        } else {
            "/opt/tools/../fnm"
        };
        for bad in [
            format!("{PS_FNM_BEGIN}{multishell}{PS_FNM_END}"),
            format!("{PS_FNM_BEGIN}{dot_path}{PS_FNM_END}"),
            format!(r"{PS_FNM_BEGIN}\\host\share\fnm{PS_FNM_END}"),
            format!("{PS_FNM_BEGIN}relative\\fnm{PS_FNM_END}"),
            format!("{PS_FNM_BEGIN}   {PS_FNM_END}"),
        ] {
            assert_eq!(extract_powershell_fnm_dir(&bad), None, "{bad}");
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/tool_cache_recovery.rs"]
mod tool_cache_recovery;
