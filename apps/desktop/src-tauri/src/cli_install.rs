//! "Install command-line tool" host commands for Settings.
//!
//! Locates the `tamma` binary shipped alongside the desktop executable and places it on the
//! user's `PATH` per OS after explicit user confirmation:
//! - macOS: symlink into `~/.local/bin/tamma` (default, no admin prompt) or `/usr/local/bin/tamma`
//!   (uses macOS administrator prompt only if `/usr/local/bin` is not writable). Never overwrites
//!   an independently installed `tamma` binary or foreign symlink.
//! - Linux: symlink (or verified managed copy when running inside an AppImage) into
//!   `~/.local/bin/tamma`. Never overwrites an independently installed binary or foreign symlink.
//! - Windows: places `tamma.exe` in a stable user bin dir (or uses the app's bin dir) and updates
//!   `HKCU\Environment\Path` directly via Win32 Registry APIs while preserving `REG_EXPAND_SZ` and
//!   unexpanded `%VAR%` references, then broadcasts `WM_SETTINGCHANGE`.

use serde::Serialize;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::daemon_link::user_home;
use crate::ipc::{redact_home, CommandError};

pub const WINDOWS_REG_SZ: u32 = 1;
pub const WINDOWS_REG_EXPAND_SZ: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallTarget {
    pub id: String,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallStatus {
    pub platform: &'static str,
    pub bundled_available: bool,
    pub bundled_path: Option<String>,
    pub installed: bool,
    pub installed_path: Option<String>,
    pub on_path: bool,
    pub path_hint: Option<String>,
    pub target_options: Vec<CliInstallTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallResult {
    pub installed: bool,
    pub installed_path: String,
    pub on_path: bool,
    pub path_hint: Option<String>,
    pub message: String,
}

fn err(code: &str, message: impl Into<String>) -> CommandError {
    CommandError {
        code: code.to_owned(),
        message: message.into(),
        details: None,
    }
}

/// Exact Tauri sidecar filename for the compiled target triple.
pub fn expected_sidecar_name() -> String {
    let triple = env!("TAMMA_TARGET_TRIPLE");
    if cfg!(windows) {
        format!("tamma-{triple}.exe")
    } else {
        format!("tamma-{triple}")
    }
}

/// Locate the bundled `tamma` CLI sidecar next to the desktop executable (never `tammad`,
/// `tamma-desktop`, build artifacts, or foreign target triples).
pub fn find_tamma_binary_in(dir: Option<&Path>) -> Option<PathBuf> {
    let dir = dir?;
    let exe_name = if cfg!(windows) { "tamma.exe" } else { "tamma" };
    let direct = dir.join(exe_name);
    if direct.is_file() {
        return Some(direct);
    }
    let sidecar = dir.join(expected_sidecar_name());
    if sidecar.is_file() {
        return Some(sidecar);
    }
    None
}

pub fn find_bundled_tamma_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    find_tamma_binary_in(exe.parent())
}

#[cfg(unix)]
fn dir_on_path(dir: &Path, path_env: Option<&OsStr>) -> bool {
    let Some(path_env) = path_env else {
        return false;
    };
    std::env::split_paths(path_env).any(|entry| {
        if entry == dir {
            return true;
        }
        match (std::fs::canonicalize(&entry), std::fs::canonicalize(dir)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    })
}

#[cfg(unix)]
fn find_tamma_on_path(path_env: Option<&OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    std::env::split_paths(path_env?)
        .map(|dir| dir.join("tamma"))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

#[cfg(unix)]
fn local_bin_dir(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".local").join("bin"))
}

#[cfg(unix)]
fn appimage_copy_marker(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| {
        h.join(".local")
            .join("share")
            .join("tamma")
            .join("cli-managed-copy.fingerprint")
    })
}

fn target_options_for_platform(platform: &str) -> Vec<CliInstallTarget> {
    match platform {
        "macos" => vec![
            CliInstallTarget {
                id: "local_bin".into(),
                label: "~/.local/bin/tamma".into(),
                description: "User directory (no administrator prompt needed)".into(),
            },
            CliInstallTarget {
                id: "usr_local_bin".into(),
                label: "/usr/local/bin/tamma".into(),
                description: "Standard system directory (may prompt for your password)".into(),
            },
        ],
        "windows" => vec![CliInstallTarget {
            id: "user_path".into(),
            label: "User PATH".into(),
            description: "Adds Tamma's command-line folder to your user PATH".into(),
        }],
        _ => vec![CliInstallTarget {
            id: "local_bin".into(),
            label: "~/.local/bin/tamma".into(),
            description: "User binary directory on Linux".into(),
        }],
    }
}

#[cfg(unix)]
#[derive(Debug)]
enum UnixInstallError {
    ExistingForeign(PathBuf),
    PermissionDenied(std::io::Error),
    Io(std::io::Error),
}

#[cfg(unix)]
impl UnixInstallError {
    fn from_io(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            Self::PermissionDenied(e)
        } else {
            Self::Io(e)
        }
    }
}

#[cfg(unix)]
fn file_fingerprint(path: &Path) -> Option<String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in &bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(format!("{}:{hash:016x}", bytes.len()))
}

#[cfg(unix)]
fn is_owned_unix_symlink(link_target: &Path, dest: &Path, source: &Path) -> bool {
    let resolved = if link_target.is_absolute() {
        link_target.to_path_buf()
    } else if let Some(parent) = dest.parent() {
        parent.join(link_target)
    } else {
        link_target.to_path_buf()
    };
    if resolved == source {
        return true;
    }
    if let (Ok(a), Ok(b)) = (
        std::fs::canonicalize(&resolved),
        std::fs::canonicalize(source),
    ) {
        if a == b {
            return true;
        }
    }
    if resolved.parent() == source.parent() {
        let sidecar = expected_sidecar_name();
        if resolved
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "tamma" || n == sidecar)
        {
            return true;
        }
    }
    if cfg!(target_os = "macos") {
        let sidecar = expected_sidecar_name();
        let parts: Vec<&str> = resolved
            .components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect();
        if parts.len() >= 4 {
            let tail = &parts[parts.len() - 4..];
            if tail[0] == "TammaDesktop.app"
                && tail[1] == "Contents"
                && tail[2] == "MacOS"
                && (tail[3] == "tamma" || tail[3] == sidecar)
            {
                return true;
            }
        }
    }
    false
}

#[cfg(unix)]
fn is_owned_appimage_copy(dest: &Path, source: &Path, marker: Option<&Path>) -> bool {
    let Some(dest_fp) = file_fingerprint(dest) else {
        return false;
    };
    if file_fingerprint(source).as_deref() == Some(dest_fp.as_str()) {
        return true;
    }
    marker
        .and_then(|m| std::fs::read_to_string(m).ok())
        .is_some_and(|recorded| recorded.trim() == dest_fp)
}

#[cfg(unix)]
fn verify_unix_dest_for_install(
    source: &Path,
    dest: &Path,
    logical_dest: &Path,
    copy_mode: bool,
    marker: Option<&Path>,
) -> Result<bool, UnixInstallError> {
    let meta = match std::fs::symlink_metadata(dest) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(UnixInstallError::from_io(e)),
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(dest).map_err(UnixInstallError::from_io)?;
        if is_owned_unix_symlink(&target, logical_dest, source) {
            return Ok(true);
        }
        return Err(UnixInstallError::ExistingForeign(dest.to_path_buf()));
    }
    if meta.is_file() && copy_mode && is_owned_appimage_copy(dest, source, marker) {
        return Ok(true);
    }
    Err(UnixInstallError::ExistingForeign(dest.to_path_buf()))
}

#[cfg(unix)]
fn install_unix_link_with_marker(
    source: &Path,
    dest: &Path,
    copy_instead_of_link: bool,
    marker: Option<&Path>,
) -> Result<(), UnixInstallError> {
    let existed = verify_unix_dest_for_install(source, dest, dest, copy_instead_of_link, marker)?;
    publish_unix_install(source, dest, copy_instead_of_link, marker, existed)
}

#[cfg(unix)]
fn publish_unix_install(
    source: &Path,
    dest: &Path,
    copy_instead_of_link: bool,
    marker: Option<&Path>,
    existed: bool,
) -> Result<(), UnixInstallError> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let parent = dest
        .parent()
        .ok_or_else(|| UnixInstallError::ExistingForeign(dest.to_owned()))?;
    std::fs::create_dir_all(parent).map_err(UnixInstallError::from_io)?;
    let staging = tempfile::Builder::new()
        .prefix(".tamma-install-")
        .tempdir_in(parent)
        .map_err(UnixInstallError::from_io)?;
    let next = staging.path().join("next");
    if copy_instead_of_link {
        std::fs::copy(source, &next).map_err(UnixInstallError::from_io)?;
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755))
            .map_err(UnixInstallError::from_io)?;
    } else {
        std::os::unix::fs::symlink(source, &next).map_err(UnixInstallError::from_io)?;
    }
    let expected = std::fs::symlink_metadata(&next).map_err(UnixInstallError::from_io)?;
    let previous = staging.path().join("previous");
    let publish = |from: &Path| {
        renameat_with(CWD, from, CWD, dest, RenameFlags::NOREPLACE).map_err(|e| {
            if e == rustix::io::Errno::EXIST {
                UnixInstallError::ExistingForeign(dest.to_owned())
            } else {
                UnixInstallError::from_io(e.into())
            }
        })
    };
    if existed {
        std::fs::rename(dest, &previous).map_err(UnixInstallError::from_io)?;
    }
    // Check the entry we actually moved. Another installer may have replaced the
    // original between discovery and rename. Never unlink a competing destination.
    let result = (|| {
        if existed {
            verify_unix_dest_for_install(source, &previous, dest, copy_instead_of_link, marker)?;
        }
        publish(&next)
    })();
    if let Err(e) = result {
        if existed && publish(&previous).is_err() {
            // A competing entry occupies dest. Preserve the displaced file for recovery.
            let saved = staging.keep();
            return Err(UnixInstallError::Io(std::io::Error::other(format!(
                "destination changed during installation; previous entry retained at {}",
                saved.join("previous").display()
            ))));
        }
        return Err(e);
    }
    let installed = std::fs::symlink_metadata(dest).map_err(UnixInstallError::from_io)?;
    if (installed.dev(), installed.ino()) != (expected.dev(), expected.ino()) {
        return Err(UnixInstallError::ExistingForeign(dest.to_owned()));
    }
    if copy_instead_of_link {
        if let (Some(marker_path), Some(fp)) = (marker, file_fingerprint(source)) {
            if let Some(parent) = marker_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(marker_path, fp);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn install_unix_link(
    source: &Path,
    dest: &Path,
    copy_instead_of_link: bool,
) -> Result<(), UnixInstallError> {
    install_unix_link_with_marker(source, dest, copy_instead_of_link, None)
}

#[cfg(unix)]
fn existing_binary_error(dest: &Path, home: Option<&Path>, fallback_hint: &str) -> CommandError {
    let display = redact_home(dest, home);
    err(
        "CLI.EXISTING_BINARY",
        format!(
            "An existing `tamma` file or link already exists at {display} and was not installed by Tamma Desktop. Remove or rename it first{fallback_hint}."
        ),
    )
}

/// Builds the guarded POSIX shell command used for macOS administrator installation.
/// Refuses (exit 42) to overwrite any regular file or foreign symlink; never runs blind `ln -sf`.
#[cfg(any(target_os = "macos", all(unix, test)))]
fn build_macos_admin_shell_script(source: &Path, dest: &Path) -> Result<String, CommandError> {
    let src_str = source
        .to_str()
        .ok_or_else(|| err("CLI.INVALID_PATH", "Bundled tamma path is not valid UTF-8"))?;
    let dst_str = dest
        .to_str()
        .ok_or_else(|| err("CLI.INVALID_PATH", "Target path is not valid UTF-8"))?;
    let parent_str = dest
        .parent()
        .and_then(Path::to_str)
        .ok_or_else(|| err("CLI.INVALID_PATH", "Target directory is not valid UTF-8"))?;
    // Strictly single-quote paths for sh; reject control chars.
    if src_str.chars().any(char::is_control)
        || dst_str.chars().any(char::is_control)
        || parent_str.chars().any(char::is_control)
    {
        return Err(err(
            "CLI.INVALID_PATH",
            "Path contains invalid control characters",
        ));
    }
    let sq = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    // The privileged fallback only creates absent links. An existing identical link
    // needs no update, and stale links require explicit removal by the administrator.
    Ok(format!(
        r#"src={src}; dst={dst}; mkdir -p {parent} || exit 1; if [ -L "$dst" ]; then [ "$(readlink "$dst")" = "$src" ] || exit 42; elif [ -e "$dst" ]; then exit 42; else ln -s "$src" "$dst" || exit 1; [ -L "$dst" ] && [ "$(readlink "$dst")" = "$src" ] || exit 42; fi"#,
        src = sq(src_str),
        dst = sq(dst_str),
        parent = sq(parent_str),
    ))
}

#[cfg(target_os = "macos")]
fn install_macos_with_admin_prompt(
    source: &Path,
    dest: &Path,
    home: Option<&Path>,
) -> Result<(), CommandError> {
    let shell_cmd = build_macos_admin_shell_script(source, dest)?;
    let escaped_apple = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("do shell script \"{escaped_apple}\" with administrator privileges");
    let out = tamma_core::process::Cmd::new("osascript")
        .act_as("shell.run.elevated")
        .args(["-e", &script])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|_| {
            err(
                "CLI.INSTALL_FAILED",
                "Could not open the macOS permission prompt",
            )
        })?;
    if !out.status.success() {
        if out.status.code() == Some(42) {
            return Err(existing_binary_error(
                dest,
                home,
                ", or install to ~/.local/bin instead",
            ));
        }
        return Err(err(
            "CLI.INSTALL_CANCELLED",
            "Administrator permission was cancelled or denied. You can install to ~/.local/bin instead.",
        ));
    }
    Ok(())
}

/// Appends `dir` to a semicolon-separated Windows PATH string if not already present (case-insensitive),
/// preserving any unexpanded `%VAR%` references verbatim.
pub fn append_windows_path(existing: &str, dir: &str) -> (String, bool) {
    let norm = |s: &str| {
        s.trim()
            .trim_matches('"')
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    let target = norm(dir);
    let present = existing
        .split(';')
        .filter(|p| !p.trim().is_empty())
        .any(|p| norm(p) == target);
    if present {
        return (existing.to_owned(), false);
    }
    let next = if existing.is_empty() || existing.ends_with(';') {
        format!("{existing}{dir}")
    } else {
        format!("{existing};{dir}")
    };
    (next, true)
}

/// Decodes raw UTF-16LE bytes returned by `RegQueryValueExW` into a Rust `String`,
/// trimming any trailing NUL code units without expanding `%VAR%` references.
pub fn decode_windows_utf16_path(raw: &[u8]) -> Result<String, CommandError> {
    if raw.len() % 2 != 0 {
        return Err(err(
            "CLI.INSTALL_FAILED",
            "Windows user PATH registry value has an invalid UTF-16 length",
        ));
    }
    let mut units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16(&units).map_err(|_| {
        err(
            "CLI.INSTALL_FAILED",
            "Windows user PATH registry value is not valid UTF-16",
        )
    })
}

/// Encodes a string as NUL-terminated UTF-16LE bytes for `RegSetValueExW`.
pub fn encode_windows_utf16_z(value: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((value.len() + 1) * 2);
    for unit in value.encode_utf16().chain(std::iter::once(0)) {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Chooses the registry value type to write for `HKCU\Environment\Path`, preserving
/// `REG_EXPAND_SZ` and refusing unknown registry value types.
pub fn preserved_windows_path_reg_type(
    existing_type: Option<u32>,
    _next_value: &str,
) -> Result<u32, CommandError> {
    match existing_type {
        None | Some(WINDOWS_REG_EXPAND_SZ) => Ok(WINDOWS_REG_EXPAND_SZ),
        Some(WINDOWS_REG_SZ) => Ok(WINDOWS_REG_SZ),
        Some(_) => Err(err(
            "CLI.INSTALL_FAILED",
            "Windows user PATH has an unexpected registry value type and was not modified",
        )),
    }
}

/// Expands `%VAR%` references for read-only filesystem lookup on Windows without modifying
/// the stored registry value.
pub fn expand_windows_percent_vars(raw: &str, lookup: &impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty() {
                if let Some(val) = lookup(var_name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var_name);
                    out.push('%');
                }
                rest = &after_start[end + 1..];
                continue;
            }
        }
        out.push('%');
        rest = after_start;
    }
    out.push_str(rest);
    out
}

/// Resolves Windows CLI installation status using both the current process `PATH` and the
/// persisted `HKCU\Environment\Path` registry string so immediate status refreshes after
/// install accurately report the installed binary.
pub fn resolve_windows_install_status(
    process_path: Option<&OsStr>,
    persisted_user_path: Option<(&str, u32)>,
    local_app_data: Option<&Path>,
    env_lookup: &impl Fn(&str) -> Option<String>,
) -> (Option<PathBuf>, bool, Option<String>) {
    if let Some(p) = process_path
        .into_iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join("tamma.exe"))
        .find(|candidate| candidate.is_file())
    {
        return (Some(p), true, None);
    }
    if let Some((user_path, reg_type @ (WINDOWS_REG_EXPAND_SZ | WINDOWS_REG_SZ))) =
        persisted_user_path
    {
        for raw_entry in user_path.split(';') {
            let trimmed = raw_entry.trim().trim_matches('"');
            if trimmed.is_empty() {
                continue;
            }
            let expanded = if reg_type == WINDOWS_REG_EXPAND_SZ {
                expand_windows_percent_vars(trimmed, env_lookup)
            } else {
                trimmed.to_owned()
            };
            let candidate = Path::new(&expanded).join("tamma.exe");
            if candidate.is_file() {
                return (
                    Some(candidate),
                    true,
                    Some(
                        "Added to your Windows user PATH. Open a new terminal to run `tamma`."
                            .to_owned(),
                    ),
                );
            }
        }
    }
    if let Some(candidate) = local_app_data
        .map(|d| d.join("Tamma").join("bin").join("tamma.exe"))
        .filter(|p| p.is_file())
    {
        return (
            Some(candidate),
            false,
            Some("Install to add this folder to your Windows user PATH.".to_owned()),
        );
    }
    (None, false, None)
}

#[cfg(windows)]
mod win_registry {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_READ, KEY_SET_VALUE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_user_env_key(access: u32) -> Result<RegKeyGuard, CommandError> {
        let subkey = wide_z("Environment");
        let mut hkey: HKEY = null_mut();
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, access, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return Err(err(
                "CLI.INSTALL_FAILED",
                "Could not open Windows user environment registry key",
            ));
        }
        Ok(RegKeyGuard(hkey))
    }

    fn query_raw_path(hkey: HKEY) -> Result<Option<(String, u32)>, CommandError> {
        let value_name = wide_z("Path");
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                null(),
                &mut reg_type,
                null_mut(),
                &mut byte_len,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != ERROR_SUCCESS {
            return Err(err(
                "CLI.INSTALL_FAILED",
                "Could not read your Windows user PATH from the registry",
            ));
        }
        if byte_len == 0 {
            return Ok(Some((String::new(), reg_type)));
        }
        let mut buf = vec![0u8; byte_len as usize];
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                null(),
                &mut reg_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(err(
                "CLI.INSTALL_FAILED",
                "Could not read your Windows user PATH from the registry",
            ));
        }
        buf.truncate(byte_len as usize);
        let decoded = decode_windows_utf16_path(&buf)?;
        Ok(Some((decoded, reg_type)))
    }

    pub fn read_windows_user_path() -> Result<Option<(String, u32)>, CommandError> {
        let key = open_user_env_key(KEY_READ)?;
        query_raw_path(key.0)
    }

    pub fn add_dir_to_windows_user_path(dir: &Path) -> Result<bool, CommandError> {
        let dir_str = dir.to_str().ok_or_else(|| {
            err(
                "CLI.INVALID_PATH",
                "Tamma's binary directory path is not valid UTF-8",
            )
        })?;
        let key = open_user_env_key(KEY_READ | KEY_SET_VALUE)?;
        let existing = query_raw_path(key.0)?;
        let (existing_val, existing_type) = match existing {
            Some((v, t)) => (v, Some(t)),
            None => (String::new(), None),
        };
        let (next_val, changed) = append_windows_path(&existing_val, dir_str);
        if !changed {
            return Ok(false);
        }
        let reg_type = preserved_windows_path_reg_type(existing_type, &next_val)?;
        let encoded = encode_windows_utf16_z(&next_val);
        let byte_len = u32::try_from(encoded.len()).map_err(|_| {
            err(
                "CLI.INSTALL_FAILED",
                "Windows user PATH is too large to update",
            )
        })?;
        let value_name = wide_z("Path");
        let rc = unsafe {
            RegSetValueExW(
                key.0,
                value_name.as_ptr(),
                0,
                reg_type,
                encoded.as_ptr(),
                byte_len,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(err(
                "CLI.INSTALL_FAILED",
                "Updating your Windows user PATH failed",
            ));
        }
        let env_param = wide_z("Environment");
        let mut result: usize = 0;
        unsafe {
            let _ = SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                env_param.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                5_000,
                &mut result,
            );
        }
        Ok(true)
    }
}

#[cfg(windows)]
fn install_windows_user_path(bundled: &Path) -> Result<(PathBuf, bool), CommandError> {
    let mut bin_dir = bundled
        .parent()
        .ok_or_else(|| {
            err(
                "CLI.INVALID_PATH",
                "Could not locate Tamma's binary directory",
            )
        })?
        .to_path_buf();
    // If bundled as `tamma-<triple>.exe`, place a `tamma.exe` copy in `%LOCALAPPDATA%\Tamma\bin`
    // so running `tamma` works directly.
    let direct_exe = bin_dir.join("tamma.exe");
    if !direct_exe.is_file() {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| err("CLI.INVALID_PATH", "LOCALAPPDATA is unavailable"))?;
        bin_dir = local_app_data.join("Tamma").join("bin");
        std::fs::create_dir_all(&bin_dir)
            .map_err(|_| err("CLI.INSTALL_FAILED", "Could not create Tamma bin directory"))?;
        std::fs::copy(bundled, bin_dir.join("tamma.exe"))
            .map_err(|_| err("CLI.INSTALL_FAILED", "Could not copy tamma.exe"))?;
    }
    let changed = win_registry::add_dir_to_windows_user_path(&bin_dir)?;
    Ok((bin_dir.join("tamma.exe"), changed))
}

#[tauri::command]
pub fn cli_install_status() -> CliInstallStatus {
    let home = user_home();
    let home_ref = home.as_deref();
    let bundled = find_bundled_tamma_binary();
    let path_env = std::env::var_os("PATH");

    #[cfg(windows)]
    let (installed_path, on_path, path_hint) = {
        let persisted = win_registry::read_windows_user_path().ok().flatten();
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        resolve_windows_install_status(
            path_env.as_deref(),
            persisted.as_ref().map(|(path, ty)| (path.as_str(), *ty)),
            local_app_data.as_deref(),
            &|name| std::env::var(name).ok(),
        )
    };

    #[cfg(unix)]
    let (installed_path, on_path, path_hint) = {
        let on_path_bin = find_tamma_on_path(path_env.as_deref());
        let local_dest = local_bin_dir(home_ref).map(|d| d.join("tamma"));
        let usr_local_dest = PathBuf::from("/usr/local/bin/tamma");

        let installed_path = if let Some(ref p) = on_path_bin {
            Some(p.clone())
        } else if cfg!(target_os = "macos") && usr_local_dest.exists() {
            Some(usr_local_dest)
        } else if local_dest.as_ref().is_some_and(|p| p.exists()) {
            local_dest.clone()
        } else {
            None
        };

        let on_path = on_path_bin.is_some();
        let path_hint = (!on_path).then(|| "export PATH=\"$HOME/.local/bin:$PATH\"".to_owned());
        (installed_path, on_path, path_hint)
    };

    CliInstallStatus {
        platform: std::env::consts::OS,
        bundled_available: bundled.is_some(),
        bundled_path: bundled.as_deref().map(|p| redact_home(p, home_ref)),
        installed: installed_path.is_some(),
        installed_path: installed_path.as_deref().map(|p| redact_home(p, home_ref)),
        on_path,
        path_hint,
        target_options: target_options_for_platform(std::env::consts::OS),
    }
}

#[tauri::command]
pub fn cli_install(
    target: Option<String>,
    confirmed: bool,
) -> Result<CliInstallResult, CommandError> {
    cli_install_to(target, confirmed, Path::new("/usr/local/bin"))
}

fn cli_install_to(
    target: Option<String>,
    confirmed: bool,
    system_bin: &Path,
) -> Result<CliInstallResult, CommandError> {
    #[cfg(windows)]
    let _ = system_bin;
    if !confirmed {
        return Err(err(
            "CLI.CONSENT_REQUIRED",
            "Confirm before installing the tamma command-line tool",
        ));
    }
    let bundled = find_bundled_tamma_binary().ok_or_else(|| {
        err(
            "CLI.NOT_BUNDLED",
            "The tamma command-line binary is not bundled in this development build. Release builds include it automatically.",
        )
    })?;
    let home = user_home();
    let home_ref = home.as_deref();
    let target_id = target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if cfg!(windows) {
            "user_path"
        } else {
            "local_bin"
        });

    #[cfg(windows)]
    {
        let _ = target_id;
        let (exe_path, changed) = install_windows_user_path(&bundled)?;
        let display = redact_home(&exe_path, home_ref);
        let message = if changed {
            format!("Added {display} to your user PATH. Open a new terminal to run `tamma`.")
        } else {
            format!("`tamma` is already on your user PATH at {display}. Open a new terminal to run `tamma`.")
        };
        Ok(CliInstallResult {
            installed: true,
            installed_path: display,
            on_path: true,
            path_hint: Some("Open a new terminal to run `tamma`.".to_owned()),
            message,
        })
    }

    #[cfg(unix)]
    {
        let path_env = std::env::var_os("PATH");
        match target_id {
            "local_bin" => {
                let dir = local_bin_dir(home_ref).ok_or_else(|| {
                    err(
                        "CLI.INVALID_PATH",
                        "Could not determine your home directory",
                    )
                })?;
                let dest = dir.join("tamma");
                // AppImage mounts live under a temporary directory that unmounts on exit, so copy.
                let copy = cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_some();
                let marker = copy.then(|| appimage_copy_marker(home_ref)).flatten();
                install_unix_link_with_marker(&bundled, &dest, copy, marker.as_deref()).map_err(
                    |e| match e {
                        UnixInstallError::ExistingForeign(p) => {
                            existing_binary_error(&p, home_ref, "")
                        }
                        UnixInstallError::PermissionDenied(io) | UnixInstallError::Io(io) => err(
                            "CLI.INSTALL_FAILED",
                            format!("Could not install tamma to ~/.local/bin: {io}"),
                        ),
                    },
                )?;
                let on_path = dir_on_path(&dir, path_env.as_deref());
                let display = redact_home(&dest, home_ref);
                let path_hint =
                    (!on_path).then(|| "export PATH=\"$HOME/.local/bin:$PATH\"".to_owned());
                let message = if on_path {
                    format!("Installed `tamma` to {display}.")
                } else {
                    format!(
                        "Installed `tamma` to {display}. Add ~/.local/bin to your shell PATH to run it from any terminal."
                    )
                };
                Ok(CliInstallResult {
                    installed: true,
                    installed_path: display,
                    on_path,
                    path_hint,
                    message,
                })
            }
            "usr_local_bin" if cfg!(target_os = "macos") => {
                let dest = system_bin.join("tamma");
                match install_unix_link(&bundled, &dest, false) {
                    Ok(()) => {}
                    Err(UnixInstallError::ExistingForeign(p)) => {
                        return Err(existing_binary_error(
                            &p,
                            home_ref,
                            ", or install to ~/.local/bin instead",
                        ));
                    }
                    Err(UnixInstallError::PermissionDenied(_)) => {
                        #[cfg(target_os = "macos")]
                        install_macos_with_admin_prompt(&bundled, &dest, home_ref)?;
                    }
                    Err(UnixInstallError::Io(e)) => {
                        return Err(err(
                            "CLI.INSTALL_FAILED",
                            format!("Could not link /usr/local/bin/tamma: {e}"),
                        ));
                    }
                }
                let on_path = dir_on_path(system_bin, path_env.as_deref());
                Ok(CliInstallResult {
                    installed: true,
                    installed_path: "/usr/local/bin/tamma".to_owned(),
                    on_path,
                    path_hint: None,
                    message: "Installed `tamma` to /usr/local/bin/tamma.".to_owned(),
                })
            }
            _ => Err(err("CLI.INVALID_TARGET", "Unsupported install location")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn path_lookup_skips_non_executable_files() {
        use std::os::unix::fs::PermissionsExt;

        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let non_executable = first.path().join("tamma");
        std::fs::write(&non_executable, b"readme").unwrap();
        std::fs::set_permissions(&non_executable, std::fs::Permissions::from_mode(0o644)).unwrap();
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        assert_eq!(find_tamma_on_path(Some(&path)), None);

        let executable = second.path().join("tamma");
        std::fs::write(&executable, b"cli").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_tamma_on_path(Some(&path)), Some(executable));
    }

    #[test]
    fn find_tamma_binary_ignores_tammad() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tammad"), b"daemon").unwrap();
        std::fs::write(dir.path().join("tammad-aarch64-apple-darwin"), b"daemon").unwrap();
        std::fs::write(dir.path().join("tamma-desktop"), b"gui").unwrap();
        std::fs::write(dir.path().join("tamma-desktop.exe"), b"gui").unwrap();
        std::fs::write(dir.path().join("tamma-desktop.d"), b"dep").unwrap();
        std::fs::write(dir.path().join("tamma-unknown-other-target"), b"other").unwrap();
        assert_eq!(find_tamma_binary_in(Some(dir.path())), None);

        let sidecar = dir.path().join(expected_sidecar_name());
        std::fs::write(&sidecar, b"cli").unwrap();
        assert_eq!(find_tamma_binary_in(Some(dir.path())), Some(sidecar));

        let direct_name = if cfg!(windows) { "tamma.exe" } else { "tamma" };
        let direct = dir.path().join(direct_name);
        std::fs::write(&direct, b"cli").unwrap();
        assert_eq!(find_tamma_binary_in(Some(dir.path())), Some(direct));
    }

    #[test]
    fn cli_install_requires_confirmation() {
        let err = cli_install(Some("local_bin".into()), false).unwrap_err();
        assert_eq!(err.code, "CLI.CONSENT_REQUIRED");
    }

    #[test]
    fn windows_path_append_is_idempotent_case_insensitive_and_preserves_env_vars() {
        let (p1, added1) = append_windows_path(
            r"%JAVA_HOME%\bin;C:\Windows\System32",
            r"C:\Users\dev\AppData\Local\Tamma\bin",
        );
        assert!(added1);
        assert_eq!(
            p1,
            r"%JAVA_HOME%\bin;C:\Windows\System32;C:\Users\dev\AppData\Local\Tamma\bin"
        );

        let (p2, added2) = append_windows_path(&p1, r"c:\users\dev\appdata\local\tamma\bin\");
        assert!(!added2);
        assert_eq!(p2, p1);

        // Preserves REG_EXPAND_SZ and round-trips raw UTF-16LE bytes without expanding %VAR%.
        assert_eq!(
            preserved_windows_path_reg_type(Some(WINDOWS_REG_EXPAND_SZ), &p1).unwrap(),
            WINDOWS_REG_EXPAND_SZ
        );
        assert_eq!(
            preserved_windows_path_reg_type(Some(WINDOWS_REG_SZ), &p1).unwrap(),
            WINDOWS_REG_SZ
        );
        assert_eq!(
            preserved_windows_path_reg_type(Some(WINDOWS_REG_SZ), r"C:\Tools;C:\Tamma\bin")
                .unwrap(),
            WINDOWS_REG_SZ
        );
        assert_eq!(
            preserved_windows_path_reg_type(None, r"C:\Tamma\bin").unwrap(),
            WINDOWS_REG_EXPAND_SZ
        );
        assert!(preserved_windows_path_reg_type(Some(7), &p1).is_err());

        let encoded = encode_windows_utf16_z(&p1);
        assert_eq!(decode_windows_utf16_path(&encoded).unwrap(), p1);
    }

    #[test]
    fn windows_status_detects_persisted_user_path_after_install() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("Tamma").join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join("tamma.exe");
        std::fs::write(&exe, b"cli").unwrap();

        let local_app_data = dir.path().to_string_lossy().into_owned();
        let lookup = |name: &str| {
            if name.eq_ignore_ascii_case("LOCALAPPDATA") {
                Some(local_app_data.clone())
            } else {
                None
            }
        };

        // Inherited process PATH does NOT contain Tamma's bin dir, but persisted user Path does.
        let sep = std::path::MAIN_SEPARATOR;
        let persisted = format!(r"%JAVA_HOME%\bin;%LOCALAPPDATA%{sep}Tamma{sep}bin");
        assert!(
            !resolve_windows_install_status(
                None,
                Some((&persisted, WINDOWS_REG_SZ)),
                None,
                &lookup
            )
            .1
        );
        let (installed, on_path, hint) = resolve_windows_install_status(
            Some(OsStr::new("")),
            Some((&persisted, WINDOWS_REG_EXPAND_SZ)),
            Some(dir.path()),
            &lookup,
        );
        assert_eq!(installed, Some(exe));
        assert!(on_path);
        assert!(
            hint.as_deref()
                .is_some_and(|h| h.to_ascii_lowercase().contains("new terminal")),
            "expected new-terminal hint, got {hint:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlink_installs_and_updates_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle");
        std::fs::create_dir_all(&bundle).unwrap();
        let src1 = bundle.join(expected_sidecar_name());
        let src2 = bundle.join("tamma");
        std::fs::write(&src1, b"v1").unwrap();
        std::fs::write(&src2, b"v2").unwrap();
        let dest = dir.path().join(".local/bin/tamma");

        install_unix_link(&src1, &dest, false).unwrap();
        assert_eq!(std::fs::read_link(&dest).unwrap(), src1);

        // Updating a symlink we created in the same bundle directory succeeds cleanly.
        install_unix_link(&src2, &dest, false).unwrap();
        assert_eq!(std::fs::read_link(&dest).unwrap(), src2);
    }

    #[cfg(unix)]
    #[test]
    fn unix_install_refuses_to_overwrite_foreign_binary_or_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = dir.path().join("bundle/tamma");
        let foreign_target = dir.path().join("homebrew/bin/tamma");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::create_dir_all(foreign_target.parent().unwrap()).unwrap();
        std::fs::write(&bundled, b"bundled-tamma").unwrap();
        std::fs::write(&foreign_target, b"homebrew-tamma").unwrap();

        // 1) Independent regular file must NOT be overwritten (symlink or copy mode).
        let dest_regular = dir.path().join(".local/bin/tamma");
        std::fs::create_dir_all(dest_regular.parent().unwrap()).unwrap();
        std::fs::write(&dest_regular, b"independent-cli").unwrap();
        assert!(matches!(
            install_unix_link(&bundled, &dest_regular, false),
            Err(UnixInstallError::ExistingForeign(_))
        ));
        assert!(matches!(
            install_unix_link(&bundled, &dest_regular, true),
            Err(UnixInstallError::ExistingForeign(_))
        ));
        assert_eq!(std::fs::read(&dest_regular).unwrap(), b"independent-cli");

        // 2) Foreign symlink pointing elsewhere must NOT be overwritten.
        let dest_foreign_link = dir.path().join("foreign-bin/tamma");
        std::fs::create_dir_all(dest_foreign_link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&foreign_target, &dest_foreign_link).unwrap();
        assert!(matches!(
            install_unix_link(&bundled, &dest_foreign_link, false),
            Err(UnixInstallError::ExistingForeign(_))
        ));
        assert_eq!(
            std::fs::read_link(&dest_foreign_link).unwrap(),
            foreign_target
        );

        // 3) Managed AppImage copy CAN be updated cleanly via its marker file.
        let dest_copy = dir.path().join("appimage-bin/tamma");
        let marker = dir.path().join("share/cli-managed.fp");
        install_unix_link_with_marker(&bundled, &dest_copy, true, Some(&marker)).unwrap();
        std::fs::write(&bundled, b"bundled-tamma-v2").unwrap();
        install_unix_link_with_marker(&bundled, &dest_copy, true, Some(&marker)).unwrap();
        assert_eq!(std::fs::read(&dest_copy).unwrap(), b"bundled-tamma-v2");
    }

    #[cfg(unix)]
    #[test]
    fn publish_refuses_replacements_after_the_destination_check() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("bundled");
        let dest = dir.path().join("tamma");
        std::fs::write(&source, b"bundled cli").unwrap();
        for existed in [false, true] {
            if existed {
                std::os::unix::fs::symlink(&source, &dest).unwrap();
            }
            let observed =
                verify_unix_dest_for_install(&source, &dest, &dest, false, None).unwrap();
            if existed {
                std::fs::remove_file(&dest).unwrap();
            }
            std::fs::write(&dest, b"foreign cli").unwrap();
            assert!(matches!(
                publish_unix_install(&source, &dest, false, None, observed),
                Err(UnixInstallError::ExistingForeign(_))
            ));
            assert_eq!(std::fs::read(&dest).unwrap(), b"foreign cli");
            std::fs::remove_file(&dest).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_copy_preparation_preserves_previous_installation() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("bundle");
        let dest = dir.path().join("tamma");
        let marker = dir.path().join("marker");
        std::fs::write(&source, b"old cli").unwrap();
        install_unix_link_with_marker(&source, &dest, true, Some(&marker)).unwrap();
        std::fs::remove_file(&source).unwrap();
        assert!(install_unix_link_with_marker(&source, &dest, true, Some(&marker)).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old cli");
    }

    #[cfg(unix)]
    #[test]
    fn macos_admin_shell_script_refuses_foreign_entries_and_updates_owned_link() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = dir.path().join("TammaDesktop.app/Contents/MacOS/tamma");
        let foreign = dir.path().join("homebrew/tamma");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::create_dir_all(foreign.parent().unwrap()).unwrap();
        std::fs::write(&bundled, b"bundled").unwrap();
        std::fs::write(&foreign, b"foreign").unwrap();

        let dest = dir.path().join("usr_local_bin/tamma");
        let script = build_macos_admin_shell_script(&bundled, &dest).unwrap();

        // Fresh install creates symlink.
        let st = std::process::Command::new("sh")
            .args(["-c", &script])
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(std::fs::read_link(&dest).unwrap(), bundled);

        // Re-running on owned symlink succeeds.
        let st2 = std::process::Command::new("sh")
            .args(["-c", &script])
            .status()
            .unwrap();
        assert!(st2.success());

        // Foreign symlink is rejected with exit code 42 and left untouched.
        std::fs::remove_file(&dest).unwrap();
        std::os::unix::fs::symlink(&foreign, &dest).unwrap();
        let st3 = std::process::Command::new("sh")
            .args(["-c", &script])
            .status()
            .unwrap();
        assert_eq!(st3.code(), Some(42));
        assert_eq!(std::fs::read_link(&dest).unwrap(), foreign);

        // Foreign regular file is rejected with exit code 42 and left untouched.
        std::fs::remove_file(&dest).unwrap();
        std::fs::write(&dest, b"custom").unwrap();
        let st4 = std::process::Command::new("sh")
            .args(["-c", &script])
            .status()
            .unwrap();
        assert_eq!(st4.code(), Some(42));
        assert_eq!(std::fs::read(&dest).unwrap(), b"custom");
    }
}

#[cfg(test)]
#[path = "cli_install_command_tests.rs"]
mod command_tests;
