//! Direct, checksum-verified official CLI installation for Antigravity (`agy`) and Codex
//! (`codex`), without invoking PowerShell or shell scripts.
//!
//! Each download fetches the vendor's official release metadata, verifies its cryptographic hash
//! (`SHA-512` for `agy` from Google's updater manifest; `SHA-256` for `codex` from OpenAI's
//! `codex-package_SHA256SUMS`), safely extracts into a staging directory (with bounded compressed
//! and decompressed sizes, entry-count caps, traversal/symlink/ADS/reserved-name rejection), and
//! atomically installs into the tool's own standard per-user bin directory (outside Tamma's
//! `state_root`, already searched by `tamma_core::tool_path`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256, Sha512};

use crate::drivers::agy_updates::{platform_file, UPDATER_BASE};
use crate::ids::DriverKind;
use crate::HubError;

/// Maximum total wall-clock duration across metadata fetch, download, verification, and unpack.
pub const DIRECT_INSTALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const METADATA_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_METADATA_BYTES: u64 = 256 * 1024;
/// Compressed download cap (observed live releases: agy Windows `.exe` ~310 MiB, Codex `.tar.gz` ~198 MiB).
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Unpacked archive cap (observed live releases: Codex Windows x64 unpacks to ~567 MiB,
/// Windows ARM64 / Linux musl ~488 MiB, macOS ~458 MiB, agy macOS ~287 MiB; archive integrity
/// is verified by SHA-256/SHA-512 before extraction).
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Extra slack on the decompressed tar stream for tar headers and zero-block padding.
const TAR_HEADER_SLACK: u64 = 64 * 1024 * 1024;
const MAX_TAR_ENTRIES: usize = 4096;
const MAX_REDIRECTS: usize = 5;
const USER_AGENT: &str = "Tamma";

/// Minimum Codex semver floor matching the official `codex-package-*.tar.gz` release layout.
const CODEX_MIN_VERSION: (u64, u64, u64) = (0, 150, 0);

const CODEX_NPM_LATEST_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";
const CODEX_RELEASES_BASE: &str = "https://github.com/openai/codex/releases/download";

static AGY_INSTALL_LOCK: Mutex<()> = Mutex::new(());
static CODEX_INSTALL_LOCK: Mutex<()> = Mutex::new(());

fn unavailable(message: impl Into<String>) -> HubError {
    HubError::internal(message)
}

/// Providers that support direct checksum-verified binary installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectDriver {
    Antigravity,
    Codex,
}

impl DirectDriver {
    pub fn from_driver(driver: &DriverKind) -> Option<Self> {
        match driver {
            DriverKind::Antigravity => Some(Self::Antigravity),
            DriverKind::Codex => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Codex => "codex",
        }
    }

    fn lock(self) -> &'static Mutex<()> {
        match self {
            Self::Antigravity => &AGY_INSTALL_LOCK,
            Self::Codex => &CODEX_INSTALL_LOCK,
        }
    }
}

/// Whether `driver` has a direct verified installer on the current OS and CPU architecture.
pub fn is_supported(driver: &DriverKind) -> bool {
    is_supported_on(driver, std::env::consts::OS, std::env::consts::ARCH)
}

pub fn is_supported_on(driver: &DriverKind, os: &str, arch: &str) -> bool {
    match DirectDriver::from_driver(driver) {
        Some(DirectDriver::Antigravity) => agy_target_info(os, arch).is_some(),
        Some(DirectDriver::Codex) => codex_target_triple(os, arch).is_some(),
        None => false,
    }
}

/// Outcome of a completed direct verified CLI install.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DirectInstallResult {
    pub driver: String,
    pub version: String,
    pub executable_path: String,
    pub verified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgyFormat {
    Executable,
    TarGz,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgyReleaseAsset {
    pub version: String,
    pub url: String,
    pub sha512: String,
    format: AgyFormat,
}

fn agy_target_info(os: &str, arch: &str) -> Option<(&'static str, &'static str, AgyFormat)> {
    match (os, arch) {
        ("macos", "aarch64") => Some(("darwin-arm", "cli_mac_arm64.tar.gz", AgyFormat::TarGz)),
        ("macos", "x86_64") => Some(("darwin-x64", "cli_mac_x64.tar.gz", AgyFormat::TarGz)),
        ("linux", "aarch64") => Some(("linux-arm", "cli_linux_arm64.tar.gz", AgyFormat::TarGz)),
        ("linux", "x86_64") => Some(("linux-x64", "cli_linux_x64.tar.gz", AgyFormat::TarGz)),
        ("windows", "aarch64") => Some((
            "windows-arm",
            "cli_windows_arm64.exe",
            AgyFormat::Executable,
        )),
        ("windows", "x86_64") => {
            Some(("windows-x64", "cli_windows_x64.exe", AgyFormat::Executable))
        }
        _ => None,
    }
}

pub fn codex_target_triple(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        ("windows", "aarch64") => Some("aarch64-pc-windows-msvc"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        _ => None,
    }
}

fn parse_semver(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

fn is_hex_of_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses and validates Google's official Antigravity CLI updater manifest JSON.
/// Requires semver >= 1.5.0, exact `storage.googleapis.com/antigravity-public/antigravity-cli`
/// path matching the platform asset, and a 128-hex-character SHA-512 digest.
pub fn parse_agy_manifest(body: &[u8], os: &str, arch: &str) -> Option<AgyReleaseAsset> {
    let (folder, file_name, format) = agy_target_info(os, arch)?;
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let obj = value.as_object()?;
    let version = obj.get("version")?.as_str()?;
    let (major, minor, _) = parse_semver(version)?;
    if (major, minor) < (1, 5) {
        return None;
    }
    let url = obj.get("url")?.as_str()?;
    let sha512 = obj.get("sha512")?.as_str()?;
    if !is_hex_of_len(sha512, 128) {
        return None;
    }
    let expected_suffix = format!("/{folder}/{file_name}");
    let valid_url = if let Some(rest) = url.strip_prefix(&format!(
        "https://storage.googleapis.com/antigravity-public/antigravity-cli/{version}-"
    )) {
        let (build, tail) = rest.split_once('/')?;
        !build.is_empty()
            && build.bytes().all(|b| b.is_ascii_digit())
            && format!("/{tail}") == expected_suffix
    } else {
        #[cfg(test)]
        {
            (url.starts_with("http://127.0.0.1:") || url.starts_with("http://[::1]:"))
                && url.ends_with(&expected_suffix)
        }
        #[cfg(not(test))]
        {
            false
        }
    };
    if !valid_url {
        return None;
    }
    Some(AgyReleaseAsset {
        version: version.to_owned(),
        url: url.to_owned(),
        sha512: sha512.to_ascii_lowercase(),
        format,
    })
}

/// Parses `{"version": "X.Y.Z"}` from npm's `@openai/codex/latest` endpoint and enforces a
/// minimum known-good semver floor (`>= 0.150.0`). One newer than Tamma starts is answered with
/// the newest it does.
pub fn parse_codex_npm_latest(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let version = value.as_object()?.get("version")?.as_str()?;
    let parsed = parse_semver(version)?;
    if parsed < CODEX_MIN_VERSION {
        return None;
    }
    if crate::drivers::codex_refuse::is_newer(parsed.0, parsed.1) {
        return Some(crate::drivers::codex_refuse::newest_release());
    }
    Some(version.to_owned())
}

/// Extracts the 64-hex SHA-256 digest for `target_file` from a GNU `SHA256SUMS` file.
pub fn parse_sha256sums(body: &str, target_file: &str) -> Option<String> {
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let name = raw_name.trim_start_matches('*');
        let name = name.strip_prefix("./").unwrap_or(name);
        if name == target_file && is_hex_of_len(hash, 64) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn remaining_budget(deadline: Instant, cap: Duration) -> Result<Duration, HubError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(unavailable("direct installation timed out"));
    }
    Ok(deadline.saturating_duration_since(now).min(cap))
}

fn is_allowed_download_url(url: &reqwest::Url, allowed_hosts: &[&str]) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    #[cfg(test)]
    if url.scheme() == "http" && matches!(host, "127.0.0.1" | "::1" | "localhost") {
        return true;
    }
    url.scheme() == "https"
        && url.port().is_none_or(|p| p == 443)
        && allowed_hosts
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

#[derive(Clone, Copy)]
enum RedirectMode {
    None,
    AllowHosts(&'static [&'static str]),
}

fn build_http_client(
    timeout: Duration,
    redirects: RedirectMode,
    https_only: bool,
) -> Result<reqwest::blocking::Client, HubError> {
    let policy = match redirects {
        RedirectMode::None => reqwest::redirect::Policy::none(),
        RedirectMode::AllowHosts(allowed_hosts) => {
            reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    return attempt.error("too many redirects");
                }
                if is_allowed_download_url(attempt.url(), allowed_hosts) {
                    attempt.follow()
                } else {
                    attempt.error("refused redirect to untrusted host")
                }
            })
        }
    };
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(METADATA_TIMEOUT))
        .redirect(policy)
        .https_only(https_only)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| unavailable(format!("could not create HTTP client: {}", e.without_url())))
}

fn fetch_bounded(
    url: &str,
    deadline: Instant,
    max_timeout: Duration,
    max_bytes: u64,
    initial_hosts: &'static [&'static str],
    redirects: RedirectMode,
) -> Result<Vec<u8>, HubError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| HubError::invalid("invalid official download URL"))?;
    if !is_allowed_download_url(&parsed, initial_hosts) {
        return Err(HubError::invalid("refused download from untrusted host"));
    }
    let timeout = remaining_budget(deadline, max_timeout)?;
    let https_only = cfg!(not(test)) || parsed.scheme() == "https";
    let client = build_http_client(timeout, redirects, https_only)?;
    let resp = client
        .get(parsed)
        .send()
        .map_err(|e| unavailable(format!("download failed: {}", e.without_url())))?;
    if !resp.status().is_success() {
        return Err(unavailable(format!(
            "release server returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let mut out = Vec::new();
    resp.take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| unavailable(format!("failed reading response: {e}")))?;
    if out.len() as u64 > max_bytes {
        return Err(unavailable("downloaded payload exceeded size cap"));
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum HashKind {
    Sha256,
    Sha512,
}

fn download_verified_file(
    url: &str,
    dest: &Path,
    expected_hex: &str,
    kind: HashKind,
    deadline: Instant,
    initial_hosts: &'static [&'static str],
    redirects: RedirectMode,
) -> Result<(), HubError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| HubError::invalid("invalid official download URL"))?;
    if !is_allowed_download_url(&parsed, initial_hosts) {
        return Err(HubError::invalid("refused download from untrusted host"));
    }
    let timeout = remaining_budget(deadline, DIRECT_INSTALL_TIMEOUT)?;
    let https_only = cfg!(not(test)) || parsed.scheme() == "https";
    let client = build_http_client(timeout, redirects, https_only)?;
    let mut resp = client
        .get(parsed)
        .send()
        .map_err(|e| unavailable(format!("download failed: {}", e.without_url())))?;
    if !resp.status().is_success() {
        return Err(unavailable(format!(
            "download server returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| unavailable(format!("could not create staging file: {e}")))?;
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        if Instant::now() >= deadline {
            drop(file);
            let _ = fs::remove_file(dest);
            return Err(unavailable("download timed out"));
        }
        let n = resp
            .read(&mut buf)
            .map_err(|e| unavailable(format!("download stream failed: {e}")))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_ARCHIVE_BYTES {
            drop(file);
            let _ = fs::remove_file(dest);
            return Err(unavailable("download exceeded maximum allowed size"));
        }
        file.write_all(&buf[..n])
            .map_err(|e| unavailable(format!("failed writing download: {e}")))?;
        match kind {
            HashKind::Sha256 => sha256.update(&buf[..n]),
            HashKind::Sha512 => sha512.update(&buf[..n]),
        }
    }
    file.flush()
        .map_err(|e| unavailable(format!("failed flushing download: {e}")))?;
    drop(file);
    let actual = match kind {
        HashKind::Sha256 => hex::encode(sha256.finalize()),
        HashKind::Sha512 => hex::encode(sha512.finalize()),
    };
    if !actual.eq_ignore_ascii_case(expected_hex) {
        let _ = fs::remove_file(dest);
        return Err(HubError::conflict(
            "downloaded archive checksum mismatch; installation aborted",
        ));
    }
    Ok(())
}

/// Rejects Windows Alternate Data Streams (`:`), trailing dots/spaces, and reserved DOS device
/// names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, with or without extension).
fn is_safe_archive_component(name: &std::ffi::OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return false;
    };
    if s.is_empty()
        || s.contains([':', '\\', '/', '\0', '*', '?', '"', '<', '>', '|'])
        || s.ends_with(['.', ' '])
    {
        return false;
    }
    let stem = s.split('.').next().unwrap_or(s);
    let upper = stem.to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Safely extracts regular files and directories from a `.tar.gz` into `dest_dir`, bounding the
/// decompressed stream and entry count and rejecting traversal, symlinks, hardlinks, special
/// files, duplicate file overwrites, Windows ADS, and reserved device names.
fn extract_tar_gz_safely(
    archive_path: &Path,
    dest_dir: &Path,
    deadline: Instant,
) -> Result<(), HubError> {
    let file = File::open(archive_path)
        .map_err(|e| unavailable(format!("could not open archive: {e}")))?;
    // Cap the decompressed stream itself to prevent gzip-bomb / header-flood DoS.
    let gz = flate2::read::GzDecoder::new(file).take(MAX_EXTRACTED_BYTES + TAR_HEADER_SLACK);
    let mut archive = tar::Archive::new(gz);
    let mut extracted_bytes: u64 = 0;
    let mut entry_count: usize = 0;

    let entries = archive
        .entries()
        .map_err(|e| unavailable(format!("invalid tar archive: {e}")))?;
    for entry in entries {
        if Instant::now() >= deadline {
            return Err(unavailable("archive extraction timed out"));
        }
        entry_count += 1;
        if entry_count > MAX_TAR_ENTRIES {
            return Err(HubError::conflict("archive exceeded maximum entry count"));
        }
        let mut entry = entry.map_err(|e| unavailable(format!("corrupt tar entry: {e}")))?;
        let entry_type = entry.header().entry_type();
        if matches!(
            entry_type,
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader
        ) {
            continue;
        }
        let rel_path = entry
            .path()
            .map_err(|e| unavailable(format!("invalid tar path: {e}")))?
            .into_owned();
        if rel_path.is_absolute() {
            return Err(HubError::conflict(
                "refused archive entry with unsafe absolute path",
            ));
        }
        let mut normal_count = 0usize;
        for comp in rel_path.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) if is_safe_archive_component(seg) => {
                    normal_count += 1;
                }
                _ => {
                    return Err(HubError::conflict(
                        "refused archive entry with unsafe path component",
                    ));
                }
            }
        }
        let target = dest_dir.join(&rel_path);
        if entry_type.is_dir() {
            if normal_count > 0 {
                fs::create_dir_all(&target)
                    .map_err(|e| unavailable(format!("could not create directory: {e}")))?;
            }
        } else if entry_type.is_file() {
            if normal_count == 0 {
                return Err(HubError::conflict("refused file entry with empty path"));
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| unavailable(format!("could not create parent directory: {e}")))?;
            }
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| unavailable(format!("could not create extracted file: {e}")))?;
            let mut buf = [0u8; 64 * 1024];
            loop {
                if Instant::now() >= deadline {
                    return Err(unavailable("archive extraction timed out"));
                }
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| unavailable(format!("failed unpacking file: {e}")))?;
                if n == 0 {
                    break;
                }
                extracted_bytes = extracted_bytes.saturating_add(n as u64);
                if extracted_bytes > MAX_EXTRACTED_BYTES {
                    return Err(unavailable("extracted archive exceeded size cap"));
                }
                out.write_all(&buf[..n])
                    .map_err(|e| unavailable(format!("failed writing unpacked file: {e}")))?;
            }
            #[cfg(unix)]
            if let Ok(mode) = entry.header().mode() {
                use std::os::unix::fs::PermissionsExt;
                let perms =
                    fs::Permissions::from_mode(if mode & 0o111 != 0 { 0o755 } else { 0o644 });
                let _ = out.set_permissions(perms);
            }
        } else {
            return Err(HubError::conflict(
                "refused archive containing link or special file",
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn mark_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Retries an atomic filesystem rename briefly on Windows where antivirus scanners can hold a
/// short lock on freshly written executables. Never pre-deletes `to`, so a failed rename leaves
/// any existing installation intact (`std::fs::rename` uses `MOVEFILE_REPLACE_EXISTING`).
fn rename_with_windows_retry(from: &Path, to: &Path) -> io::Result<()> {
    let attempts = if cfg!(windows) { 20 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if i + 1 < attempts {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("rename failed")))
}

fn find_extracted_agy_binary(root: &Path, is_windows: bool) -> Option<PathBuf> {
    let names: &[&str] = if is_windows {
        &["agy.exe", "antigravity.exe"]
    } else {
        &["agy", "antigravity"]
    };
    // Prefer a direct top-level binary in deterministic name order before walking subdirs.
    for cand in names {
        let top = root.join(cand);
        if top.is_file() {
            return Some(top);
        }
    }
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                queue.push_back(path);
            } else if path.is_file()
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| names.iter().any(|cand| n.eq_ignore_ascii_case(cand)))
            {
                return Some(path);
            }
        }
    }
    None
}

fn env_path(env: &[(String, String)], key: &str) -> Option<PathBuf> {
    env.iter()
        .rev()
        .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
        .and_then(|(_, v)| tamma_core::tool_path::local_folder(v))
}

/// Official per-user bin directory for `agy` (outside Tamma's `state_root`, already searched by
/// `tamma_core::tool_path`).
fn agy_install_bin_dir(env: &[(String, String)], is_windows: bool) -> Result<PathBuf, HubError> {
    if is_windows {
        let local = env_path(env, "LOCALAPPDATA")
            .ok_or_else(|| unavailable("LOCALAPPDATA is unavailable"))?;
        Ok(local.join("agy").join("bin"))
    } else {
        let home =
            env_path(env, "HOME").ok_or_else(|| unavailable("HOME directory is unavailable"))?;
        Ok(home.join(".local").join("bin"))
    }
}

/// Official per-user install root and optional Unix bin link directory for `codex`.
fn codex_install_paths(
    env: &[(String, String)],
    is_windows: bool,
) -> Result<(PathBuf, Option<PathBuf>), HubError> {
    if is_windows {
        let local = env_path(env, "LOCALAPPDATA")
            .ok_or_else(|| unavailable("LOCALAPPDATA is unavailable"))?;
        Ok((local.join("Programs").join("OpenAI").join("Codex"), None))
    } else {
        let home =
            env_path(env, "HOME").ok_or_else(|| unavailable("HOME directory is unavailable"))?;
        Ok((
            home.join(".local")
                .join("share")
                .join("codex")
                .join("current"),
            Some(home.join(".local").join("bin")),
        ))
    }
}

/// Installs the official verified binary for `driver` (`Antigravity` or `Codex`) into the user's
/// standard tool folder for the current platform. Serialized per driver so concurrent install
/// requests never race on the target directory or symlink.
pub fn install(
    driver: DirectDriver,
    env: &[(String, String)],
) -> Result<DirectInstallResult, HubError> {
    let _guard = match driver.lock().try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::WouldBlock) => {
            return Err(HubError::conflict(
                "An installation for this provider is already in progress.",
            ));
        }
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
    };
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let is_windows = cfg!(windows);
    match driver {
        DirectDriver::Antigravity => {
            let bin_dir = agy_install_bin_dir(env, is_windows)?;
            install_agy_from(UPDATER_BASE, os, arch, &bin_dir)
        }
        DirectDriver::Codex => {
            let (install_root, unix_bin_dir) = codex_install_paths(env, is_windows)?;
            install_codex_from(
                CODEX_NPM_LATEST_URL,
                CODEX_RELEASES_BASE,
                os,
                arch,
                &install_root,
                unix_bin_dir.as_deref(),
            )
        }
    }
}

pub fn install_agy_from(
    manifest_base: &str,
    os: &str,
    arch: &str,
    bin_dir: &Path,
) -> Result<DirectInstallResult, HubError> {
    const AGY_MANIFEST_HOSTS: &[&str] =
        &["antigravity-cli-auto-updater-974169037036.us-central1.run.app"];
    const AGY_ARCHIVE_HOSTS: &[&str] = &["storage.googleapis.com"];
    let deadline = Instant::now() + DIRECT_INSTALL_TIMEOUT;

    let manifest_file = platform_file(os, arch)
        .ok_or_else(|| HubError::invalid("Antigravity CLI is not published for this platform"))?;
    let manifest_url = format!(
        "{}/manifests/{manifest_file}",
        manifest_base.trim_end_matches('/')
    );
    let manifest_bytes = fetch_bounded(
        &manifest_url,
        deadline,
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
        AGY_MANIFEST_HOSTS,
        RedirectMode::None,
    )?;
    let asset = parse_agy_manifest(&manifest_bytes, os, arch)
        .ok_or_else(|| unavailable("official Antigravity release manifest was invalid"))?;

    fs::create_dir_all(bin_dir)
        .map_err(|e| unavailable(format!("could not create install folder: {e}")))?;
    let stage = tempfile::Builder::new()
        .prefix(".tamma-agy-stage-")
        .tempdir_in(bin_dir)
        .map_err(|e| unavailable(format!("could not create staging folder: {e}")))?;

    let is_windows = os == "windows";
    let dest_name = if is_windows { "agy.exe" } else { "agy" };
    let dest_path = bin_dir.join(dest_name);

    match asset.format {
        AgyFormat::Executable => {
            let staged_exe = stage.path().join(dest_name);
            download_verified_file(
                &asset.url,
                &staged_exe,
                &asset.sha512,
                HashKind::Sha512,
                deadline,
                AGY_ARCHIVE_HOSTS,
                RedirectMode::None,
            )?;
            mark_executable(&staged_exe)
                .map_err(|e| unavailable(format!("could not set permissions: {e}")))?;
            rename_with_windows_retry(&staged_exe, &dest_path)
                .map_err(|e| unavailable(format!("could not install agy binary: {e}")))?;
        }
        AgyFormat::TarGz => {
            let archive_path = stage.path().join("agy.tar.gz");
            download_verified_file(
                &asset.url,
                &archive_path,
                &asset.sha512,
                HashKind::Sha512,
                deadline,
                AGY_ARCHIVE_HOSTS,
                RedirectMode::None,
            )?;
            let unpacked = stage.path().join("unpacked");
            fs::create_dir_all(&unpacked)
                .map_err(|e| unavailable(format!("could not create unpack folder: {e}")))?;
            extract_tar_gz_safely(&archive_path, &unpacked, deadline)?;
            let extracted_bin = find_extracted_agy_binary(&unpacked, is_windows)
                .ok_or_else(|| unavailable("downloaded archive did not contain agy binary"))?;
            mark_executable(&extracted_bin)
                .map_err(|e| unavailable(format!("could not set permissions: {e}")))?;
            rename_with_windows_retry(&extracted_bin, &dest_path)
                .map_err(|e| unavailable(format!("could not install agy binary: {e}")))?;
        }
    }

    Ok(DirectInstallResult {
        driver: DirectDriver::Antigravity.wire().to_owned(),
        version: asset.version,
        executable_path: dest_path.to_string_lossy().into_owned(),
        verified: true,
    })
}

pub fn install_codex_from(
    npm_latest_url: &str,
    releases_base: &str,
    os: &str,
    arch: &str,
    install_root: &Path,
    unix_bin_dir: Option<&Path>,
) -> Result<DirectInstallResult, HubError> {
    const CODEX_NPM_HOSTS: &[&str] = &["registry.npmjs.org"];
    const CODEX_GITHUB_HOSTS: &[&str] = &[
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ];
    let deadline = Instant::now() + DIRECT_INSTALL_TIMEOUT;

    let target = codex_target_triple(os, arch)
        .ok_or_else(|| HubError::invalid("Codex CLI is not published for this platform"))?;
    let latest_bytes = fetch_bounded(
        npm_latest_url,
        deadline,
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
        CODEX_NPM_HOSTS,
        RedirectMode::None,
    )?;
    let version = parse_codex_npm_latest(&latest_bytes)
        .ok_or_else(|| unavailable("could not read latest Codex version"))?;

    let release_prefix = format!("{}/rust-v{version}", releases_base.trim_end_matches('/'));
    let file_name = format!("codex-package-{target}.tar.gz");
    let sums_bytes = fetch_bounded(
        &format!("{release_prefix}/codex-package_SHA256SUMS"),
        deadline,
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
        CODEX_GITHUB_HOSTS,
        RedirectMode::AllowHosts(CODEX_GITHUB_HOSTS),
    )?;
    let sums_text = std::str::from_utf8(&sums_bytes)
        .map_err(|_| unavailable("Codex checksum file was not valid UTF-8"))?;
    let sha256 = parse_sha256sums(sums_text, &file_name)
        .ok_or_else(|| unavailable("Codex release checksum missing for this platform"))?;

    let parent = install_root
        .parent()
        .ok_or_else(|| HubError::invalid("invalid Codex install root"))?;
    fs::create_dir_all(parent)
        .map_err(|e| unavailable(format!("could not create install parent: {e}")))?;
    let stage = tempfile::Builder::new()
        .prefix(".tamma-codex-stage-")
        .tempdir_in(parent)
        .map_err(|e| unavailable(format!("could not create staging folder: {e}")))?;

    let archive_path = stage.path().join(&file_name);
    download_verified_file(
        &format!("{release_prefix}/{file_name}"),
        &archive_path,
        &sha256,
        HashKind::Sha256,
        deadline,
        CODEX_GITHUB_HOSTS,
        RedirectMode::AllowHosts(CODEX_GITHUB_HOSTS),
    )?;
    let unpacked = stage.path().join("pkg");
    fs::create_dir_all(&unpacked)
        .map_err(|e| unavailable(format!("could not create unpack folder: {e}")))?;
    extract_tar_gz_safely(&archive_path, &unpacked, deadline)?;

    let ext = if os == "windows" { ".exe" } else { "" };
    let required_rel = [
        format!("bin/codex{ext}"),
        format!("bin/codex-code-mode-host{ext}"),
        format!("codex-path/rg{ext}"),
    ];
    for rel in &required_rel {
        let p = unpacked.join(rel);
        let meta = fs::metadata(&p)
            .map_err(|_| unavailable(format!("Codex package is missing expected file `{rel}`")))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(unavailable(format!("Codex package file `{rel}` is empty")));
        }
        mark_executable(&p).map_err(|e| unavailable(format!("could not set permissions: {e}")))?;
    }

    // Swap into `install_root` cleanly (`symlink_metadata` also catches dangling symlinks).
    let backup = stage.path().join("previous");
    let had_existing = fs::symlink_metadata(install_root).is_ok();
    if had_existing {
        rename_with_windows_retry(install_root, &backup)
            .map_err(|e| unavailable(format!("could not replace existing Codex install: {e}")))?;
    }
    if let Err(e) = rename_with_windows_retry(&unpacked, install_root) {
        if had_existing {
            let _ = rename_with_windows_retry(&backup, install_root);
        }
        return Err(unavailable(format!(
            "could not finalize Codex install: {e}"
        )));
    }

    let installed_exe = install_root.join("bin").join(format!("codex{ext}"));
    #[cfg(unix)]
    if let Some(bin_dir) = unix_bin_dir {
        fs::create_dir_all(bin_dir)
            .map_err(|e| unavailable(format!("could not create bin folder: {e}")))?;
        let link = bin_dir.join("codex");
        let tmp_link = bin_dir.join(format!(".codex-link-{}", uuid::Uuid::new_v4()));
        std::os::unix::fs::symlink(&installed_exe, &tmp_link)
            .map_err(|e| unavailable(format!("could not link codex binary: {e}")))?;
        if let Err(e) = fs::rename(&tmp_link, &link) {
            let _ = fs::remove_file(&tmp_link);
            return Err(unavailable(format!("could not update codex symlink: {e}")));
        }
    }
    #[cfg(not(unix))]
    let _ = unix_bin_dir;

    Ok(DirectInstallResult {
        driver: DirectDriver::Codex.wire().to_owned(),
        version,
        executable_path: installed_exe.to_string_lossy().into_owned(),
        verified: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;

    fn make_tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            for (path, data) in files {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, *path, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    fn spawn_fixture_server(
        routes: Vec<(String, Vec<u8>)>,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expected = routes.len();
        let handle = std::thread::spawn(move || {
            for _ in 0..expected {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = io::BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_owned();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                if let Some((_, body)) = routes.iter().find(|(p, _)| *p == path) {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(body);
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn parses_valid_agy_manifests_and_rejects_bad_urls_or_hashes() {
        let sha = "a".repeat(128);
        let mac = serde_json::json!({
            "version": "1.5.22",
            "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.22-12345/darwin-arm/cli_mac_arm64.tar.gz",
            "sha512": sha,
        });
        let parsed = parse_agy_manifest(mac.to_string().as_bytes(), "macos", "aarch64").unwrap();
        assert_eq!(parsed.version, "1.5.22");
        assert_eq!(parsed.format, AgyFormat::TarGz);

        let win = serde_json::json!({
            "version": "1.6.0",
            "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.0-99/windows-x64/cli_windows_x64.exe",
            "sha512": sha,
        });
        let parsed = parse_agy_manifest(win.to_string().as_bytes(), "windows", "x86_64").unwrap();
        assert_eq!(parsed.format, AgyFormat::Executable);

        let evil = serde_json::json!({
            "version": "1.6.0",
            "url": "https://evil.example/windows-x64/cli_windows_x64.exe",
            "sha512": sha,
        });
        assert!(parse_agy_manifest(evil.to_string().as_bytes(), "windows", "x86_64").is_none());

        let old = serde_json::json!({
            "version": "1.4.9",
            "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.4.9-1/darwin-arm/cli_mac_arm64.tar.gz",
            "sha512": sha,
        });
        assert!(parse_agy_manifest(old.to_string().as_bytes(), "macos", "aarch64").is_none());
    }

    #[test]
    fn parses_codex_version_floor_and_sha256sums_lines() {
        assert_eq!(
            parse_codex_npm_latest(br#"{"version":"0.177.0"}"#).as_deref(),
            Some("0.177.0")
        );
        assert_eq!(parse_codex_npm_latest(br#"{"version":"0.149.9"}"#), None);
        for (latest, installed) in [
            ("0.180.3", "0.180.3"),
            ("0.181.0", "0.180.0"),
            ("1.0.0", "0.180.0"),
        ] {
            let body = format!(r#"{{"version":"{latest}"}}"#);
            assert_eq!(
                parse_codex_npm_latest(body.as_bytes()).as_deref(),
                Some(installed)
            );
        }

        let h1 = "0".repeat(64);
        let h2 = "f".repeat(64);
        let text = format!(
            "# comment\nsingle-token-line\n{h1}  ./codex-package-x86_64-pc-windows-msvc.tar.gz\n{h2} *codex-package-aarch64-apple-darwin.tar.gz\n"
        );
        assert_eq!(
            parse_sha256sums(&text, "codex-package-x86_64-pc-windows-msvc.tar.gz").as_deref(),
            Some(h1.as_str())
        );
        assert_eq!(
            parse_sha256sums(&text, "codex-package-aarch64-apple-darwin.tar.gz").as_deref(),
            Some(h2.as_str())
        );
        assert_eq!(parse_sha256sums(&text, "missing.tar.gz"), None);
    }

    /// The commands a person can run instead get the same version.
    #[test]
    fn the_codex_install_commands_name_the_newest_version_tamma_starts() {
        use crate::cli_install::{recipe, Platform};
        for platform in [Platform::Windows, Platform::Macos, Platform::Linux] {
            let command = recipe(&DriverKind::Codex, platform).unwrap().documented;
            let release = crate::drivers::codex_refuse::newest_release();
            assert!(command.contains(&format!("elease {release}")), "{command}");
        }
    }

    #[test]
    fn rejects_unsafe_download_urls_and_archive_components() {
        let hosts = &["github.com"];
        assert!(is_allowed_download_url(
            &reqwest::Url::parse("https://github.com/openai/codex").unwrap(),
            hosts
        ));
        assert!(!is_allowed_download_url(
            &reqwest::Url::parse("https://github.com:8443/openai/codex").unwrap(),
            hosts
        ));
        assert!(!is_allowed_download_url(
            &reqwest::Url::parse("https://user:pass@github.com/openai/codex").unwrap(),
            hosts
        ));
        assert!(!is_safe_archive_component(std::ffi::OsStr::new("file:ads")));
        assert!(!is_safe_archive_component(std::ffi::OsStr::new("NUL.txt")));
        assert!(!is_safe_archive_component(std::ffi::OsStr::new("COM1")));
        assert!(is_safe_archive_component(std::ffi::OsStr::new("codex.exe")));
    }

    #[test]
    fn installs_verified_agy_archive_and_rejects_tampered_sha512() {
        let archive = make_tar_gz(&[("antigravity", b"#!/bin/sh\necho 1.5.22\n")]);
        let sha512 = hex::encode(Sha512::digest(&archive));
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let manifest_ok = serde_json::json!({
            "version": "1.5.22",
            "url": format!("{base}/darwin-arm/cli_mac_arm64.tar.gz"),
            "sha512": sha512,
        })
        .to_string()
        .into_bytes();
        let archive_clone = archive.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = io::BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_owned();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body = if path == "/manifests/darwin_arm64.json" {
                    &manifest_ok
                } else {
                    &archive_clone
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });

        let res = install_agy_from(&base, "macos", "aarch64", &bin_dir).unwrap();
        server.join().unwrap();
        assert_eq!(res.version, "1.5.22");
        assert!(res.verified);
        assert!(bin_dir.join("agy").is_file());

        // Tampered SHA-512 must fail closed without touching destination
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let bad_manifest = serde_json::json!({
            "version": "1.5.23",
            "url": format!("{base}/windows-x64/cli_windows_x64.exe"),
            "sha512": "0".repeat(128),
        })
        .to_string()
        .into_bytes();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = io::BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let path = req_line.split_whitespace().nth(1).unwrap_or("").to_owned();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let body: &[u8] = if path == "/manifests/windows_amd64.json" {
                    &bad_manifest
                } else {
                    b"MZ-tampered"
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(hdr.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });
        let win_dir = tmp.path().join("win-bin");
        let err = install_agy_from(&base, "windows", "x86_64", &win_dir).unwrap_err();
        server.join().unwrap();
        assert!(err.message.contains("checksum"));
        assert!(!win_dir.join("agy.exe").exists());
    }

    #[test]
    fn installs_verified_codex_package_with_required_siblings() {
        let archive = make_tar_gz(&[
            ("bin/codex", b"#!/bin/sh\necho codex 0.177.0\n"),
            ("bin/codex-code-mode-host", b"host"),
            ("codex-path/rg", b"rg"),
        ]);
        let sha256 = hex::encode(Sha256::digest(&archive));
        let latest = br#"{"version":"0.177.0"}"#.to_vec();
        let sums = format!("{sha256}  codex-package-aarch64-apple-darwin.tar.gz\n").into_bytes();
        let (base, handle) = spawn_fixture_server(vec![
            ("/latest".to_owned(), latest),
            (
                "/releases/rust-v0.177.0/codex-package_SHA256SUMS".to_owned(),
                sums,
            ),
            (
                "/releases/rust-v0.177.0/codex-package-aarch64-apple-darwin.tar.gz".to_owned(),
                archive,
            ),
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let install_root = tmp.path().join("share").join("codex").join("current");
        let bin_dir = tmp.path().join("bin");

        let res = install_codex_from(
            &format!("{base}/latest"),
            &format!("{base}/releases"),
            "macos",
            "aarch64",
            &install_root,
            Some(&bin_dir),
        )
        .unwrap();
        handle.join().unwrap();
        assert_eq!(res.version, "0.177.0");
        assert!(res.verified);
        assert!(install_root.join("bin/codex").is_file());
        assert!(install_root.join("bin/codex-code-mode-host").is_file());
        assert!(install_root.join("codex-path/rg").is_file());
        #[cfg(unix)]
        assert!(bin_dir.join("codex").exists());
    }

    #[test]
    fn size_caps_leave_headroom_for_observed_official_releases() {
        const MIB: u64 = 1024 * 1024;
        // Observed live releases (Codex 0.179.0 / Antigravity 1.6.1):
        // - agy Windows x64 `.exe`: ~310 MiB compressed download
        // - Codex Windows x64 `.tar.gz`: ~198 MiB compressed, ~567 MiB unpacked
        const { assert!(MAX_ARCHIVE_BYTES >= 512 * MIB) };
        const { assert!(MAX_EXTRACTED_BYTES >= 1536 * MIB) };
        const { assert!(MAX_EXTRACTED_BYTES.saturating_add(TAR_HEADER_SLACK) > MAX_EXTRACTED_BYTES) };
    }
}
