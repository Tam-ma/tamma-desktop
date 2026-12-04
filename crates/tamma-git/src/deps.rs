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

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::runner::Git;

/// Maximum bytes read from a manifest or project config file (1 MiB).
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Maximum bytes read from a lockfile for hashing or script inspection (64 MiB).
const MAX_LOCKFILE_BYTES: u64 = 64 * 1024 * 1024;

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

    /// Frozen install argv with install scripts and native builds turned off (`deps.install.locked`).
    pub fn locked_install_argv(self) -> Option<Vec<String>> {
        let args: &[&str] = match self {
            Self::Npm => &["npm", "ci", "--ignore-scripts"],
            Self::Pnpm => &["pnpm", "i", "--frozen-lockfile", "--ignore-scripts"],
            Self::YarnBerry => &["yarn", "install", "--immutable", "--mode=skip-build"],
            Self::YarnClassic => &["yarn", "install", "--frozen-lockfile", "--ignore-scripts"],
            Self::Bun => &["bun", "install", "--frozen-lockfile", "--ignore-scripts"],
            Self::Uv => &["uv", "sync", "--frozen", "--no-build"],
            Self::Poetry => &["poetry", "install", "--no-interaction", "--sync"],
            Self::Bundler => &["bundle", "install", "--frozen"],
            Self::Cargo | Self::Go | Self::None => return None,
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
    /// Relative paths created in the worktree (`node_modules`, `.venv`, `vendor/bundle`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dep_entries: Vec<String>,
    /// Canonical project checkout root the worktree was created from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    /// Canonical targets in the project checkout when `mode == DepsMode::Linked`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_targets: Vec<PathBuf>,
    /// Why a pending install is waiting (`"installing"` | `"awaiting_approval"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_reason: Option<String>,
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

    /// Projects only closed codes and counts for `WORKTREE.SETUP.RESULT`.
    pub fn event_summary(&self) -> DepsEventSummary {
        DepsEventSummary {
            deps: self.mode,
            ecosystem: self.ecosystem,
            outcome: self.outcome,
            action_id: self.action_id.clone(),
            action_level: self.action_level,
            script_packages: self.script_packages,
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

fn contained_regular_file(root: &Path, rel: &str) -> Option<PathBuf> {
    let canonical_root = tamma_core::paths::canonicalize(root).ok()?;
    let candidate = root.join(rel);
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let real = tamma_core::paths::canonicalize(&candidate).ok()?;
    real.starts_with(&canonical_root).then_some(real)
}

fn contained_dir(root: &Path, rel: &str) -> Option<PathBuf> {
    let canonical_root = tamma_core::paths::canonicalize(root).ok()?;
    let candidate = root.join(rel);
    let meta = std::fs::symlink_metadata(&candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let real = tamma_core::paths::canonicalize(&candidate).ok()?;
    real.starts_with(&canonical_root).then_some(real)
}

fn read_package_json(root: &Path) -> Option<serde_json::Value> {
    let bytes = read_contained_file(root, "package.json", MAX_CONFIG_BYTES)?;
    serde_json::from_slice(&bytes).ok()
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
                let out = Command::new(&path)
                    .arg("--version")
                    .env_clear()
                    .env("LC_ALL", "C")
                    .stdin(Stdio::null())
                    .output()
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
    RuntimeMismatch,
    WorktreeDiff,
}

/// Plan produced when the worktree matches the original checkout's install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePlan {
    pub ecosystem: Ecosystem,
    pub lockfile_rel: String,
    pub lockfile_sha256: String,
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

/// Evaluates all four match conditions between `project_root` and `worktree_path`:
/// 1. byte-identical lockfile (SHA-256) with the same package manager;
/// 2. original checkout's install is complete by its marker;
/// 3. same OS, architecture, and runtime major version;
/// 4. no diff to the manifest or lockfile in the worktree.
pub fn evaluate_match(
    git: &Git,
    project_root: &Path,
    worktree_path: &Path,
    base_oid: Option<&str>,
    runtime_probe: &dyn RuntimeProbe,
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
        return MatchEvaluation::NoMatch {
            ecosystem: wt.ecosystem,
            reason: NoMatchReason::NotNeeded,
            lockfile_rel: None,
            lockfile_sha256: None,
        };
    };
    let wt_lock_sha = sha256_file(worktree_path, &wt_lock_rel);

    let no_match = |reason: NoMatchReason| MatchEvaluation::NoMatch {
        ecosystem: wt.ecosystem,
        reason,
        lockfile_rel: Some(wt_lock_rel.clone()),
        lockfile_sha256: wt_lock_sha.clone(),
    };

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

    // Condition 2: original checkout's install is complete by its marker.
    let Some(dep_entries) = complete_install_entries(project_root, wt.ecosystem) else {
        return no_match(NoMatchReason::IncompleteInstallMarker);
    };

    // Condition 3: same OS, architecture, and runtime major version.
    let current_rt = runtime_probe.current_runtime(wt.ecosystem);
    let checkout_rt = runtime_probe.checkout_runtime(project_root, wt.ecosystem);
    if current_rt.is_none() || current_rt != checkout_rt {
        return no_match(NoMatchReason::RuntimeMismatch);
    }

    let canonical_project = tamma_core::paths::canonicalize(project_root)
        .unwrap_or_else(|_| project_root.to_path_buf());
    MatchEvaluation::Matched(SharePlan {
        ecosystem: wt.ecosystem,
        lockfile_rel: wt_lock_rel,
        lockfile_sha256: wt_sha,
        dep_entries,
        project_root: canonical_project,
    })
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

/// Pluggable filesystem backend for CoW clone vs read-only link fallback (allows tests to
/// fake filesystem capabilities deterministically).
pub trait ShareBackend: Send + Sync + std::fmt::Debug {
    fn probe_cow(&self, src: &Path, dst_parent: &Path) -> CowSupport;
    fn cow_clone(&self, support: CowSupport, src: &Path, dst: &Path) -> std::io::Result<()>;
    fn create_link(&self, src: &Path, dst: &Path) -> std::io::Result<()>;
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
            use nix::sys::statfs::{statfs, BTRFS_SUPER_MAGIC, XFS_SUPER_MAGIC};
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
            let ok = |t| t == BTRFS_SUPER_MAGIC || t == XFS_SUPER_MAGIC;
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
                let status = Command::new("/bin/cp")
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
                let status = Command::new(cp)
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
    let out = Command::new("fsutil")
        .args(["fsinfo", "volumeinfo", &a])
        .env_clear()
        .stdin(Stdio::null())
        .output();
    out.is_ok_and(|o| {
        o.status.success() && String::from_utf8_lossy(&o.stdout).contains("File System Name : ReFS")
    })
}

/// Removes a previously created cloned or linked dependency entry inside `worktree_path`.
/// Never follows a symlink into the original checkout.
pub fn remove_worktree_dep_entry(worktree_path: &Path, rel: &str) -> std::io::Result<()> {
    let canonical_wt = tamma_core::paths::canonicalize(worktree_path)?;
    // Reject any relative path with `..` or absolute prefix.
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::Prefix(_) | Component::RootDir
            )
        })
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "unsafe dependency entry path",
        ));
    }
    let target = canonical_wt.join(rel_path);
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        #[cfg(windows)]
        {
            // On Windows, directory symlinks are removed with remove_dir, file symlinks with remove_file.
            if std::fs::remove_dir(&target).is_err() {
                std::fs::remove_file(&target)?;
            }
        }
        #[cfg(not(windows))]
        {
            std::fs::remove_file(&target)?;
        }
    } else if meta.is_dir() {
        let real = tamma_core::paths::canonicalize(&target)?;
        if !real.starts_with(&canonical_wt) || real == canonical_wt {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to delete directory outside worktree",
            ));
        }
        std::fs::remove_dir_all(&real)?;
    } else {
        std::fs::remove_file(&target)?;
    }
    Ok(())
}

/// Executes [`SharePlan`]: attempts CoW clone first; if unsupported or failing, falls back to a
/// read-only link. Logs `deps.share` at level 10 with no paths or package names.
pub fn execute_share(
    plan: &SharePlan,
    worktree_path: &Path,
    backend: &dyn ShareBackend,
) -> std::io::Result<DepsRecord> {
    let mut created: Vec<String> = Vec::new();
    let mut to_provision: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    for rel in &plan.dep_entries {
        let dst = worktree_path.join(rel);
        // Never overwrite a file or folder already present in the worktree (e.g. git-tracked).
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        let src = tamma_core::paths::canonicalize(plan.project_root.join(rel))?;
        if !src.starts_with(&plan.project_root) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "dependency source escapes project root",
            ));
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        to_provision.push((rel.clone(), src, dst));
    }

    // 1. Try copy-on-write clone for every entry.
    let mut cloned_ok = !to_provision.is_empty();
    for (rel, src, dst) in &to_provision {
        let dst_parent = dst.parent().unwrap_or(worktree_path);
        let support = backend.probe_cow(src, dst_parent);
        if support == CowSupport::Unsupported {
            cloned_ok = false;
            break;
        }
        match backend.cow_clone(support, src, dst) {
            Ok(()) => created.push(rel.clone()),
            Err(_) => {
                // Remove any partial file/directory left behind by the failed clone before
                // falling back to read-only links.
                let _ = remove_worktree_dep_entry(worktree_path, rel);
                cloned_ok = false;
                break;
            }
        }
    }

    if cloned_ok {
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
            lockfile_rel: Some(plan.lockfile_rel.clone()),
            lockfile_sha256: Some(plan.lockfile_sha256.clone()),
            dep_entries: created,
            project_root: Some(plan.project_root.clone()),
            linked_targets: Vec::new(),
            pending_reason: None,
        });
    }

    // Clean up any partial clones before falling back to read-only links.
    for rel in created.drain(..) {
        let _ = remove_worktree_dep_entry(worktree_path, &rel);
    }

    // 2. Fallback: read-only links pointing to the canonical targets in the project checkout.
    let mut linked_targets = Vec::new();
    for (rel, src, dst) in &to_provision {
        if let Err(e) = backend.create_link(src, dst) {
            for r in &created {
                let _ = remove_worktree_dep_entry(worktree_path, r);
            }
            return Err(e);
        }
        created.push(rel.clone());
        linked_targets.push(src.clone());
    }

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
        lockfile_rel: Some(plan.lockfile_rel.clone()),
        lockfile_sha256: Some(plan.lockfile_sha256.clone()),
        dep_entries: created,
        project_root: Some(plan.project_root.clone()),
        linked_targets,
        pending_reason: None,
    })
}

/// Checks whether a project-local config file (`.npmrc`, `.yarnrc`, `.yarnrc.yml`, `bunfig.toml`,
/// `uv.toml`, `pyproject.toml`, `poetry.toml`, `.bundle/config`, `.pnpmfile.cjs`) sets a custom
/// registry or script setting, which raises `deps.install.locked` (50) to level 85.
pub fn has_project_registry_or_script_config(worktree_path: &Path, ecosystem: Ecosystem) -> bool {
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
                && yarnrc_sets_registry_or_scripts(worktree_path)
            {
                return true;
            }
            if ecosystem == Ecosystem::Pnpm
                && (contained_regular_file(worktree_path, ".pnpmfile.cjs").is_some()
                    || contained_regular_file(worktree_path, "pnpmfile.js").is_some())
            {
                return true;
            }
            if ecosystem == Ecosystem::Bun && bunfig_sets_registry_or_scripts(worktree_path) {
                return true;
            }
            false
        }
        Ecosystem::Uv | Ecosystem::Poetry => python_config_sets_registry(worktree_path),
        Ecosystem::Bundler => bundler_config_sets_registry(worktree_path),
        Ecosystem::Cargo | Ecosystem::Go | Ecosystem::None => false,
    }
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

fn python_config_sets_registry(root: &Path) -> bool {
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
                    || tbl.contains_key("repositories")
                {
                    return true;
                }
            }
        }
    }
    if let Some(bytes) = read_contained_file(root, "pyproject.toml", MAX_CONFIG_BYTES) {
        if let Ok(val) = toml::from_str::<toml::Value>(&String::from_utf8_lossy(&bytes)) {
            if let Some(uv) = val
                .get("tool")
                .and_then(|t| t.get("uv"))
                .and_then(toml::Value::as_table)
            {
                if uv.contains_key("index-url")
                    || uv.contains_key("extra-index-url")
                    || uv.contains_key("index")
                {
                    return true;
                }
            }
            if let Some(poetry) = val
                .get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(toml::Value::as_table)
            {
                if poetry.contains_key("source") {
                    return true;
                }
            }
        }
    }
    false
}

fn bundler_config_sets_registry(root: &Path) -> bool {
    if std::fs::symlink_metadata(root.join(".bundle/config")).is_err() {
        return false;
    }
    let Some(bytes) = read_contained_file(root, ".bundle/config", MAX_CONFIG_BYTES) else {
        return true;
    };
    let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
    text.contains("bundle_mirror__") || text.contains("mirror.")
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
        let Some(files) = pkg.get("files").and_then(toml::Value::as_array) else {
            continue;
        };
        let has_sdist = files.iter().any(|f| {
            f.get("file")
                .and_then(toml::Value::as_str)
                .is_some_and(|name| name.ends_with(".tar.gz") || name.ends_with(".zip"))
        });
        if !has_sdist {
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

/// Planned dependency install when a worktree cannot share the original checkout's dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepsInstallPlan {
    pub ecosystem: Ecosystem,
    pub action: DepsAction,
    pub argv: Vec<String>,
    pub lockfile_rel: String,
    pub lockfile_sha256: String,
    pub script_packages: usize,
    pub project_config_escalation: bool,
    pub mode_after_install: DepsMode,
}

/// Builds the install plan for a worktree that has a supported lockfile and did not match.
///
/// Levels:
/// - `deps.change` (85): the worktree added or upgraded dependencies (manifest/lockfile diff).
/// - `deps.install.scripts` (85): lockfile marks packages needing scripts/builds, lockfile is
///   unparseable (fail closed), or project config (`.npmrc`/`.yarnrc`/...) sets a registry/script.
/// - `deps.install.locked` (50): frozen install with scripts off, user/default registry only.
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

    let needs_scripts = script_packages > 0 || parse_failed;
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
        det.ecosystem.locked_install_argv()?
    };
    let mode_after_install = if needs_scripts {
        DepsMode::InstalledScripts
    } else {
        DepsMode::Installed
    };

    Some(DepsInstallPlan {
        ecosystem: det.ecosystem,
        action,
        argv,
        lockfile_rel,
        lockfile_sha256,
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
        env.retain(|(k, _)| !matches!(k.as_str(), "TMPDIR" | "TEMP" | "TMP"));
        env.push(("TMPDIR".into(), scratch.as_os_str().to_owned()));
        #[cfg(windows)]
        {
            env.push(("TEMP".into(), scratch.as_os_str().to_owned()));
            env.push(("TMP".into(), scratch.as_os_str().to_owned()));
        }
    }

    #[cfg(windows)]
    env.push((tool_path::NO_CWD_EXE_SEARCH.into(), OsString::from("1")));
    env.push((tamma_core::AGENT_SESSION_ENV.into(), OsString::from("1")));
    env
}

/// Configuration hooks for dependency provisioning on a [`crate::Workspace`].
#[derive(Clone)]
pub struct DepsHooks {
    pub runtime_probe: Arc<dyn RuntimeProbe>,
    pub share_backend: Arc<dyn ShareBackend>,
    /// Returns the current automation dial (`0..=100`). When `None`, installs stay `Pending`
    /// until explicitly triggered after approval.
    pub dial_lookup: Option<Arc<dyn Fn() -> u8 + Send + Sync>>,
}

impl std::fmt::Debug for DepsHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DepsHooks")
            .field("runtime_probe", &self.runtime_probe)
            .field("share_backend", &self.share_backend)
            .field("has_dial_lookup", &self.dial_lookup.is_some())
            .finish()
    }
}

impl Default for DepsHooks {
    fn default() -> Self {
        Self {
            runtime_probe: Arc::new(SystemRuntimeProbe),
            share_backend: Arc::new(SystemShareBackend),
            dial_lookup: None,
        }
    }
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
