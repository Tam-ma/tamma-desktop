//! Direct, checksum-verified official CLI installation for Antigravity (`agy`) and Codex
//! (`codex`), without invoking PowerShell or shell scripts.
//!
//! Each download fetches the vendor's official release metadata, verifies its cryptographic hash
//! (`SHA-512` for `agy` from Google's updater manifest; `SHA-256` for `codex` from OpenAI's
//! `codex-package_SHA256SUMS`), safely extracts into a staging directory (rejecting path
//! traversal, symlinks, and oversized payloads), and atomically installs into the tool's own
//! standard per-user bin directory (outside Tamma's `state_root`, already searched by
//! `tamma_core::tool_path`).

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256, Sha512};

use crate::drivers::agy_updates::{platform_file, UPDATER_BASE};
use crate::ids::DriverKind;
use crate::HubError;

fn unavailable(message: impl Into<String>) -> HubError {
    HubError::internal(message)
}

/// Maximum wall-clock duration for a direct verified CLI download and unpack.
pub const DIRECT_INSTALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const METADATA_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_METADATA_BYTES: u64 = 256 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const USER_AGENT: &str = "Tamma";

const CODEX_NPM_LATEST_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";
const CODEX_RELEASES_BASE: &str = "https://github.com/openai/codex/releases/download";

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
    // Validate exact URL prefix outside loopback unit-test fixtures.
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

/// Parses `{"version": "X.Y.Z"}` from npm's `@openai/codex/latest` endpoint.
pub fn parse_codex_npm_latest(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let version = value.as_object()?.get("version")?.as_str()?;
    parse_semver(version).map(|_| version.to_owned())
}

/// Extracts the 64-hex SHA-256 digest for `target_file` from a GNU `SHA256SUMS` file.
pub fn parse_sha256sums(body: &str, target_file: &str) -> Option<String> {
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == target_file && is_hex_of_len(hash, 64) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn is_allowed_download_host(url: &reqwest::Url, allowed_hosts: &[&str]) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    #[cfg(test)]
    if url.scheme() == "http" && matches!(host, "127.0.0.1" | "::1" | "localhost") {
        return true;
    }
    url.scheme() == "https"
        && allowed_hosts
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

fn build_http_client(
    timeout: Duration,
    allowed_hosts: &'static [&'static str],
    https_only: bool,
) -> Result<reqwest::blocking::Client, HubError> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.stop();
        }
        if is_allowed_download_host(attempt.url(), allowed_hosts) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(METADATA_TIMEOUT)
        .redirect(policy)
        .https_only(https_only)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| unavailable(format!("could not create HTTP client: {e}")))
}

fn fetch_bounded(
    url: &str,
    timeout: Duration,
    max_bytes: u64,
    allowed_hosts: &'static [&'static str],
) -> Result<Vec<u8>, HubError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| HubError::invalid("invalid official download URL"))?;
    if !is_allowed_download_host(&parsed, allowed_hosts) {
        return Err(HubError::invalid("refused download from untrusted host"));
    }
    let https_only = cfg!(not(test)) || parsed.scheme() == "https";
    let client = build_http_client(timeout, allowed_hosts, https_only)?;
    let resp = client
        .get(parsed)
        .send()
        .map_err(|e| unavailable(format!("download failed: {e}")))?;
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
    allowed_hosts: &'static [&'static str],
) -> Result<(), HubError> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| HubError::invalid("invalid official download URL"))?;
    if !is_allowed_download_host(&parsed, allowed_hosts) {
        return Err(HubError::invalid("refused download from untrusted host"));
    }
    let https_only = cfg!(not(test)) || parsed.scheme() == "https";
    let client = build_http_client(DIRECT_INSTALL_TIMEOUT, allowed_hosts, https_only)?;
    let mut resp = client
        .get(parsed)
        .send()
        .map_err(|e| unavailable(format!("download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(unavailable(format!(
            "download server returned HTTP {}",
            resp.status().as_u16()
        )));
    }
    let mut file = File::create(dest)
        .map_err(|e| unavailable(format!("could not create staging file: {e}")))?;
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| unavailable(format!("download stream failed: {e}")))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_ARCHIVE_BYTES {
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

/// Safely extracts regular files and directories from a `.tar.gz` into `dest_dir`, rejecting
/// absolute paths, `..`, symlinks, hardlinks, special files, and excessive unpacked sizes.
fn extract_tar_gz_safely(archive_path: &Path, dest_dir: &Path) -> Result<(), HubError> {
    let file = File::open(archive_path)
        .map_err(|e| unavailable(format!("could not open archive: {e}")))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    let mut extracted_bytes: u64 = 0;

    let entries = archive
        .entries()
        .map_err(|e| unavailable(format!("invalid tar archive: {e}")))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| unavailable(format!("corrupt tar entry: {e}")))?;
        let entry_type = entry.header().entry_type();
        let rel_path = entry
            .path()
            .map_err(|e| unavailable(format!("invalid tar path: {e}")))?
            .into_owned();
        if rel_path.is_absolute()
            || !rel_path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(HubError::conflict(
                "refused archive entry with unsafe path traversal",
            ));
        }
        let target = dest_dir.join(&rel_path);
        if entry_type.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| unavailable(format!("could not create directory: {e}")))?;
        } else if entry_type.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| unavailable(format!("could not create parent directory: {e}")))?;
            }
            let mut out = File::create(&target)
                .map_err(|e| unavailable(format!("could not create extracted file: {e}")))?;
            let mut buf = [0u8; 64 * 1024];
            loop {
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
                let _ = fs::set_permissions(&target, perms);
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

/// Retries a filesystem rename briefly on Windows where antivirus scanners can hold a short lock
/// on freshly written executables.
fn rename_with_windows_retry(from: &Path, to: &Path) -> io::Result<()> {
    let attempts = if cfg!(windows) { 20 } else { 1 };
    let mut last_err = None;
    for i in 0..attempts {
        if cfg!(windows) && to.is_file() {
            let _ = fs::remove_file(to);
        }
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
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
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
/// standard tool folder for the current platform.
pub fn install(
    driver: DirectDriver,
    env: &[(String, String)],
) -> Result<DirectInstallResult, HubError> {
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
    const AGY_HOSTS: &[&str] = &[
        "antigravity-cli-auto-updater-974169037036.us-central1.run.app",
        "storage.googleapis.com",
    ];
    let manifest_file = platform_file(os, arch)
        .ok_or_else(|| HubError::invalid("Antigravity CLI is not published for this platform"))?;
    let manifest_url = format!(
        "{}/manifests/{manifest_file}",
        manifest_base.trim_end_matches('/')
    );
    let manifest_bytes = fetch_bounded(
        &manifest_url,
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
        AGY_HOSTS,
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
                AGY_HOSTS,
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
                AGY_HOSTS,
            )?;
            let unpacked = stage.path().join("unpacked");
            fs::create_dir_all(&unpacked)
                .map_err(|e| unavailable(format!("could not create unpack folder: {e}")))?;
            extract_tar_gz_safely(&archive_path, &unpacked)?;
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
    const CODEX_HOSTS: &[&str] = &[
        "registry.npmjs.org",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ];
    let target = codex_target_triple(os, arch)
        .ok_or_else(|| HubError::invalid("Codex CLI is not published for this platform"))?;
    let latest_bytes = fetch_bounded(
        npm_latest_url,
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
        CODEX_HOSTS,
    )?;
    let version = parse_codex_npm_latest(&latest_bytes)
        .ok_or_else(|| unavailable("could not read latest Codex version"))?;

    let release_prefix = format!("{}/rust-v{version}", releases_base.trim_end_matches('/'));
    let file_name = format!("codex-package-{target}.tar.gz");
    let sums_bytes = fetch_bounded(
        &format!("{release_prefix}/codex-package_SHA256SUMS"),
        METADATA_TIMEOUT,
        MAX_METADATA_BYTES,
        CODEX_HOSTS,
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
        CODEX_HOSTS,
    )?;
    let unpacked = stage.path().join("pkg");
    fs::create_dir_all(&unpacked)
        .map_err(|e| unavailable(format!("could not create unpack folder: {e}")))?;
    extract_tar_gz_safely(&archive_path, &unpacked)?;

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

    // Swap into `install_root` cleanly (backup old directory while renaming so failure rolls back).
    let backup = stage.path().join("previous");
    let had_existing = install_root.exists();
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
        let tmp_link = bin_dir.join(format!(".codex-link-{}", std::process::id()));
        let _ = fs::remove_file(&tmp_link);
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

        // Wrong host rejected
        let evil = serde_json::json!({
            "version": "1.6.0",
            "url": "https://evil.example/windows-x64/cli_windows_x64.exe",
            "sha512": sha,
        });
        assert!(parse_agy_manifest(evil.to_string().as_bytes(), "windows", "x86_64").is_none());

        // Version below 1.5.0 rejected
        let old = serde_json::json!({
            "version": "1.4.9",
            "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.4.9-1/darwin-arm/cli_mac_arm64.tar.gz",
            "sha512": sha,
        });
        assert!(parse_agy_manifest(old.to_string().as_bytes(), "macos", "aarch64").is_none());
    }

    #[test]
    fn parses_codex_sha256sums_lines() {
        let h1 = "0".repeat(64);
        let h2 = "f".repeat(64);
        let text = format!(
            "# comment\n{h1}  codex-package-x86_64-pc-windows-msvc.tar.gz\n{h2} *codex-package-aarch64-apple-darwin.tar.gz\n"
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

    #[test]
    fn installs_verified_agy_archive_and_rejects_tampered_sha512() {
        let archive = make_tar_gz(&[("antigravity", b"#!/bin/sh\necho 1.5.22\n")]);
        let sha512 = hex::encode(Sha512::digest(&archive));
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");

        // 1. Valid install
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let manifest = serde_json::json!({
            "version": "1.5.22",
            "url": format!("{base}/darwin-arm/cli_mac_arm64.tar.gz"),
            "sha512": sha512,
        })
        .to_string()
        .into_bytes();
        drop(listener);
        let (base, handle) = spawn_fixture_server(vec![
            ("/manifests/darwin_arm64.json".to_owned(), manifest),
            (
                "/darwin-arm/cli_mac_arm64.tar.gz".to_owned(),
                archive.clone(),
            ),
        ]);
        // Re-create with the actual bound port in the manifest URL.
        drop(handle);
        let _ = base;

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

        // 2. Tampered SHA-512 must fail closed without overwriting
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
}
