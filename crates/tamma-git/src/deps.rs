//! Worktree dependency provisioning: detection, match checks, copy-on-write sharing or
//! read-only link fallback, frozen scripts-off installs, project-config/script escalation,
//! and mid-run lockfile change re-checking.
//!
//! Security and privacy invariants:
//! - Package-manager binaries are resolved ONLY from trusted locations on a sanitized `PATH`,
//!   never from the project, worktree, `~/.tamma`, relative or world-writable directories.
//! - Installs run directly (argv only, never via a shell) with an allowlisted environment.
//! - Events and structured logs carry ONLY closed codes and counts (`deps`, `ecosystem`,
//!   `outcome`, `action_id`, `action_level`, `script_packages`): never paths, filenames,
//!   commands, hosts or package names.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tamma_core::process::Cmd;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::runner::Git;

/// Maximum bytes read from a manifest or project config file (1 MiB).
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Maximum bytes read from a lockfile for hashing or script inspection (64 MiB).
const MAX_LOCKFILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum decompressed bytes accepted when validating `.yarn/install-state.gz` (256 MiB).
///
/// Real Yarn Berry monorepo `install-state.gz` files (~67 KiB compressed) can legitimately
/// decompress past [`MAX_LOCKFILE_BYTES`] (64 MiB). Validation streams into a fixed 8 KiB
/// buffer without retaining decompressed data, so this separate budget bounds CPU work
/// against gzip bombs without rejecting valid Yarn Berry state files.
const MAX_YARN_INSTALL_STATE_DECOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

/// Allowlisted base environment variables for dependency installs.
const INSTALL_BASE_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

#[cfg(windows)]
const INSTALL_PLATFORM_ENV: &[&str] = &[
    "USERPROFILE",
    "SystemRoot",
    "ComSpec",
    "PATHEXT",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
];

#[cfg(not(windows))]
const INSTALL_PLATFORM_ENV: &[&str] = &[];

/// Supported dependency ecosystems (closed vocabulary for events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Npm,
    Pnpm,
    YarnClassic,
    YarnBerry,
    Bun,
    Uv,
    Poetry,
    Bundler,
    Cargo,
    Go,
    #[default]
    None,
}

impl Ecosystem {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::YarnClassic => "yarn_classic",
            Self::YarnBerry => "yarn_berry",
            Self::Bun => "bun",
            Self::Uv => "uv",
            Self::Poetry => "poetry",
            Self::Bundler => "bundler",
            Self::Cargo => "cargo",
            Self::Go => "go",
            Self::None => "none",
        }
    }

    /// Cargo and Go share global caches and need no per-worktree dependency setup.
    /// Everything unrecognized also counts as none.
    pub const fn needs_worktree_deps(self) -> bool {
        matches!(
            self,
            Self::Npm
                | Self::Pnpm
                | Self::YarnClassic
                | Self::YarnBerry
                | Self::Bun
                | Self::Uv
                | Self::Poetry
                | Self::Bundler
        )
    }

    /// The primary manifest filename for this ecosystem, if any.
    pub const fn manifest_file(self) -> Option<&'static str> {
        match self {
            Self::Npm | Self::Pnpm | Self::YarnClassic | Self::YarnBerry | Self::Bun => {
                Some("package.json")
            }
            Self::Uv | Self::Poetry => Some("pyproject.toml"),
            Self::Bundler => Some("Gemfile"),
            Self::Cargo => Some("Cargo.toml"),
            Self::Go => Some("go.mod"),
            Self::None => None,
        }
    }

    /// Trusted binary name of the runtime whose major version must match.
    pub const fn runtime_binary(self) -> Option<&'static str> {
        match self {
            Self::Npm | Self::Pnpm | Self::YarnClassic | Self::YarnBerry => Some("node"),
            Self::Bun => Some("bun"),
            Self::Uv | Self::Poetry => Some("python3"),
            Self::Bundler => Some("ruby"),
            Self::Cargo | Self::Go | Self::None => None,
        }
    }

    /// Trusted binary name of the package manager.
    pub const fn package_manager_binary(self) -> Option<&'static str> {
        match self {
            Self::Npm => Some("npm"),
            Self::Pnpm => Some("pnpm"),
            Self::YarnClassic | Self::YarnBerry => Some("yarn"),
            Self::Bun => Some("bun"),
            Self::Uv => Some("uv"),
            Self::Poetry => Some("poetry"),
            Self::Bundler => Some("bundle"),
            Self::Cargo | Self::Go | Self::None => None,
        }
    }

    /// True when the ecosystem's installer executes project or package build code even on a
    /// locked install (e.g. Ruby `Gemfile`, Poetry PEP 517 builds with no universal `--no-build`
    /// flag), so it must always run at level 85 (`deps.install.scripts`) rather than level 50.
    pub const fn always_executes_project_code(self) -> bool {
        matches!(self, Self::Bundler | Self::Poetry)
    }

    /// Frozen install argv with install scripts and native builds turned off (`deps.install.locked`).
    pub fn locked_install_argv(self) -> Option<Vec<String>> {
        let args: &[&str] = match self {
            Self::Npm => &["npm", "ci", "--ignore-scripts"],
            Self::Pnpm => &[
                "pnpm",
                "i",
                "--frozen-lockfile",
                "--ignore-scripts",
                "--config.ignore-pnpmfile=true",
            ],
            Self::YarnBerry => &["yarn", "install", "--immutable", "--mode=skip-build"],
            Self::YarnClassic => &["yarn", "install", "--frozen-lockfile", "--ignore-scripts"],
            Self::Bun => &["bun", "install", "--frozen-lockfile", "--ignore-scripts"],
            Self::Uv => &["uv", "sync", "--frozen", "--no-build"],
            // Poetry lacks a universal `--no-build` flag across versions and Bundler evaluates
            // `Gemfile` as arbitrary Ruby code; neither may run at level 50.
            Self::Poetry | Self::Bundler | Self::Cargo | Self::Go | Self::None => return None,
        };
        Some(args.iter().map(|s| (*s).to_owned()).collect())
    }

    /// Frozen install argv allowing install scripts or native builds (`deps.install.scripts` / `deps.change`).
    pub fn scripts_install_argv(self) -> Option<Vec<String>> {
        let args: &[&str] = match self {
            Self::Npm => &["npm", "ci"],
            Self::Pnpm => &["pnpm", "i", "--frozen-lockfile"],
            Self::YarnBerry => &["yarn", "install", "--immutable"],
            Self::YarnClassic => &["yarn", "install", "--frozen-lockfile"],
            Self::Bun => &["bun", "install", "--frozen-lockfile"],
            Self::Uv => &["uv", "sync", "--frozen"],
            Self::Poetry => &["poetry", "install", "--no-interaction", "--sync"],
            Self::Bundler => &["bundle", "install", "--frozen"],
            Self::Cargo | Self::Go | Self::None => return None,
        };
        Some(args.iter().map(|s| (*s).to_owned()).collect())
    }
}

/// How dependencies were provisioned into the worktree (reported as `deps` in `WORKTREE.SETUP.RESULT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepsMode {
    Cloned,
    Linked,
    Installed,
    InstalledScripts,
    #[default]
    None,
}

impl DepsMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cloned => "cloned",
            Self::Linked => "linked",
            Self::Installed => "installed",
            Self::InstalledScripts => "installed_scripts",
            Self::None => "none",
        }
    }
}

/// Outcome of worktree dependency provisioning (reported as `outcome` in `WORKTREE.SETUP.RESULT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepsOutcome {
    Ready,
    NotNeeded,
    Pending,
    Failed,
    Skipped,
    /// The manifest declares dependencies but the project has no lockfile: nothing was installed,
    /// because a worktree install follows the project's own lockfile.
    NoLockfile,
    #[default]
    None,
}

impl DepsOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NotNeeded => "not_needed",
            Self::Pending => "pending",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::NoLockfile => "no_lockfile",
            Self::None => "none",
        }
    }
}

/// Action-matrix classification for worktree dependency operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DepsAction {
    /// `deps.share` (10): copy-on-write clone or read-only link from matching checkout.
    Share,
    /// `deps.install.locked` (50): frozen install with scripts off, user/default registry only.
    InstallLocked,
    /// `deps.install.scripts` (85): install with scripts/builds or project registry/script config.
    InstallScripts,
    /// `deps.change` (85): task added or upgraded a dependency.
    Change,
}

impl DepsAction {
    pub const fn action_id(self) -> &'static str {
        match self {
            Self::Share => "deps.share",
            Self::InstallLocked => "deps.install.locked",
            Self::InstallScripts => "deps.install.scripts",
            Self::Change => "deps.change",
        }
    }

    pub const fn level(self) -> u8 {
        match self {
            Self::Share => 10,
            Self::InstallLocked => 50,
            Self::InstallScripts => 85,
            Self::Change => 85,
        }
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Privacy-safe summary emitted in `WORKTREE.SETUP.RESULT`.
/// Contains ONLY closed codes and counts: never paths, filenames, commands or package names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DepsEventSummary {
    pub deps: DepsMode,
    pub ecosystem: Ecosystem,
    pub outcome: DepsOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_level: Option<u8>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub script_packages: usize,
    /// Number of distinct sites blocked by Tamma's per-install proxy (count only — never hostnames).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub blocked_hosts_count: usize,
}

/// Durable per-worktree dependency state stored in the local worktree registry (`registry.json`).
/// Never serialized directly into events; use [`DepsRecord::event_summary`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DepsRecord {
    pub mode: DepsMode,
    pub ecosystem: Ecosystem,
    pub outcome: DepsOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_level: Option<u8>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub script_packages: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub project_config_escalation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_rel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_sha256: Option<String>,
    /// Canonical SHA-256 over the lockfile, manifest, and all ecosystem config/hook files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs_sha256: Option<String>,
    /// Cryptographic digest binding ecosystem, action, level, argv, and `inputs_sha256`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_digest: Option<String>,
    /// Exact argv planned for this install (verified against live files before execution).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planned_argv: Vec<String>,
    /// Relative paths created in the worktree (`node_modules`, `.venv`, `vendor/bundle`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dep_entries: Vec<String>,
    /// Canonical project checkout root the worktree was created from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    /// Canonical targets in the project checkout when `mode == DepsMode::Linked`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_targets: Vec<PathBuf>,
    /// SHA-256 pins of provisioned dependency binaries (`node_modules/.bin/*`, `.venv/bin/*`, ...)
    /// captured when Tamma clones, links, or installs dependencies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dep_bin_pins: BTreeMap<String, String>,
    /// Why a pending install is waiting (`"installing"` | `"awaiting_approval"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reason: Option<String>,
    /// Monotonic generation ID of the active background install, checked atomically inside
    /// `Workspace::mutate` so a stale watcher can never mark a newer install of the same plan Ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_gen: Option<u64>,
    /// Distinct hosts blocked by Tamma's per-install proxy during the most recent failed install.
    /// Kept strictly local (`registry.json` and Desktop card); NEVER serialized into events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_hosts: Vec<crate::install_proxy::BlockedInstallHost>,
    /// True when the most recent failed install had direct upstream connection failures while the
    /// daemon itself has an outbound proxy configured (`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upstream_proxy_detected: bool,
}

impl DepsRecord {
    pub fn not_needed(ecosystem: Ecosystem) -> Self {
        Self {
            mode: DepsMode::None,
            ecosystem,
            outcome: DepsOutcome::NotNeeded,
            ..Self::default()
        }
    }

    /// The record of a project whose `package.json` has no lockfile next to it (the only
    /// manifest [`detect_ecosystem`] accepts without one): nothing to install when it declares
    /// no dependencies, [`DepsOutcome::NoLockfile`] when it does. It keeps the inputs digest so
    /// a later re-check sees the same inputs as unchanged.
    pub fn lockless(worktree_path: &Path, ecosystem: Ecosystem) -> Self {
        if !ecosystem.needs_worktree_deps() {
            return Self::not_needed(ecosystem);
        }
        let outcome = if manifest_declares_dependencies(worktree_path) {
            DepsOutcome::NoLockfile
        } else {
            DepsOutcome::NotNeeded
        };
        Self {
            mode: DepsMode::None,
            ecosystem,
            outcome,
            inputs_sha256: compute_inputs_sha256(worktree_path, ecosystem, None),
            ..Self::default()
        }
    }

    /// Projects only closed codes and counts for `WORKTREE.SETUP.RESULT`.
    pub fn event_summary(&self) -> DepsEventSummary {
        DepsEventSummary {
            deps: self.mode,
            ecosystem: self.ecosystem,
            outcome: self.outcome,
            action_id: self.action_id.clone(),
            action_level: self.action_level,
            script_packages: self.script_packages,
            blocked_hosts_count: self.blocked_hosts.len(),
        }
    }

    /// True while a dependency install has not finished yet (blocks test and run steps only).
    pub fn is_pending(&self) -> bool {
        self.outcome == DepsOutcome::Pending
    }
}

/// Detection result for a checkout directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedProject {
    pub ecosystem: Ecosystem,
    /// Relative path of the detected lockfile (e.g. `package-lock.json`), if any.
    pub lockfile_rel: Option<String>,
    /// Relative path of the manifest file (e.g. `package.json`), if present.
    pub manifest_rel: Option<String>,
}

/// Parsed `packageManager` field from `package.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageManagerSpec {
    name: String,
    major: Option<u32>,
}

fn parse_package_manager_field(raw: &str) -> Option<PackageManagerSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (name, rest) = match trimmed.split_once('@') {
        Some((n, r)) => (n.trim(), Some(r.trim())),
        None => (trimmed, None),
    };
    let name_lower = name.to_ascii_lowercase();
    if !matches!(name_lower.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        return None;
    }
    let major = rest.and_then(|r| {
        let ver = r.split('+').next().unwrap_or(r);
        let ver = ver
            .strip_prefix('^')
            .or_else(|| ver.strip_prefix('~'))
            .unwrap_or(ver);
        let ver = ver.strip_prefix('v').unwrap_or(ver);
        ver.split('.').next()?.parse::<u32>().ok()
    });
    Some(PackageManagerSpec {
        name: name_lower,
        major,
    })
}

/// Reads a regular file strictly inside `root` without following escaping symlinks, bounded to `max_bytes`.
fn read_contained_file(root: &Path, rel: &str, max_bytes: u64) -> Option<Vec<u8>> {
    let path = contained_regular_file(root, rel)?;
    let file = std::fs::File::open(&path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta.len().min(65536)).unwrap_or(0));
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if (buf.len() as u64) > max_bytes {
        return None;
    }
    Some(buf)
}

/// Splits `rel` into its normal components, rejecting an empty or absolute path, any `..`, root,
/// prefix or `.` component, and any `.git` component (case-insensitive).
fn safe_relative_parts(rel: &str) -> std::io::Result<Vec<&std::ffi::OsStr>> {
    let rel_path = Path::new(rel);
    if rel.is_empty() || rel_path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsafe dependency entry path",
        ));
    }
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(name) => {
                let text = name.to_string_lossy();
                if text.eq_ignore_ascii_case(".git") {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "refusing .git path component",
                    ));
                }
                parts.push(name);
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "unsafe dependency entry path",
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty dependency entry path",
        ));
    }
    Ok(parts)
}

/// Fails unless `cur` is a real non-symlink directory whose canonical path is `cur` itself and
/// lies inside `canonical_root`.
fn ensure_contained_dir(
    canonical_root: &Path,
    cur: &Path,
    meta: &std::fs::Metadata,
    kind_msg: &'static str,
    escape_msg: &'static str,
) -> std::io::Result<()> {
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            kind_msg,
        ));
    }
    let real = tamma_core::paths::canonicalize(cur)?;
    if real != cur || !real.starts_with(canonical_root) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            escape_msg,
        ));
    }
    Ok(())
}

/// Looks up `rel` under `canonical_root` without following symlinks. Rejects unsafe paths (see
/// [`safe_relative_parts`]) and any ancestor that is a symlink, a non-directory or escapes
/// `canonical_root`. Returns `Ok(None)` at the first ancestor that does not exist.
fn resolve_contained_path_no_follow(
    canonical_root: &Path,
    rel: &str,
) -> std::io::Result<Option<PathBuf>> {
    let parts = safe_relative_parts(rel)?;
    let mut cur = canonical_root.to_path_buf();
    for ancestor in &parts[..parts.len() - 1] {
        cur.push(ancestor);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => ensure_contained_dir(
                canonical_root,
                &cur,
                &meta,
                "dependency ancestor is a symlink or non-directory",
                "dependency ancestor escapes root",
            )?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    cur.push(parts[parts.len() - 1]);
    Ok(Some(cur))
}

/// Resolves `rel` under `canonical_root` with the checks of [`resolve_contained_path_no_follow`],
/// creating each missing ancestor directory one component at a time (never following symlinks)
/// and re-checking it after creation. Every ancestor exists when this returns `Ok`.
fn create_contained_path_no_follow(canonical_root: &Path, rel: &str) -> std::io::Result<PathBuf> {
    let parts = safe_relative_parts(rel)?;
    let mut cur = canonical_root.to_path_buf();
    for ancestor in &parts[..parts.len() - 1] {
        cur.push(ancestor);
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                ensure_contained_dir(
                    canonical_root,
                    &cur,
                    &meta,
                    "dependency ancestor is a symlink or non-directory",
                    "dependency ancestor escapes root",
                )?;
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur)?;
                std::fs::symlink_metadata(&cur)?
            }
            Err(e) => return Err(e),
        };
        ensure_contained_dir(
            canonical_root,
            &cur,
            &meta,
            "created dependency ancestor is not a directory",
            "created dependency ancestor escapes root",
        )?;
    }
    cur.push(parts[parts.len() - 1]);
    Ok(cur)
}

fn contained_regular_file(root: &Path, rel: &str) -> Option<PathBuf> {
    let canonical_root = tamma_core::paths::canonicalize(root).ok()?;
    let candidate = resolve_contained_path_no_follow(&canonical_root, rel).ok()??;
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let real = tamma_core::paths::canonicalize(&candidate).ok()?;
    (real == candidate && real.starts_with(&canonical_root)).then_some(real)
}

fn contained_dir(root: &Path, rel: &str) -> Option<PathBuf> {
    let canonical_root = tamma_core::paths::canonicalize(root).ok()?;
    let candidate = resolve_contained_path_no_follow(&canonical_root, rel).ok()??;
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let real = tamma_core::paths::canonicalize(&candidate).ok()?;
    (real == candidate && real.starts_with(&canonical_root)).then_some(real)
}

fn read_package_json(root: &Path) -> Option<serde_json::Value> {
    let bytes = read_contained_file(root, "package.json", MAX_CONFIG_BYTES)?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether the project's `package.json` declares any dependency to install (`dependencies`,
/// `devDependencies`, `optionalDependencies`); an unreadable or invalid one counts as declaring
/// some, so the record never claims there is nothing to install.
fn manifest_declares_dependencies(root: &Path) -> bool {
    let Some(pkg) = read_package_json(root) else {
        return true;
    };
    ["dependencies", "devDependencies", "optionalDependencies"]
        .iter()
        .any(|k| {
            pkg.get(*k)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|m| !m.is_empty())
        })
}

/// The JavaScript package manager of a `package.json` with no lockfile: the one its
/// `packageManager` field names, npm otherwise.
fn lockless_js_ecosystem(root: &Path, pm_spec: Option<&PackageManagerSpec>) -> Ecosystem {
    match pm_spec.map(|s| s.name.as_str()) {
        Some("pnpm") => Ecosystem::Pnpm,
        Some("yarn") => detect_yarn_flavor(root, pm_spec),
        Some("bun") => Ecosystem::Bun,
        _ => Ecosystem::Npm,
    }
}

fn detect_yarn_flavor(root: &Path, pm_spec: Option<&PackageManagerSpec>) -> Ecosystem {
    if let Some(spec) = pm_spec.filter(|s| s.name == "yarn") {
        if let Some(major) = spec.major {
            return if major >= 2 {
                Ecosystem::YarnBerry
            } else {
                Ecosystem::YarnClassic
            };
        }
    }
    if contained_regular_file(root, ".yarnrc.yml").is_some()
        || contained_regular_file(root, ".yarn/install-state.gz").is_some()
    {
        return Ecosystem::YarnBerry;
    }
    if let Some(bytes) = read_contained_file(root, "yarn.lock", 4096) {
        let head = String::from_utf8_lossy(&bytes);
        if head.contains("__metadata:") {
            return Ecosystem::YarnBerry;
        }
        if head.contains("# yarn lockfile v1") {
            return Ecosystem::YarnClassic;
        }
    }
    Ecosystem::YarnClassic
}

/// Detects the package manager and lockfile in `root`.
///
/// - Supported managed ecosystems: npm (`package-lock.json`), pnpm (`pnpm-lock.yaml`),
///   yarn classic & berry (`yarn.lock`), bun (`bun.lock` / `bun.lockb`), uv (`uv.lock`),
///   poetry (`poetry.lock`), bundler (`Gemfile.lock`).
/// - The `packageManager` field in `package.json` breaks ties among present JS lockfiles.
/// - Cargo (`Cargo.lock`/`Cargo.toml`) and Go (`go.sum`/`go.mod`) are recognized and need nothing.
/// - A `package.json` with no lockfile (and no other ecosystem) is still a JavaScript project,
///   with no lockfile: the `packageManager` field's manager, npm otherwise.
/// - Anything else returns [`Ecosystem::None`].
pub fn detect_ecosystem(root: &Path) -> DetectedProject {
    let pkg_json = read_package_json(root);
    let pm_spec = pkg_json
        .as_ref()
        .and_then(|v| v.get("packageManager"))
        .and_then(serde_json::Value::as_str)
        .and_then(parse_package_manager_field);

    let has_npm = contained_regular_file(root, "package-lock.json").is_some();
    let has_pnpm = contained_regular_file(root, "pnpm-lock.yaml").is_some();
    let has_yarn = contained_regular_file(root, "yarn.lock").is_some();
    let bun_lock = if contained_regular_file(root, "bun.lock").is_some() {
        Some("bun.lock")
    } else if contained_regular_file(root, "bun.lockb").is_some() {
        Some("bun.lockb")
    } else {
        None
    };

    let js_manifest =
        contained_regular_file(root, "package.json").map(|_| "package.json".to_owned());

    // First: if `packageManager` names a JS manager whose lockfile is present, it wins (breaks ties).
    if let Some(spec) = &pm_spec {
        match spec.name.as_str() {
            "npm" if has_npm => {
                return DetectedProject {
                    ecosystem: Ecosystem::Npm,
                    lockfile_rel: Some("package-lock.json".into()),
                    manifest_rel: js_manifest,
                };
            }
            "pnpm" if has_pnpm => {
                return DetectedProject {
                    ecosystem: Ecosystem::Pnpm,
                    lockfile_rel: Some("pnpm-lock.yaml".into()),
                    manifest_rel: js_manifest,
                };
            }
            "yarn" if has_yarn => {
                return DetectedProject {
                    ecosystem: detect_yarn_flavor(root, Some(spec)),
                    lockfile_rel: Some("yarn.lock".into()),
                    manifest_rel: js_manifest,
                };
            }
            "bun" if bun_lock.is_some() => {
                return DetectedProject {
                    ecosystem: Ecosystem::Bun,
                    lockfile_rel: bun_lock.map(str::to_owned),
                    manifest_rel: js_manifest,
                };
            }
            _ => {}
        }
    }

    // Deterministic JS priority when no `packageManager` tie-breaker matched.
    if has_pnpm {
        return DetectedProject {
            ecosystem: Ecosystem::Pnpm,
            lockfile_rel: Some("pnpm-lock.yaml".into()),
            manifest_rel: js_manifest,
        };
    }
    if has_yarn {
        return DetectedProject {
            ecosystem: detect_yarn_flavor(root, pm_spec.as_ref()),
            lockfile_rel: Some("yarn.lock".into()),
            manifest_rel: js_manifest,
        };
    }
    if let Some(lock) = bun_lock {
        return DetectedProject {
            ecosystem: Ecosystem::Bun,
            lockfile_rel: Some(lock.into()),
            manifest_rel: js_manifest,
        };
    }
    if has_npm {
        return DetectedProject {
            ecosystem: Ecosystem::Npm,
            lockfile_rel: Some("package-lock.json".into()),
            manifest_rel: js_manifest,
        };
    }

    // Python ecosystems.
    let py_manifest =
        contained_regular_file(root, "pyproject.toml").map(|_| "pyproject.toml".to_owned());
    if contained_regular_file(root, "uv.lock").is_some() {
        return DetectedProject {
            ecosystem: Ecosystem::Uv,
            lockfile_rel: Some("uv.lock".into()),
            manifest_rel: py_manifest,
        };
    }
    if contained_regular_file(root, "poetry.lock").is_some() {
        return DetectedProject {
            ecosystem: Ecosystem::Poetry,
            lockfile_rel: Some("poetry.lock".into()),
            manifest_rel: py_manifest,
        };
    }

    // Ruby Bundler.
    if contained_regular_file(root, "Gemfile.lock").is_some() {
        let ruby_manifest = contained_regular_file(root, "Gemfile").map(|_| "Gemfile".to_owned());
        return DetectedProject {
            ecosystem: Ecosystem::Bundler,
            lockfile_rel: Some("Gemfile.lock".into()),
            manifest_rel: ruby_manifest,
        };
    }

    // Cargo and Go need nothing.
    if contained_regular_file(root, "Cargo.lock").is_some()
        || contained_regular_file(root, "Cargo.toml").is_some()
    {
        return DetectedProject {
            ecosystem: Ecosystem::Cargo,
            lockfile_rel: contained_regular_file(root, "Cargo.lock")
                .map(|_| "Cargo.lock".to_owned()),
            manifest_rel: contained_regular_file(root, "Cargo.toml")
                .map(|_| "Cargo.toml".to_owned()),
        };
    }
    if contained_regular_file(root, "go.sum").is_some()
        || contained_regular_file(root, "go.mod").is_some()
    {
        return DetectedProject {
            ecosystem: Ecosystem::Go,
            lockfile_rel: contained_regular_file(root, "go.sum").map(|_| "go.sum".to_owned()),
            manifest_rel: contained_regular_file(root, "go.mod").map(|_| "go.mod".to_owned()),
        };
    }

    if js_manifest.is_some() {
        return DetectedProject {
            ecosystem: lockless_js_ecosystem(root, pm_spec.as_ref()),
            lockfile_rel: None,
            manifest_rel: js_manifest,
        };
    }

    DetectedProject {
        ecosystem: Ecosystem::None,
        lockfile_rel: None,
        manifest_rel: None,
    }
}

/// Computes the hex SHA-256 of a contained regular file inside `root`.
pub fn sha256_file(root: &Path, rel: &str) -> Option<String> {
    let bytes = read_contained_file(root, rel, MAX_LOCKFILE_BYTES)?;
    Some(hex::encode(Sha256::digest(&bytes)))
}

/// OS, CPU architecture, and runtime major version used to validate dependency compatibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeIdentity {
    pub os: String,
    pub arch: String,
    pub major: u32,
}

/// Probes the current runtime and the runtime recorded in an existing checkout's install.
pub trait RuntimeProbe: Send + Sync + std::fmt::Debug {
    fn current_runtime(&self, ecosystem: Ecosystem) -> Option<RuntimeIdentity>;
    fn checkout_runtime(
        &self,
        project_root: &Path,
        ecosystem: Ecosystem,
    ) -> Option<RuntimeIdentity>;
}

/// Default runtime probe backed by trusted system binaries and checkout install markers.
#[derive(Debug, Default)]
pub struct SystemRuntimeProbe;

impl SystemRuntimeProbe {
    fn probe_binary_major(ecosystem: Ecosystem) -> Option<u32> {
        let raw_path = tamma_core::tool_path::var_os("PATH")
            .and_then(|p| p.into_string().ok())
            .unwrap_or_default();
        let candidates: &[&str] = match ecosystem {
            Ecosystem::Npm | Ecosystem::Pnpm | Ecosystem::YarnClassic | Ecosystem::YarnBerry => {
                &["node"]
            }
            Ecosystem::Bun => &["bun"],
            Ecosystem::Uv | Ecosystem::Poetry => &["python3", "python"],
            Ecosystem::Bundler => &["ruby"],
            Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => return None,
        };
        let empty = Path::new("");
        for bin in candidates {
            if let Ok(path) = resolve_trusted_binary(bin, empty, empty, &raw_path) {
                let out = Cmd::new(&path)
                    .arg("--version")
                    .env_clear()
                    .env("LC_ALL", "C")
                    .stdin(Stdio::null())
                    .output_retrying()
                    .ok()?;
                if out.status.success() {
                    let text = format!(
                        "{} {}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                    if let Some(major) = parse_version_major(&text) {
                        return Some(major);
                    }
                }
            }
        }
        None
    }
}

fn parse_version_major(text: &str) -> Option<u32> {
    for token in text.split_whitespace() {
        let stripped = token.trim_start_matches('v');
        let mut parts = stripped.split('.');
        let first = parts.next()?;
        let second = parts.next();
        if !first.is_empty()
            && first.bytes().all(|b| b.is_ascii_digit())
            && second.is_some_and(|s| {
                !s.is_empty() && s.bytes().take_while(|b| b.is_ascii_digit()).count() > 0
            })
        {
            if let Ok(major) = first.parse::<u32>() {
                return Some(major);
            }
        }
    }
    None
}

fn parse_pyvenv_runtime(project_root: &Path) -> Option<RuntimeIdentity> {
    let bytes = read_contained_file(project_root, ".venv/pyvenv.cfg", MAX_CONFIG_BYTES)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut major = None;
    let mut explicit_os = None;
    let mut explicit_arch = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        if matches!(key.as_str(), "version" | "version_info") && major.is_none() {
            major = parse_version_major(val);
        } else if key == "os" {
            explicit_os = Some(normalize_os(val));
        } else if key == "arch" {
            explicit_arch = Some(normalize_arch(val));
        }
    }
    let major = major?;
    let inferred_os = if let Some(os) = explicit_os {
        os
    } else if project_root.join(".venv/Scripts/python.exe").exists() {
        "windows".to_owned()
    } else if let Some((bin_os, bin_arch)) =
        sniff_executable_platform(&project_root.join(".venv/bin/python"))
            .or_else(|| sniff_executable_platform(&project_root.join(".venv/bin/python3")))
    {
        return Some(RuntimeIdentity {
            os: bin_os,
            arch: explicit_arch.unwrap_or(bin_arch),
            major,
        });
    } else {
        std::env::consts::OS.to_owned()
    };
    Some(RuntimeIdentity {
        os: inferred_os,
        arch: explicit_arch.unwrap_or_else(|| std::env::consts::ARCH.to_owned()),
        major,
    })
}

/// Sniffs ELF / Mach-O / PE headers from a binary (first 64 bytes) to detect cross-OS or
/// cross-arch dependency trees without executing anything.
fn sniff_executable_platform(path: &Path) -> Option<(String, String)> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 64];
    let n = file.take(64).read(&mut buf).ok()?;
    if n < 20 {
        return None;
    }
    // ELF: 0x7f 'E' 'L' 'F'
    if &buf[0..4] == b"\x7fELF" {
        let e_machine = u16::from_le_bytes([buf[18], buf[19]]);
        let arch = match e_machine {
            62 => "x86_64",
            183 => "aarch64",
            _ => return None,
        };
        return Some(("linux".to_owned(), arch.to_owned()));
    }
    // Mach-O 64-bit little-endian (0xfeedfacf -> cf fa ed fe)
    if &buf[0..4] == b"\xcf\xfa\xed\xfe" {
        let cputype = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let arch = match cputype {
            0x0100_0007 => "x86_64",
            0x0100_000c => "aarch64",
            _ => return None,
        };
        return Some(("macos".to_owned(), arch.to_owned()));
    }
    // PE/MZ header
    if &buf[0..2] == b"MZ" {
        return Some(("windows".to_owned(), std::env::consts::ARCH.to_owned()));
    }
    None
}

fn normalize_os(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "darwin" | "macos" | "osx" => "macos".to_owned(),
        "win32" | "windows" => "windows".to_owned(),
        "linux" => "linux".to_owned(),
        other => other.to_owned(),
    }
}

fn normalize_arch(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => "aarch64".to_owned(),
        "x64" | "x86_64" | "amd64" => "x86_64".to_owned(),
        other => other.to_owned(),
    }
}

fn read_tamma_runtime_stamp(project_root: &Path, dep_dir: &str) -> Option<RuntimeIdentity> {
    let rel = format!("{dep_dir}/.tamma-deps-runtime.json");
    let bytes = read_contained_file(project_root, &rel, MAX_CONFIG_BYTES)?;
    serde_json::from_slice(&bytes).ok()
}

fn parse_yarn_integrity_os_arch(project_root: &Path) -> Option<(String, String)> {
    let bytes = read_contained_file(
        project_root,
        "node_modules/.yarn-integrity",
        MAX_CONFIG_BYTES,
    )?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let sys = val.get("systemParams")?.as_str()?;
    let mut parts = sys.split('-');
    let os = normalize_os(parts.next()?);
    let arch = normalize_arch(parts.next()?);
    Some((os, arch))
}

impl RuntimeProbe for SystemRuntimeProbe {
    fn current_runtime(&self, ecosystem: Ecosystem) -> Option<RuntimeIdentity> {
        let major = Self::probe_binary_major(ecosystem)?;
        Some(RuntimeIdentity {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            major,
        })
    }

    fn checkout_runtime(
        &self,
        project_root: &Path,
        ecosystem: Ecosystem,
    ) -> Option<RuntimeIdentity> {
        match ecosystem {
            Ecosystem::Uv | Ecosystem::Poetry => {
                if let Some(stamp) = read_tamma_runtime_stamp(project_root, ".venv") {
                    return Some(stamp);
                }
                parse_pyvenv_runtime(project_root)
            }
            Ecosystem::Npm
            | Ecosystem::Pnpm
            | Ecosystem::YarnClassic
            | Ecosystem::YarnBerry
            | Ecosystem::Bun => {
                if let Some(stamp) = read_tamma_runtime_stamp(project_root, "node_modules") {
                    return Some(stamp);
                }
                let current = self.current_runtime(ecosystem)?;
                if ecosystem == Ecosystem::YarnClassic {
                    if let Some((os, arch)) = parse_yarn_integrity_os_arch(project_root) {
                        return Some(RuntimeIdentity {
                            os,
                            arch,
                            major: current.major,
                        });
                    }
                }
                Some(current)
            }
            Ecosystem::Bundler => {
                if let Some(stamp) = read_tamma_runtime_stamp(project_root, "vendor/bundle") {
                    return Some(stamp);
                }
                self.current_runtime(ecosystem)
            }
            Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => None,
        }
    }
}

/// Checks whether the original checkout has a complete dependency install for `ecosystem` and
/// returns the relative dependency entries to clone or link into the worktree.
pub fn complete_install_entries(project_root: &Path, ecosystem: Ecosystem) -> Option<Vec<String>> {
    match ecosystem {
        Ecosystem::Npm => {
            contained_dir(project_root, "node_modules")?;
            contained_regular_file(project_root, "node_modules/.package-lock.json")?;
            Some(vec!["node_modules".into()])
        }
        Ecosystem::Pnpm => {
            contained_dir(project_root, "node_modules")?;
            contained_regular_file(project_root, "node_modules/.modules.yaml")?;
            Some(vec!["node_modules".into()])
        }
        Ecosystem::YarnClassic => {
            contained_dir(project_root, "node_modules")?;
            contained_regular_file(project_root, "node_modules/.yarn-integrity")?;
            Some(vec!["node_modules".into()])
        }
        Ecosystem::YarnBerry => {
            contained_regular_file(project_root, ".yarn/install-state.gz")?;
            let mut entries = Vec::new();
            if contained_dir(project_root, "node_modules").is_some() {
                entries.push("node_modules".into());
            }
            if contained_regular_file(project_root, ".pnp.cjs").is_some() {
                entries.push(".pnp.cjs".into());
            }
            if contained_regular_file(project_root, ".pnp.loader.mjs").is_some() {
                entries.push(".pnp.loader.mjs".into());
            }
            entries.push(".yarn/install-state.gz".into());
            Some(entries)
        }
        Ecosystem::Bun => {
            contained_dir(project_root, "node_modules")?;
            contained_dir(project_root, "node_modules/.bun")?;
            Some(vec!["node_modules".into()])
        }
        Ecosystem::Uv | Ecosystem::Poetry => {
            contained_dir(project_root, ".venv")?;
            contained_regular_file(project_root, ".venv/pyvenv.cfg")?;
            Some(vec![".venv".into()])
        }
        Ecosystem::Bundler => {
            contained_dir(project_root, "vendor/bundle")?;
            contained_regular_file(project_root, ".bundle/config")?;
            Some(vec!["vendor/bundle".into()])
        }
        Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => None,
    }
}

/// Checks whether the worktree has uncommitted or committed changes (since `base_oid`) to the
/// manifest or lockfile.
pub fn worktree_has_manifest_or_lockfile_diff(
    git: &Git,
    worktree_path: &Path,
    base_oid: Option<&str>,
    manifest_rel: Option<&str>,
    lockfile_rel: Option<&str>,
) -> bool {
    let mut paths: Vec<&str> = Vec::new();
    if let Some(m) = manifest_rel {
        paths.push(m);
    }
    if let Some(l) = lockfile_rel {
        paths.push(l);
    }
    if paths.is_empty() {
        return false;
    }
    // `git status` runs the clean filter of every file with a `filter=<x>` attribute, and the
    // worktree's own settings (which an agent can write) may name that program. Run git with
    // filter drivers, the file-system monitor and replace objects switched off; a checkout the
    // guard refuses counts as changed, so nothing is shared into it (#936).
    let Ok(git) = crate::repo_guard::for_checks(git, worktree_path, false) else {
        return true;
    };
    let git = &git;
    // 1. Any staged, unstaged, or untracked change to manifest or lockfile in the worktree.
    let mut status = git.cmd(worktree_path).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--",
    ]);
    for p in &paths {
        status = status.arg(*p);
    }
    match status.run() {
        Ok(out) if !out.stdout.is_empty() => return true,
        Err(_) => return true, // fail closed
        Ok(_) => {}
    }

    // 2. Any committed change between base_oid and HEAD on manifest or lockfile.
    if let Some(base) = base_oid.filter(|b| !b.is_empty()) {
        let mut diff = git.cmd(worktree_path).args([
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            base,
            "HEAD",
            "--",
        ]);
        for p in &paths {
            diff = diff.arg(*p);
        }
        match diff.run() {
            Ok(out) if !out.stdout.is_empty() => return true,
            Err(_) => return true, // fail closed
            Ok(_) => {}
        }
    }
    false
}

/// Why a worktree did not match the original checkout's dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoMatchReason {
    NotNeeded,
    DifferentEcosystem,
    LockfileHashMismatch,
    ManifestHashMismatch,
    IncompleteInstallMarker,
    /// Original checkout's installed dependency tree did not match its lockfile or failed integrity checks.
    InstallLockfileMismatch,
    RuntimeMismatch,
    WorktreeDiff,
}

/// Plan produced when the worktree matches the original checkout's install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePlan {
    pub ecosystem: Ecosystem,
    /// The lockfile both checkouts share; `None` for a `package.json` with no lockfile whose
    /// checkout already holds a complete install ([`evaluate_match`]).
    pub lockfile_rel: Option<String>,
    pub lockfile_sha256: Option<String>,
    pub inputs_sha256: String,
    pub dep_entries: Vec<String>,
    pub project_root: PathBuf,
}

/// Result of evaluating whether a worktree can share the original checkout's dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchEvaluation {
    Matched(SharePlan),
    NoMatch {
        ecosystem: Ecosystem,
        reason: NoMatchReason,
        lockfile_rel: Option<String>,
        lockfile_sha256: Option<String>,
    },
}

/// Evaluates match conditions between `project_root` and `worktree_path`:
/// 1. same package manager and byte-identical lockfile (SHA-256), or a lockless JS project with
///    matching manifest/config inputs and no lockfile (including symlinks) in either checkout;
/// 2. original checkout's install is complete and validated by its marker;
/// 3. same OS, architecture, and runtime major version;
/// 4. no diff to the manifest or lockfile in the worktree.
pub fn evaluate_match(
    git: &Git,
    project_root: &Path,
    worktree_path: &Path,
    base_oid: Option<&str>,
    runtime_probe: &dyn RuntimeProbe,
) -> MatchEvaluation {
    evaluate_match_bounded(
        git,
        project_root,
        worktree_path,
        base_oid,
        runtime_probe,
        None,
    )
}

/// Like [`evaluate_match`], but bounds filesystem walks (symlink and lockfile verification) by
/// `deadline` so slow/huge dependency trees never hang ephemeral preview setup.
pub fn evaluate_match_bounded(
    git: &Git,
    project_root: &Path,
    worktree_path: &Path,
    base_oid: Option<&str>,
    runtime_probe: &dyn RuntimeProbe,
    deadline: Option<std::time::Instant>,
) -> MatchEvaluation {
    let wt = detect_ecosystem(worktree_path);
    if !wt.ecosystem.needs_worktree_deps() {
        return MatchEvaluation::NoMatch {
            ecosystem: wt.ecosystem,
            reason: NoMatchReason::NotNeeded,
            lockfile_rel: wt.lockfile_rel,
            lockfile_sha256: None,
        };
    }
    let Some(wt_lock_rel) = wt.lockfile_rel.clone() else {
        return evaluate_lockless_match_bounded(
            git,
            project_root,
            worktree_path,
            base_oid,
            runtime_probe,
            &wt,
            deadline,
        );
    };
    let wt_lock_sha = sha256_file(worktree_path, &wt_lock_rel);

    let no_match = |reason: NoMatchReason| MatchEvaluation::NoMatch {
        ecosystem: wt.ecosystem,
        reason,
        lockfile_rel: Some(wt_lock_rel.clone()),
        lockfile_sha256: wt_lock_sha.clone(),
    };

    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return no_match(NoMatchReason::InstallLockfileMismatch);
    }

    // Condition 4: no diff to manifest or lockfile in the worktree.
    if worktree_has_manifest_or_lockfile_diff(
        git,
        worktree_path,
        base_oid,
        wt.manifest_rel.as_deref(),
        Some(&wt_lock_rel),
    ) {
        return no_match(NoMatchReason::WorktreeDiff);
    }

    // Condition 1: same package manager and byte-identical lockfile (SHA-256).
    let proj = detect_ecosystem(project_root);
    if proj.ecosystem != wt.ecosystem || proj.lockfile_rel.as_deref() != Some(wt_lock_rel.as_str())
    {
        return no_match(NoMatchReason::DifferentEcosystem);
    }
    let Some(wt_sha) = wt_lock_sha.clone() else {
        return no_match(NoMatchReason::LockfileHashMismatch);
    };
    let Some(proj_sha) = sha256_file(project_root, &wt_lock_rel) else {
        return no_match(NoMatchReason::LockfileHashMismatch);
    };
    if wt_sha != proj_sha {
        return no_match(NoMatchReason::LockfileHashMismatch);
    }
    // Also require the manifest (when present) to be byte-identical between original checkout and worktree.
    if let Some(manifest) = wt.manifest_rel.as_deref() {
        let wt_m = sha256_file(worktree_path, manifest);
        let proj_m = sha256_file(project_root, manifest);
        if wt_m != proj_m {
            return no_match(NoMatchReason::ManifestHashMismatch);
        }
    }

    // Condition 2: original checkout's install is complete by its marker AND matches the lockfile.
    let Some(dep_entries) = complete_install_entries(project_root, wt.ecosystem) else {
        return no_match(NoMatchReason::IncompleteInstallMarker);
    };
    if !verify_install_matches_lockfile_bounded(
        project_root,
        wt.ecosystem,
        &wt_lock_rel,
        &dep_entries,
        deadline,
    ) {
        return no_match(NoMatchReason::InstallLockfileMismatch);
    }

    // Condition 3: same OS, architecture, and runtime major version.
    let current_rt = runtime_probe.current_runtime(wt.ecosystem);
    let checkout_rt = runtime_probe.checkout_runtime(project_root, wt.ecosystem);
    if current_rt.is_none() || current_rt != checkout_rt {
        return no_match(NoMatchReason::RuntimeMismatch);
    }

    let Some(inputs_sha256) =
        compute_inputs_sha256(worktree_path, wt.ecosystem, Some(&wt_lock_rel))
    else {
        return no_match(NoMatchReason::WorktreeDiff);
    };
    // Ensure config/hook inputs also match between project checkout and worktree.
    if compute_inputs_sha256(project_root, wt.ecosystem, Some(&wt_lock_rel)).as_deref()
        != Some(inputs_sha256.as_str())
    {
        return no_match(NoMatchReason::ManifestHashMismatch);
    }

    let canonical_project = canonical_project_path(project_root);
    MatchEvaluation::Matched(SharePlan {
        ecosystem: wt.ecosystem,
        lockfile_rel: Some(wt_lock_rel),
        lockfile_sha256: Some(wt_sha),
        inputs_sha256,
        dep_entries,
        project_root: canonical_project,
    })
}

/// All JavaScript/Node lockfile filenames watched by lockless sharing so a symlinked or
/// non-regular lockfile can never silently fall through to the lockless path.
const JS_LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

/// Returns `true` if any JS lockfile filename exists in `root` (including symlinks, directories,
/// or unreadable entries — fail closed).
fn has_any_js_lockfile_entry(root: &Path) -> bool {
    JS_LOCKFILES
        .iter()
        .any(|name| match std::fs::symlink_metadata(root.join(name)) {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
        })
}

/// Validates that `name` is a safe npm package directory name (`pkg` or `@scope/pkg`) with no
/// traversal, path separators, NUL bytes, leading dot segments, or `.git`.
fn is_safe_npm_package_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\\') || name.contains('\0') || name.contains(':') {
        return false;
    }
    let valid_part = |part: &str, allow_at: bool| {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.starts_with('.')
            || part.eq_ignore_ascii_case(".git")
            || part.bytes().any(|b| b.is_ascii_control() || b == b' ')
        {
            return false;
        }
        if allow_at {
            part.starts_with('@') && part.len() > 1 && !part[1..].starts_with('.')
        } else {
            !part.starts_with('@')
        }
    };
    let mut parts = name.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(pkg), None, None) => valid_part(pkg, false),
        (Some(scope), Some(pkg), None) => valid_part(scope, true) && valid_part(pkg, false),
        _ => false,
    }
}

/// Validates marker integrity, on-disk consistency, manifest freshness, and declared
/// `dependencies` / `devDependencies` for a lockless JS checkout before sharing.
fn verify_lockless_install(
    project_root: &Path,
    ecosystem: Ecosystem,
    manifest_rel: &str,
    pkg_obj: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    let mut declared_deps: Vec<&str> = Vec::new();
    for section in ["dependencies", "devDependencies"] {
        match pkg_obj.get(section) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Object(map)) => {
                for dep in map.keys() {
                    if !is_safe_npm_package_name(dep) {
                        return false;
                    }
                    declared_deps.push(dep.as_str());
                }
            }
            Some(_) => return false,
        }
    }
    let has_declared_deps = !declared_deps.is_empty();

    let marker_rel = match ecosystem {
        Ecosystem::Npm => {
            let Some(marker_bytes) = read_contained_file(
                project_root,
                "node_modules/.package-lock.json",
                MAX_LOCKFILE_BYTES,
            ) else {
                return false;
            };
            let Ok(marker) = serde_json::from_slice::<serde_json::Value>(&marker_bytes) else {
                return false;
            };
            let Some(marker_obj) = marker.as_object() else {
                return false;
            };
            let Some(on_disk_keys) = collect_npm_installed_package_keys(project_root) else {
                return false;
            };
            if let Some(marker_pkgs) = marker_obj
                .get("packages")
                .and_then(serde_json::Value::as_object)
            {
                for disk_key in &on_disk_keys {
                    if !marker_pkgs.contains_key(disk_key) {
                        return false;
                    }
                }
                for (pkg_key, marker_entry) in marker_pkgs {
                    if pkg_key.is_empty()
                        || marker_entry
                            .get("link")
                            .and_then(serde_json::Value::as_bool)
                            == Some(true)
                    {
                        continue;
                    }
                    let is_optional = marker_entry
                        .get("optional")
                        .and_then(serde_json::Value::as_bool)
                        == Some(true);
                    let pkg_dir = contained_dir(project_root, pkg_key);
                    if pkg_dir.is_none() {
                        if is_optional {
                            continue;
                        }
                        return false;
                    }
                    if let Some(expected_ver) = marker_entry
                        .get("version")
                        .and_then(serde_json::Value::as_str)
                    {
                        let pkg_json_rel = format!("{pkg_key}/package.json");
                        let Some(pkg_bytes) =
                            read_contained_file(project_root, &pkg_json_rel, MAX_LOCKFILE_BYTES)
                        else {
                            return false;
                        };
                        let Ok(installed_pkg) =
                            serde_json::from_slice::<serde_json::Value>(&pkg_bytes)
                        else {
                            return false;
                        };
                        if installed_pkg
                            .get("version")
                            .and_then(serde_json::Value::as_str)
                            != Some(expected_ver)
                        {
                            return false;
                        }
                    }
                }
            } else if marker_obj
                .get("dependencies")
                .and_then(serde_json::Value::as_object)
                .is_none()
            {
                return false;
            }
            "node_modules/.package-lock.json"
        }
        Ecosystem::Pnpm => {
            let Some(marker_bytes) = read_contained_file(
                project_root,
                "node_modules/.modules.yaml",
                MAX_LOCKFILE_BYTES,
            ) else {
                return false;
            };
            let Ok(marker) = serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(&marker_bytes)
            else {
                return false;
            };
            let Some(marker_map) = marker.as_mapping() else {
                return false;
            };
            if marker_map.is_empty() {
                return false;
            }
            if let Some(pending) = marker
                .get("pendingBuilds")
                .and_then(serde_yaml_ng::Value::as_sequence)
            {
                if !pending.is_empty() {
                    return false;
                }
            }
            "node_modules/.modules.yaml"
        }
        Ecosystem::YarnClassic => {
            let Some(marker_bytes) = read_contained_file(
                project_root,
                "node_modules/.yarn-integrity",
                MAX_LOCKFILE_BYTES,
            ) else {
                return false;
            };
            let Ok(marker) = serde_json::from_slice::<serde_json::Value>(&marker_bytes) else {
                return false;
            };
            if !marker.is_object() {
                return false;
            }
            "node_modules/.yarn-integrity"
        }
        Ecosystem::YarnBerry => {
            let Some(bytes) =
                read_contained_file(project_root, ".yarn/install-state.gz", MAX_LOCKFILE_BYTES)
            else {
                return false;
            };
            if validate_non_empty_gzip(&bytes, MAX_YARN_INSTALL_STATE_DECOMPRESSED_BYTES)
                != GzipValidation::Valid
            {
                return false;
            }
            ".yarn/install-state.gz"
        }
        Ecosystem::Bun => {
            let Some(bun_dir) = contained_dir(project_root, "node_modules/.bun") else {
                return false;
            };
            let has_entry = std::fs::read_dir(&bun_dir)
                .ok()
                .and_then(|mut it| it.next())
                .is_some();
            if !has_entry {
                return false;
            }
            "node_modules/.bun"
        }
        _ => return false,
    };

    if has_declared_deps {
        if lockfile_newer_than_marker(project_root, manifest_rel, marker_rel) {
            return false;
        }
        if ecosystem != Ecosystem::YarnBerry
            || contained_dir(project_root, "node_modules").is_some()
        {
            for dep in declared_deps {
                if contained_dir(project_root, &format!("node_modules/{dep}")).is_none() {
                    return false;
                }
            }
        }
    }
    true
}

/// A `package.json` with no lockfile. Tamma installs nothing for it, but when the project
/// checkout already holds a complete, validated install (`node_modules` with a valid ecosystem
/// marker), the worktree shares that install the way a lockfile project's does so project-local
/// CLI binaries remain available. It shares only when `package.json` is valid JSON, the manifest
/// and config inputs are byte-identical in both checkouts and unchanged in the worktree, neither
/// checkout has any lockfile entry (including symlinks), the install passes marker/declared-dep
/// validation and holds no escaping symlink, and the runtime matches. Anything else is
/// [`NoMatchReason::NotNeeded`], which records the lockless outcome as before.
fn evaluate_lockless_match_bounded(
    git: &Git,
    project_root: &Path,
    worktree_path: &Path,
    base_oid: Option<&str>,
    runtime_probe: &dyn RuntimeProbe,
    wt: &DetectedProject,
    deadline: Option<std::time::Instant>,
) -> MatchEvaluation {
    let not_needed = MatchEvaluation::NoMatch {
        ecosystem: wt.ecosystem,
        reason: NoMatchReason::NotNeeded,
        lockfile_rel: None,
        lockfile_sha256: None,
    };
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return not_needed;
    }
    let Some(manifest) = wt.manifest_rel.as_deref() else {
        return not_needed;
    };
    // Fail closed if any JS lockfile filename exists (even as a symlink or non-regular file) in
    // either checkout, so a symlinked lockfile can never bypass lockfile verification.
    if has_any_js_lockfile_entry(worktree_path) || has_any_js_lockfile_entry(project_root) {
        return not_needed;
    }
    if worktree_has_manifest_or_lockfile_diff(git, worktree_path, base_oid, Some(manifest), None) {
        return not_needed;
    }
    let proj = detect_ecosystem(project_root);
    if proj.ecosystem != wt.ecosystem || proj.lockfile_rel.is_some() {
        return not_needed;
    }
    // Both checkouts must have a parseable JSON object `package.json`.
    let (Some(proj_pkg), Some(wt_pkg)) = (
        read_package_json(project_root),
        read_package_json(worktree_path),
    ) else {
        return not_needed;
    };
    let (Some(proj_pkg_obj), true) = (proj_pkg.as_object(), wt_pkg.is_object()) else {
        return not_needed;
    };
    let Some(inputs_sha256) = compute_inputs_sha256(worktree_path, wt.ecosystem, None) else {
        return not_needed;
    };
    if compute_inputs_sha256(project_root, wt.ecosystem, None).as_deref()
        != Some(inputs_sha256.as_str())
    {
        return not_needed;
    }
    let Some(dep_entries) = complete_install_entries(project_root, wt.ecosystem) else {
        return not_needed;
    };
    if !verify_lockless_install(project_root, wt.ecosystem, manifest, proj_pkg_obj) {
        return not_needed;
    }
    let Ok(canonical_project) = tamma_core::paths::canonicalize(project_root) else {
        return not_needed;
    };
    for rel in &dep_entries {
        let Ok(Some(entry_path)) = resolve_contained_path_no_follow(&canonical_project, rel) else {
            return not_needed;
        };
        if !matches!(
            tree_has_no_escaping_symlinks_bounded(&canonical_project, &entry_path, rel, deadline),
            SymlinkWalkResult::Clean
        ) {
            return not_needed;
        }
    }
    let current_rt = runtime_probe.current_runtime(wt.ecosystem);
    if current_rt.is_none()
        || current_rt != runtime_probe.checkout_runtime(project_root, wt.ecosystem)
    {
        return not_needed;
    }
    MatchEvaluation::Matched(SharePlan {
        ecosystem: wt.ecosystem,
        lockfile_rel: None,
        lockfile_sha256: None,
        inputs_sha256,
        dep_entries,
        project_root: canonical_project,
    })
}

/// Maximum directory entries inspected when verifying a checkout's dependency tree for escaping
/// symlinks or computing pins.
const MAX_DEP_VERIFY_ENTRIES: usize = 200_000;

/// Verifies that the original checkout's installed dependency tree actually matches the checkout's
/// lockfile (not stale from an earlier lockfile and free of escaping symlinks).
pub fn verify_install_matches_lockfile(
    project_root: &Path,
    ecosystem: Ecosystem,
    lockfile_rel: &str,
    dep_entries: &[String],
) -> bool {
    verify_install_matches_lockfile_bounded(
        project_root,
        ecosystem,
        lockfile_rel,
        dep_entries,
        None,
    )
}

fn verify_install_matches_lockfile_bounded(
    project_root: &Path,
    ecosystem: Ecosystem,
    lockfile_rel: &str,
    dep_entries: &[String],
    deadline: Option<std::time::Instant>,
) -> bool {
    let Ok(canonical_project) = tamma_core::paths::canonicalize(project_root) else {
        return false;
    };
    // Reject any escaping symlinks inside the source dependency entries before cloning or linking.
    for rel in dep_entries {
        let Ok(Some(entry_path)) = resolve_contained_path_no_follow(&canonical_project, rel) else {
            return false;
        };
        if !matches!(
            tree_has_no_escaping_symlinks_bounded(&canonical_project, &entry_path, rel, deadline),
            SymlinkWalkResult::Clean
        ) {
            return false;
        }
    }
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return false;
    }

    match ecosystem {
        Ecosystem::Npm => verify_npm_install_matches_lockfile(project_root, lockfile_rel),
        Ecosystem::Pnpm => verify_pnpm_install_matches_lockfile(project_root, lockfile_rel),
        Ecosystem::YarnClassic => {
            verify_yarn_classic_install_matches_lockfile(project_root, lockfile_rel)
        }
        Ecosystem::YarnBerry => {
            verify_yarn_berry_install_matches_lockfile(project_root, lockfile_rel)
        }
        Ecosystem::Bun => verify_bun_install_matches_lockfile(project_root, lockfile_rel),
        Ecosystem::Uv | Ecosystem::Poetry => {
            verify_python_install_matches_lockfile(project_root, lockfile_rel)
        }
        Ecosystem::Bundler => verify_bundler_install_matches_lockfile(project_root, lockfile_rel),
        Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => true,
    }
}

pub(super) fn canonical_project_path(root: &Path) -> PathBuf {
    tamma_core::paths::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

fn lockfile_newer_than_marker(root: &Path, lockfile_rel: &str, marker_rel: &str) -> bool {
    let (Some(lock_path), Some(marker_path)) = (
        contained_regular_file(root, lockfile_rel),
        resolve_contained_path_no_follow(&canonical_project_path(root), marker_rel)
            .ok()
            .flatten(),
    ) else {
        return true;
    };
    let (Ok(lm), Ok(mm)) = (
        std::fs::symlink_metadata(&lock_path),
        std::fs::symlink_metadata(&marker_path),
    ) else {
        return true;
    };
    let (Ok(lt), Ok(mt)) = (lm.modified(), mm.modified()) else {
        return false;
    };
    // Allow 1s filesystem mtime granularity skew only when marker wasn't explicitly older.
    lt > mt + std::time::Duration::from_secs(1)
}

/// Enumerates all non-dot package entries on disk under `node_modules/` (top-level, `@scope/*`,
/// and nested `node_modules/` subdirectories) as npm lockfile package keys (`node_modules/...`).
/// Returns `None` on I/O error, non-UTF-8 entry name, symlinked scope/nested `node_modules`, or
/// entry-count overflow (fail closed).
fn collect_npm_installed_package_keys(project_root: &Path) -> Option<Vec<String>> {
    let canonical_nm = contained_dir(project_root, "node_modules")?;
    let mut keys = Vec::new();
    let mut stack = vec![(canonical_nm, "node_modules".to_owned())];
    let mut visited = 0usize;

    while let Some((nm_dir, rel_prefix)) = stack.pop() {
        let entries = std::fs::read_dir(&nm_dir).ok()?;
        for entry in entries {
            visited += 1;
            if visited > MAX_DEP_VERIFY_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if name.starts_with('@') {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return None;
                }
                let scoped = std::fs::read_dir(&path).ok()?;
                for sc in scoped {
                    visited += 1;
                    if visited > MAX_DEP_VERIFY_ENTRIES {
                        return None;
                    }
                    let sc = sc.ok()?;
                    let sc_name = sc.file_name().into_string().ok()?;
                    let sc_path = sc.path();
                    let sc_meta = std::fs::symlink_metadata(&sc_path).ok()?;
                    if sc_name.starts_with('.') {
                        if sc_meta.is_dir() || sc_meta.file_type().is_symlink() {
                            return None;
                        }
                        continue;
                    }
                    let pkg_key = format!("{rel_prefix}/{name}/{sc_name}");
                    keys.push(pkg_key.clone());
                    if sc_meta.is_dir() && !sc_meta.file_type().is_symlink() {
                        let nested = sc_path.join("node_modules");
                        match std::fs::symlink_metadata(&nested) {
                            Ok(nm_meta) => {
                                if nm_meta.file_type().is_symlink() || !nm_meta.is_dir() {
                                    return None;
                                }
                                stack.push((nested, format!("{pkg_key}/node_modules")));
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(_) => return None,
                        }
                    }
                }
            } else {
                let pkg_key = format!("{rel_prefix}/{name}");
                keys.push(pkg_key.clone());
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    let nested = path.join("node_modules");
                    match std::fs::symlink_metadata(&nested) {
                        Ok(nm_meta) => {
                            if nm_meta.file_type().is_symlink() || !nm_meta.is_dir() {
                                return None;
                            }
                            stack.push((nested, format!("{pkg_key}/node_modules")));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => return None,
                    }
                }
            }
        }
    }
    Some(keys)
}

fn verify_npm_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    let Some(lock_bytes) = read_contained_file(project_root, lockfile_rel, MAX_LOCKFILE_BYTES)
    else {
        return false;
    };
    let Some(marker_bytes) = read_contained_file(
        project_root,
        "node_modules/.package-lock.json",
        MAX_LOCKFILE_BYTES,
    ) else {
        return false;
    };
    let (Ok(lock), Ok(marker)) = (
        serde_json::from_slice::<serde_json::Value>(&lock_bytes),
        serde_json::from_slice::<serde_json::Value>(&marker_bytes),
    ) else {
        return false;
    };
    let Some(lock_obj) = lock.as_object() else {
        return false;
    };
    let Some(marker_obj) = marker.as_object() else {
        return false;
    };
    if let Some(lv) = lock_obj.get("lockfileVersion") {
        if marker_obj.get("lockfileVersion") != Some(lv) {
            return false;
        }
    }
    let Some(on_disk_keys) = collect_npm_installed_package_keys(project_root) else {
        return false;
    };
    if let Some(lock_pkgs) = lock_obj
        .get("packages")
        .and_then(serde_json::Value::as_object)
    {
        let Some(marker_pkgs) = marker_obj
            .get("packages")
            .and_then(serde_json::Value::as_object)
        else {
            return false;
        };
        // Reject any extra stale package in `node_modules/.package-lock.json` that is not in `package-lock.json`.
        for marker_key in marker_pkgs.keys() {
            if !marker_key.is_empty() && !lock_pkgs.contains_key(marker_key) {
                return false;
            }
        }
        // Reject any extra on-disk package in `node_modules/` (top-level, scoped, or nested)
        // that is not accounted for by `package-lock.json`.
        for disk_key in &on_disk_keys {
            if !lock_pkgs.contains_key(disk_key) {
                return false;
            }
        }
        for (pkg_key, lock_entry) in lock_pkgs {
            if pkg_key.is_empty()
                || lock_entry.get("link").and_then(serde_json::Value::as_bool) == Some(true)
            {
                continue;
            }
            let is_optional = lock_entry
                .get("optional")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
            let marker_entry = marker_pkgs.get(pkg_key);
            if is_optional
                && marker_entry.is_none()
                && contained_dir(project_root, pkg_key).is_none()
            {
                // Platform-skipped optional dependency legitimately absent from both marker and disk.
                continue;
            }
            let Some(marker_entry) = marker_entry else {
                return false;
            };
            for field in ["version", "integrity", "resolved"] {
                if let Some(expected_val) = lock_entry.get(field) {
                    if marker_entry.get(field) != Some(expected_val) {
                        return false;
                    }
                }
            }
            // Verify the installed package directory and its `package.json` actually exist on disk
            // with the locked version (rejects missing/deleted or tampered packages).
            if contained_dir(project_root, pkg_key).is_none() {
                return false;
            }
            let installed_pkg_json = format!("{pkg_key}/package.json");
            let Some(installed_bytes) =
                read_contained_file(project_root, &installed_pkg_json, MAX_CONFIG_BYTES)
            else {
                return false;
            };
            let Ok(installed) = serde_json::from_slice::<serde_json::Value>(&installed_bytes)
            else {
                return false;
            };
            if let Some(expected_ver) = lock_entry.get("version") {
                if installed.get("version") != Some(expected_ver) {
                    return false;
                }
            }
        }
    } else if !on_disk_keys.is_empty() {
        return false;
    }
    !lockfile_newer_than_marker(
        project_root,
        lockfile_rel,
        "node_modules/.package-lock.json",
    )
}

/// Parses a pnpm lockfile `packages` key (v6 `/pkg@1.0.0`, `/@scope/pkg@1.0.0`, `/pkg/1.0.0`,
/// or v9 `pkg@1.0.0`, `@scope/pkg@1.0.0`, optionally with `(peer...)` suffix) into `(name, version)`.
fn parse_pnpm_package_key(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.strip_prefix('/').unwrap_or(raw);
    let base = trimmed.split('(').next().unwrap_or(trimmed);
    if base.is_empty() {
        return None;
    }
    if let Some(rest) = base.strip_prefix('@') {
        // Scoped package: `@scope/name@ver` or `@scope/name/ver`
        let (scope, after_scope) = rest.split_once('/')?;
        if let Some((name, ver)) = after_scope.split_once('@') {
            return (!name.is_empty() && !ver.is_empty())
                .then(|| (format!("@{scope}/{name}"), ver.to_owned()));
        }
        if let Some((name, ver)) = after_scope.split_once('/') {
            return (!name.is_empty() && !ver.is_empty())
                .then(|| (format!("@{scope}/{name}"), ver.to_owned()));
        }
        None
    } else if let Some((name, ver)) = base.split_once('@') {
        (!name.is_empty() && !ver.is_empty()).then(|| (name.to_owned(), ver.to_owned()))
    } else if let Some((name, ver)) = base.split_once('/') {
        (!name.is_empty() && !ver.is_empty()).then(|| (name.to_owned(), ver.to_owned()))
    } else {
        None
    }
}

/// Reads a `package.json`'s `(name, version)` from `pkg_json`, verifying that its canonical
/// location stays strictly inside at least one directory in `allowed_roots`.
fn read_installed_pkg_name_version_inside(
    allowed_roots: &[&Path],
    pkg_json: &Path,
) -> Option<(Option<String>, String)> {
    let real = tamma_core::paths::canonicalize(pkg_json).ok()?;
    if !allowed_roots.iter().any(|root| real.starts_with(root)) || !real.is_file() {
        return None;
    }
    let file = std::fs::File::open(&real).ok()?;
    let meta = file.metadata().ok()?;
    if meta.len() > MAX_CONFIG_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut buf).ok()?;
    if (buf.len() as u64) > MAX_CONFIG_BYTES {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    let ver = val.get("version")?.as_str()?.to_owned();
    let name = val
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    Some((name, ver))
}

/// Reads a `package.json`'s `version` field from `path`, verifying that its canonical location
/// stays strictly inside `allowed_root` (safe for pnpm's internal relative symlinks inside
/// `node_modules/.pnpm`).
fn read_installed_pkg_version_inside(allowed_root: &Path, pkg_json: &Path) -> Option<String> {
    read_installed_pkg_name_version_inside(&[allowed_root], pkg_json).map(|(_, ver)| ver)
}

/// Resolves a pnpm `link:` or `file:` relative target into a canonical directory strictly inside
/// `canonical_project`. Locked `file:` paths in `pnpm-lock.yaml` are always resolved relative to
/// the lockfile directory (`canonical_project`), while `link:` paths are resolved relative to
/// `importer_rel`. Returns `None` on escaping, absolute, non-dir, or unresolvable (e.g. bare
/// `workspace:*`) targets.
fn resolve_pnpm_local_target(
    canonical_project: &Path,
    importer_rel: &str,
    ver: &str,
) -> Option<PathBuf> {
    let (is_file, rel_raw) = if let Some(rest) = ver.strip_prefix("file:") {
        (true, rest)
    } else {
        (false, ver.strip_prefix("link:")?)
    };
    let rel_str = rel_raw.split('(').next().unwrap_or(rel_raw).trim();
    if rel_str.is_empty() || Path::new(rel_str).is_absolute() {
        return None;
    }
    let base_dir = if is_file || importer_rel == "." {
        canonical_project.to_path_buf()
    } else {
        contained_dir(canonical_project, importer_rel)?
    };
    let resolved = tamma_core::paths::canonicalize(base_dir.join(rel_str)).ok()?;
    if !resolved.starts_with(canonical_project) || !resolved.is_dir() {
        return None;
    }
    Some(resolved)
}

/// Computes a deterministic map of `rel_path -> sha256` for every regular file in a local package
/// directory.
/// - When `skip_nested_node_modules` is `true` (source directory): skips root `.git` and real
///   `node_modules` directories at every depth (matching pnpm's directory fetcher).
/// - When `skip_nested_node_modules` is `false` (installed directory): does NOT skip `.git` (fails
///   closed on root `.git`), and for any entry matching `node_modules` (ASCII case-insensitively):
///   fails closed (`None`) if it is a symlink, non-directory, or at depth > 0, and skips only a
///   real root-level `node_modules` directory (already scanned by `scan_pnpm_installed_packages`).
///
/// Always fails closed (`None`) on any symlink, special file, unreadable entry, oversized file,
/// or entry-count overflow.
fn hash_local_pkg_tree(
    root: &Path,
    skip_nested_node_modules: bool,
) -> Option<BTreeMap<String, [u8; 32]>> {
    let canon_root = tamma_core::paths::canonicalize(root).ok()?;
    if !canon_root.is_dir() {
        return None;
    }
    let mut files = BTreeMap::new();
    let mut stack = vec![(canon_root.clone(), String::new())];
    let mut visited = 0usize;
    while let Some((dir, prefix)) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()? {
            visited += 1;
            if visited > MAX_DEP_VERIFY_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if meta.file_type().is_symlink() {
                return None;
            }
            if skip_nested_node_modules {
                if meta.is_dir()
                    && (name == "node_modules" || (prefix.is_empty() && name == ".git"))
                {
                    continue;
                }
            } else {
                if prefix.is_empty() && name.eq_ignore_ascii_case(".git") {
                    // pnpm's directory fetcher omits `.git` from copied `file:` packages; seeing
                    // one inside an installed copy fails closed even when empty.
                    return None;
                }
                if name.eq_ignore_ascii_case("node_modules") {
                    if !meta.is_dir() {
                        return None;
                    }
                    if prefix.is_empty() {
                        // Root-level `<pkg>/node_modules` is scanned by `scan_pnpm_installed_packages`.
                        continue;
                    }
                    // pnpm's directory fetcher never copies nested `node_modules` into an
                    // installed package; finding one (under any ASCII casing) inside an
                    // installed copy fails closed.
                    return None;
                }
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if meta.is_dir() {
                stack.push((path, rel));
            } else if meta.is_file() {
                if meta.len() > MAX_LOCKFILE_BYTES {
                    return None;
                }
                let mut file = std::fs::File::open(&path).ok()?;
                let mut hasher = Sha256::new();
                let mut buf = [0u8; 8192];
                let mut total = 0u64;
                loop {
                    let n = file.read(&mut buf).ok()?;
                    if n == 0 {
                        break;
                    }
                    total += n as u64;
                    if total > MAX_LOCKFILE_BYTES {
                        return None;
                    }
                    hasher.update(&buf[..n]);
                }
                let digest: [u8; 32] = hasher.finalize().into();
                files.insert(rel, digest);
            } else {
                return None;
            }
        }
    }
    Some(files)
}

/// Verifies that an installed pnpm `file:` package directory matches the exact file set and
/// SHA-256 contents of its declared local source directory (ignoring `node_modules` at every
/// depth on the source side, while failing closed on nested `node_modules` inside the installed
/// copy), rejecting copies from a different directory even if `package.json` shares `(name, version)`.
fn installed_dir_matches_local_source(installed_dir: &Path, source_dir: &Path) -> bool {
    let (Some(inst), Some(src)) = (
        hash_local_pkg_tree(installed_dir, false),
        hash_local_pkg_tree(source_dir, true),
    ) else {
        return false;
    };
    !inst.is_empty() && inst.contains_key("package.json") && inst == src
}

/// Walks subdirectories of `pkg_dir` (without following symlinks) to discover every nested
/// `node_modules` directory at any depth (e.g. `<pkg>/node_modules`, `<pkg>/src/node_modules`).
/// Matches `node_modules` ASCII case-insensitively so differently-cased directories on
/// macOS/Windows case-insensitive volumes cannot bypass scanning. Fails closed (`None`) on I/O
/// errors, entry-count overflow, or any `node_modules` entry that is a symlink or non-directory.
/// Does not recurse into discovered `node_modules` directories (the caller queues them onto
/// `nm_stack` with cycle and scope checks).
fn collect_nested_node_modules_dirs(
    pkg_dir: &Path,
    visited: &mut usize,
    out: &mut Vec<PathBuf>,
) -> Option<()> {
    let mut stack = vec![pkg_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()? {
            *visited += 1;
            if *visited > MAX_DEP_VERIFY_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name();
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if name
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("node_modules"))
            {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return None;
                }
                out.push(path);
                continue;
            }
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Some(())
}

type PnpmScannedPackages = (
    BTreeMap<(String, String), HashSet<PathBuf>>,
    HashSet<(String, PathBuf)>,
);

/// Strictly scans `node_modules/` (top-level & `@scope/*`), `node_modules/.pnpm/node_modules/`,
/// `node_modules/.pnpm/<store_entry>/node_modules/`, and any nested `<pkg>/node_modules/`
/// recursively to collect installed `(package_name, version)` pairs (and their canonical package
/// directories) plus matched `(package_name, target_dir)` local links.
/// Fails closed (`None`) on I/O errors, entry-count overflow, non-dot regular files in `node_modules`,
/// non-package directories lacking a readable `package.json` inside `canonical_nm`, local/workspace
/// entries whose resolved target does not match the exact declared path in `allowed_locals`,
/// symlinked nested `node_modules`, or unexpected directories in `.pnpm/` lacking a `node_modules` dir.
fn scan_pnpm_installed_packages(
    canonical_nm: &Path,
    allowed_locals: &BTreeMap<String, HashSet<PathBuf>>,
) -> Option<PnpmScannedPackages> {
    let mut installed: BTreeMap<(String, String), HashSet<PathBuf>> = BTreeMap::new();
    let mut matched_locals: HashSet<(String, PathBuf)> = HashSet::new();
    let mut visited = 0usize;
    // Each entry is `(nm_dir_to_scan, scope_root)` where `scope_root` bounds canonical paths
    // discovered under that `node_modules` directory (`canonical_nm` normally, or the resolved
    // linked local package dir when descending into a workspace/local package's nested `node_modules`).
    let mut nm_stack: Vec<(PathBuf, PathBuf)> =
        vec![(canonical_nm.to_path_buf(), canonical_nm.to_path_buf())];
    let mut visited_nm_dirs: HashSet<PathBuf> = HashSet::new();
    let mut visited_pkg_dirs: HashSet<PathBuf> = HashSet::new();

    // Collect virtual store `node_modules` roots under `node_modules/.pnpm/`.
    let store_dir = canonical_nm.join(".pnpm");
    match std::fs::symlink_metadata(&store_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return None;
            }
            for se in std::fs::read_dir(&store_dir).ok()? {
                visited += 1;
                if visited > MAX_DEP_VERIFY_ENTRIES {
                    return None;
                }
                let se = se.ok()?;
                let se_name = se.file_name().into_string().ok()?;
                if se_name.starts_with('.') {
                    continue;
                }
                let se_path = se.path();
                let se_meta = std::fs::symlink_metadata(&se_path).ok()?;
                if se_meta.file_type().is_symlink() {
                    return None;
                }
                if se_meta.is_file() {
                    // pnpm stores its lockfile snapshot at `node_modules/.pnpm/lock.yaml`.
                    if se_name == "lock.yaml" {
                        continue;
                    }
                    return None;
                }
                if !se_meta.is_dir() {
                    return None;
                }
                if se_name == "node_modules" {
                    // Hoisted virtual store directory `node_modules/.pnpm/node_modules/`.
                    nm_stack.push((se_path, canonical_nm.to_path_buf()));
                } else {
                    let inner_nm = se_path.join("node_modules");
                    let inner_meta = std::fs::symlink_metadata(&inner_nm).ok()?;
                    if inner_meta.file_type().is_symlink() || !inner_meta.is_dir() {
                        return None;
                    }
                    nm_stack.push((inner_nm, canonical_nm.to_path_buf()));
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }

    // Recursively inspect every `node_modules` directory (including nested `<pkg>/node_modules/`
    // under both real, symlinked internal, and linked local packages), using canonical visited sets
    // to prevent cycles.
    while let Some((nm_dir, scope_root)) = nm_stack.pop() {
        let canon_nm_dir = tamma_core::paths::canonicalize(&nm_dir).ok()?;
        if (!canon_nm_dir.starts_with(canonical_nm) && !canon_nm_dir.starts_with(&scope_root))
            || !canon_nm_dir.is_dir()
        {
            return None;
        }
        if !visited_nm_dirs.insert(canon_nm_dir.clone()) {
            continue;
        }
        let entries = std::fs::read_dir(&canon_nm_dir).ok()?;
        for entry in entries {
            visited += 1;
            if visited > MAX_DEP_VERIFY_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;

            let pkg_entries: Vec<(String, PathBuf, std::fs::Metadata)> = if name.starts_with('@') {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return None;
                }
                let mut scoped_pkgs = Vec::new();
                for sc in std::fs::read_dir(&path).ok()? {
                    visited += 1;
                    if visited > MAX_DEP_VERIFY_ENTRIES {
                        return None;
                    }
                    let sc = sc.ok()?;
                    let sc_name = sc.file_name().into_string().ok()?;
                    let sc_path = sc.path();
                    let sc_meta = std::fs::symlink_metadata(&sc_path).ok()?;
                    if sc_name.starts_with('.') {
                        if sc_meta.is_dir() || sc_meta.file_type().is_symlink() {
                            return None;
                        }
                        continue;
                    }
                    scoped_pkgs.push((format!("{name}/{sc_name}"), sc_path, sc_meta));
                }
                scoped_pkgs
            } else {
                vec![(name, path, meta)]
            };

            for (pkg_name, pkg_path, pkg_meta) in pkg_entries {
                if !pkg_meta.is_dir() && !pkg_meta.file_type().is_symlink() {
                    return None;
                }
                let resolved_pkg = tamma_core::paths::canonicalize(&pkg_path).ok()?;
                if !resolved_pkg.is_dir() {
                    return None;
                }
                // Validate declared workspace/local (`link:` / `file:`) dependencies against their
                // exact canonical target path inside `project_root`, AND still queue their nested
                // `node_modules` directory so extras cannot hide inside a linked package!
                if let Some(allowed_targets) = allowed_locals.get(&pkg_name) {
                    if allowed_targets.contains(&resolved_pkg) {
                        matched_locals.insert((pkg_name, resolved_pkg.clone()));
                        if visited_pkg_dirs.insert(resolved_pkg.clone()) {
                            let mut nested_nms = Vec::new();
                            collect_nested_node_modules_dirs(
                                &resolved_pkg,
                                &mut visited,
                                &mut nested_nms,
                            )?;
                            for nested in nested_nms {
                                nm_stack.push((nested, resolved_pkg.clone()));
                            }
                        }
                        continue;
                    }
                    // A symlink/target outside `canonical_nm` (and outside the current local scope)
                    // that doesn't match the declared workspace/local target fails closed.
                    if pkg_meta.file_type().is_symlink()
                        && !resolved_pkg.starts_with(canonical_nm)
                        && !resolved_pkg.starts_with(&scope_root)
                    {
                        return None;
                    }
                    if !resolved_pkg.starts_with(canonical_nm)
                        && !resolved_pkg.starts_with(&scope_root)
                    {
                        return None;
                    }
                }
                let (_, ver) = read_installed_pkg_name_version_inside(
                    &[canonical_nm, scope_root.as_path()],
                    &pkg_path.join("package.json"),
                )?;
                // Resolve both real directories and internal symlinks (guarded by `visited_pkg_dirs`
                // to prevent cycles) and descend recursively into any nested `<pkg>/node_modules`.
                if !resolved_pkg.starts_with(canonical_nm) && !resolved_pkg.starts_with(&scope_root)
                {
                    return None;
                }
                installed
                    .entry((pkg_name, ver))
                    .or_default()
                    .insert(resolved_pkg.clone());
                if visited_pkg_dirs.insert(resolved_pkg.clone()) {
                    let mut nested_nms = Vec::new();
                    collect_nested_node_modules_dirs(&resolved_pkg, &mut visited, &mut nested_nms)?;
                    let next_scope = if resolved_pkg.starts_with(canonical_nm) {
                        canonical_nm.to_path_buf()
                    } else {
                        scope_root.clone()
                    };
                    for nested in nested_nms {
                        nm_stack.push((nested, next_scope.clone()));
                    }
                }
            }
        }
    }
    Some((installed, matched_locals))
}

fn verify_pnpm_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    let Some(canonical_project) = tamma_core::paths::canonicalize(project_root).ok() else {
        return false;
    };
    let Some(lock_bytes) = read_contained_file(project_root, lockfile_rel, MAX_LOCKFILE_BYTES)
    else {
        return false;
    };
    let Some(marker_bytes) = read_contained_file(
        project_root,
        "node_modules/.modules.yaml",
        MAX_LOCKFILE_BYTES,
    ) else {
        return false;
    };
    let (Ok(lock), Ok(marker)) = (
        serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(&lock_bytes),
        serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(&marker_bytes),
    ) else {
        return false;
    };
    let Some(marker_map) = marker.as_mapping() else {
        return false;
    };
    if marker_map.is_empty() {
        return false;
    }
    // Pending builds means install did not finish cleanly.
    if let Some(pending) = marker
        .get("pendingBuilds")
        .and_then(serde_yaml_ng::Value::as_sequence)
    {
        if !pending.is_empty() {
            return false;
        }
    }
    let Some(canonical_nm) = contained_dir(project_root, "node_modules") else {
        return false;
    };

    // Collect required non-optional registry packages AND all allowed registry packages separately
    // from local `file:` sources (tracked individually by canonical source directory), so:
    //  1. Two required `file:` entries sharing `(name, version)` with distinct source directories
    //     each independently require a matching installed copy; and
    //  2. A legitimate registry package sharing `(name, version)` with a local `file:` package is
    //     not rejected for having different contents than the local `file:` directory.
    let mut expected_registry_pkgs: Vec<(String, String)> = Vec::new();
    let mut allowed_registry_pkgs: HashSet<(String, String)> = HashSet::new();
    let mut allowed_locals: BTreeMap<String, HashSet<PathBuf>> = BTreeMap::new();
    let mut allowed_file_sources: BTreeMap<(String, String), HashSet<PathBuf>> = BTreeMap::new();
    let mut required_file_sources: Vec<(String, String, PathBuf)> = Vec::new();
    if let Some(lock_pkgs) = lock
        .get("packages")
        .and_then(serde_yaml_ng::Value::as_mapping)
    {
        for (k, v) in lock_pkgs {
            let Some(key_str) = k.as_str() else {
                return false;
            };
            let Some((pkg_name, pkg_ver)) = parse_pnpm_package_key(key_str) else {
                return false; // fail closed on unrecognized package key
            };
            let is_optional = v.get("optional").and_then(serde_yaml_ng::Value::as_bool)
                == Some(true)
                || v.get("os").is_some()
                || v.get("cpu").is_some();
            if pkg_ver.starts_with("file:") {
                let Some(target_dir) = resolve_pnpm_local_target(&canonical_project, ".", &pkg_ver)
                else {
                    return false;
                };
                let Some((Some(src_name), src_ver)) = read_installed_pkg_name_version_inside(
                    &[canonical_project.as_path()],
                    &target_dir.join("package.json"),
                ) else {
                    return false;
                };
                if src_name != pkg_name {
                    return false;
                }
                allowed_locals
                    .entry(pkg_name.clone())
                    .or_default()
                    .insert(target_dir.clone());
                let pair = (pkg_name.clone(), src_ver.clone());
                allowed_file_sources
                    .entry(pair)
                    .or_default()
                    .insert(target_dir.clone());
                if !is_optional {
                    required_file_sources.push((pkg_name, src_ver, target_dir));
                }
                continue;
            }
            let pair = (pkg_name, pkg_ver);
            allowed_registry_pkgs.insert(pair.clone());
            if !is_optional {
                expected_registry_pkgs.push(pair);
            }
        }
    }
    if let Some(snapshots) = lock
        .get("snapshots")
        .and_then(serde_yaml_ng::Value::as_mapping)
    {
        for (k, _) in snapshots {
            let Some(key_str) = k.as_str() else {
                return false;
            };
            if let Some((pkg_name, pkg_ver)) = parse_pnpm_package_key(key_str) {
                if pkg_ver.starts_with("file:") {
                    let Some(target_dir) =
                        resolve_pnpm_local_target(&canonical_project, ".", &pkg_ver)
                    else {
                        return false;
                    };
                    let Some((Some(src_name), src_ver)) = read_installed_pkg_name_version_inside(
                        &[canonical_project.as_path()],
                        &target_dir.join("package.json"),
                    ) else {
                        return false;
                    };
                    if src_name != pkg_name {
                        return false;
                    }
                    allowed_locals
                        .entry(pkg_name.clone())
                        .or_default()
                        .insert(target_dir.clone());
                    allowed_file_sources
                        .entry((pkg_name, src_ver))
                        .or_default()
                        .insert(target_dir);
                } else {
                    allowed_registry_pkgs.insert((pkg_name, pkg_ver));
                }
            }
        }
    }

    struct PnpmDirectLocal {
        name: String,
        target_dir: PathBuf,
        is_file: bool,
        is_optional: bool,
    }

    // Collect direct dependencies from `importers['.']` (or top-level `dependencies`/`devDependencies`),
    // plus resolved canonical target paths for any `link:` / `file:` workspace/local deps.
    let mut direct_deps: Vec<(String, String)> = Vec::new();
    let mut root_direct_locals: Vec<PnpmDirectLocal> = Vec::new();
    let mut unresolvable_optional_locals: HashSet<String> = HashSet::new();
    let mut unresolvable_required_local = false;
    let mut collect_importer_deps =
        |importer_rel: &str,
         importer: &serde_yaml_ng::Value,
         record_direct: bool,
         direct: &mut Vec<(String, String)>,
         direct_locals: &mut Vec<PnpmDirectLocal>,
         allowed_reg: &mut HashSet<(String, String)>,
         locals: &mut BTreeMap<String, HashSet<PathBuf>>,
         file_sources: &mut BTreeMap<(String, String), HashSet<PathBuf>>| {
            for (section, is_optional) in [
                ("dependencies", false),
                ("devDependencies", false),
                ("optionalDependencies", true),
            ] {
                if let Some(map) = importer
                    .get(section)
                    .and_then(serde_yaml_ng::Value::as_mapping)
                {
                    for (k, v) in map {
                        let Some(name) = k.as_str() else { continue };
                        let raw_ver = v
                            .as_str()
                            .or_else(|| v.get("version").and_then(serde_yaml_ng::Value::as_str));
                        let Some(ver) = raw_ver else { continue };
                        if ver.starts_with("link:")
                            || ver.starts_with("workspace:")
                            || ver.starts_with("file:")
                        {
                            let is_file = ver.starts_with("file:");
                            if let Some(target_dir) =
                                resolve_pnpm_local_target(&canonical_project, importer_rel, ver)
                            {
                                locals
                                    .entry(name.to_owned())
                                    .or_default()
                                    .insert(target_dir.clone());
                                // For pnpm `file:` installs (hard-linked/copied into `.pnpm/`),
                                // bind `(name, version)` to its exact declared lockfile-relative
                                // source directory (never into `allowed_registry_pkgs`).
                                if is_file {
                                    if let Some((Some(pkg_n), pkg_v)) =
                                        read_installed_pkg_name_version_inside(
                                            &[canonical_project.as_path()],
                                            &target_dir.join("package.json"),
                                        )
                                    {
                                        if pkg_n == name {
                                            file_sources
                                                .entry((name.to_owned(), pkg_v))
                                                .or_default()
                                                .insert(target_dir.clone());
                                        }
                                    }
                                }
                                if record_direct {
                                    direct_locals.push(PnpmDirectLocal {
                                        name: name.to_owned(),
                                        target_dir,
                                        is_file,
                                        is_optional,
                                    });
                                }
                            } else if record_direct {
                                if is_optional {
                                    unresolvable_optional_locals.insert(name.to_owned());
                                } else {
                                    unresolvable_required_local = true;
                                }
                            }
                            continue;
                        }
                        let clean_ver = ver.split('(').next().unwrap_or(ver);
                        if !clean_ver.is_empty() {
                            allowed_reg.insert((name.to_owned(), clean_ver.to_owned()));
                            if record_direct && !is_optional {
                                direct.push((name.to_owned(), clean_ver.to_owned()));
                            }
                        }
                    }
                }
            }
        };
    if let Some(importers) = lock
        .get("importers")
        .and_then(serde_yaml_ng::Value::as_mapping)
    {
        for (imp_key, imp_val) in importers {
            let Some(imp_rel) = imp_key.as_str() else {
                return false;
            };
            let is_root = imp_rel == ".";
            collect_importer_deps(
                imp_rel,
                imp_val,
                is_root,
                &mut direct_deps,
                &mut root_direct_locals,
                &mut allowed_registry_pkgs,
                &mut allowed_locals,
                &mut allowed_file_sources,
            );
        }
    } else {
        collect_importer_deps(
            ".",
            &lock,
            true,
            &mut direct_deps,
            &mut root_direct_locals,
            &mut allowed_registry_pkgs,
            &mut allowed_locals,
            &mut allowed_file_sources,
        );
    }
    if unresolvable_required_local {
        return false;
    }
    // Fail closed whenever the lockfile declares BOTH a registry package AND a local `file:`
    // package with the exact same `(name, version)`: safely fall back to a fresh install rather
    // than guessing registry vs `file:` from `.pnpm/<store_key>` naming heuristics.
    if allowed_file_sources
        .keys()
        .any(|pkg| allowed_registry_pkgs.contains(pkg))
    {
        return false;
    }

    // Always scan on-disk `node_modules/`, `.pnpm/`, and nested `<pkg>/node_modules/` even when
    // the lockfile declares zero packages, rejecting any unexpected extra package on disk!
    let Some((installed, matched_locals)) =
        scan_pnpm_installed_packages(&canonical_nm, &allowed_locals)
    else {
        return false;
    };
    for (pkg, inst_dirs) in &installed {
        if allowed_registry_pkgs.contains(pkg) {
            // Pure registry `(name, version)` (guaranteed disjoint from `allowed_file_sources`).
            continue;
        }
        let Some(expected_sources) = allowed_file_sources.get(pkg) else {
            return false;
        };
        // Pure local `file:` `(name, version)`: every installed copy MUST match the exact file set
        // and SHA-256 contents of one of its declared source dirs.
        for inst_dir in inst_dirs {
            let matches_source = expected_sources
                .iter()
                .any(|src| installed_dir_matches_local_source(inst_dir, src));
            if !matches_source {
                return false;
            }
        }
    }
    // 1-to-1 distinct matching: each installed package directory (or direct local link) can
    // satisfy at most ONE required `file:` source (so two byte-identical `file:` sources at
    // distinct paths require two distinct installed copies).
    let mut consumed_installed_dirs: HashSet<PathBuf> = HashSet::new();
    let mut consumed_local_links: HashSet<(String, PathBuf)> = HashSet::new();
    for (name, ver, target_dir) in &required_file_sources {
        let link_key = (name.clone(), target_dir.clone());
        if matched_locals.contains(&link_key) && consumed_local_links.insert(link_key) {
            continue;
        }
        let matched_copy = installed
            .get(&(name.clone(), ver.clone()))
            .and_then(|dirs| {
                dirs.iter().find(|inst_dir| {
                    !consumed_installed_dirs.contains(*inst_dir)
                        && installed_dir_matches_local_source(inst_dir, target_dir)
                })
            })
            .cloned();
        let Some(claimed_dir) = matched_copy else {
            return false;
        };
        consumed_installed_dirs.insert(claimed_dir);
    }
    for (name, ver) in &expected_registry_pkgs {
        if !installed.contains_key(&(name.clone(), ver.clone())) {
            return false;
        }
    }
    for (name, ver) in &direct_deps {
        let direct_pkg_json = canonical_nm.join(name).join("package.json");
        let actual = read_installed_pkg_version_inside(&canonical_nm, &direct_pkg_json);
        if actual.as_deref() != Some(ver.as_str()) {
            return false;
        }
    }
    // Any unresolvable root optional local dep must not be present on disk.
    for name in &unresolvable_optional_locals {
        if std::fs::symlink_metadata(canonical_nm.join(name)).is_ok() {
            return false;
        }
    }
    // Every root direct `link:` / `file:` dependency (required, or optional when present on disk)
    // MUST match the root importer's OWN declared target (exact canonical target for `link:`, or
    // either exact canonical target or byte-for-byte matching copy inside `canonical_nm` for pnpm
    // `file:` installs).
    for local in &root_direct_locals {
        let direct_path = canonical_nm.join(&local.name);
        match std::fs::symlink_metadata(&direct_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !local.is_optional {
                    return false;
                }
            }
            Err(_) => return false,
            Ok(_) => {
                let Ok(resolved) = tamma_core::paths::canonicalize(&direct_path) else {
                    return false;
                };
                if resolved == local.target_dir {
                    continue;
                }
                if local.is_file && resolved.starts_with(&canonical_nm) {
                    let Some((Some(exp_name), exp_ver)) = read_installed_pkg_name_version_inside(
                        &[canonical_project.as_path()],
                        &local.target_dir.join("package.json"),
                    ) else {
                        return false;
                    };
                    let Some((Some(act_name), act_ver)) = read_installed_pkg_name_version_inside(
                        &[canonical_nm.as_path()],
                        &direct_path.join("package.json"),
                    ) else {
                        return false;
                    };
                    if exp_name == local.name
                        && act_name == local.name
                        && act_ver == exp_ver
                        && installed_dir_matches_local_source(&resolved, &local.target_dir)
                    {
                        continue;
                    }
                }
                return false;
            }
        }
    }

    !lockfile_newer_than_marker(project_root, lockfile_rel, "node_modules/.modules.yaml")
}

fn verify_yarn_classic_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    let Some(lock_bytes) = read_contained_file(project_root, lockfile_rel, MAX_LOCKFILE_BYTES)
    else {
        return false;
    };
    let Some(marker_bytes) = read_contained_file(
        project_root,
        "node_modules/.yarn-integrity",
        MAX_LOCKFILE_BYTES,
    ) else {
        return false;
    };
    let Ok(marker) = serde_json::from_slice::<serde_json::Value>(&marker_bytes) else {
        return false;
    };
    let lock_text = String::from_utf8_lossy(&lock_bytes);
    if let Some(entries) = marker
        .get("lockfileEntries")
        .and_then(serde_json::Value::as_object)
    {
        for resolved in entries.values().filter_map(serde_json::Value::as_str) {
            if !resolved.is_empty() && !lock_text.contains(resolved) {
                return false;
            }
        }
    }
    !lockfile_newer_than_marker(project_root, lockfile_rel, "node_modules/.yarn-integrity")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GzipValidation {
    Valid,
    InvalidGzip,
    BudgetExceeded,
}

fn verify_yarn_berry_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    let Some(bytes) =
        read_contained_file(project_root, ".yarn/install-state.gz", MAX_LOCKFILE_BYTES)
    else {
        return false;
    };
    if validate_non_empty_gzip(&bytes, MAX_YARN_INSTALL_STATE_DECOMPRESSED_BYTES)
        != GzipValidation::Valid
    {
        return false;
    }
    !lockfile_newer_than_marker(project_root, lockfile_rel, ".yarn/install-state.gz")
}

/// Validates that `bytes` is a complete, well-formed gzip stream (header, deflate payload,
/// CRC32/ISIZE trailer, and no trailing non-gzip garbage) whose decompressed payload is
/// non-empty and within `max_decompressed_bytes`.
fn validate_non_empty_gzip(bytes: &[u8], max_decompressed_bytes: u64) -> GzipValidation {
    use std::io::Read;

    if bytes.len() < 2 || bytes[0] != 0x1f || bytes[1] != 0x8b {
        return GzipValidation::InvalidGzip;
    }
    let mut decoder = flate2::read::MultiGzDecoder::new(bytes);
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        match decoder.read(&mut buf) {
            Ok(0) => {
                return if total > 0 {
                    GzipValidation::Valid
                } else {
                    GzipValidation::InvalidGzip
                };
            }
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if total > max_decompressed_bytes {
                    return GzipValidation::BudgetExceeded;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return GzipValidation::InvalidGzip,
        }
    }
}

fn verify_bun_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    let Some(bun_dir) = contained_dir(project_root, "node_modules/.bun") else {
        return false;
    };
    let has_entry = std::fs::read_dir(&bun_dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some();
    if !has_entry {
        return false;
    }
    !lockfile_newer_than_marker(project_root, lockfile_rel, "node_modules/.bun")
}

fn verify_python_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    let Some(lock_bytes) = read_contained_file(project_root, lockfile_rel, MAX_LOCKFILE_BYTES)
    else {
        return false;
    };
    let Ok(lock) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&lock_bytes)) else {
        return false;
    };
    if parse_pyvenv_runtime(project_root).is_none() {
        return false;
    }
    if lockfile_newer_than_marker(project_root, lockfile_rel, ".venv/pyvenv.cfg") {
        return false;
    }
    let packages: Vec<(&str, &str)> = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    if let Some(src) = p.get("source").and_then(toml::Value::as_table) {
                        if src.contains_key("virtual") || src.contains_key("editable") {
                            return None;
                        }
                    }
                    let name = p.get("name")?.as_str()?;
                    let ver = p.get("version")?.as_str()?;
                    Some((name, ver))
                })
                .collect()
        })
        .unwrap_or_default();
    if packages.is_empty() {
        return true;
    }
    let Some(site_packages) = find_venv_site_packages(project_root) else {
        return false;
    };
    let installed = read_site_packages_versions(&site_packages);
    for (name, ver) in packages {
        let norm = normalize_python_dist_name(name);
        if installed.get(&norm).map(String::as_str) != Some(ver) {
            return false;
        }
    }
    true
}

fn normalize_python_dist_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !prev_sep {
                out.push('-');
                prev_sep = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    out
}

fn find_venv_site_packages(project_root: &Path) -> Option<PathBuf> {
    if let Some(win) = contained_dir(project_root, ".venv/Lib/site-packages") {
        return Some(win);
    }
    let lib = contained_dir(project_root, ".venv/lib")?;
    for entry in std::fs::read_dir(&lib).ok()?.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("python") {
            let rel = format!(".venv/lib/{}/site-packages", name.to_string_lossy());
            if let Some(sp) = contained_dir(project_root, &rel) {
                return Some(sp);
            }
        }
    }
    None
}

fn read_site_packages_versions(site_packages: &Path) -> BTreeMap<String, String> {
    let mut versions = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(site_packages) else {
        return versions;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.ends_with(".dist-info") {
            continue;
        }
        let meta_rel = format!("{name_str}/METADATA");
        let Some(bytes) = read_contained_file(site_packages, &meta_rel, MAX_CONFIG_BYTES) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut pkg_name = None;
        let mut pkg_ver = None;
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            if let Some(v) = line.strip_prefix("Name:") {
                pkg_name = Some(normalize_python_dist_name(v.trim()));
            } else if let Some(v) = line.strip_prefix("Version:") {
                pkg_ver = Some(v.trim().to_owned());
            }
        }
        if let (Some(n), Some(v)) = (pkg_name, pkg_ver) {
            versions.insert(n, v);
        }
    }
    versions
}

fn verify_bundler_install_matches_lockfile(project_root: &Path, lockfile_rel: &str) -> bool {
    if read_contained_file(project_root, ".bundle/config", MAX_CONFIG_BYTES).is_none() {
        return false;
    }
    let Some(vendor_dir) = contained_dir(project_root, "vendor/bundle") else {
        return false;
    };
    let has_entry = std::fs::read_dir(&vendor_dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some();
    if !has_entry {
        return false;
    }
    !lockfile_newer_than_marker(project_root, lockfile_rel, "vendor/bundle")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymlinkWalkResult {
    Clean,
    Invalid,
    TimedOut,
}

/// Checks that no symlink inside `entry_path` escapes `entry_root` (except `.venv/bin/python*`
/// symlinks pointing to a trusted non-project system executable), bounded by `deadline` when set.
fn tree_has_no_escaping_symlinks_bounded(
    canonical_project: &Path,
    entry_path: &Path,
    entry_rel: &str,
    deadline: Option<std::time::Instant>,
) -> SymlinkWalkResult {
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return SymlinkWalkResult::TimedOut;
    }
    let Ok(meta) = std::fs::symlink_metadata(entry_path) else {
        return SymlinkWalkResult::Invalid;
    };
    if meta.file_type().is_symlink() {
        return SymlinkWalkResult::Invalid;
    }
    if !meta.is_dir() {
        return SymlinkWalkResult::Clean;
    }
    let Ok(entry_root) = tamma_core::paths::canonicalize(entry_path) else {
        return SymlinkWalkResult::Invalid;
    };
    let allow_venv_python_links = entry_rel == ".venv";
    let mut stack = vec![entry_root.clone()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return SymlinkWalkResult::TimedOut;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            return SymlinkWalkResult::Invalid;
        };
        for item in read_dir {
            visited += 1;
            if visited > MAX_DEP_VERIFY_ENTRIES {
                return SymlinkWalkResult::Invalid;
            }
            if visited.is_multiple_of(256)
                && deadline.is_some_and(|d| std::time::Instant::now() >= d)
            {
                return SymlinkWalkResult::TimedOut;
            }
            let Ok(item) = item else {
                return SymlinkWalkResult::Invalid;
            };
            let path = item.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else {
                return SymlinkWalkResult::Invalid;
            };
            if m.file_type().is_symlink() {
                if !is_allowed_dep_symlink(
                    canonical_project,
                    &entry_root,
                    &path,
                    allow_venv_python_links,
                ) {
                    return SymlinkWalkResult::Invalid;
                }
            } else if m.is_dir() {
                stack.push(path);
            }
        }
    }
    SymlinkWalkResult::Clean
}

fn check_no_escaping_symlinks_io(
    canonical_root: &Path,
    entry_path: &Path,
    entry_rel: &str,
    deadline: Option<std::time::Instant>,
    invalid_msg: &str,
) -> std::io::Result<()> {
    match tree_has_no_escaping_symlinks_bounded(canonical_root, entry_path, entry_rel, deadline) {
        SymlinkWalkResult::Clean => Ok(()),
        SymlinkWalkResult::TimedOut => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "dependency verification walk exceeded time limit",
        )),
        SymlinkWalkResult::Invalid => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            invalid_msg,
        )),
    }
}

fn is_allowed_venv_python_symlink(
    forbidden_roots: &[&Path],
    entry_root: &Path,
    link_path: &Path,
    target: &Path,
    resolved: &Path,
) -> bool {
    if !target.is_absolute() || resolved.starts_with(entry_root) {
        return false;
    }
    for root in forbidden_roots {
        if resolved.starts_with(root) {
            return false;
        }
    }
    let Ok(rel) = link_path.strip_prefix(entry_root) else {
        return false;
    };
    // Inspect native `Path::components()` directly — never normalize `\` to `/` (on Unix a
    // literal filename like `bin\python3` is a single component, not a child of `bin/`).
    let mut comps = rel.components();
    let (Some(Component::Normal(dir)), Some(Component::Normal(file)), None) =
        (comps.next(), comps.next(), comps.next())
    else {
        return false;
    };
    let valid_bin_dir = {
        #[cfg(windows)]
        {
            dir.to_str()
                .is_some_and(|d| d.eq_ignore_ascii_case("Scripts") || d.eq_ignore_ascii_case("bin"))
        }
        #[cfg(not(windows))]
        {
            dir == "bin"
        }
    };
    if !valid_bin_dir {
        return false;
    }
    let Some(link_name) = file.to_str() else {
        return false;
    };
    if !link_name.to_ascii_lowercase().starts_with("python") {
        return false;
    }
    let Some(target_name) = resolved.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !target_name.to_ascii_lowercase().starts_with("python") {
        return false;
    }
    let Ok(meta) = std::fs::metadata(resolved) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    !resolved
        .parent()
        .is_some_and(tamma_core::tool_path::writable_by_others)
}

fn is_allowed_dep_symlink(
    canonical_project: &Path,
    entry_root: &Path,
    link_path: &Path,
    allow_venv_python_links: bool,
) -> bool {
    let Ok(target) = std::fs::read_link(link_path) else {
        return false;
    };
    let Ok(resolved) = tamma_core::paths::canonicalize(link_path) else {
        // Dangling symlinks inside a dependency tree fail closed.
        return false;
    };
    // Only RELATIVE symlinks whose resolved target stays strictly inside `entry_root` are safe
    // across CoW clones (`cp -c -R -P` / `cp --reflink=always -a`). An absolute symlink pointing
    // into `project_root/node_modules/...` would survive a CoW clone and still point back into
    // the original checkout!
    if !target.is_absolute() && resolved.starts_with(entry_root) {
        return true;
    }
    // Never allow a symlink pointing into the project checkout (including absolute links into `entry_root`).
    if resolved.starts_with(canonical_project) || resolved.starts_with(entry_root) {
        return false;
    }
    // Python `.venv/bin/python*` legitimately symlinks to the host's trusted Python interpreter binary
    // strictly outside `canonical_project`.
    if allow_venv_python_links {
        return is_allowed_venv_python_symlink(
            &[canonical_project],
            entry_root,
            link_path,
            &target,
            &resolved,
        );
    }
    false
}

/// Filesystem copy-on-write clone capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CowSupport {
    /// macOS APFS `clonefile(2)`.
    ApfsClonefile,
    /// Linux btrfs or XFS `FICLONE` reflink.
    Reflink,
    /// Windows ReFS Dev Drive block cloning.
    RefsDevDrive,
    /// Copy-on-write cloning is unavailable between source and destination.
    Unsupported,
}

/// Pluggable filesystem backend for CoW clone vs private copy / sandboxed read-only link
/// fallback (allows tests to fake filesystem capabilities deterministically).
pub trait ShareBackend: Send + Sync + std::fmt::Debug {
    fn probe_cow(&self, src: &Path, dst_parent: &Path) -> CowSupport;
    fn cow_clone(&self, support: CowSupport, src: &Path, dst: &Path) -> std::io::Result<()>;
    fn create_link(&self, src: &Path, dst: &Path) -> std::io::Result<()>;
    /// Isolated private copy used when CoW clone is unavailable and OS write sandboxing is not
    /// active, so child processes can never write back into the original checkout.
    fn private_copy(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
        copy_tree_isolated(src, dst)
    }
    /// Isolated private copy bounded by an optional wall-clock deadline.
    fn private_copy_with_deadline(
        &self,
        src: &Path,
        dst: &Path,
        deadline: Option<std::time::Instant>,
    ) -> std::io::Result<()> {
        match deadline {
            Some(d) => copy_tree_isolated_with_deadline(src, dst, Some(d)),
            None => self.private_copy(src, dst),
        }
    }
}

/// Recursively copies `src` to `dst` into an isolated private tree (regular files are copied by
/// bytes, never hardlinked; internal relative symlinks are preserved; escaping symlinks fail
/// closed unless they are `.venv/bin/python*` pointing to a trusted system runtime outside the
/// parent project directory).
pub fn copy_tree_isolated(src: &Path, dst: &Path) -> std::io::Result<()> {
    copy_tree_isolated_with_deadline(src, dst, None)
}

/// Like [`copy_tree_isolated`], returning `ErrorKind::TimedOut` if `deadline` is reached before
/// the copy completes.
pub fn copy_tree_isolated_with_deadline(
    src: &Path,
    dst: &Path,
    deadline: Option<std::time::Instant>,
) -> std::io::Result<()> {
    let src_root = tamma_core::paths::canonicalize(src)?;
    let forbidden_parent = src_root.parent().map(Path::to_path_buf);
    let allow_venv_python = src_root.file_name().is_some_and(|n| n == ".venv");
    let mut visited = 0usize;
    copy_tree_isolated_inner(
        &src_root,
        forbidden_parent.as_deref(),
        &src_root,
        dst,
        allow_venv_python,
        &mut visited,
        deadline,
    )
}

fn copy_tree_isolated_inner(
    src_root: &Path,
    forbidden_parent: Option<&Path>,
    src: &Path,
    dst: &Path,
    allow_venv_python: bool,
    visited: &mut usize,
    deadline: Option<std::time::Instant>,
) -> std::io::Result<()> {
    *visited += 1;
    if *visited > MAX_DEP_VERIFY_ENTRIES {
        return Err(std::io::Error::other(
            "dependency tree exceeds safe copy entry limit",
        ));
    }
    if let Some(d) = deadline {
        if (*visited == 1 || (*visited).is_multiple_of(64)) && std::time::Instant::now() >= d {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "dependency copy exceeded time limit",
            ));
        }
    }
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        let resolved = tamma_core::paths::canonicalize(src)?;
        let relative_inside_src = !target.is_absolute() && resolved.starts_with(src_root);
        let allowed_python = allow_venv_python && {
            let mut forbidden: Vec<&Path> = vec![src_root];
            if let Some(parent) = forbidden_parent {
                forbidden.push(parent);
            }
            is_allowed_venv_python_symlink(&forbidden, src_root, src, &target, &resolved)
        };
        if !relative_inside_src && !allowed_python {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to copy absolute or escaping symlink in dependency tree",
            ));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, dst)?;
        }
        #[cfg(windows)]
        {
            if resolved.is_dir() {
                std::os::windows::fs::symlink_dir(&target, dst)?;
            } else {
                std::os::windows::fs::symlink_file(&target, dst)?;
            }
        }
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree_isolated_inner(
                src_root,
                forbidden_parent,
                &entry.path(),
                &dst.join(entry.file_name()),
                allow_venv_python,
                visited,
                deadline,
            )?;
        }
        return Ok(());
    }
    if meta.is_file() {
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "unsupported special file in dependency tree",
    ))
}

/// Real OS copy-on-write / symlink backend (zero unsafe code).
#[derive(Debug, Default)]
pub struct SystemShareBackend;

impl ShareBackend for SystemShareBackend {
    fn probe_cow(&self, src: &Path, dst_parent: &Path) -> CowSupport {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt as _;
            let (Ok(sm), Ok(dm)) = (std::fs::metadata(src), std::fs::metadata(dst_parent)) else {
                return CowSupport::Unsupported;
            };
            if sm.dev() != dm.dev() {
                return CowSupport::Unsupported;
            }
            let (Ok(sfs), Ok(dfs)) = (
                nix::sys::statfs::statfs(src),
                nix::sys::statfs::statfs(dst_parent),
            ) else {
                return CowSupport::Unsupported;
            };
            if sfs.filesystem_type_name() == "apfs" && dfs.filesystem_type_name() == "apfs" {
                return CowSupport::ApfsClonefile;
            }
            CowSupport::Unsupported
        }
        #[cfg(target_os = "linux")]
        {
            use nix::sys::statfs::{statfs, FsType, BTRFS_SUPER_MAGIC};
            // nix has no `XFS_SUPER_MAGIC` on musl (the static `tamma-shell-reader` build), and
            // `FsType`'s inner type differs by libc: compare the magic number as a `u64`.
            const XFS_MAGIC: u64 = 0x5846_5342;
            #[allow(clippy::unnecessary_cast)]
            let is_xfs = |t: FsType| t.0 as u64 == XFS_MAGIC;
            use std::os::unix::fs::MetadataExt as _;
            let (Ok(sm), Ok(dm)) = (std::fs::metadata(src), std::fs::metadata(dst_parent)) else {
                return CowSupport::Unsupported;
            };
            if sm.dev() != dm.dev() {
                return CowSupport::Unsupported;
            }
            let (Ok(sfs), Ok(dfs)) = (statfs(src), statfs(dst_parent)) else {
                return CowSupport::Unsupported;
            };
            let ok = |t: FsType| t == BTRFS_SUPER_MAGIC || is_xfs(t);
            if ok(sfs.filesystem_type()) && ok(dfs.filesystem_type()) {
                return CowSupport::Reflink;
            }
            CowSupport::Unsupported
        }
        #[cfg(windows)]
        {
            let _ = (src, dst_parent);
            // ReFS Dev Drive block-cloning detection: check volume root filesystem via fsutil.
            if windows_same_refs_volume(src, dst_parent) {
                CowSupport::RefsDevDrive
            } else {
                CowSupport::Unsupported
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _ = (src, dst_parent);
            CowSupport::Unsupported
        }
    }

    fn cow_clone(&self, support: CowSupport, src: &Path, dst: &Path) -> std::io::Result<()> {
        match support {
            CowSupport::ApfsClonefile => {
                // `/bin/cp -c -R -P` uses `clonefile(2)` on APFS and preserves internal symlinks.
                // `probe_cow` has already confirmed both paths share the same APFS volume.
                let status = Cmd::new("/bin/cp")
                    .args(["-c", "-R", "-P", "--"])
                    .arg(src)
                    .arg(dst)
                    .env_clear()
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(std::io::Error::other("APFS clonefile failed"))
                }
            }
            CowSupport::Reflink => {
                let cp = if Path::new("/bin/cp").is_file() {
                    "/bin/cp"
                } else {
                    "/usr/bin/cp"
                };
                let status = Cmd::new(cp)
                    .args(["--reflink=always", "-a", "--"])
                    .arg(src)
                    .arg(dst)
                    .env_clear()
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(std::io::Error::other("reflink clone failed"))
                }
            }
            CowSupport::RefsDevDrive => {
                // Fall back to read-only link unless native ReFS block clone succeeds.
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "ReFS block clone requires native FSCTL_DUPLICATE_EXTENTS_TO_FILE",
                ))
            }
            CowSupport::Unsupported => Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "copy-on-write clone unsupported",
            )),
        }
    }

    fn create_link(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src, dst)
        }
        #[cfg(windows)]
        {
            if src.is_dir() {
                // Prefer an unprivileged NTFS directory junction on Windows; fall back to
                // `symlink_dir` when a junction cannot be created (e.g. non-local/UNC target).
                if junction::create(src, dst).is_ok() {
                    return Ok(());
                }
                std::os::windows::fs::symlink_dir(src, dst)
            } else {
                std::os::windows::fs::symlink_file(src, dst)
            }
        }
    }
}

#[cfg(windows)]
fn windows_same_refs_volume(src: &Path, dst_parent: &Path) -> bool {
    let root_of = |p: &Path| -> Option<String> {
        let mut comps = p.components();
        match comps.next()? {
            Component::Prefix(pre) => Some(format!("{}\\", pre.as_os_str().to_string_lossy())),
            _ => None,
        }
    };
    let (Some(a), Some(b)) = (root_of(src), root_of(dst_parent)) else {
        return false;
    };
    if !a.eq_ignore_ascii_case(&b) {
        return false;
    }
    let out = Cmd::new("fsutil")
        .args(["fsinfo", "volumeinfo", &a])
        .env_clear()
        .stdin(Stdio::null())
        .output();
    out.is_ok_and(|o| {
        o.status.success() && String::from_utf8_lossy(&o.stdout).contains("File System Name : ReFS")
    })
}

fn split_safe_rel_components(rel: &str) -> std::io::Result<Vec<OsString>> {
    let rel_path = Path::new(rel);
    if rel.is_empty() || rel_path.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsafe dependency entry path",
        ));
    }
    let mut parts: Vec<OsString> = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(name) => {
                if name.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "refusing .git path component",
                    ));
                }
                parts.push(name.to_os_string());
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "unsafe dependency entry path",
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty dependency entry path",
        ));
    }
    Ok(parts)
}

#[cfg(unix)]
fn nix_to_io(err: nix::errno::Errno) -> std::io::Error {
    use nix::errno::Errno;
    if matches!(err, Errno::ELOOP | Errno::ENOTDIR) {
        return std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing to traverse symlink or non-directory ancestor ({err})"),
        );
    }
    std::io::Error::from_raw_os_error(err as i32)
}

#[cfg(unix)]
fn remove_dir_fd_no_follow(
    parent_fd: std::os::fd::RawFd,
    name: &std::ffi::CStr,
) -> std::io::Result<()> {
    use nix::dir::Dir;
    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag};
    use nix::sys::stat::{fchmod, fchmodat, fstatat, FchmodatFlags, Mode, SFlag};
    use nix::unistd::{unlinkat, UnlinkatFlags};
    use std::os::fd::AsRawFd as _;

    let open_flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut dir = match Dir::openat(Some(parent_fd), name, open_flags, Mode::empty()) {
        Ok(d) => d,
        Err(Errno::EACCES) => {
            let _ = fchmodat(
                Some(parent_fd),
                name,
                Mode::from_bits_truncate(0o700),
                FchmodatFlags::NoFollowSymlink,
            );
            Dir::openat(Some(parent_fd), name, open_flags, Mode::empty()).map_err(nix_to_io)?
        }
        Err(e) => return Err(nix_to_io(e)),
    };
    let dir_fd = dir.as_raw_fd();
    let _ = fchmod(dir_fd, Mode::from_bits_truncate(0o700));

    let mut names: Vec<std::ffi::CString> = Vec::new();
    for entry in dir.iter() {
        let entry = entry.map_err(nix_to_io)?;
        let raw = entry.file_name();
        if raw.to_bytes() == b"." || raw.to_bytes() == b".." {
            continue;
        }
        names.push(raw.to_owned());
    }

    for child_name in &names {
        let st = match fstatat(
            Some(dir_fd),
            child_name.as_c_str(),
            AtFlags::AT_SYMLINK_NOFOLLOW,
        ) {
            Ok(st) => st,
            Err(Errno::ENOENT) => continue,
            Err(e) => return Err(nix_to_io(e)),
        };
        let ftype = SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT;
        if ftype == SFlag::S_IFDIR {
            remove_dir_fd_no_follow(dir_fd, child_name.as_c_str())?;
        } else {
            unlinkat(
                Some(dir_fd),
                child_name.as_c_str(),
                UnlinkatFlags::NoRemoveDir,
            )
            .map_err(nix_to_io)?;
        }
    }
    drop(dir);
    unlinkat(Some(parent_fd), name, UnlinkatFlags::RemoveDir).map_err(nix_to_io)
}

#[cfg(unix)]
fn remove_worktree_dep_entry_unix(canonical_wt: &Path, parts: &[OsString]) -> std::io::Result<()> {
    use nix::dir::Dir;
    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag};
    use nix::sys::stat::{fstatat, Mode, SFlag};
    use nix::unistd::{unlinkat, UnlinkatFlags};
    use std::ffi::CString;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;

    let open_flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut cur_dir = Dir::open(canonical_wt, open_flags, Mode::empty()).map_err(nix_to_io)?;
    for ancestor in &parts[..parts.len() - 1] {
        let cname = CString::new(ancestor.as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL in path")
        })?;
        match Dir::openat(
            Some(cur_dir.as_raw_fd()),
            cname.as_c_str(),
            open_flags,
            Mode::empty(),
        ) {
            Ok(next) => cur_dir = next,
            Err(Errno::ENOENT) => return Ok(()),
            Err(e) => return Err(nix_to_io(e)),
        }
    }

    let leaf = CString::new(parts[parts.len() - 1].as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "interior NUL in path")
    })?;
    let parent_fd = cur_dir.as_raw_fd();
    let st = match fstatat(
        Some(parent_fd),
        leaf.as_c_str(),
        AtFlags::AT_SYMLINK_NOFOLLOW,
    ) {
        Ok(st) => st,
        Err(Errno::ENOENT) => return Ok(()),
        Err(e) => return Err(nix_to_io(e)),
    };
    let ftype = SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT;
    if ftype == SFlag::S_IFDIR {
        remove_dir_fd_no_follow(parent_fd, leaf.as_c_str())?;
    } else {
        unlinkat(Some(parent_fd), leaf.as_c_str(), UnlinkatFlags::NoRemoveDir)
            .map_err(nix_to_io)?;
    }
    Ok(())
}

/// Removes a previously created cloned or linked dependency entry inside `worktree_path`.
/// On Unix, uses directory-descriptor-anchored `openat(..., O_NOFOLLOW | O_DIRECTORY)` + `fstatat`
/// + `unlinkat` so concurrent ancestor swaps cannot redirect removal outside the worktree.
pub fn remove_worktree_dep_entry(worktree_path: &Path, rel: &str) -> std::io::Result<()> {
    let canonical_wt = tamma_core::paths::canonicalize(worktree_path)?;
    let parts = split_safe_rel_components(rel)?;
    #[cfg(unix)]
    {
        remove_worktree_dep_entry_unix(&canonical_wt, &parts)
    }
    #[cfg(not(unix))]
    {
        let _ = parts;
        remove_worktree_dep_entry_non_unix(&canonical_wt, rel)
    }
}

#[cfg(not(unix))]
fn remove_worktree_dep_entry_non_unix(canonical_wt: &Path, rel: &str) -> std::io::Result<()> {
    let Some(target) = resolve_contained_path_no_follow(canonical_wt, rel)? else {
        return Ok(());
    };
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory")
    })?;
    let real_parent = tamma_core::paths::canonicalize(parent)?;
    if real_parent != parent || !real_parent.starts_with(canonical_wt) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to remove entry through escaping ancestor",
        ));
    }
    if meta.file_type().is_symlink() {
        if std::fs::remove_dir(&target).is_err() {
            std::fs::remove_file(&target)?;
        }
    } else if meta.is_dir() {
        let real = tamma_core::paths::canonicalize(&target)?;
        if real != target || !real.starts_with(canonical_wt) || real == canonical_wt {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to delete directory outside worktree",
            ));
        }
        remove_dir_tree_no_follow(canonical_wt, &real)?;
    } else {
        std::fs::remove_file(&target)?;
    }
    Ok(())
}

/// Recursively removes a real directory inside `canonical_root` without following any symlinks.
#[cfg(not(unix))]
fn remove_dir_tree_no_follow(canonical_root: &Path, dir: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "expected real directory during removal",
        ));
    }
    let real = tamma_core::paths::canonicalize(dir)?;
    if real != dir || !real.starts_with(canonical_root) || real == canonical_root {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to remove directory outside worktree",
        ));
    }
    for entry in std::fs::read_dir(&real)? {
        let entry = entry?;
        let path = entry.path();
        let m = std::fs::symlink_metadata(&path)?;
        if m.file_type().is_symlink() {
            if std::fs::remove_dir(&path).is_err() {
                std::fs::remove_file(&path)?;
            }
        } else if m.is_dir() {
            remove_dir_tree_no_follow(canonical_root, &path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    std::fs::remove_dir(&real)
}

/// Executes [`SharePlan`]: attempts CoW clone first; if unsupported or failing:
/// - when `sandbox_write_confined` is true (verified OS write sandbox prevents writes to the
///   original checkout), falls back to read-only links (`DepsMode::Linked`);
/// - when `sandbox_write_confined` is false (unsandboxed child processes), NEVER creates writable
///   symlinks into the original checkout and instead creates an isolated private copy
///   (`DepsMode::Cloned`).
///
/// Validates all source and destination ancestors without following symlinks and aborts on any
/// cleanup error. Logs `deps.share` at level 10 with no paths or package names.
pub fn execute_share(
    plan: &SharePlan,
    worktree_path: &Path,
    backend: &dyn ShareBackend,
    sandbox_write_confined: bool,
) -> std::io::Result<DepsRecord> {
    execute_share_bounded(plan, worktree_path, backend, sandbox_write_confined, None)
}

/// Like [`execute_share`], bounding any non-CoW private copy fallback to `copy_deadline`.
pub fn execute_share_bounded(
    plan: &SharePlan,
    worktree_path: &Path,
    backend: &dyn ShareBackend,
    sandbox_write_confined: bool,
    copy_deadline: Option<std::time::Duration>,
) -> std::io::Result<DepsRecord> {
    let share_deadline = copy_deadline.map(|d| std::time::Instant::now() + d);
    let canonical_wt = tamma_core::paths::canonicalize(worktree_path)?;
    let canonical_project = tamma_core::paths::canonicalize(&plan.project_root)?;
    let mut created: Vec<String> = Vec::new();
    let mut to_provision: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    for rel in &plan.dep_entries {
        // Validate destination ancestors strictly inside `canonical_wt` without following symlinks.
        let dst = create_contained_path_no_follow(&canonical_wt, rel)?;
        // Never overwrite a file or folder already present in the worktree (e.g. git-tracked).
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        // Validate source ancestors strictly inside `canonical_project` without following symlinks.
        let src = resolve_contained_path_no_follow(&canonical_project, rel)?.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing dependency source")
        })?;
        let src_meta = std::fs::symlink_metadata(&src)?;
        if src_meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "dependency source is a symlink",
            ));
        }
        let real_src = tamma_core::paths::canonicalize(&src)?;
        if real_src != src || !real_src.starts_with(&canonical_project) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "dependency source escapes project root",
            ));
        }
        // Reject any absolute or escaping symlink inside the source tree before cloning/copying.
        check_no_escaping_symlinks_io(
            &canonical_project,
            &real_src,
            rel,
            share_deadline,
            "dependency source contains absolute or escaping symlink",
        )?;
        to_provision.push((rel.clone(), real_src, dst));
    }

    // 1. Try copy-on-write clone for every entry.
    let mut cloned_ok = !to_provision.is_empty();
    for (rel, src, dst) in &to_provision {
        let dst_parent = dst.parent().unwrap_or(&canonical_wt);
        let support = backend.probe_cow(src, dst_parent);
        if support == CowSupport::Unsupported {
            cloned_ok = false;
            break;
        }
        match backend.cow_clone(support, src, dst) {
            Ok(()) => {
                // Re-verify the cloned tree holds no absolute or escaping symlinks pointing back
                // into `canonical_project` (closes TOCTOU window during clone).
                let post_check = check_no_escaping_symlinks_io(
                    &canonical_project,
                    dst,
                    rel,
                    share_deadline,
                    "cloned dependency tree contains absolute or escaping symlink",
                )
                .and_then(|()| {
                    check_no_escaping_symlinks_io(
                        &canonical_wt,
                        dst,
                        rel,
                        share_deadline,
                        "cloned dependency tree contains absolute or escaping symlink",
                    )
                });
                if let Err(err) = post_check {
                    remove_worktree_dep_entry(&canonical_wt, rel)?;
                    for r in created.drain(..) {
                        remove_worktree_dep_entry(&canonical_wt, &r)?;
                    }
                    return Err(err);
                }
                created.push(rel.clone());
            }
            Err(_) => {
                // Fail closed if partial clone cleanup fails.
                remove_worktree_dep_entry(&canonical_wt, rel)?;
                cloned_ok = false;
                break;
            }
        }
    }

    if cloned_ok {
        let dep_bin_pins = compute_dep_bin_pins(&canonical_wt);
        tracing::info!(
            target: "tamma::deps",
            action_id = DepsAction::Share.action_id(),
            level = DepsAction::Share.level(),
            deps = DepsMode::Cloned.as_str(),
            ecosystem = plan.ecosystem.as_str(),
            outcome = DepsOutcome::Ready.as_str(),
            "worktree dependencies shared"
        );
        return Ok(DepsRecord {
            mode: DepsMode::Cloned,
            ecosystem: plan.ecosystem,
            outcome: DepsOutcome::Ready,
            action_id: Some(DepsAction::Share.action_id().to_owned()),
            action_level: Some(DepsAction::Share.level()),
            script_packages: 0,
            project_config_escalation: false,
            lockfile_rel: plan.lockfile_rel.clone(),
            lockfile_sha256: plan.lockfile_sha256.clone(),
            inputs_sha256: Some(plan.inputs_sha256.clone()),
            plan_digest: None,
            planned_argv: Vec::new(),
            dep_entries: created,
            project_root: Some(canonical_project),
            linked_targets: Vec::new(),
            dep_bin_pins,
            pending_reason: None,
            install_gen: None,
            ..DepsRecord::default()
        });
    }

    // Clean up any partial clones before fallback; abort on any cleanup failure.
    for rel in created.drain(..) {
        remove_worktree_dep_entry(&canonical_wt, &rel)?;
    }

    // 2. Fallback when CoW clone is unavailable:
    //    - Unsandboxed (`!sandbox_write_confined`): isolated private copy (`DepsMode::Cloned`) so
    //      child processes can NEVER write through symlinks into the original checkout.
    //    - Sandboxed (`sandbox_write_confined`): read-only links (`DepsMode::Linked`).
    if !sandbox_write_confined {
        let deadline = share_deadline;
        for (rel, src, dst) in &to_provision {
            let copy_res = backend
                .private_copy_with_deadline(src, dst, deadline)
                .and_then(|()| {
                    // Re-verify the copied tree holds no absolute or escaping symlinks pointing back
                    // into `canonical_project` (closes TOCTOU window during copy and catches unsafe
                    // symlinks produced by any custom backend).
                    check_no_escaping_symlinks_io(
                        &canonical_project,
                        dst,
                        rel,
                        deadline,
                        "copied dependency tree contains absolute or escaping symlink",
                    )?;
                    check_no_escaping_symlinks_io(
                        &canonical_wt,
                        dst,
                        rel,
                        deadline,
                        "copied dependency tree contains absolute or escaping symlink",
                    )
                });
            if let Err(copy_err) = copy_res {
                let mut cleanup_err = remove_worktree_dep_entry(&canonical_wt, rel).err();
                for r in &created {
                    if let Err(ce) = remove_worktree_dep_entry(&canonical_wt, r) {
                        cleanup_err.get_or_insert(ce);
                    }
                }
                if let Some(ce) = cleanup_err {
                    return Err(std::io::Error::new(
                        ce.kind(),
                        format!("private copy failed ({copy_err}); cleanup failed ({ce})"),
                    ));
                }
                return Err(copy_err);
            }
            created.push(rel.clone());
        }
        let dep_bin_pins = compute_dep_bin_pins(&canonical_wt);
        tracing::info!(
            target: "tamma::deps",
            action_id = DepsAction::Share.action_id(),
            level = DepsAction::Share.level(),
            deps = DepsMode::Cloned.as_str(),
            ecosystem = plan.ecosystem.as_str(),
            outcome = DepsOutcome::Ready.as_str(),
            "worktree dependencies shared"
        );
        return Ok(DepsRecord {
            mode: DepsMode::Cloned,
            ecosystem: plan.ecosystem,
            outcome: DepsOutcome::Ready,
            action_id: Some(DepsAction::Share.action_id().to_owned()),
            action_level: Some(DepsAction::Share.level()),
            script_packages: 0,
            project_config_escalation: false,
            lockfile_rel: plan.lockfile_rel.clone(),
            lockfile_sha256: plan.lockfile_sha256.clone(),
            inputs_sha256: Some(plan.inputs_sha256.clone()),
            plan_digest: None,
            planned_argv: Vec::new(),
            dep_entries: created,
            project_root: Some(canonical_project),
            linked_targets: Vec::new(),
            dep_bin_pins,
            pending_reason: None,
            install_gen: None,
            ..DepsRecord::default()
        });
    }

    let mut linked_targets = Vec::new();
    for (rel, src, dst) in &to_provision {
        if let Err(e) = backend.create_link(src, dst) {
            for r in &created {
                remove_worktree_dep_entry(&canonical_wt, r)?;
            }
            return Err(e);
        }
        created.push(rel.clone());
        linked_targets.push(src.clone());
    }
    let dep_bin_pins = compute_dep_bin_pins(&canonical_wt);

    tracing::info!(
        target: "tamma::deps",
        action_id = DepsAction::Share.action_id(),
        level = DepsAction::Share.level(),
        deps = DepsMode::Linked.as_str(),
        ecosystem = plan.ecosystem.as_str(),
        outcome = DepsOutcome::Ready.as_str(),
        "worktree dependencies shared"
    );

    Ok(DepsRecord {
        mode: DepsMode::Linked,
        ecosystem: plan.ecosystem,
        outcome: DepsOutcome::Ready,
        action_id: Some(DepsAction::Share.action_id().to_owned()),
        action_level: Some(DepsAction::Share.level()),
        script_packages: 0,
        project_config_escalation: false,
        lockfile_rel: plan.lockfile_rel.clone(),
        lockfile_sha256: plan.lockfile_sha256.clone(),
        inputs_sha256: Some(plan.inputs_sha256.clone()),
        plan_digest: None,
        planned_argv: Vec::new(),
        dep_entries: created,
        project_root: Some(canonical_project),
        linked_targets,
        dep_bin_pins,
        pending_reason: None,
        install_gen: None,
        ..DepsRecord::default()
    })
}

/// Computes SHA-256 hashes of dependency binaries (`node_modules/.bin/*`, `.venv/bin/*`,
/// `.venv/Scripts/*`, `vendor/bundle/bin/*`, `vendor/bundle/ruby/*/bin/*`) inside `worktree_path`.
/// Used to detect post-provisioning tampering before allowing a dep binary under `test.run` (30).
pub fn compute_dep_bin_pins(worktree_path: &Path) -> BTreeMap<String, String> {
    let mut pins = BTreeMap::new();
    let Ok(canonical_wt) = tamma_core::paths::canonicalize(worktree_path) else {
        return pins;
    };
    let mut bin_dirs = vec![
        "node_modules/.bin".to_owned(),
        ".venv/bin".to_owned(),
        ".venv/Scripts".to_owned(),
        "vendor/bundle/bin".to_owned(),
    ];
    let ruby_dir = canonical_wt.join("vendor/bundle/ruby");
    if let Ok(entries) = std::fs::read_dir(&ruby_dir) {
        for e in entries.flatten() {
            let name = e.file_name();
            bin_dirs.push(format!("vendor/bundle/ruby/{}/bin", name.to_string_lossy()));
        }
    }
    for rel_dir in bin_dirs {
        let dir_path = canonical_wt.join(&rel_dir);
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.is_empty() || name_str.contains('/') || name_str.contains('\\') {
                continue;
            }
            let entry_path = entry.path();
            // Hash the target executable's actual bytes (capped at MAX_LOCKFILE_BYTES).
            let Ok(file) = std::fs::File::open(&entry_path) else {
                continue;
            };
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_LOCKFILE_BYTES {
                continue;
            }
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 8192];
            let mut reader = file.take(MAX_LOCKFILE_BYTES);
            let mut ok = true;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => hasher.update(&buf[..n]),
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                let rel_key = format!("{rel_dir}/{name_str}");
                pins.insert(rel_key, hex::encode(hasher.finalize()));
            }
        }
    }
    pins
}

/// Checks whether a project-local config file (`.npmrc`, `.yarnrc`, `.yarnrc.yml`, `bunfig.toml`,
/// `uv.toml`, `pyproject.toml`, `poetry.toml`, `.bundle/config`, `.pnpmfile.*`, `pnpm-workspace.yaml`,
/// `.yarn/plugins`, `.yarn/releases`, `setup.py`, `Gemfile`, etc.) sets a custom registry, hook,
/// plugin, or script setting, which raises `deps.install.locked` (50) to level 85.
pub fn has_project_registry_or_script_config(worktree_path: &Path, ecosystem: Ecosystem) -> bool {
    if ecosystem.always_executes_project_code() {
        return true;
    }
    match ecosystem {
        Ecosystem::Npm
        | Ecosystem::Pnpm
        | Ecosystem::YarnClassic
        | Ecosystem::YarnBerry
        | Ecosystem::Bun => {
            if npmrc_sets_registry_or_scripts(worktree_path) {
                return true;
            }
            if matches!(ecosystem, Ecosystem::YarnClassic | Ecosystem::YarnBerry)
                && (yarnrc_sets_registry_or_scripts(worktree_path)
                    || std::fs::symlink_metadata(worktree_path.join(".yarn/plugins")).is_ok()
                    || std::fs::symlink_metadata(worktree_path.join(".yarn/releases")).is_ok())
            {
                return true;
            }
            if ecosystem == Ecosystem::Pnpm && pnpm_config_sets_hooks_or_registry(worktree_path) {
                return true;
            }
            if ecosystem == Ecosystem::Bun && bunfig_sets_registry_or_scripts(worktree_path) {
                return true;
            }
            false
        }
        Ecosystem::Uv | Ecosystem::Poetry => {
            python_config_sets_registry_or_build(worktree_path, ecosystem)
        }
        Ecosystem::Bundler => true,
        Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => false,
    }
}

fn pnpm_config_sets_hooks_or_registry(root: &Path) -> bool {
    // Any pnpmfile variant (CJS, MJS, JS) executes arbitrary project JavaScript during install.
    for file in [
        ".pnpmfile.cjs",
        ".pnpmfile.mjs",
        "pnpmfile.js",
        "pnpmfile.cjs",
        "pnpmfile.mjs",
    ] {
        if std::fs::symlink_metadata(root.join(file)).is_ok() {
            return true;
        }
    }
    // pnpm v10+ allows hooks, pnpmfile path, built-dep allowlists, configDependencies, and
    // registry/script settings inside `pnpm-workspace.yaml`.
    if std::fs::symlink_metadata(root.join("pnpm-workspace.yaml")).is_ok() {
        let Some(bytes) = read_contained_file(root, "pnpm-workspace.yaml", MAX_CONFIG_BYTES) else {
            return true; // fail closed on symlink or unreadable file
        };
        let Ok(val) = serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(&bytes) else {
            return true; // fail closed on unparseable YAML
        };
        if let Some(map) = val.as_mapping() {
            for (k, _) in map {
                let Some(key) = k.as_str() else {
                    return true;
                };
                let lower = key.to_ascii_lowercase();
                if lower == "registry"
                    || lower.ends_with(":registry")
                    || matches!(
                        lower.as_str(),
                        "pnpmfile"
                            | "ignorepnpmfile"
                            | "ignore-pnpmfile"
                            | "hooks"
                            | "onlybuiltdependencies"
                            | "only-built-dependencies"
                            | "neverbuiltdependencies"
                            | "never-built-dependencies"
                            | "ignoredbuiltdependencies"
                            | "ignored-built-dependencies"
                            | "allowbuilds"
                            | "allow-builds"
                            | "configdependencies"
                            | "config-dependencies"
                            | "patcheddependencies"
                            | "patched-dependencies"
                            | "npmregistryserver"
                            | "scriptshell"
                            | "script-shell"
                            | "enableprepostscripts"
                            | "enable-pre-post-scripts"
                            | "ignorescripts"
                            | "ignore-scripts"
                            | "shell"
                            | "nodeoptions"
                            | "node-options"
                            | "cafile"
                            | "proxy"
                            | "httpsproxy"
                            | "https-proxy"
                    )
                {
                    return true;
                }
            }
        }
    }
    // Also check `package.json` `pnpm` settings that enable builds, hooks, or configDependencies.
    if let Some(pkg) = read_package_json(root) {
        if let Some(pnpm) = pkg.get("pnpm").and_then(serde_json::Value::as_object) {
            for key in [
                "hooks",
                "onlyBuiltDependencies",
                "allowBuilds",
                "configDependencies",
                "patchedDependencies",
            ] {
                if pnpm.contains_key(key) {
                    return true;
                }
            }
        }
    }
    false
}

fn npmrc_sets_registry_or_scripts(root: &Path) -> bool {
    let Some(bytes) = read_contained_file(root, ".npmrc", MAX_CONFIG_BYTES) else {
        // Fail closed if `.npmrc` exists as a symlink or unreadable file.
        return std::fs::symlink_metadata(root.join(".npmrc")).is_ok();
    };
    let text = String::from_utf8_lossy(&bytes);
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, _)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        if key == "registry"
            || key.ends_with(":registry")
            || matches!(
                key.as_str(),
                "script-shell"
                    | "ignore-scripts"
                    | "enable-pre-post-scripts"
                    | "allow-scripts"
                    | "unsafe-perm"
                    | "onload-script"
                    | "npm-path"
                    | "shell"
                    | "node-options"
                    | "pnpmfile"
                    | "ignore-pnpmfile"
                    | "proxy"
                    | "https-proxy"
                    | "cafile"
            )
        {
            return true;
        }
    }
    false
}

fn yarnrc_sets_registry_or_scripts(root: &Path) -> bool {
    // Yarn Classic `.yarnrc`
    if std::fs::symlink_metadata(root.join(".yarnrc")).is_ok() {
        let Some(bytes) = read_contained_file(root, ".yarnrc", MAX_CONFIG_BYTES) else {
            return true;
        };
        let text = String::from_utf8_lossy(&bytes);
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let first = line
                .split(|c: char| c.is_whitespace() || c == ':' || c == '=')
                .next()
                .unwrap_or("")
                .trim_matches('"')
                .to_ascii_lowercase();
            if first == "registry"
                || first.ends_with(":registry")
                || matches!(
                    first.as_str(),
                    "npmregistryserver"
                        | "ignore-scripts"
                        | "script-shell"
                        | "yarn-path"
                        | "plugins"
                        | "proxy"
                        | "https-proxy"
                )
            {
                return true;
            }
        }
    }
    // Yarn Berry `.yarnrc.yml`
    if std::fs::symlink_metadata(root.join(".yarnrc.yml")).is_ok() {
        let Some(bytes) = read_contained_file(root, ".yarnrc.yml", MAX_CONFIG_BYTES) else {
            return true;
        };
        let Ok(val) = serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(&bytes) else {
            return true; // fail closed on unparseable config
        };
        if let Some(map) = val.as_mapping() {
            for (k, _) in map {
                let Some(key) = k.as_str() else { continue };
                let lower = key.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "npmregistryserver"
                        | "npmscopes"
                        | "npmregistries"
                        | "enablescripts"
                        | "yarnpath"
                        | "plugins"
                        | "httpproxy"
                        | "httpsproxy"
                        | "unsafehttpwhitelist"
                ) {
                    return true;
                }
            }
        }
    }
    false
}

fn bunfig_sets_registry_or_scripts(root: &Path) -> bool {
    if std::fs::symlink_metadata(root.join("bunfig.toml")).is_err() {
        return false;
    }
    let Some(bytes) = read_contained_file(root, "bunfig.toml", MAX_CONFIG_BYTES) else {
        return true;
    };
    let Ok(val) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&bytes)) else {
        return true;
    };
    if let Some(install) = val.get("install").and_then(toml::Value::as_table) {
        if install.contains_key("registry")
            || install.contains_key("scopes")
            || install.contains_key("trustedDependencies")
        {
            return true;
        }
    }
    false
}

fn python_config_sets_registry_or_build(root: &Path, ecosystem: Ecosystem) -> bool {
    if std::fs::symlink_metadata(root.join("setup.py")).is_ok() {
        return true;
    }
    if ecosystem == Ecosystem::Poetry
        && (std::fs::symlink_metadata(root.join("build.py")).is_ok()
            || std::fs::symlink_metadata(root.join("setup.cfg")).is_ok())
    {
        return true;
    }
    for rel in ["uv.toml", "poetry.toml"] {
        if std::fs::symlink_metadata(root.join(rel)).is_ok() {
            let Some(bytes) = read_contained_file(root, rel, MAX_CONFIG_BYTES) else {
                return true;
            };
            let Ok(val) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&bytes)) else {
                return true;
            };
            if let Some(tbl) = val.as_table() {
                if tbl.contains_key("index-url")
                    || tbl.contains_key("extra-index-url")
                    || tbl.contains_key("index")
                    || tbl.contains_key("find-links")
                    || tbl.contains_key("repositories")
                {
                    return true;
                }
            }
        }
    }
    if let Some(bytes) = read_contained_file(root, "pyproject.toml", MAX_CONFIG_BYTES) {
        let Ok(val) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&bytes)) else {
            return true;
        };
        if let Some(uv) = val
            .get("tool")
            .and_then(|t| t.get("uv"))
            .and_then(toml::Value::as_table)
        {
            if uv.contains_key("index-url")
                || uv.contains_key("extra-index-url")
                || uv.contains_key("index")
                || uv.contains_key("find-links")
            {
                return true;
            }
        }
        if let Some(poetry) = val
            .get("tool")
            .and_then(|t| t.get("poetry"))
            .and_then(toml::Value::as_table)
        {
            if poetry.contains_key("source") || poetry.contains_key("build") {
                return true;
            }
        }
    } else if std::fs::symlink_metadata(root.join("pyproject.toml")).is_ok() {
        return true;
    }
    false
}

/// Counts how many packages in the lockfile (or manifest) require install scripts or native builds.
/// Returns `None` when a lockfile is malformed so callers fail closed (escalating to level 85).
pub fn count_script_or_build_packages(
    worktree_path: &Path,
    ecosystem: Ecosystem,
    lockfile_rel: &str,
    target_os: &str,
    target_arch: &str,
) -> Option<usize> {
    match ecosystem {
        Ecosystem::Npm => count_npm_install_scripts(worktree_path, lockfile_rel),
        Ecosystem::Pnpm => count_pnpm_requires_build(worktree_path, lockfile_rel),
        Ecosystem::Uv => count_uv_sdists(worktree_path, lockfile_rel, target_os, target_arch),
        Ecosystem::Poetry => {
            count_poetry_sdists(worktree_path, lockfile_rel, target_os, target_arch)
        }
        Ecosystem::YarnClassic | Ecosystem::YarnBerry => count_yarn_built_packages(worktree_path),
        Ecosystem::Bun => count_bun_trusted_dependencies(worktree_path),
        Ecosystem::Bundler => count_bundler_git_or_native(worktree_path, lockfile_rel),
        Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => Some(0),
    }
}

fn count_npm_install_scripts(root: &Path, lockfile_rel: &str) -> Option<usize> {
    let bytes = read_contained_file(root, lockfile_rel, MAX_LOCKFILE_BYTES)?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(packages) = val.get("packages").and_then(serde_json::Value::as_object) {
        let count = packages
            .iter()
            .filter(|(k, v)| {
                !k.is_empty()
                    && v.get("hasInstallScript")
                        .and_then(serde_json::Value::as_bool)
                        == Some(true)
            })
            .count();
        return Some(count);
    }
    if let Some(deps) = val
        .get("dependencies")
        .and_then(serde_json::Value::as_object)
    {
        return Some(count_npm_v1_deps(deps));
    }
    Some(0)
}

fn count_npm_v1_deps(deps: &serde_json::Map<String, serde_json::Value>) -> usize {
    let mut count = 0;
    for v in deps.values() {
        if v.get("hasInstallScript")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            count += 1;
        }
        if let Some(nested) = v.get("dependencies").and_then(serde_json::Value::as_object) {
            count += count_npm_v1_deps(nested);
        }
    }
    count
}

fn count_pnpm_requires_build(root: &Path, lockfile_rel: &str) -> Option<usize> {
    let bytes = read_contained_file(root, lockfile_rel, MAX_LOCKFILE_BYTES)?;
    let val: serde_yaml_ng::Value = serde_yaml_ng::from_slice(&bytes).ok()?;
    let mut seen: HashSet<String> = HashSet::new();
    for section in ["packages", "snapshots"] {
        if let Some(map) = val.get(section).and_then(serde_yaml_ng::Value::as_mapping) {
            for (k, v) in map {
                let requires = v
                    .get("requiresBuild")
                    .and_then(serde_yaml_ng::Value::as_bool)
                    == Some(true);
                if requires {
                    if let Some(name) = k.as_str() {
                        // Normalize snapshots key `pkg@ver(peer)` -> `pkg@ver` to avoid double-counting.
                        let base = name.split('(').next().unwrap_or(name);
                        seen.insert(base.to_owned());
                    }
                }
            }
        }
    }
    Some(seen.len())
}

fn wheel_matches_platform(filename: &str, target_os: &str, target_arch: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    if !lower.ends_with(".whl") {
        return false;
    }
    let stem = lower.trim_end_matches(".whl");
    // Wheel tag ends with `-{py}-{abi}-{platform}`
    let platform = stem.rsplit('-').next().unwrap_or("");
    if platform == "any" {
        return true;
    }
    let os_ok = match target_os {
        "macos" => platform.contains("macosx"),
        "linux" => platform.contains("linux"),
        "windows" => platform.contains("win"),
        _ => false,
    };
    if !os_ok {
        return false;
    }
    match target_arch {
        "aarch64" => {
            platform.contains("arm64")
                || platform.contains("aarch64")
                || platform.contains("universal2")
        }
        "x86_64" => {
            platform.contains("x86_64")
                || platform.contains("amd64")
                || platform.contains("universal2")
        }
        _ => false,
    }
}

fn count_uv_sdists(
    root: &Path,
    lockfile_rel: &str,
    target_os: &str,
    target_arch: &str,
) -> Option<usize> {
    let bytes = read_contained_file(root, lockfile_rel, MAX_LOCKFILE_BYTES)?;
    let val: toml::Value = toml::from_str(&String::from_utf8_lossy(&bytes)).ok()?;
    let Some(packages) = val.get("package").and_then(toml::Value::as_array) else {
        return Some(0);
    };
    let mut count = 0;
    for pkg in packages {
        if let Some(src) = pkg.get("source").and_then(toml::Value::as_table) {
            if src.contains_key("virtual") || src.contains_key("editable") {
                continue;
            }
            if src.contains_key("git") {
                let has_matching_wheel = pkg
                    .get("wheels")
                    .and_then(toml::Value::as_array)
                    .is_some_and(|ws| {
                        ws.iter().any(|w| {
                            w.get("url")
                                .or_else(|| w.get("filename"))
                                .and_then(toml::Value::as_str)
                                .is_some_and(|u| {
                                    let file = u.rsplit('/').next().unwrap_or(u);
                                    wheel_matches_platform(file, target_os, target_arch)
                                })
                        })
                    });
                if !has_matching_wheel {
                    count += 1;
                }
                continue;
            }
        }
        let has_sdist = pkg.get("sdist").is_some();
        if !has_sdist {
            continue;
        }
        let has_matching_wheel = pkg
            .get("wheels")
            .and_then(toml::Value::as_array)
            .is_some_and(|ws| {
                ws.iter().any(|w| {
                    w.get("url")
                        .or_else(|| w.get("filename"))
                        .and_then(toml::Value::as_str)
                        .is_some_and(|u| {
                            let file = u.rsplit('/').next().unwrap_or(u);
                            wheel_matches_platform(file, target_os, target_arch)
                        })
                })
            });
        if !has_matching_wheel {
            count += 1;
        }
    }
    Some(count)
}

fn count_poetry_sdists(
    root: &Path,
    lockfile_rel: &str,
    target_os: &str,
    target_arch: &str,
) -> Option<usize> {
    let bytes = read_contained_file(root, lockfile_rel, MAX_LOCKFILE_BYTES)?;
    let val: toml::Value = toml::from_str(&String::from_utf8_lossy(&bytes)).ok()?;
    let Some(packages) = val.get("package").and_then(toml::Value::as_array) else {
        return Some(0);
    };
    let mut count = 0;
    for pkg in packages {
        // Fail closed: any package missing a `files` array or with an empty `files` array
        // (e.g., git/path/url source dependency or legacy lockfile) may require a source build.
        let Some(files) = pkg.get("files").and_then(toml::Value::as_array) else {
            count += 1;
            continue;
        };
        if files.is_empty() {
            count += 1;
            continue;
        }
        let has_matching_wheel = files.iter().any(|f| {
            f.get("file")
                .and_then(toml::Value::as_str)
                .is_some_and(|name| wheel_matches_platform(name, target_os, target_arch))
        });
        if !has_matching_wheel {
            count += 1;
        }
    }
    Some(count)
}

fn count_yarn_built_packages(root: &Path) -> Option<usize> {
    let Some(pkg) = read_package_json(root) else {
        return Some(0);
    };
    let count = pkg
        .get("dependenciesMeta")
        .and_then(serde_json::Value::as_object)
        .map_or(0, |m| {
            m.values()
                .filter(|v| v.get("built").and_then(serde_json::Value::as_bool) == Some(true))
                .count()
        });
    Some(count)
}

fn count_bun_trusted_dependencies(root: &Path) -> Option<usize> {
    let Some(pkg) = read_package_json(root) else {
        return Some(0);
    };
    Some(
        pkg.get("trustedDependencies")
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len),
    )
}

fn count_bundler_git_or_native(root: &Path, lockfile_rel: &str) -> Option<usize> {
    let bytes = read_contained_file(root, lockfile_rel, MAX_LOCKFILE_BYTES)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut in_git = false;
    let mut count = 0;
    for line in text.lines() {
        if !line.starts_with(' ') && !line.is_empty() {
            in_git = line.trim() == "GIT";
            continue;
        }
        if in_git && line.starts_with("    ") && !line.starts_with("      ") {
            count += 1;
        }
    }
    Some(count)
}

/// Computes a canonical SHA-256 over ALL files that determine how dependencies are planned or
/// installed for `ecosystem`: the lockfile, manifest, and every ecosystem config/hook/plugin file.
/// Returns `None` (fail closed) if a present watched file is a symlink or unreadable.
pub fn compute_inputs_sha256(
    worktree_path: &Path,
    ecosystem: Ecosystem,
    lockfile_rel: Option<&str>,
) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"tamma-deps-inputs/v1\0");
    hasher.update(ecosystem.as_str().as_bytes());
    hasher.update(b"\0");

    let mut files: Vec<&str> = Vec::new();
    if let Some(l) = lockfile_rel {
        files.push(l);
    }
    if let Some(m) = ecosystem.manifest_file() {
        files.push(m);
    }
    match ecosystem {
        Ecosystem::Npm
        | Ecosystem::Pnpm
        | Ecosystem::YarnClassic
        | Ecosystem::YarnBerry
        | Ecosystem::Bun => {
            // In lockless mode, fail closed if any JS lockfile filename appears (including a
            // symlink or non-regular file) so `recheck_deps` drops the shared `node_modules`.
            if lockfile_rel.is_none() && has_any_js_lockfile_entry(worktree_path) {
                return None;
            }
            files.extend_from_slice(&[
                ".npmrc",
                ".yarnrc",
                ".yarnrc.yml",
                ".pnpmfile.cjs",
                ".pnpmfile.mjs",
                "pnpmfile.js",
                "pnpmfile.cjs",
                "pnpmfile.mjs",
                "pnpm-workspace.yaml",
                "bunfig.toml",
            ]);
        }
        Ecosystem::Uv | Ecosystem::Poetry => {
            files.extend_from_slice(&[
                "uv.toml",
                "poetry.toml",
                "setup.py",
                "setup.cfg",
                "build.py",
            ]);
        }
        Ecosystem::Bundler => {
            files.extend_from_slice(&[".bundle/config"]);
        }
        Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => {}
    }
    files.sort_unstable();
    files.dedup();

    for rel in files {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        let full = worktree_path.join(rel);
        match std::fs::symlink_metadata(&full) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                hasher.update(b"ABSENT\0");
            }
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return None; // fail closed on symlinked or non-regular watched input
                }
                let max = if Some(rel) == lockfile_rel {
                    MAX_LOCKFILE_BYTES
                } else {
                    MAX_CONFIG_BYTES
                };
                let bytes = read_contained_file(worktree_path, rel, max)?;
                hasher.update(b"PRESENT:");
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(b":");
                hasher.update(&bytes);
                hasher.update(b"\0");
            }
            Err(_) => return None,
        }
    }

    // For Yarn ecosystems, recursively bind both names AND file contents of `.yarn/plugins` and
    // `.yarn/releases`, failing closed on any symlink or unreadable entry so in-place edits
    // immediately invalidate prior approvals.
    if matches!(ecosystem, Ecosystem::YarnClassic | Ecosystem::YarnBerry) {
        let canonical_wt = tamma_core::paths::canonicalize(worktree_path).ok()?;
        for dir_rel in [".yarn/plugins", ".yarn/releases"] {
            hasher.update(dir_rel.as_bytes());
            hasher.update(b"\0");
            hash_contained_dir_tree(&mut hasher, &canonical_wt, dir_rel)?;
        }
    }

    Some(hex::encode(hasher.finalize()))
}

/// Recursively hashes all directory entries and regular-file contents inside `canonical_root/dir_rel`
/// in deterministic sorted order. Fails closed (`None`) if any ancestor or descendant is a symlink
/// or non-regular/unreadable file.
///
/// On Unix, every directory step and file open is directory-FD anchored with `O_NOFOLLOW` and
/// verified via `fstat` (`S_IFREG`) on the opened descriptor, eliminating symlink-swap races.
#[cfg(unix)]
fn hash_contained_dir_tree(
    hasher: &mut Sha256,
    canonical_root: &Path,
    dir_rel: &str,
) -> Option<()> {
    use nix::dir::Dir;
    use nix::errno::Errno;
    use nix::fcntl::OFlag;
    use nix::sys::stat::Mode;
    use std::ffi::CString;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;

    let mut parts: Vec<CString> = Vec::new();
    for comp in Path::new(dir_rel).components() {
        match comp {
            Component::Normal(p) => {
                parts.push(CString::new(p.as_bytes()).ok()?);
            }
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }

    let open_dir_flags =
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let mut cur_dir = Dir::open(canonical_root, open_dir_flags, Mode::empty()).ok()?;
    for part in &parts {
        match Dir::openat(
            Some(cur_dir.as_raw_fd()),
            part.as_c_str(),
            open_dir_flags,
            Mode::empty(),
        ) {
            Ok(next) => cur_dir = next,
            Err(Errno::ENOENT) => {
                hasher.update(b"ABSENT\0");
                return Some(());
            }
            // Symlink (`ELOOP`), non-dir (`ENOTDIR`), permission error, etc. -> fail closed.
            Err(_) => return None,
        }
    }
    hasher.update(b"DIR\0");
    let mut visited = 0usize;
    hash_dir_fd_recursive(hasher, &mut cur_dir, "", &mut visited)
}

#[cfg(unix)]
fn hash_dir_fd_recursive(
    hasher: &mut Sha256,
    dir: &mut nix::dir::Dir,
    prefix: &str,
    visited: &mut usize,
) -> Option<()> {
    use nix::dir::Dir;
    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag};
    use nix::sys::stat::{fstat, fstatat, Mode, SFlag};
    use std::ffi::CString;
    use std::os::fd::{AsRawFd as _, RawFd};

    struct OwnedRawFd(RawFd);
    impl Drop for OwnedRawFd {
        fn drop(&mut self) {
            let _ = nix::unistd::close(self.0);
        }
    }

    const MAX_HASH_ENTRIES: usize = 10_000;
    let dir_fd = dir.as_raw_fd();
    let mut entries: Vec<(String, CString)> = Vec::new();
    for entry in dir.iter() {
        let entry = entry.ok()?;
        let raw = entry.file_name();
        if raw.to_bytes() == b"." || raw.to_bytes() == b".." {
            continue;
        }
        let name = raw.to_str().ok()?.to_owned();
        entries.push((name, raw.to_owned()));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let open_dir_flags =
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    let open_file_flags =
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;

    for (name, cname) in entries {
        *visited += 1;
        if *visited > MAX_HASH_ENTRIES {
            return None;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let st = fstatat(Some(dir_fd), cname.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW).ok()?;
        let ftype = SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT;
        if ftype == SFlag::S_IFDIR {
            let mut child_dir = Dir::openat(
                Some(dir_fd),
                cname.as_c_str(),
                open_dir_flags,
                Mode::empty(),
            )
            .ok()?;
            hasher.update(b"D:");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            hash_dir_fd_recursive(hasher, &mut child_dir, &rel, visited)?;
        } else if ftype == SFlag::S_IFREG {
            let raw_fd = nix::fcntl::openat(
                Some(dir_fd),
                cname.as_c_str(),
                open_file_flags,
                Mode::empty(),
            )
            .ok()?;
            let fd = OwnedRawFd(raw_fd);
            // Verify the opened descriptor itself is a regular file within the byte cap.
            let fst = fstat(fd.0).ok()?;
            let opened_type = SFlag::from_bits_truncate(fst.st_mode) & SFlag::S_IFMT;
            if opened_type != SFlag::S_IFREG
                || fst.st_size < 0
                || (fst.st_size as u64) > MAX_LOCKFILE_BYTES
            {
                return None;
            }
            let mut file_hasher = Sha256::new();
            let mut buf = [0u8; 8192];
            let mut total = 0u64;
            loop {
                match nix::unistd::read(fd.0, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        total += n as u64;
                        if total > MAX_LOCKFILE_BYTES {
                            return None;
                        }
                        file_hasher.update(&buf[..n]);
                    }
                    Err(Errno::EINTR) => continue,
                    Err(_) => return None,
                }
            }
            hasher.update(b"F:");
            hasher.update(rel.as_bytes());
            hasher.update(b":");
            hasher.update(total.to_le_bytes());
            hasher.update(b":");
            hasher.update(file_hasher.finalize());
            hasher.update(b"\0");
        } else {
            // Symlink, FIFO, socket, or device node -> fail closed.
            return None;
        }
    }
    Some(())
}

/// Recursively hashes all directory entries and regular-file contents inside `canonical_root/dir_rel`
/// in deterministic sorted order. Fails closed (`None`) if any ancestor or descendant is a symlink
/// or non-regular/unreadable file.
#[cfg(not(unix))]
fn hash_contained_dir_tree(
    hasher: &mut Sha256,
    canonical_root: &Path,
    dir_rel: &str,
) -> Option<()> {
    let Some(dir_path) = resolve_contained_path_no_follow(canonical_root, dir_rel).ok()? else {
        hasher.update(b"ABSENT\0");
        return Some(());
    };
    let meta = match std::fs::symlink_metadata(&dir_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            hasher.update(b"ABSENT\0");
            return Some(());
        }
        Ok(m) => m,
        Err(_) => return None,
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    let real_dir = tamma_core::paths::canonicalize(&dir_path).ok()?;
    if real_dir != dir_path || !real_dir.starts_with(canonical_root) {
        return None;
    }
    hasher.update(b"DIR\0");
    let mut visited = 0usize;
    hash_dir_recursive(hasher, canonical_root, &real_dir, &real_dir, &mut visited)
}

#[cfg(not(unix))]
fn hash_dir_recursive(
    hasher: &mut Sha256,
    canonical_root: &Path,
    base_dir: &Path,
    cur_dir: &Path,
    visited: &mut usize,
) -> Option<()> {
    const MAX_HASH_ENTRIES: usize = 10_000;
    let mut entries: Vec<(String, PathBuf)> = std::fs::read_dir(cur_dir)
        .ok()?
        .map(|res| {
            let e = res.ok()?;
            Some((e.file_name().to_string_lossy().into_owned(), e.path()))
        })
        .collect::<Option<Vec<_>>>()?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (_name, path) in entries {
        *visited += 1;
        if *visited > MAX_HASH_ENTRIES {
            return None;
        }
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        let rel = path
            .strip_prefix(base_dir)
            .ok()?
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            let real = tamma_core::paths::canonicalize(&path).ok()?;
            if real != path || !real.starts_with(canonical_root) {
                return None;
            }
            hasher.update(b"D:");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            hash_dir_recursive(hasher, canonical_root, base_dir, &real, visited)?;
        } else if meta.is_file() {
            if meta.len() > MAX_LOCKFILE_BYTES {
                return None;
            }
            let file = std::fs::File::open(&path).ok()?;
            let mut file_hasher = Sha256::new();
            let mut buf = [0u8; 8192];
            let mut reader = file.take(MAX_LOCKFILE_BYTES + 1);
            let mut total = 0u64;
            loop {
                let n = reader.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if total > MAX_LOCKFILE_BYTES {
                    return None;
                }
                file_hasher.update(&buf[..n]);
            }
            hasher.update(b"F:");
            hasher.update(rel.as_bytes());
            hasher.update(b":");
            hasher.update(total.to_le_bytes());
            hasher.update(b":");
            hasher.update(file_hasher.finalize());
            hasher.update(b"\0");
        } else {
            return None;
        }
    }
    Some(())
}

/// Computes the cryptographic digest binding an entire [`DepsInstallPlan`] (ecosystem, action,
/// level, exact argv, script count, config escalation, mode, and `inputs_sha256`).
pub fn compute_plan_digest(
    ecosystem: Ecosystem,
    action: DepsAction,
    argv: &[String],
    script_packages: usize,
    project_config_escalation: bool,
    mode_after_install: DepsMode,
    inputs_sha256: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"tamma-deps-plan/v1\0");
    hasher.update(ecosystem.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(action.action_id().as_bytes());
    hasher.update(b"\0");
    hasher.update([action.level()]);
    hasher.update(b"\0");
    hasher.update((argv.len() as u64).to_le_bytes());
    for arg in argv {
        hasher.update(arg.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update((script_packages as u64).to_le_bytes());
    hasher.update([u8::from(project_config_escalation)]);
    hasher.update(mode_after_install.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(inputs_sha256.as_bytes());
    hex::encode(hasher.finalize())
}

/// Planned dependency install when a worktree cannot share the original checkout's dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepsInstallPlan {
    pub ecosystem: Ecosystem,
    pub action: DepsAction,
    pub argv: Vec<String>,
    pub lockfile_rel: String,
    pub lockfile_sha256: String,
    pub inputs_sha256: String,
    pub plan_digest: String,
    pub script_packages: usize,
    pub project_config_escalation: bool,
    pub mode_after_install: DepsMode,
}

/// Builds the install plan for a worktree that has a supported lockfile and did not match.
///
/// Levels:
/// - `deps.change` (85): the worktree added or upgraded dependencies (manifest/lockfile diff).
/// - `deps.install.scripts` (85): lockfile marks packages needing scripts/builds, lockfile is
///   unparseable (fail closed), ecosystem executes its manifest as code (e.g. Bundler `Gemfile`),
///   or project config (`.npmrc`/`.yarnrc`/`.pnpmfile.*`/`pnpm-workspace.yaml`/...) sets a
///   registry, hook, or script setting.
/// - `deps.install.locked` (50): frozen install with scripts and hooks off, user/default registry only.
pub fn plan_install(
    git: &Git,
    worktree_path: &Path,
    base_oid: Option<&str>,
    mid_run_change: bool,
    target_os: &str,
    target_arch: &str,
) -> Option<DepsInstallPlan> {
    let det = detect_ecosystem(worktree_path);
    if !det.ecosystem.needs_worktree_deps() {
        return None;
    }
    let lockfile_rel = det.lockfile_rel?;
    let lockfile_sha256 = sha256_file(worktree_path, &lockfile_rel)?;
    let inputs_sha256 = compute_inputs_sha256(worktree_path, det.ecosystem, Some(&lockfile_rel))?;

    let changed_in_worktree = mid_run_change
        || worktree_has_manifest_or_lockfile_diff(
            git,
            worktree_path,
            base_oid,
            det.manifest_rel.as_deref(),
            Some(&lockfile_rel),
        );
    let project_config_escalation =
        has_project_registry_or_script_config(worktree_path, det.ecosystem);
    let (script_packages, parse_failed) = match count_script_or_build_packages(
        worktree_path,
        det.ecosystem,
        &lockfile_rel,
        target_os,
        target_arch,
    ) {
        Some(n) => (n, false),
        None => (0, true),
    };

    let needs_scripts =
        script_packages > 0 || parse_failed || det.ecosystem.always_executes_project_code();
    let action = if changed_in_worktree {
        DepsAction::Change
    } else if needs_scripts || project_config_escalation {
        DepsAction::InstallScripts
    } else {
        DepsAction::InstallLocked
    };

    let argv = if needs_scripts {
        det.ecosystem.scripts_install_argv()?
    } else {
        // Every ecosystem that can get here has a locked command: Cargo, Go and unknown
        // ecosystems returned above, and Poetry and Bundler always set `needs_scripts`. Never fall
        // back to the scripts command here, since this plan is labelled `deps.install.locked`.
        det.ecosystem.locked_install_argv()?
    };
    let mode_after_install = if needs_scripts {
        DepsMode::InstalledScripts
    } else {
        DepsMode::Installed
    };
    let plan_digest = compute_plan_digest(
        det.ecosystem,
        action,
        &argv,
        script_packages,
        project_config_escalation,
        mode_after_install,
        &inputs_sha256,
    );

    Some(DepsInstallPlan {
        ecosystem: det.ecosystem,
        action,
        argv,
        lockfile_rel,
        lockfile_sha256,
        inputs_sha256,
        plan_digest,
        script_packages,
        project_config_escalation,
        mode_after_install,
    })
}

/// Resolves a package-manager or runtime binary ONLY from trusted directories on `raw_path`.
/// Never resolves relative paths, or binaries inside `project_root`, `worktree_path`, `~/.tamma`,
/// `tamma_core::tool_path::excluded_roots()`, `node_modules`, `.venv`, or world-writable folders.
pub fn resolve_trusted_binary(
    program: &str,
    project_root: &Path,
    worktree_path: &Path,
    raw_path: &str,
) -> Result<PathBuf, String> {
    use tamma_core::tool_path;

    if program.is_empty()
        || program.contains('/')
        || program.contains('\\')
        || program == "."
        || program == ".."
    {
        return Err(format!(
            "refused: `{program}` is not a bare trusted tool name"
        ));
    }

    let mut excluded: Vec<PathBuf> = tool_path::excluded_roots();
    if !project_root.as_os_str().is_empty() {
        excluded.push(project_root.to_path_buf());
    }
    if !worktree_path.as_os_str().is_empty() {
        excluded.push(worktree_path.to_path_buf());
    }
    if let Some(home) = tool_path::var_os("HOME").or_else(|| tool_path::var_os("USERPROFILE")) {
        excluded.push(PathBuf::from(home).join(".tamma"));
    }

    #[cfg(windows)]
    let exts: Vec<String> = {
        let mut e = vec![String::new()];
        e.extend(tool_path::launchable_pathext(
            tool_path::var_os("PATHEXT")
                .as_deref()
                .and_then(std::ffi::OsStr::to_str),
        ));
        e
    };
    #[cfg(not(windows))]
    let exts: Vec<String> = vec![String::new()];

    let mut refused = None;
    for dir in tool_path::split(raw_path) {
        if !tool_path::usable_entry(&dir, &excluded) || in_venv_dir(&dir) {
            if exts
                .iter()
                .any(|ext| is_executable_file(&dir.join(format!("{program}{ext}"))))
            {
                refused = refused.or_else(|| {
                    Some(format!(
                        "refused: `{program}` was only found in an untrusted folder (project, worktree, ~/.tamma, relative or world-writable)"
                    ))
                });
            }
            continue;
        }
        for ext in &exts {
            let candidate = dir.join(format!("{program}{ext}"));
            if !is_executable_file(&candidate) {
                continue;
            }
            if tool_path::inside_any(&candidate, &excluded)
                || candidate
                    .parent()
                    .is_some_and(tool_path::writable_by_others)
            {
                refused = refused.or_else(|| {
                    Some(format!(
                        "refused: `{program}` resolves into an untrusted folder"
                    ))
                });
                continue;
            }
            return Ok(candidate);
        }
    }

    Err(refused.unwrap_or_else(|| format!("`{program}` was not found in trusted PATH locations")))
}

fn in_venv_dir(path: &Path) -> bool {
    path.components().any(|c| {
        matches!(c, Component::Normal(n) if n.to_str().is_some_and(|s| {
            s.eq_ignore_ascii_case(".venv") || s.eq_ignore_ascii_case("venv")
        }))
    })
}

#[cfg(unix)]
fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// Builds the strictly allowlisted environment for a dependency install command.
/// Drops all secrets, `TAMMA_*` variables, and untrusted registry/script overrides; sanitizes
/// `PATH` to exclude `project_root`, `worktree_path`, `~/.tamma`, relative and world-writable dirs.
pub fn build_install_env(
    get: impl Fn(&str) -> Option<OsString>,
    project_root: &Path,
    worktree_path: &Path,
    scratch_dir: Option<&Path>,
) -> Vec<(String, OsString)> {
    use tamma_core::tool_path;

    let mut excluded = tool_path::excluded_roots();
    if !project_root.as_os_str().is_empty() {
        excluded.push(project_root.to_path_buf());
    }
    if !worktree_path.as_os_str().is_empty() {
        excluded.push(worktree_path.to_path_buf());
    }
    if let Some(home) = get("HOME").or_else(|| get("USERPROFILE")) {
        excluded.push(PathBuf::from(home).join(".tamma"));
    }

    let mut env: Vec<(String, OsString)> = Vec::new();
    if let Some(raw_path) = get("PATH").and_then(|p| p.into_string().ok()) {
        let kept: Vec<PathBuf> = tool_path::split(&raw_path)
            .into_iter()
            .filter(|p| tool_path::usable_entry(p, &excluded) && !in_venv_dir(p))
            .collect();
        if let Ok(joined) = std::env::join_paths(kept) {
            env.push(("PATH".into(), joined));
        }
    }

    for key in INSTALL_BASE_ENV.iter().chain(INSTALL_PLATFORM_ENV) {
        if let Some(val) = get(key) {
            env.push(((*key).to_owned(), val));
        }
    }

    if let Some(scratch) = scratch_dir {
        let cache_root = scratch.join("deps-cache");
        let npm_cache = cache_root.join("npm");
        let pnpm_store = cache_root.join("pnpm");
        let pnpm_cache = cache_root.join("pnpm-cache");
        let pnpm_state = cache_root.join("pnpm-state");
        let yarn_cache = cache_root.join("yarn");
        let pip_cache = cache_root.join("pip");
        let uv_cache = cache_root.join("uv");
        let cargo_home = cache_root.join("cargo");
        let nuget_pkgs = cache_root.join("nuget");
        let dotnet_cli_home = cache_root.join("dotnet-cli");
        let xdg_cache = cache_root.join("xdg");
        let xdg_data = cache_root.join("xdg-data");
        let xdg_state = cache_root.join("xdg-state");
        env.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "TMPDIR"
                    | "TEMP"
                    | "TMP"
                    | "TMPPREFIX"
                    | "XDG_CACHE_HOME"
                    | "XDG_DATA_HOME"
                    | "XDG_STATE_HOME"
                    | "NPM_CONFIG_CACHE"
                    | "PNPM_STORE_DIR"
                    | "npm_config_store_dir"
                    | "pnpm_config_store_dir"
                    | "pnpm_config_cache_dir"
                    | "pnpm_config_state_dir"
                    | "YARN_CACHE_FOLDER"
                    | "PIP_CACHE_DIR"
                    | "UV_CACHE_DIR"
                    | "CARGO_HOME"
                    | "NUGET_PACKAGES"
                    | "DOTNET_CLI_HOME"
                    | "DOTNET_SKIP_FIRST_TIME_EXPERIENCE"
                    | "DOTNET_CLI_TELEMETRY_OPTOUT"
                    | "DOTNET_NOLOGO"
            )
        });
        env.push(("TMPDIR".into(), scratch.as_os_str().to_owned()));
        #[cfg(unix)]
        env.push(("TMPPREFIX".into(), scratch.join("zsh").into_os_string()));
        #[cfg(windows)]
        {
            env.push(("TEMP".into(), scratch.as_os_str().to_owned()));
            env.push(("TMP".into(), scratch.as_os_str().to_owned()));
        }
        env.push(("XDG_CACHE_HOME".into(), xdg_cache.into_os_string()));
        env.push(("XDG_DATA_HOME".into(), xdg_data.into_os_string()));
        env.push(("XDG_STATE_HOME".into(), xdg_state.into_os_string()));
        env.push(("NPM_CONFIG_CACHE".into(), npm_cache.into_os_string()));
        env.push(("PNPM_STORE_DIR".into(), pnpm_store.as_os_str().to_owned()));
        env.push((
            "npm_config_store_dir".into(),
            pnpm_store.as_os_str().to_owned(),
        ));
        env.push(("pnpm_config_store_dir".into(), pnpm_store.into_os_string()));
        env.push(("pnpm_config_cache_dir".into(), pnpm_cache.into_os_string()));
        env.push(("pnpm_config_state_dir".into(), pnpm_state.into_os_string()));
        env.push(("YARN_CACHE_FOLDER".into(), yarn_cache.into_os_string()));
        env.push(("PIP_CACHE_DIR".into(), pip_cache.into_os_string()));
        env.push(("UV_CACHE_DIR".into(), uv_cache.into_os_string()));
        env.push(("CARGO_HOME".into(), cargo_home.into_os_string()));
        env.push(("NUGET_PACKAGES".into(), nuget_pkgs.into_os_string()));
        env.push(("DOTNET_CLI_HOME".into(), dotnet_cli_home.into_os_string()));
        env.push((
            "DOTNET_SKIP_FIRST_TIME_EXPERIENCE".into(),
            OsString::from("1"),
        ));
        env.push(("DOTNET_CLI_TELEMETRY_OPTOUT".into(), OsString::from("1")));
        env.push(("DOTNET_NOLOGO".into(), OsString::from("1")));
        if let Some(rustup) = get("RUSTUP_HOME").or_else(|| {
            get("HOME")
                .or_else(|| get("USERPROFILE"))
                .map(|h| PathBuf::from(h).join(".rustup").into_os_string())
        }) {
            if !env.iter().any(|(k, _)| k == "RUSTUP_HOME") {
                env.push(("RUSTUP_HOME".into(), rustup));
            }
        }
    }

    #[cfg(windows)]
    env.push((tool_path::NO_CWD_EXE_SEARCH.into(), OsString::from("1")));
    env.push((tamma_core::AGENT_SESSION_ENV.into(), OsString::from("1")));
    env
}

/// Callback checking whether `action_id` is automatically allowed under the active policy.
pub type DepsPolicyAllows = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Callback returning person-added package install hosts for `(worktree_id, workflow_id, project_root)`.
/// Must ONLY read person-managed daemon storage (never repository files or environment variables).
pub type InstallHostsProvider =
    Arc<dyn Fn(&str, &str, &Path) -> Vec<crate::install_proxy::AllowedInstallHost> + Send + Sync>;

/// Configuration hooks for dependency provisioning on a [`crate::Workspace`].
#[derive(Clone)]
pub struct DepsHooks {
    pub runtime_probe: Arc<dyn RuntimeProbe>,
    pub share_backend: Arc<dyn ShareBackend>,
    /// Policy resolver callback returning whether `action_id` (`deps.install.locked`,
    /// `deps.install.scripts`, `deps.change`) is automatically allowed under the active policy
    /// (honoring global dial, per-action overrides, per-group overrides, tutorial gate, and
    /// always-escalate floors). When `None`, installs stay `Pending` until explicitly approved.
    pub policy_allows: Option<DepsPolicyAllows>,
    /// True ONLY when an OS-enforced filesystem write sandbox prevents child processes from
    /// writing through symlinks into the original checkout. Default is `false`, so unsandboxed
    /// runs never fall back to writable symlinks (they use CoW clone or an isolated private copy).
    pub sandbox_write_confined: bool,
    /// Verified OS sandbox used to confine dependency installs (`Purpose::DependencyInstall`) to
    /// the worktree copy and its per-run scratch/cache directory. When `None` (or on OSes whose
    /// backend does not support confined dependency installs), installs never run unconfined
    /// automatically and require explicit computer-only user approval.
    pub install_sandbox: Option<Arc<tamma_sandbox::Sandbox>>,
}

impl std::fmt::Debug for DepsHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DepsHooks")
            .field("runtime_probe", &self.runtime_probe)
            .field("share_backend", &self.share_backend)
            .field("has_policy_allows", &self.policy_allows.is_some())
            .field("sandbox_write_confined", &self.sandbox_write_confined)
            .field("has_install_sandbox", &self.install_sandbox.is_some())
            .finish()
    }
}

impl Default for DepsHooks {
    fn default() -> Self {
        Self {
            runtime_probe: Arc::new(SystemRuntimeProbe),
            share_backend: Arc::new(SystemShareBackend),
            policy_allows: None,
            sandbox_write_confined: false,
            install_sandbox: None,
        }
    }
}

/// Outcome of executing an approved or auto-allowed dependency install against an expected plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepsInstallRun {
    /// The verified plan ran to completion (check `record.outcome`: `Ready` or `Failed`).
    Completed(DepsRecord),
    /// Live files changed since the plan was approved/computed, so execution was refused and the
    /// worktree record was updated to the new pending plan (caller must re-check/re-ask).
    PlanChanged(DepsRecord),
}

/// Outcome of re-checking a worktree's lockfile at the start of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepsRecheck {
    /// Lockfile hash has not changed since setup (or no deps apply).
    Unchanged(Option<DepsRecord>),
    /// Lockfile changed mid-run: any cloned/linked deps were dropped and the install path was taken.
    Changed {
        dropped_previous: DepsMode,
        record: DepsRecord,
        plan: Option<DepsInstallPlan>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #936: checking the worktree's manifest and lockfile for changes runs `git status`,
    /// which runs the clean filter of every file with a `filter=<x>` attribute. The checkout's
    /// own settings (which an agent can write) must never get to start that program, and a
    /// checkout the guard refuses (grafts) counts as changed, so no dependencies are shared.
    #[cfg(unix)]
    #[test]
    fn manifest_diff_check_never_runs_the_checkouts_filter_drivers() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = Git::system().unwrap();
        let run = |args: &[&str]| {
            let out = git.cmd(&repo).args(args).run().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("package.json"), "{\"name\":\"a\"}\n").unwrap();
        std::fs::write(repo.join("yarn.lock"), "# lock\n").unwrap();
        std::fs::write(repo.join(".gitattributes"), "*.lock filter=probe\n").unwrap();
        run(&["add", "."]);
        run(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "c",
        ]);
        let head = run(&["rev-parse", "HEAD"]);
        let marker = tmp.path().join("filter-ran");
        let script = tmp.path().join("clean.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Set after the commit, so the test's own `git add` does not run it.
        run(&["config", "filter.probe.clean", &script.to_string_lossy()]);
        // Make the index stale so `git status` has to read the lockfile again.
        std::fs::write(repo.join("yarn.lock"), "# lock\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(repo.join("yarn.lock"))
            .unwrap()
            .set_modified(later)
            .unwrap();

        let changed = worktree_has_manifest_or_lockfile_diff(
            &git,
            &repo,
            Some(&head),
            Some("package.json"),
            Some("yarn.lock"),
        );
        assert!(!marker.exists(), "the checkout's filter driver ran");
        assert!(!changed, "an unchanged lockfile must not count as changed");

        // A checkout the guard refuses counts as changed (no dependency sharing).
        std::fs::write(
            repo.join(".git/info/grafts"),
            format!("{}\n", "1".repeat(40)),
        )
        .unwrap();
        assert!(worktree_has_manifest_or_lockfile_diff(
            &git,
            &repo,
            Some(&head),
            Some("package.json"),
            Some("yarn.lock"),
        ));
    }

    #[test]
    fn hash_local_pkg_tree_installed_side_rejects_git_file_node_modules_and_nested_case_variants() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src-pkg");
        let inst = tmp.path().join("inst-pkg");
        for dir in [&src, &inst] {
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(
                dir.join("package.json"),
                r#"{"name":"local-lib","version":"1.0.0"}"#,
            )
            .unwrap();
            std::fs::write(dir.join("src/index.js"), "module.exports = 1;\n").unwrap();
        }
        // Source skips root `.git` and nested `src/node_modules`; installed skips root `node_modules`.
        std::fs::create_dir_all(src.join(".git")).unwrap();
        std::fs::write(src.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(src.join("src/node_modules/dev-only")).unwrap();
        std::fs::write(
            src.join("src/node_modules/dev-only/index.js"),
            "module.exports = 0;\n",
        )
        .unwrap();
        std::fs::create_dir_all(inst.join("node_modules")).unwrap();
        assert!(installed_dir_matches_local_source(&inst, &src));

        // (a) Regular file named `Node_Modules` inside installed copy fails closed.
        std::fs::remove_dir_all(inst.join("node_modules")).unwrap();
        std::fs::write(inst.join("Node_Modules"), "not a dir").unwrap();
        assert!(!installed_dir_matches_local_source(&inst, &src));
        std::fs::remove_file(inst.join("Node_Modules")).unwrap();
        assert!(installed_dir_matches_local_source(&inst, &src));

        // (b) Root `.git` directory (even empty!) inside installed copy fails closed.
        std::fs::create_dir_all(inst.join(".git")).unwrap();
        assert!(!installed_dir_matches_local_source(&inst, &src));
        std::fs::remove_dir_all(inst.join(".git")).unwrap();
        assert!(installed_dir_matches_local_source(&inst, &src));

        // (c) Nested `src/Node_Modules` directory inside installed copy fails closed.
        std::fs::create_dir_all(inst.join("src/Node_Modules")).unwrap();
        assert!(!installed_dir_matches_local_source(&inst, &src));
        std::fs::remove_dir_all(inst.join("src/Node_Modules")).unwrap();
        assert!(installed_dir_matches_local_source(&inst, &src));
    }

    #[test]
    fn collect_nested_node_modules_catches_case_variants_files_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("pkg");

        // Differently-cased `Node_Modules` directory (and under `.git`) MUST be discovered.
        let cased_nm = pkg.join("src/Node_Modules");
        let git_nm = pkg.join(".git/node_modules");
        std::fs::create_dir_all(&cased_nm).unwrap();
        std::fs::create_dir_all(&git_nm).unwrap();
        let mut visited = 0;
        let mut out = Vec::new();
        assert!(collect_nested_node_modules_dirs(&pkg, &mut visited, &mut out).is_some());
        assert!(out.contains(&cased_nm), "out={out:?}");
        assert!(out.contains(&git_nm), "out={out:?}");

        // Regular file named `Node_Modules` MUST fail closed (`None`).
        std::fs::remove_dir_all(&cased_nm).unwrap();
        std::fs::write(&cased_nm, "not a dir").unwrap();
        let mut visited = 0;
        let mut out = Vec::new();
        assert!(collect_nested_node_modules_dirs(&pkg, &mut visited, &mut out).is_none());

        // Symlink named `Node_Modules` MUST fail closed (`None`).
        #[cfg(unix)]
        {
            std::fs::remove_file(&cased_nm).unwrap();
            let target = tmp.path().join("real-target");
            std::fs::create_dir_all(&target).unwrap();
            std::os::unix::fs::symlink(&target, &cased_nm).unwrap();
            let mut visited = 0;
            let mut out = Vec::new();
            assert!(collect_nested_node_modules_dirs(&pkg, &mut visited, &mut out).is_none());
        }
    }

    #[test]
    fn yarn_berry_install_state_requires_complete_non_empty_gzip() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let gzip_bytes = |payload: &[u8]| {
            let mut enc = GzEncoder::new(Vec::new(), Compression::default());
            enc.write_all(payload).unwrap();
            enc.finish().unwrap()
        };

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("yarn.lock"), "fixture").unwrap();
        std::fs::create_dir_all(root.join(".yarn")).unwrap();
        let state = root.join(".yarn/install-state.gz");

        let valid = gzip_bytes(b"fixture");
        let empty = gzip_bytes(b"");
        let truncated = valid[..valid.len() - 4].to_vec();
        let mut bad_crc = valid.clone();
        let crc_idx = bad_crc.len() - 8;
        bad_crc[crc_idx] ^= 0xff;
        let mut trailing_garbage = valid.clone();
        trailing_garbage.extend_from_slice(b"junk");

        for (label, bytes) in [
            ("fake header", b"\x1f\x8b\x08\x00fake-gzip-header".to_vec()),
            ("empty gzip payload", empty),
            ("truncated trailer", truncated),
            ("corrupted crc", bad_crc),
            ("trailing garbage", trailing_garbage),
        ] {
            assert_eq!(
                validate_non_empty_gzip(&bytes, MAX_YARN_INSTALL_STATE_DECOMPRESSED_BYTES),
                GzipValidation::InvalidGzip,
                "expected {label} to classify as InvalidGzip"
            );
            std::fs::write(&state, bytes).unwrap();
            assert!(
                !verify_install_matches_lockfile(root, Ecosystem::YarnBerry, "yarn.lock", &[]),
                "expected {label} to be rejected"
            );
        }

        // Budget exhaustion is distinguished from invalid gzip.
        let medium = gzip_bytes(&[b'a'; 4096]);
        assert_eq!(
            validate_non_empty_gzip(&medium, 4096),
            GzipValidation::Valid
        );
        assert_eq!(
            validate_non_empty_gzip(&medium, 4095),
            GzipValidation::BudgetExceeded
        );

        // Complete valid gzip stream (matching PR #435's fixture record) is accepted.
        let pr435_fixture: &[u8] = &[
            31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 75, 203, 172, 40, 41, 45, 74, 5, 0, 238, 64, 229, 5,
            7, 0, 0, 0,
        ];
        for bytes in [valid.as_slice(), pr435_fixture] {
            std::fs::write(&state, bytes).unwrap();
            assert!(verify_install_matches_lockfile(
                root,
                Ecosystem::YarnBerry,
                "yarn.lock",
                &[],
            ));
        }

        // Valid Yarn Berry install-state.gz decompressing past MAX_LOCKFILE_BYTES (64 MiB)
        // must still be accepted under the dedicated Yarn install-state budget.
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        let chunk = vec![0u8; 1024 * 1024];
        for _ in 0..65 {
            enc.write_all(&chunk).unwrap();
        }
        let large_valid = enc.finish().unwrap();
        assert!(
            (large_valid.len() as u64) < MAX_LOCKFILE_BYTES,
            "compressed fixture should stay well below MAX_LOCKFILE_BYTES"
        );
        assert_eq!(
            validate_non_empty_gzip(&large_valid, MAX_LOCKFILE_BYTES),
            GzipValidation::BudgetExceeded
        );
        assert_eq!(
            validate_non_empty_gzip(&large_valid, MAX_YARN_INSTALL_STATE_DECOMPRESSED_BYTES),
            GzipValidation::Valid
        );
        std::fs::write(&state, &large_valid).unwrap();
        assert!(verify_install_matches_lockfile(
            root,
            Ecosystem::YarnBerry,
            "yarn.lock",
            &[],
        ));
    }

    #[test]
    fn evaluate_match_bounded_and_symlink_walk_respect_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join("node_modules/a")).unwrap();
        std::fs::write(
            proj.join("node_modules/a/index.js"),
            "module.exports = 1;\n",
        )
        .unwrap();
        let canonical = tamma_core::paths::canonicalize(&proj).unwrap();
        let nm = canonical.join("node_modules");

        // Healthy tree with no deadline succeeds.
        assert_eq!(
            tree_has_no_escaping_symlinks_bounded(&canonical, &nm, "node_modules", None),
            SymlinkWalkResult::Clean
        );
        // Already-expired deadline returns TimedOut immediately.
        let expired = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_millis(1))
            .unwrap_or_else(std::time::Instant::now);
        assert_eq!(
            tree_has_no_escaping_symlinks_bounded(&canonical, &nm, "node_modules", Some(expired)),
            SymlinkWalkResult::TimedOut
        );

        // `evaluate_match_bounded` also respects an expired deadline without walking the tree.
        let git = Git::system().unwrap();
        let run_git = |dir: &Path, args: &[&str]| {
            let out = git.cmd(dir).args(args).run_allow_fail().unwrap();
            assert!(out.success(), "git {args:?} failed: {}", out.stderr);
        };
        run_git(&proj, &["init", "-b", "main"]);
        std::fs::write(proj.join("package.json"), r#"{"name":"app"}"#).unwrap();
        std::fs::write(
            proj.join("package-lock.json"),
            r#"{"name":"app","lockfileVersion":3,"packages":{"":{"name":"app"}}}"#,
        )
        .unwrap();
        let res =
            evaluate_match_bounded(&git, &proj, &proj, None, &SystemRuntimeProbe, Some(expired));
        assert!(
            matches!(
                res,
                MatchEvaluation::NoMatch {
                    reason: NoMatchReason::InstallLockfileMismatch,
                    ..
                }
            ),
            "expired deadline must bail out early: {res:?}"
        );
    }
}

#[cfg(test)]
#[path = "deps_error_tests.rs"]
mod error_tests;
