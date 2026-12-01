//! "Install command-line tool" host commands for Settings.
//!
//! Locates the `tamma` binary shipped alongside the desktop executable and places it on the
//! user's `PATH` per OS after explicit user confirmation:
//! - macOS: symlink into `~/.local/bin/tamma` (default, no admin prompt) or `/usr/local/bin/tamma`
//!   (uses macOS administrator prompt only if `/usr/local/bin` is not writable).
//! - Linux: symlink (or copy when running inside an AppImage) into `~/.local/bin/tamma`.
//! - Windows: places `tamma.exe` in a stable user bin dir (or uses the app's bin dir) and adds
//!   that directory to the user `Path` environment variable.

use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::daemon_link::user_home;
use crate::ipc::{redact_home, CommandError};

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
    }
}

/// Locate the bundled `tamma` CLI sidecar next to the desktop executable (never `tammad`).
pub fn find_tamma_binary_in(dir: Option<&Path>) -> Option<PathBuf> {
    let dir = dir?;
    let exe_name = if cfg!(windows) { "tamma.exe" } else { "tamma" };
    let direct = dir.join(exe_name);
    if direct.is_file() {
        return Some(direct);
    }
    // Check Tauri sidecar target-triple naming (e.g. `tamma-aarch64-apple-darwin`,
    // `tamma-x86_64-pc-windows-msvc.exe`), explicitly excluding `tammad-*`.
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("tamma-")
            && !name.starts_with("tammad")
            && (!cfg!(windows) || name.ends_with(".exe"))
        {
            return Some(path);
        }
    }
    None
}

pub fn find_bundled_tamma_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    find_tamma_binary_in(exe.parent())
}

fn dir_on_path(dir: &Path, path_env: Option<&std::ffi::OsStr>) -> bool {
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

fn find_tamma_on_path(path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path_env = path_env?;
    let exe_name = if cfg!(windows) { "tamma.exe" } else { "tamma" };
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn local_bin_dir(home: Option<&Path>) -> Option<PathBuf> {
    home.map(|h| h.join(".local").join("bin"))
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
fn install_unix_link(
    source: &Path,
    dest: &Path,
    copy_instead_of_link: bool,
) -> Result<(), std::io::Error> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() || copy_instead_of_link {
            std::fs::remove_file(dest)?;
        } else {
            // Only replace an existing regular file if it already matches or is not a foreign dir.
            if meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "destination is a directory",
                ));
            }
            std::fs::remove_file(dest)?;
        }
    }
    if copy_instead_of_link {
        std::fs::copy(source, dest)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755))?;
    } else {
        std::os::unix::fs::symlink(source, dest)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn install_macos_with_admin_prompt(source: &Path, dest: &Path) -> Result<(), CommandError> {
    let src_str = source
        .to_str()
        .ok_or_else(|| err("CLI.INVALID_PATH", "Bundled tamma path is not valid UTF-8"))?;
    let dst_str = dest
        .to_str()
        .ok_or_else(|| err("CLI.INVALID_PATH", "Target path is not valid UTF-8"))?;
    // Strictly single-quote paths for sh inside osascript; reject control chars.
    if src_str.chars().any(char::is_control) || dst_str.chars().any(char::is_control) {
        return Err(err(
            "CLI.INVALID_PATH",
            "Path contains invalid control characters",
        ));
    }
    let sq = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let shell_cmd = format!(
        "mkdir -p '/usr/local/bin' && ln -sf {} {}",
        sq(src_str),
        sq(dst_str)
    );
    let escaped_apple = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("do shell script \"{escaped_apple}\" with administrator privileges");
    let out = std::process::Command::new("osascript")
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
        return Err(err(
            "CLI.INSTALL_CANCELLED",
            "Administrator permission was cancelled or denied. You can install to ~/.local/bin instead.",
        ));
    }
    Ok(())
}

/// Appends `dir` to a semicolon-separated Windows PATH string if not already present (case-insensitive).
pub fn append_windows_path(existing: &str, dir: &str) -> (String, bool) {
    let norm = |s: &str| s.trim().trim_end_matches('\\').to_ascii_lowercase();
    let target = norm(dir);
    let present = existing
        .split(';')
        .filter(|p| !p.trim().is_empty())
        .any(|p| norm(p) == target);
    if present {
        return (existing.to_owned(), false);
    }
    let next = if existing.trim().is_empty() {
        dir.to_owned()
    } else {
        format!("{};{dir}", existing.trim_end_matches(';'))
    };
    (next, true)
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
    // Pass bin_dir via environment variable so there is zero command interpolation.
    let script = r#"
$dir = $env:TAMMA_CLI_BIN_DIR
$cur = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($null -eq $cur) { $cur = '' }
$parts = $cur -split ';' | Where-Object { $_.Trim() -ne '' }
$norm = $dir.TrimEnd('\').ToLowerInvariant()
$has = $false
foreach ($p in $parts) {
  if ($p.Trim().TrimEnd('\').ToLowerInvariant() -eq $norm) { $has = $true; break }
}
if (-not $has) {
  $next = if ([string]::IsNullOrWhiteSpace($cur)) { $dir } else { ($cur.TrimEnd(';')) + ';' + $dir }
  [Environment]::SetEnvironmentVariable('Path', $next, 'User')
}
"#;
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("TAMMA_CLI_BIN_DIR", &bin_dir)
        .stdin(std::process::Stdio::null());
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|_| {
        err(
            "CLI.INSTALL_FAILED",
            "Could not update your Windows user PATH",
        )
    })?;
    if !out.status.success() {
        return Err(err(
            "CLI.INSTALL_FAILED",
            "Updating your Windows user PATH failed",
        ));
    }
    Ok((bin_dir.join("tamma.exe"), true))
}

#[tauri::command]
pub fn cli_install_status() -> CliInstallStatus {
    let home = user_home();
    let home_ref = home.as_deref();
    let bundled = find_bundled_tamma_binary();
    let path_env = std::env::var_os("PATH");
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
    let path_hint = if !on_path && !cfg!(windows) {
        Some("export PATH=\"$HOME/.local/bin:$PATH\"".to_owned())
    } else {
        None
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
        let (exe_path, _) = install_windows_user_path(&bundled)?;
        let display = redact_home(&exe_path, home_ref);
        return Ok(CliInstallResult {
            installed: true,
            installed_path: display.clone(),
            on_path: true,
            path_hint: None,
            message: format!(
                "Added {display} to your user PATH. Open a new terminal to run `tamma`."
            ),
        });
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
                install_unix_link(&bundled, &dest, copy).map_err(|e| {
                    err(
                        "CLI.INSTALL_FAILED",
                        format!("Could not install tamma to ~/.local/bin: {e}"),
                    )
                })?;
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
                let dest = PathBuf::from("/usr/local/bin/tamma");
                match install_unix_link(&bundled, &dest, false) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                        #[cfg(target_os = "macos")]
                        install_macos_with_admin_prompt(&bundled, &dest)?;
                    }
                    Err(e) => {
                        return Err(err(
                            "CLI.INSTALL_FAILED",
                            format!("Could not link /usr/local/bin/tamma: {e}"),
                        ));
                    }
                }
                let on_path = dir_on_path(Path::new("/usr/local/bin"), path_env.as_deref());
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

    #[test]
    fn find_tamma_binary_ignores_tammad() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tammad"), b"daemon").unwrap();
        std::fs::write(dir.path().join("tammad-aarch64-apple-darwin"), b"daemon").unwrap();
        assert_eq!(find_tamma_binary_in(Some(dir.path())), None);

        let sidecar = dir.path().join("tamma-aarch64-apple-darwin");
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
    fn windows_path_append_is_idempotent_and_case_insensitive() {
        let (p1, added1) = append_windows_path(
            r"C:\Windows\System32",
            r"C:\Users\dev\AppData\Local\Tamma\bin",
        );
        assert!(added1);
        assert_eq!(
            p1,
            r"C:\Windows\System32;C:\Users\dev\AppData\Local\Tamma\bin"
        );

        let (p2, added2) = append_windows_path(&p1, r"c:\users\dev\appdata\local\tamma\bin\");
        assert!(!added2);
        assert_eq!(p2, p1);
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlink_installs_and_updates_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let src1 = dir.path().join("tamma-v1");
        let src2 = dir.path().join("tamma-v2");
        std::fs::write(&src1, b"v1").unwrap();
        std::fs::write(&src2, b"v2").unwrap();
        let dest = dir.path().join(".local/bin/tamma");

        install_unix_link(&src1, &dest, false).unwrap();
        assert_eq!(std::fs::read_link(&dest).unwrap(), src1);

        // Updating replaces the existing symlink cleanly.
        install_unix_link(&src2, &dest, false).unwrap();
        assert_eq!(std::fs::read_link(&dest).unwrap(), src2);
    }
}
