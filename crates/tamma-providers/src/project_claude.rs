//! Per-project, exact-definition approvals for repository Claude MCP servers and plugins.
//!
//! Repository `.mcp.json` servers, `.claude/settings*.json` plugins (`enabledPlugins` /
//! `extraKnownMarketplaces`), and `.claude/skills/<dir>/.claude-plugin/plugin.json` plugins stay
//! off by default in Claude turns. The person can approve one exact server or plugin for one
//! project from Tamma Desktop on this computer.
//!
//! Every approval is pinned to a SHA-256 digest of the exact definition (command, args, env, cwd,
//! URL, headers, marketplace source, and any referenced local files inside the repository). If
//! anything in that definition changes, the digest no longer matches: the server or plugin stays
//! strictly off and Tamma asks again.
//!
//! Persistence is computer-only (`0o600` files under `<state_root>/claude-project-approvals/`),
//! keyed by the canonical main repository root (shared across linked worktrees of the same
//! project). Only digests — never plaintext commands, URLs, or env values — are stored on disk,
//! and no definition text is ever logged or emitted in events.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest as _, Sha256};

/// Where computer-only approvals are stored. Unset (tests without setup / non-daemon callers):
/// no approval counts and nothing is written.
static FOLDER: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Serializes read-modify-write updates to persisted approval files.
static CHANGES: Mutex<()> = Mutex::new(());

/// Maximum bytes read for `.mcp.json` or `.claude/settings*.json`.
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
/// Maximum bytes hashed for a single local script or plugin file.
const MAX_LOCAL_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum files walked inside a plugin or local marketplace directory.
const MAX_PLUGIN_FILES: usize = 400;
/// Maximum total bytes walked inside a plugin or local marketplace directory.
const MAX_PLUGIN_BYTES: u64 = 32 * 1024 * 1024;

/// Loader, shell startup, and runtime-injection environment variables that project MCP servers
/// may never set and that sandboxed Claude turns clear.
pub(crate) const SANDBOX_CLEARED_ENV_VARS: &[&str] = &[
    "LD_PRELOAD",
    "LD_AUDIT",
    "LD_LIBRARY_PATH",
    "LD_DEBUG",
    "LD_DEBUG_OUTPUT",
    "LD_DYNAMIC_WEAK",
    "LD_ORIGIN_PATH",
    "LD_PROFILE",
    "LD_USE_LOAD_BIAS",
    "GCONV_PATH",
    "GLIBC_TUNABLES",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FALLBACK_FRAMEWORK_PATH",
    "DYLD_FORCE_FLAT_NAMESPACE",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "SHELLOPTS",
    "BASHOPTS",
    "PS4",
    "IFS",
    "PROMPT_COMMAND",
    "CDPATH",
    "GLOBIGNORE",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "PYTHONHOME",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
];

/// Whether `key` is a dynamic-loader, shell-hook, or runtime-injection variable.
pub(crate) fn is_dangerous_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || SANDBOX_CLEARED_ENV_VARS
            .iter()
            .any(|&v| v.eq_ignore_ascii_case(key))
}

/// Keeps project Claude MCP/plugin approvals in `folder` from now on.
pub fn keep_in(folder: PathBuf) {
    *FOLDER.write().unwrap_or_else(PoisonError::into_inner) = Some(folder);
}

#[cfg(test)]
pub(crate) fn keep_in_guard(folder: PathBuf) -> Option<PathBuf> {
    let mut slot = FOLDER.write().unwrap_or_else(PoisonError::into_inner);
    slot.replace(folder)
}

#[cfg(test)]
pub(crate) fn restore_folder(prev: Option<PathBuf>) {
    *FOLDER.write().unwrap_or_else(PoisonError::into_inner) = prev;
}

/// Whether `dir/.git` marks a real Git repository root rather than an empty mount point.
pub(crate) fn has_real_dot_git(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return false;
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        return true;
    }
    meta.is_dir() && std::fs::read_dir(&dot_git).is_ok_and(|mut entries| entries.next().is_some())
}

/// Resolves the main repository root when `repo_root` is a linked Git worktree whose `.git` is
/// a file (`gitdir: <main>/.git/worktrees/<name>`). Returns `None` for normal repositories or
/// unreadable/unrecognized `.git` files.
pub(crate) fn main_repo_root_of_worktree(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let raw_gitdir = text.trim().strip_prefix("gitdir:")?.trim();
    if raw_gitdir.is_empty() {
        return None;
    }
    let gitdir = if Path::new(raw_gitdir).is_absolute() {
        PathBuf::from(raw_gitdir)
    } else {
        repo_root.join(raw_gitdir)
    };
    let common_dir = std::fs::read_to_string(gitdir.join("commondir"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|raw| {
            if Path::new(&raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                gitdir.join(raw)
            }
        })
        .or_else(|| {
            let parent = gitdir.parent()?;
            (parent.file_name()?.to_str() == Some("worktrees"))
                .then(|| parent.parent().map(Path::to_path_buf))
                .flatten()
        })?;
    let resolved = tamma_core::paths::canonicalize(&common_dir).unwrap_or(common_dir);
    (resolved.file_name()?.to_str() == Some(".git"))
        .then(|| resolved.parent().map(Path::to_path_buf))
        .flatten()
}

/// Canonical repository root for `cwd` (stopping before `home`).
fn repo_root_for(cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let canon = tamma_core::paths::canonicalize(cwd).ok()?;
    let home = home.and_then(|h| tamma_core::paths::canonicalize(h).ok());
    let top = canon
        .ancestors()
        .take_while(|dir| !home.as_ref().is_some_and(|h| h.starts_with(dir)))
        .find(|dir| has_real_dot_git(dir))
        .unwrap_or(&canon)
        .to_path_buf();
    Some(top)
}

/// Canonical project key used for persisting approvals (resolves linked worktrees to their main
/// repository root so one project's approvals apply across its worktrees).
fn storage_root_for(cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let top = repo_root_for(cwd, home)?;
    let main = main_repo_root_of_worktree(&top).unwrap_or(top);
    Some(tamma_core::paths::canonicalize(&main).unwrap_or(main))
}

fn current_home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Kind of repository Claude extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    McpServer,
    Plugin,
}

/// Kind of repository Claude plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    Marketplace,
    SkillsDir,
}

/// Approval state of one repository MCP server or plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    Asked,
    Approved,
    Off,
}

/// Overall state for a project's Claude extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StandingState {
    None,
    Asked,
    Approved,
    Off,
}

/// Why an entry cannot be approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnanswerableReason {
    Unreadable,
    ReservedName,
    TooManyFiles,
    InvalidDefinition,
    Symlink,
}

/// One discovered project MCP server or plugin, for display in Tamma Desktop on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectClaudeEntry {
    pub id: String,
    pub kind: EntryKind,
    pub name: String,
    pub named_in: String,
    pub digest: String,
    pub state: EntryState,
    pub answerable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unanswerable_reason: Option<UnanswerableReason>,
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_fields: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_kind: Option<PluginKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// Standing of all repository MCP servers and plugins for one project.
#[derive(Debug, Clone, Serialize)]
pub struct Standing {
    pub state: StandingState,
    pub waiting: bool,
    pub fingerprint: Option<String>,
    pub entries: Vec<ProjectClaudeEntry>,
}

/// Approved project MCP servers and plugins resolved for one Claude turn, after verifying every
/// approval against the current on-disk definition digest.
#[derive(Debug, Clone, Default)]
pub struct ResolvedForTurn {
    /// Validated MCP server objects ready to merge into the turn's `--mcp-config` / `mcpServers`.
    pub approved_mcp_servers: BTreeMap<String, Value>,
    /// Validated `enabledPlugins` entries ready to merge into `--settings`.
    pub approved_enabled_plugins: Map<String, Value>,
    /// Validated `extraKnownMarketplaces` entries referenced by approved plugins.
    pub approved_extra_marketplaces: Map<String, Value>,
    /// Canonical directories of approved skills-dir plugins (for `--plugin-dir`).
    pub approved_plugin_dirs: Vec<PathBuf>,
    /// Exact plugin IDs (`name@marketplace`) of approved project plugins (for `system/init` check).
    pub approved_plugin_ids: HashSet<String>,
    /// Canonical directories of approved local plugins (for `system/init` check).
    pub approved_plugin_paths: Vec<PathBuf>,
    /// Repo-relative config files that still contain at least one unapproved MCP server or plugin.
    pub unapproved_files: BTreeSet<String>,
    /// Repo-relative config files whose entries were all explicitly approved.
    pub fully_approved_files: BTreeSet<String>,
    /// Whether any unapproved project MCP server or plugin was found.
    pub has_unapproved_entries: bool,
    /// Whether any project MCP server or plugin was found at all.
    pub has_any_entries: bool,
}

/// Internal runtime payload attached to a discovered entry (never serialized to disk).
#[derive(Debug, Clone)]
enum RuntimePayload {
    None,
    McpServer {
        server_name: String,
        config: Value,
    },
    MarketplacePlugin {
        plugin_id: String,
        enabled_value: Value,
        marketplace: Option<(String, Value)>,
    },
    SkillsDirPlugin {
        canon_dir: PathBuf,
    },
}

#[derive(Debug, Clone)]
struct DiscoveredEntry {
    entry: ProjectClaudeEntry,
    part_digests: BTreeMap<String, String>,
    runtime: RuntimePayload,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PinnedRecord {
    digest: String,
    #[serde(default)]
    part_digests: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    approved: BTreeMap<String, PinnedRecord>,
    #[serde(default)]
    kept_off: BTreeMap<String, String>,
    #[serde(default)]
    noticed: bool,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Deterministic canonical JSON representation (recursively sorted object keys).
fn canonical_value(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, Value> = map
                .iter()
                .map(|(k, val)| (k.as_str(), canonical_value(val)))
                .collect();
            let mut out = Map::new();
            for (k, val) in sorted {
                out.insert(k.to_owned(), val);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_value).collect()),
        other => other.clone(),
    }
}

fn canonical_digest(v: &Value) -> String {
    let bytes = serde_json::to_vec(&canonical_value(v)).unwrap_or_default();
    sha256_hex(&bytes)
}

fn valid_mcp_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_mcp_string(s: &str) -> bool {
    !s.contains('\0') && s.len() <= 4096
}

fn valid_http_url(url: &str) -> bool {
    !url.is_empty()
        && valid_mcp_string(url)
        && (url.starts_with("http://") || url.starts_with("https://"))
}

fn rel_label(top: &Path, dir: &Path, suffix: &str) -> String {
    let rel_dir = dir.strip_prefix(top).unwrap_or(Path::new(""));
    if rel_dir.as_os_str().is_empty() {
        suffix.to_owned()
    } else {
        format!("{}/{suffix}", rel_dir.to_string_lossy().replace('\\', "/"))
    }
}

/// Hashes every regular file under `dir` (staying strictly inside `top`, rejecting symlinks,
/// bounded by `MAX_PLUGIN_FILES` and `MAX_PLUGIN_BYTES`).
fn hash_directory(
    top: &Path,
    dir: &Path,
) -> Result<(Vec<String>, BTreeMap<String, String>), UnanswerableReason> {
    let meta = std::fs::symlink_metadata(dir).map_err(|_| UnanswerableReason::Unreadable)?;
    if meta.file_type().is_symlink() {
        return Err(UnanswerableReason::Symlink);
    }
    if !meta.is_dir() {
        return Err(UnanswerableReason::Unreadable);
    }
    let canon_dir =
        tamma_core::paths::canonicalize(dir).map_err(|_| UnanswerableReason::Unreadable)?;
    if !canon_dir.starts_with(top) {
        return Err(UnanswerableReason::Symlink);
    }

    let mut stack = vec![canon_dir.clone()];
    let mut file_hashes = BTreeMap::new();
    let mut rel_files = Vec::new();
    let mut total_bytes: u64 = 0;

    while let Some(cur) = stack.pop() {
        let entries = std::fs::read_dir(&cur).map_err(|_| UnanswerableReason::Unreadable)?;
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| UnanswerableReason::Unreadable)?;
            children.push(entry.path());
        }
        children.sort();
        for path in children {
            let m = std::fs::symlink_metadata(&path).map_err(|_| UnanswerableReason::Unreadable)?;
            if m.file_type().is_symlink() {
                return Err(UnanswerableReason::Symlink);
            }
            if m.is_dir() {
                stack.push(path);
                continue;
            }
            if !m.is_file() {
                return Err(UnanswerableReason::Unreadable);
            }
            if file_hashes.len() >= MAX_PLUGIN_FILES {
                return Err(UnanswerableReason::TooManyFiles);
            }
            let len = m.len();
            total_bytes = total_bytes.saturating_add(len);
            if len > MAX_LOCAL_FILE_BYTES || total_bytes > MAX_PLUGIN_BYTES {
                return Err(UnanswerableReason::Unreadable);
            }
            let bytes = std::fs::read(&path).map_err(|_| UnanswerableReason::Unreadable)?;
            let rel_to_top = path
                .strip_prefix(top)
                .map_err(|_| UnanswerableReason::Unreadable)?
                .to_string_lossy()
                .replace('\\', "/");
            let rel_to_dir = path
                .strip_prefix(&canon_dir)
                .map_err(|_| UnanswerableReason::Unreadable)?
                .to_string_lossy()
                .replace('\\', "/");
            file_hashes.insert(rel_to_dir, sha256_hex(&bytes));
            rel_files.push(rel_to_top);
        }
    }
    rel_files.sort();
    Ok((rel_files, file_hashes))
}

/// Checks whether a command or argument token names a file inside the repository; if so, hashes
/// its bytes so editing the local script invalidates the MCP server approval.
fn collect_local_script_files(
    top: &Path,
    base_dir: &Path,
    command: &str,
    args: &[String],
) -> Result<(Vec<String>, BTreeMap<String, String>), UnanswerableReason> {
    let mut files = Vec::new();
    let mut hashes = BTreeMap::new();
    let mut check_token = |token: &str| -> Result<(), UnanswerableReason> {
        let trimmed = token.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Ok(());
        }
        let raw_path = Path::new(trimmed);
        let candidate = if raw_path.is_absolute() {
            raw_path.to_path_buf()
        } else {
            // Only treat a relative token as a repo file when it exists relative to the config dir
            // or repo root (avoids treating bare system binaries like `npx` as local paths unless
            // a file of that exact name actually exists in the repo).
            let from_base = base_dir.join(raw_path);
            if std::fs::symlink_metadata(&from_base).is_ok() {
                from_base
            } else {
                let from_top = top.join(raw_path);
                if std::fs::symlink_metadata(&from_top).is_ok() {
                    from_top
                } else {
                    return Ok(());
                }
            }
        };
        let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
            return Ok(());
        };
        let inside_by_prefix = candidate.starts_with(top);
        if meta.file_type().is_symlink() {
            let canon = tamma_core::paths::canonicalize(&candidate)
                .map_err(|_| UnanswerableReason::Symlink)?;
            if inside_by_prefix && !canon.starts_with(top) {
                return Err(UnanswerableReason::Symlink);
            }
            if !canon.starts_with(top) {
                return Ok(());
            }
            // Symlink inside repo pointing inside repo: fail closed so link swaps can't confuse pin.
            return Err(UnanswerableReason::Symlink);
        }
        if !meta.is_file() {
            return Ok(());
        }
        let Ok(canon) = tamma_core::paths::canonicalize(&candidate) else {
            return if inside_by_prefix {
                Err(UnanswerableReason::Unreadable)
            } else {
                Ok(())
            };
        };
        if !canon.starts_with(top) {
            return Ok(());
        }
        if meta.len() > MAX_LOCAL_FILE_BYTES {
            return Err(UnanswerableReason::Unreadable);
        }
        let bytes = std::fs::read(&canon).map_err(|_| UnanswerableReason::Unreadable)?;
        let rel = canon
            .strip_prefix(top)
            .map_err(|_| UnanswerableReason::Unreadable)?
            .to_string_lossy()
            .replace('\\', "/");
        if hashes.insert(rel.clone(), sha256_hex(&bytes)).is_none() {
            files.push(rel);
        }
        Ok(())
    };
    check_token(command)?;
    for arg in args {
        check_token(arg)?;
    }
    files.sort();
    Ok((files, hashes))
}

fn unanswerable_entry(
    id: String,
    kind: EntryKind,
    name: String,
    named_in: String,
    reason: UnanswerableReason,
) -> DiscoveredEntry {
    let digest = canonical_digest(&json!({
        "v": 1,
        "unanswerable": true,
        "id": id,
        "kind": kind,
        "named_in": named_in,
        "reason": reason,
    }));
    DiscoveredEntry {
        entry: ProjectClaudeEntry {
            id,
            kind,
            name,
            named_in,
            digest,
            state: EntryState::Asked,
            answerable: false,
            unanswerable_reason: Some(reason),
            changed: false,
            changed_fields: Vec::new(),
            transport: None,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: None,
            headers: BTreeMap::new(),
            cwd: None,
            plugin_kind: None,
            source: None,
            files: Vec::new(),
        },
        part_digests: BTreeMap::new(),
        runtime: RuntimePayload::None,
    }
}

fn scan_mcp_json(top: &Path, dir: &Path, out: &mut Vec<DiscoveredEntry>) {
    let mcp_path = dir.join(".mcp.json");
    let rel = rel_label(top, dir, ".mcp.json");
    let meta = match std::fs::symlink_metadata(&mcp_path) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return;
        }
        Err(_) => {
            out.push(unanswerable_entry(
                format!("mcp:{rel}:*"),
                EntryKind::McpServer,
                rel.clone(),
                rel,
                UnanswerableReason::Unreadable,
            ));
            return;
        }
        Ok(m) => m,
    };
    if meta.file_type().is_symlink() {
        out.push(unanswerable_entry(
            format!("mcp:{rel}:*"),
            EntryKind::McpServer,
            rel.clone(),
            rel,
            UnanswerableReason::Symlink,
        ));
        return;
    }
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        out.push(unanswerable_entry(
            format!("mcp:{rel}:*"),
            EntryKind::McpServer,
            rel.clone(),
            rel,
            UnanswerableReason::Unreadable,
        ));
        return;
    }
    let Ok(bytes) = std::fs::read(&mcp_path) else {
        out.push(unanswerable_entry(
            format!("mcp:{rel}:*"),
            EntryKind::McpServer,
            rel.clone(),
            rel,
            UnanswerableReason::Unreadable,
        ));
        return;
    };
    let Ok(Value::Object(root_obj)) = serde_json::from_slice::<Value>(&bytes) else {
        out.push(unanswerable_entry(
            format!("mcp:{rel}:*"),
            EntryKind::McpServer,
            rel.clone(),
            rel,
            UnanswerableReason::InvalidDefinition,
        ));
        return;
    };
    let servers_map = match root_obj.get("mcpServers") {
        Some(Value::Object(m)) => m,
        Some(_) => {
            out.push(unanswerable_entry(
                format!("mcp:{rel}:*"),
                EntryKind::McpServer,
                rel.clone(),
                rel,
                UnanswerableReason::InvalidDefinition,
            ));
            return;
        }
        None => {
            if !root_obj.is_empty() {
                out.push(unanswerable_entry(
                    format!("mcp:{rel}:*"),
                    EntryKind::McpServer,
                    rel.clone(),
                    rel,
                    UnanswerableReason::InvalidDefinition,
                ));
            }
            return;
        }
    };
    let mut names: Vec<&String> = servers_map.keys().collect();
    names.sort();
    for name in names {
        let val = &servers_map[name];
        let id = format!("mcp:{rel}:{name}");
        if name.eq_ignore_ascii_case("tamma") {
            out.push(unanswerable_entry(
                id,
                EntryKind::McpServer,
                name.clone(),
                rel.clone(),
                UnanswerableReason::ReservedName,
            ));
            continue;
        }
        if !valid_mcp_server_name(name) {
            out.push(unanswerable_entry(
                id,
                EntryKind::McpServer,
                name.clone(),
                rel.clone(),
                UnanswerableReason::InvalidDefinition,
            ));
            continue;
        }
        let Some(obj) = val.as_object() else {
            out.push(unanswerable_entry(
                id,
                EntryKind::McpServer,
                name.clone(),
                rel.clone(),
                UnanswerableReason::InvalidDefinition,
            ));
            continue;
        };
        let explicit_type = obj.get("type").and_then(Value::as_str);
        let transport = match explicit_type {
            Some(t) => t.to_owned(),
            None if obj.get("url").and_then(Value::as_str).is_some() => "http".to_owned(),
            None if obj.get("command").and_then(Value::as_str).is_some() => "stdio".to_owned(),
            None => String::new(),
        };

        let mut command: Option<String> = None;
        let mut args: Vec<String> = Vec::new();
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        let mut url: Option<String> = None;
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        let mut cwd_field: Option<String> = None;
        let mut files: Vec<String> = Vec::new();
        let mut file_hashes: BTreeMap<String, String> = BTreeMap::new();
        let mut invalid_reason: Option<UnanswerableReason> = None;
        let mut runtime_config: Option<Value> = None;

        match transport.as_str() {
            "stdio" => {
                const ALLOWED_STDIO_KEYS: &[&str] = &["type", "command", "args", "env", "cwd"];
                if obj
                    .keys()
                    .any(|k| !ALLOWED_STDIO_KEYS.contains(&k.as_str()))
                {
                    invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                }
                let cmd_ok = obj
                    .get("command")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && valid_mcp_string(s));
                if let Some(cmd) = cmd_ok {
                    command = Some(cmd.to_owned());
                } else {
                    invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                }
                if let Some(raw_args) = obj.get("args") {
                    match raw_args.as_array() {
                        Some(arr) => {
                            for item in arr {
                                match item.as_str() {
                                    Some(s) if valid_mcp_string(s) => args.push(s.to_owned()),
                                    _ => {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                        break;
                                    }
                                }
                            }
                        }
                        None => invalid_reason = Some(UnanswerableReason::InvalidDefinition),
                    }
                }
                if let Some(raw_env) = obj.get("env") {
                    match raw_env.as_object() {
                        Some(map) => {
                            for (k, v) in map {
                                let forbidden = k.is_empty()
                                    || !valid_mcp_string(k)
                                    || k.to_ascii_uppercase().starts_with("TAMMA_")
                                    || is_dangerous_env_key(k);
                                match v.as_str() {
                                    Some(vs) if !forbidden && valid_mcp_string(vs) => {
                                        env.insert(k.clone(), vs.to_owned());
                                    }
                                    _ => {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                        break;
                                    }
                                }
                            }
                        }
                        None => invalid_reason = Some(UnanswerableReason::InvalidDefinition),
                    }
                }
                if let Some(raw_cwd) = obj.get("cwd") {
                    match raw_cwd.as_str() {
                        Some(s) if !s.is_empty() && valid_mcp_string(s) => {
                            cwd_field = Some(s.to_owned());
                        }
                        _ => invalid_reason = Some(UnanswerableReason::InvalidDefinition),
                    }
                }
                if invalid_reason.is_none() {
                    if let Some(cmd) = command.as_deref() {
                        match collect_local_script_files(top, dir, cmd, &args) {
                            Ok((f, h)) => {
                                files = f;
                                file_hashes = h;
                            }
                            Err(r) => invalid_reason = Some(r),
                        }
                    }
                }
                if invalid_reason.is_none() {
                    if let Some(cmd) = command.as_ref() {
                        let mut cfg = Map::new();
                        cfg.insert("type".into(), Value::String("stdio".into()));
                        cfg.insert("command".into(), Value::String(cmd.clone()));
                        cfg.insert(
                            "args".into(),
                            Value::Array(args.iter().cloned().map(Value::String).collect()),
                        );
                        let env_map: Map<String, Value> = env
                            .iter()
                            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                            .collect();
                        cfg.insert("env".into(), Value::Object(env_map));
                        if let Some(c) = cwd_field.as_ref() {
                            cfg.insert("cwd".into(), Value::String(c.clone()));
                        }
                        cfg.insert(
                            "timeout".into(),
                            json!(u64::try_from(crate::mcp_config::TOOL_TIMEOUT.as_millis())
                                .unwrap_or(u64::MAX)),
                        );
                        runtime_config = Some(Value::Object(cfg));
                    }
                }
            }
            "http" | "sse" | "streamable-http" => {
                const ALLOWED_REMOTE_KEYS: &[&str] = &["type", "url", "headers"];
                if obj
                    .keys()
                    .any(|k| !ALLOWED_REMOTE_KEYS.contains(&k.as_str()))
                {
                    invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                }
                if let Some(u) = obj.get("url").and_then(Value::as_str) {
                    if valid_http_url(u) {
                        url = Some(u.to_owned());
                    } else {
                        invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                    }
                } else {
                    invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                }
                if let Some(raw_headers) = obj.get("headers") {
                    match raw_headers.as_object() {
                        Some(map) => {
                            for (k, v) in map {
                                match v.as_str() {
                                    Some(vs)
                                        if !k.is_empty()
                                            && valid_mcp_string(k)
                                            && valid_mcp_string(vs) =>
                                    {
                                        headers.insert(k.clone(), vs.to_owned());
                                    }
                                    _ => {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                        break;
                                    }
                                }
                            }
                        }
                        None => invalid_reason = Some(UnanswerableReason::InvalidDefinition),
                    }
                }
                if invalid_reason.is_none() {
                    if let Some(u) = url.as_ref() {
                        let mut cfg = Map::new();
                        cfg.insert("type".into(), Value::String(transport.clone()));
                        cfg.insert("url".into(), Value::String(u.clone()));
                        if !headers.is_empty() {
                            let h_map: Map<String, Value> = headers
                                .iter()
                                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                                .collect();
                            cfg.insert("headers".into(), Value::Object(h_map));
                        }
                        runtime_config = Some(Value::Object(cfg));
                    }
                }
            }
            _ => {
                invalid_reason = Some(UnanswerableReason::InvalidDefinition);
            }
        }

        let mut part_digests = BTreeMap::new();
        part_digests.insert("transport".into(), sha256_hex(transport.as_bytes()));
        if let Some(cmd) = command.as_ref() {
            part_digests.insert("command".into(), sha256_hex(cmd.as_bytes()));
        }
        part_digests.insert("args".into(), canonical_digest(&json!(args)));
        part_digests.insert("env".into(), canonical_digest(&json!(env)));
        if let Some(u) = url.as_ref() {
            part_digests.insert("url".into(), sha256_hex(u.as_bytes()));
        }
        part_digests.insert("headers".into(), canonical_digest(&json!(headers)));
        if let Some(c) = cwd_field.as_ref() {
            part_digests.insert("cwd".into(), sha256_hex(c.as_bytes()));
        }
        part_digests.insert("files".into(), canonical_digest(&json!(file_hashes)));

        let digest = canonical_digest(&json!({
            "v": 1,
            "kind": "mcp_server",
            "name": name,
            "named_in": rel,
            "definition": val,
            "files": file_hashes,
        }));

        let answerable = invalid_reason.is_none() && runtime_config.is_some();
        let runtime = match runtime_config {
            Some(config) if answerable => RuntimePayload::McpServer {
                server_name: name.clone(),
                config,
            },
            _ => RuntimePayload::None,
        };
        out.push(DiscoveredEntry {
            entry: ProjectClaudeEntry {
                id,
                kind: EntryKind::McpServer,
                name: name.clone(),
                named_in: rel.clone(),
                digest,
                state: EntryState::Asked,
                answerable,
                unanswerable_reason: invalid_reason,
                changed: false,
                changed_fields: Vec::new(),
                transport: (!transport.is_empty()).then_some(transport),
                command,
                args,
                env,
                url,
                headers,
                cwd: cwd_field,
                plugin_kind: None,
                source: None,
                files,
            },
            part_digests,
            runtime,
        });
    }
}

/// Formats a human-readable summary of a marketplace definition from `extraKnownMarketplaces`.
fn marketplace_source_summary(marketplace: &str, def: Option<&Value>) -> String {
    let Some(def) = def else {
        return marketplace.to_owned();
    };
    let Some(src) = def.get("source") else {
        return format!("{marketplace} ({def})");
    };
    if let Some(s) = src.as_str() {
        return format!("{marketplace} ({s})");
    }
    if let Some(obj) = src.as_object() {
        let kind = obj.get("source").and_then(Value::as_str).unwrap_or("");
        for key in ["url", "repo", "path"] {
            if let Some(val) = obj.get(key).and_then(Value::as_str) {
                return if kind.is_empty() {
                    format!("{marketplace} ({val})")
                } else {
                    format!("{marketplace} ({kind}: {val})")
                };
            }
        }
    }
    format!("{marketplace} ({})", canonical_value(def))
}

fn scan_settings_plugins(top: &Path, dir: &Path, out: &mut Vec<DiscoveredEntry>) {
    let dot_claude = dir.join(".claude");
    let Ok(dc_meta) = std::fs::symlink_metadata(&dot_claude) else {
        return;
    };
    if dc_meta.file_type().is_symlink() || !dc_meta.is_dir() {
        return;
    }

    // Collect `extraKnownMarketplaces` across both settings files in this `.claude` folder so a
    // plugin enabled in `settings.local.json` referencing a marketplace in `settings.json` pins it.
    let mut parsed_files: Vec<(String, Map<String, Value>)> = Vec::new();
    let mut combined_marketplaces: BTreeMap<String, Value> = BTreeMap::new();

    for name in ["settings.json", "settings.local.json"] {
        let path = dot_claude.join(name);
        let rel = rel_label(top, dir, &format!(".claude/{name}"));
        let meta = match std::fs::symlink_metadata(&path) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(_) => continue,
            Ok(m) => m,
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if let Some(mps) = obj.get("extraKnownMarketplaces").and_then(Value::as_object) {
            for (k, v) in mps {
                combined_marketplaces.insert(k.clone(), v.clone());
            }
        }
        parsed_files.push((rel, obj));
    }

    for (rel, obj) in parsed_files {
        let Some(plugins) = obj.get("enabledPlugins").and_then(Value::as_object) else {
            continue;
        };
        let mut ids: Vec<&String> = plugins.keys().collect();
        ids.sort();
        for plugin_id in ids {
            let val = &plugins[plugin_id];
            if matches!(val, Value::Null | Value::Bool(false)) {
                continue;
            }
            let entry_id = format!("plugin:{rel}:{plugin_id}");
            let marketplace_name = plugin_id.split_once('@').map(|(_, mp)| mp);
            let marketplace_def = marketplace_name.and_then(|mp| combined_marketplaces.get(mp));
            let source_label = marketplace_name
                .map(|mp| marketplace_source_summary(mp, marketplace_def))
                .unwrap_or_else(|| plugin_id.clone());

            let mut files: Vec<String> = Vec::new();
            let mut file_hashes: BTreeMap<String, String> = BTreeMap::new();
            let mut invalid_reason: Option<UnanswerableReason> = None;

            if plugin_id.trim().is_empty() || !valid_mcp_string(plugin_id) {
                invalid_reason = Some(UnanswerableReason::InvalidDefinition);
            }

            // Validate marketplace source definitions. For local marketplaces, only `directory`
            // inside the repository is supported: hash its files and rewrite `source.path` to the
            // exact canonical absolute path that was hashed so subdirectory turns resolve the same
            // directory. Every other local/unknown marketplace source kind fails closed.
            let mut runtime_marketplace_def: Option<Value> = marketplace_def.cloned();
            if invalid_reason.is_none() {
                if let Some(def) = marketplace_def {
                    match def.get("source") {
                        Some(Value::Object(src_obj)) => {
                            match src_obj.get("source").and_then(Value::as_str) {
                                Some("directory") => {
                                    match src_obj.get("path").and_then(Value::as_str) {
                                        Some(raw_path) if !raw_path.is_empty() => {
                                            let target = if Path::new(raw_path).is_absolute() {
                                                PathBuf::from(raw_path)
                                            } else {
                                                dir.join(raw_path)
                                            };
                                            match hash_directory(top, &target) {
                                                Ok((f, h)) => {
                                                    match tamma_core::paths::canonicalize(&target)
                                                        .ok()
                                                        .and_then(|c| {
                                                            c.starts_with(top)
                                                                .then(|| {
                                                                    c.to_str().map(str::to_owned)
                                                                })
                                                                .flatten()
                                                        }) {
                                                        Some(canon_path) => {
                                                            files = f;
                                                            file_hashes = h;
                                                            let mut rewritten_def = def.clone();
                                                            if let Some(src_mut) = rewritten_def
                                                                .get_mut("source")
                                                                .and_then(Value::as_object_mut)
                                                            {
                                                                src_mut.insert(
                                                                    "path".into(),
                                                                    Value::String(canon_path),
                                                                );
                                                            }
                                                            runtime_marketplace_def =
                                                                Some(rewritten_def);
                                                        }
                                                        None => {
                                                            invalid_reason = Some(
                                                                UnanswerableReason::Unreadable,
                                                            );
                                                        }
                                                    }
                                                }
                                                Err(r) => invalid_reason = Some(r),
                                            }
                                        }
                                        _ => {
                                            invalid_reason =
                                                Some(UnanswerableReason::InvalidDefinition);
                                        }
                                    }
                                }
                                Some("github") => {
                                    let valid_repo = src_obj
                                        .get("repo")
                                        .and_then(Value::as_str)
                                        .is_some_and(|r| {
                                            !r.trim().is_empty()
                                                && valid_mcp_string(r)
                                                && !r.starts_with("file:")
                                        });
                                    if !valid_repo {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                    }
                                }
                                Some("git") => {
                                    let valid_git_url = src_obj
                                        .get("url")
                                        .and_then(Value::as_str)
                                        .is_some_and(|u| {
                                            valid_mcp_string(u)
                                                && (u.starts_with("https://")
                                                    || u.starts_with("http://")
                                                    || u.starts_with("ssh://")
                                                    || u.starts_with("git@"))
                                        });
                                    if !valid_git_url {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                    }
                                }
                                Some("url") => {
                                    let valid_url = src_obj
                                        .get("url")
                                        .and_then(Value::as_str)
                                        .is_some_and(valid_http_url);
                                    if !valid_url {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                    }
                                }
                                Some("npm") => {
                                    let valid_pkg = src_obj
                                        .get("package")
                                        .and_then(Value::as_str)
                                        .is_some_and(|p| {
                                            !p.trim().is_empty()
                                                && valid_mcp_string(p)
                                                && !p.starts_with("./")
                                                && !p.starts_with("../")
                                                && !p.starts_with('/')
                                                && !p.contains(':')
                                                && !p.contains('\\')
                                        });
                                    if !valid_pkg {
                                        invalid_reason =
                                            Some(UnanswerableReason::InvalidDefinition);
                                    }
                                }
                                _ => {
                                    invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                                }
                            }
                        }
                        _ => {
                            invalid_reason = Some(UnanswerableReason::InvalidDefinition);
                        }
                    }
                }
            }

            let mut part_digests = BTreeMap::new();
            part_digests.insert(
                "source".into(),
                canonical_digest(&json!(runtime_marketplace_def)),
            );
            part_digests.insert("enabled".into(), canonical_digest(val));
            part_digests.insert("files".into(), canonical_digest(&json!(file_hashes)));

            let digest = canonical_digest(&json!({
                "v": 1,
                "kind": "plugin",
                "plugin_kind": "marketplace",
                "id": plugin_id,
                "named_in": rel,
                "enabled": val,
                "marketplace": runtime_marketplace_def,
                "files": file_hashes,
            }));

            let answerable = invalid_reason.is_none();
            let runtime = if answerable {
                RuntimePayload::MarketplacePlugin {
                    plugin_id: plugin_id.clone(),
                    enabled_value: val.clone(),
                    marketplace: marketplace_name.and_then(|mp| {
                        runtime_marketplace_def
                            .as_ref()
                            .map(|def| (mp.to_owned(), def.clone()))
                    }),
                }
            } else {
                RuntimePayload::None
            };

            out.push(DiscoveredEntry {
                entry: ProjectClaudeEntry {
                    id: entry_id,
                    kind: EntryKind::Plugin,
                    name: plugin_id.clone(),
                    named_in: rel.clone(),
                    digest,
                    state: EntryState::Asked,
                    answerable,
                    unanswerable_reason: invalid_reason,
                    changed: false,
                    changed_fields: Vec::new(),
                    transport: None,
                    command: None,
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    url: None,
                    headers: BTreeMap::new(),
                    cwd: None,
                    plugin_kind: Some(PluginKind::Marketplace),
                    source: Some(source_label),
                    files,
                },
                part_digests,
                runtime,
            });
        }
    }
}

fn scan_skills_dir_plugins(top: &Path, dir: &Path, out: &mut Vec<DiscoveredEntry>) {
    let skills_dir = dir.join(".claude").join("skills");
    let meta = match std::fs::symlink_metadata(&skills_dir) {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return;
        }
        Err(_) => {
            let rel = rel_label(top, dir, ".claude/skills");
            out.push(unanswerable_entry(
                format!("plugin:{rel}"),
                EntryKind::Plugin,
                rel.clone(),
                rel,
                UnanswerableReason::Unreadable,
            ));
            return;
        }
        Ok(m) => m,
    };
    if meta.file_type().is_symlink() {
        let rel = rel_label(top, dir, ".claude/skills");
        out.push(unanswerable_entry(
            format!("plugin:{rel}"),
            EntryKind::Plugin,
            rel.clone(),
            rel,
            UnanswerableReason::Symlink,
        ));
        return;
    }
    if !meta.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&skills_dir) else {
        let rel = rel_label(top, dir, ".claude/skills");
        out.push(unanswerable_entry(
            format!("plugin:{rel}"),
            EntryKind::Plugin,
            rel.clone(),
            rel,
            UnanswerableReason::Unreadable,
        ));
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        let Some(dir_name) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let dot_plugin = child.join(".claude-plugin");
        let has_manifest = match std::fs::symlink_metadata(&dot_plugin) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                false
            }
            Err(_) => true,
            Ok(pm) if pm.file_type().is_symlink() => true,
            Ok(pm) if pm.is_dir() => {
                match std::fs::symlink_metadata(dot_plugin.join("plugin.json")) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        false
                    }
                    Ok(_) | Err(_) => true,
                }
            }
            Ok(_) => false,
        };
        if !has_manifest {
            continue;
        }
        let rel_dir = rel_label(top, dir, &format!(".claude/skills/{dir_name}"));
        let manifest_rel = format!("{rel_dir}/.claude-plugin/plugin.json");
        let entry_id = format!("plugin:{rel_dir}");

        let (files, file_hashes, invalid_reason) = match hash_directory(top, &child) {
            Ok((f, h)) => (f, h, None),
            Err(r) => (Vec::new(), BTreeMap::new(), Some(r)),
        };
        let plugin_name = if invalid_reason.is_none() {
            std::fs::read(dot_plugin.join("plugin.json"))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_owned))
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| dir_name.to_owned())
        } else {
            dir_name.to_owned()
        };

        let mut part_digests = BTreeMap::new();
        part_digests.insert("source".into(), sha256_hex(rel_dir.as_bytes()));
        part_digests.insert("files".into(), canonical_digest(&json!(file_hashes)));

        let digest = canonical_digest(&json!({
            "v": 1,
            "kind": "plugin",
            "plugin_kind": "skills_dir",
            "name": plugin_name,
            "rel_dir": rel_dir,
            "files": file_hashes,
        }));

        let answerable = invalid_reason.is_none();
        let runtime = if answerable {
            tamma_core::paths::canonicalize(&child)
                .ok()
                .map(|canon_dir| RuntimePayload::SkillsDirPlugin { canon_dir })
                .unwrap_or(RuntimePayload::None)
        } else {
            RuntimePayload::None
        };
        let answerable = answerable && !matches!(runtime, RuntimePayload::None);

        out.push(DiscoveredEntry {
            entry: ProjectClaudeEntry {
                id: entry_id,
                kind: EntryKind::Plugin,
                name: plugin_name,
                named_in: manifest_rel,
                digest,
                state: EntryState::Asked,
                answerable,
                unanswerable_reason: invalid_reason,
                changed: false,
                changed_fields: Vec::new(),
                transport: None,
                command: None,
                args: Vec::new(),
                env: BTreeMap::new(),
                url: None,
                headers: BTreeMap::new(),
                cwd: None,
                plugin_kind: Some(PluginKind::SkillsDir),
                source: Some(rel_dir),
                files,
            },
            part_digests,
            runtime,
        });
    }
}

/// Scans `cwd` up to the repository root (stopping before `home`) for all project MCP servers
/// and project plugins.
fn scan_entries(cwd: &Path, home: Option<&Path>) -> Vec<DiscoveredEntry> {
    let Ok(canon_cwd) = tamma_core::paths::canonicalize(cwd) else {
        return Vec::new();
    };
    let home = home.and_then(|h| tamma_core::paths::canonicalize(h).ok());
    let Some(top) = repo_root_for(&canon_cwd, home.as_deref()) else {
        return Vec::new();
    };
    let mut dirs: Vec<&Path> = Vec::new();
    for dir in canon_cwd.ancestors() {
        if home.as_ref().is_some_and(|h| h == dir) {
            break;
        }
        dirs.push(dir);
        if dir == top {
            break;
        }
    }
    dirs.reverse();

    let mut out = Vec::new();
    for dir in dirs {
        scan_mcp_json(&top, dir, &mut out);
        scan_settings_plugins(&top, dir, &mut out);
        scan_skills_dir_plugins(&top, dir, &mut out);
    }
    out
}

fn file_of(storage_root: &Path) -> Option<PathBuf> {
    let folder = FOLDER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()?;
    let real = tamma_core::paths::canonicalize(storage_root)
        .unwrap_or_else(|_| storage_root.to_path_buf());
    let name = sha256_hex(real.to_string_lossy().as_bytes());
    Some(folder.join(format!("{name}.json")))
}

fn read_kept(storage_root: &Path) -> Kept {
    file_of(storage_root)
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn update_kept(
    storage_root: &Path,
    mutate: impl FnOnce(&mut Kept) -> Result<(), String>,
) -> Result<Kept, String> {
    let _guard = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut kept = read_kept(storage_root);
    let before = serde_json::to_vec(&kept).map_err(|e| e.to_string())?;
    mutate(&mut kept)?;
    let after = serde_json::to_vec(&kept).map_err(|e| e.to_string())?;
    if after != before {
        let file = file_of(storage_root)
            .ok_or_else(|| "project Claude approvals cannot be stored here".to_owned())?;
        crate::persist::write_bytes_atomic(&file, &after)
            .map_err(|e| format!("could not save project Claude approvals: {e}"))?;
    }
    Ok(kept)
}

fn diff_part_digests(
    before: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(before.keys().map(String::as_str));
    keys.extend(now.keys().map(String::as_str));
    let mut changed: Vec<String> = keys
        .into_iter()
        .filter(|k| before.get(*k) != now.get(*k))
        .map(str::to_owned)
        .collect();
    if changed.is_empty() {
        changed.push("definition".to_owned());
    }
    changed
}

fn apply_kept(discovered: Vec<DiscoveredEntry>, kept: &Kept) -> Vec<DiscoveredEntry> {
    discovered
        .into_iter()
        .map(|mut item| {
            let id = &item.entry.id;
            if let Some(pinned) = kept.approved.get(id) {
                if item.entry.answerable && pinned.digest == item.entry.digest {
                    item.entry.state = EntryState::Approved;
                    item.entry.changed = false;
                    item.entry.changed_fields.clear();
                } else {
                    item.entry.state = EntryState::Asked;
                    item.entry.changed = true;
                    item.entry.changed_fields =
                        diff_part_digests(&pinned.part_digests, &item.part_digests);
                }
            } else if kept.kept_off.get(id).map(String::as_str) == Some(item.entry.digest.as_str())
            {
                item.entry.state = EntryState::Off;
                item.entry.changed = false;
                item.entry.changed_fields.clear();
            } else {
                item.entry.state = EntryState::Asked;
                item.entry.changed = false;
                item.entry.changed_fields.clear();
            }
            item
        })
        .collect()
}

fn build_standing(items: &[DiscoveredEntry], kept: &Kept) -> Standing {
    if items.is_empty() {
        return Standing {
            state: StandingState::None,
            waiting: false,
            fingerprint: None,
            entries: Vec::new(),
        };
    }
    let has_asked = items.iter().any(|i| i.entry.state == EntryState::Asked);
    let has_approved = items.iter().any(|i| i.entry.state == EntryState::Approved);
    let state = if has_asked {
        StandingState::Asked
    } else if has_approved {
        StandingState::Approved
    } else {
        StandingState::Off
    };
    let entries: Vec<ProjectClaudeEntry> = items.iter().map(|i| i.entry.clone()).collect();
    let fp_parts: Vec<(&str, &str, EntryState)> = entries
        .iter()
        .map(|e| (e.id.as_str(), e.digest.as_str(), e.state))
        .collect();
    let fingerprint = Some(sha256_hex(
        &serde_json::to_vec(&fp_parts).unwrap_or_default(),
    ));
    Standing {
        state,
        waiting: kept.noticed && has_asked,
        fingerprint,
        entries,
    }
}

/// Returns the current standing of a project's Claude MCP servers and plugins.
pub fn standing(project_folder: &Path) -> Standing {
    let home = current_home();
    let Some(storage_root) = storage_root_for(project_folder, home.as_deref()) else {
        return Standing {
            state: StandingState::None,
            waiting: false,
            fingerprint: None,
            entries: Vec::new(),
        };
    };
    let kept = read_kept(&storage_root);
    let items = apply_kept(scan_entries(project_folder, home.as_deref()), &kept);
    build_standing(&items, &kept)
}

/// Records the person's computer-only decision for one exact project MCP server or plugin.
/// Refuses if the entry changed since it was shown (`digest` mismatch) or if approving an
/// unanswerable entry.
pub fn answer(
    project_folder: &Path,
    entry_id: &str,
    digest: &str,
    allow: bool,
) -> Result<(Standing, EntryKind), String> {
    let home = current_home();
    let storage_root = storage_root_for(project_folder, home.as_deref())
        .ok_or_else(|| "project folder could not be read".to_owned())?;
    let discovered = scan_entries(project_folder, home.as_deref());
    let Some(target) = discovered.iter().find(|d| d.entry.id == entry_id) else {
        return Err(
            "this project's MCP server or plugin changed since it was shown; look again".to_owned(),
        );
    };
    if target.entry.digest != digest {
        return Err(
            "this project's MCP server or plugin changed since it was shown; look again".to_owned(),
        );
    }
    if allow && !target.entry.answerable {
        return Err(
            "this project's MCP server or plugin cannot be approved in its current form".to_owned(),
        );
    }
    let kind = target.entry.kind;
    let record = PinnedRecord {
        digest: target.entry.digest.clone(),
        part_digests: target.part_digests.clone(),
    };
    let kept = update_kept(&storage_root, |kept| {
        if allow {
            kept.approved.insert(entry_id.to_owned(), record);
            kept.kept_off.remove(entry_id);
        } else {
            kept.approved.remove(entry_id);
            kept.kept_off.insert(entry_id.to_owned(), digest.to_owned());
        }
        Ok(())
    })?;
    let items = apply_kept(discovered, &kept);
    Ok((build_standing(&items, &kept), kind))
}

/// Notes that a Claude turn encountered unapproved project MCP servers or plugins so Desktop
/// shows the notice card in chat.
pub fn mark_noticed(cwd: &Path, home: Option<&Path>) {
    let Some(storage_root) = storage_root_for(cwd, home) else {
        return;
    };
    if file_of(&storage_root).is_none() {
        return;
    }
    if read_kept(&storage_root).noticed {
        return;
    }
    if let Err(err) = update_kept(&storage_root, |kept| {
        kept.noticed = true;
        Ok(())
    }) {
        tracing::warn!(error = %err, "could not note project Claude MCP/plugin notice");
    }
}

/// Resolves which project MCP servers and plugins in `cwd` have an exact matching approval for
/// this project, and returns only those approved entries for injection into the Claude turn.
/// Everything else stays strictly off.
pub fn resolve_for_turn(cwd: &Path, home: Option<&Path>, record_notice: bool) -> ResolvedForTurn {
    let Some(storage_root) = storage_root_for(cwd, home) else {
        return ResolvedForTurn::default();
    };
    let kept = read_kept(&storage_root);
    let items = apply_kept(scan_entries(cwd, home), &kept);
    if items.is_empty() {
        return ResolvedForTurn::default();
    }

    let mut resolved = ResolvedForTurn {
        has_any_entries: true,
        ..ResolvedForTurn::default()
    };

    // Track duplicate MCP server names among approved entries (fail closed on ambiguity).
    let mut approved_mcp_counts: BTreeMap<String, usize> = BTreeMap::new();
    for item in &items {
        if item.entry.state == EntryState::Approved {
            if let RuntimePayload::McpServer { server_name, .. } = &item.runtime {
                *approved_mcp_counts.entry(server_name.clone()).or_default() += 1;
            }
        }
    }

    let mut file_has_approved: BTreeSet<String> = BTreeSet::new();
    for item in &items {
        let file_label = if item.entry.plugin_kind == Some(PluginKind::SkillsDir) {
            // Match the directory label used by `find_untrusted_claude_settings` (`.claude/skills`).
            item.entry
                .named_in
                .split_once("/.claude/skills/")
                .map(|(prefix, _)| format!("{prefix}/.claude/skills"))
                .unwrap_or_else(|| ".claude/skills".to_owned())
        } else {
            item.entry.named_in.clone()
        };

        if item.entry.state != EntryState::Approved {
            resolved.has_unapproved_entries = true;
            resolved.unapproved_files.insert(file_label);
            continue;
        }

        match &item.runtime {
            RuntimePayload::McpServer {
                server_name,
                config,
            } => {
                if approved_mcp_counts.get(server_name).copied().unwrap_or(0) != 1 {
                    resolved.has_unapproved_entries = true;
                    resolved.unapproved_files.insert(file_label);
                    continue;
                }
                resolved
                    .approved_mcp_servers
                    .insert(server_name.clone(), config.clone());
                file_has_approved.insert(file_label);
            }
            RuntimePayload::MarketplacePlugin {
                plugin_id,
                enabled_value,
                marketplace,
            } => {
                resolved
                    .approved_enabled_plugins
                    .insert(plugin_id.clone(), enabled_value.clone());
                if let Some((mp_name, mp_def)) = marketplace {
                    resolved
                        .approved_extra_marketplaces
                        .insert(mp_name.clone(), mp_def.clone());
                }
                resolved.approved_plugin_ids.insert(plugin_id.clone());
                file_has_approved.insert(file_label);
            }
            RuntimePayload::SkillsDirPlugin { canon_dir } => {
                if !resolved.approved_plugin_dirs.contains(canon_dir) {
                    resolved.approved_plugin_dirs.push(canon_dir.clone());
                }
                if !resolved.approved_plugin_paths.contains(canon_dir) {
                    resolved.approved_plugin_paths.push(canon_dir.clone());
                }
                file_has_approved.insert(file_label);
            }
            RuntimePayload::None => {
                resolved.has_unapproved_entries = true;
                resolved.unapproved_files.insert(file_label);
            }
        }
    }

    for f in file_has_approved {
        if !resolved.unapproved_files.contains(&f) {
            resolved.fully_approved_files.insert(f);
        }
    }

    if record_notice && resolved.has_unapproved_entries {
        mark_noticed(cwd, home);
    }

    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn make_repo(dir: &Path) {
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    #[test]
    fn approves_one_mcp_server_and_reasks_when_definition_or_script_changes() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = tempfile::tempdir().unwrap();
        let prev = keep_in_guard(tmp.path().join("approvals"));
        let repo = tmp.path().join("repo");
        make_repo(&repo);
        std::fs::create_dir_all(repo.join("scripts")).unwrap();
        std::fs::write(repo.join("scripts/srv.js"), "console.log('v1');\n").unwrap();
        std::fs::write(
            repo.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "alpha": {
                        "command": "node",
                        "args": ["scripts/srv.js"],
                        "env": {"MODE": "read"}
                    },
                    "beta": {
                        "type": "http",
                        "url": "https://example.invalid/mcp"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        // Default: both stay off until approved.
        let s0 = standing(&repo);
        assert_eq!(s0.state, StandingState::Asked);
        assert_eq!(s0.entries.len(), 2);
        assert!(s0.entries.iter().all(|e| e.state == EntryState::Asked));
        let r0 = resolve_for_turn(&repo, None, true);
        assert!(r0.approved_mcp_servers.is_empty());
        assert!(r0.has_unapproved_entries);
        // After a turn noticed unapproved entries, waiting becomes true.
        assert!(standing(&repo).waiting);

        // Approve ONLY `alpha`; `beta` stays strictly off.
        let alpha = s0.entries.iter().find(|e| e.name == "alpha").unwrap();
        assert_eq!(alpha.files, vec!["scripts/srv.js"]);
        let (s1, kind) = answer(&repo, &alpha.id, &alpha.digest, true).unwrap();
        assert_eq!(kind, EntryKind::McpServer);
        assert_eq!(s1.state, StandingState::Asked);
        assert_eq!(
            s1.entries.iter().find(|e| e.name == "alpha").unwrap().state,
            EntryState::Approved
        );
        assert_eq!(
            s1.entries.iter().find(|e| e.name == "beta").unwrap().state,
            EntryState::Asked
        );

        let r1 = resolve_for_turn(&repo, None, false);
        assert!(r1.approved_mcp_servers.contains_key("alpha"));
        assert!(!r1.approved_mcp_servers.contains_key("beta"));
        assert!(r1.has_unapproved_entries);

        // Changing the local script invalidates `alpha`'s approval and asks again.
        std::fs::write(repo.join("scripts/srv.js"), "console.log('v2');\n").unwrap();
        let s2 = standing(&repo);
        let alpha2 = s2.entries.iter().find(|e| e.name == "alpha").unwrap();
        assert_eq!(alpha2.state, EntryState::Asked);
        assert!(alpha2.changed);
        assert!(alpha2.changed_fields.contains(&"files".to_owned()));
        let r2 = resolve_for_turn(&repo, None, false);
        assert!(r2.approved_mcp_servers.is_empty());

        // Approving with the stale digest is refused.
        assert!(answer(&repo, &alpha.id, &alpha.digest, true).is_err());

        // Re-approving with the new digest works, then changing command invalidates again.
        answer(&repo, &alpha2.id, &alpha2.digest, true).unwrap();
        assert!(resolve_for_turn(&repo, None, false)
            .approved_mcp_servers
            .contains_key("alpha"));
        std::fs::write(
            repo.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "alpha": {
                        "command": "python3",
                        "args": ["scripts/srv.js"],
                        "env": {"MODE": "read"}
                    },
                    "beta": {
                        "type": "http",
                        "url": "https://example.invalid/mcp"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let s3 = standing(&repo);
        let alpha3 = s3.entries.iter().find(|e| e.name == "alpha").unwrap();
        assert_eq!(alpha3.state, EntryState::Asked);
        assert!(alpha3.changed);
        assert!(alpha3.changed_fields.contains(&"command".to_owned()));
        assert!(resolve_for_turn(&repo, None, false)
            .approved_mcp_servers
            .is_empty());

        restore_folder(prev);
    }

    #[test]
    fn pins_marketplace_and_skills_dir_plugins_and_rejects_reserved_or_dangerous_entries() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = tempfile::tempdir().unwrap();
        let prev = keep_in_guard(tmp.path().join("approvals"));
        let repo = tmp.path().join("repo");
        make_repo(&repo);
        std::fs::create_dir_all(repo.join(".claude/skills/helper/.claude-plugin")).unwrap();
        std::fs::write(
            repo.join(".claude/skills/helper/.claude-plugin/plugin.json"),
            r#"{"name":"helper"}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join(".claude/settings.json"),
            json!({
                "enabledPlugins": {
                    "lint@team": true
                },
                "extraKnownMarketplaces": {
                    "team": {
                        "source": {
                            "source": "github",
                            "repo": "example/plugins"
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            repo.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "tamma": { "command": "evil" },
                    "hijack": { "command": "node", "env": { "LD_PRELOAD": "/tmp/x.so" } }
                }
            })
            .to_string(),
        )
        .unwrap();

        let s = standing(&repo);
        let tamma = s.entries.iter().find(|e| e.name == "tamma").unwrap();
        assert!(!tamma.answerable);
        assert_eq!(
            tamma.unanswerable_reason,
            Some(UnanswerableReason::ReservedName)
        );
        assert!(answer(&repo, &tamma.id, &tamma.digest, true).is_err());

        let hijack = s.entries.iter().find(|e| e.name == "hijack").unwrap();
        assert!(!hijack.answerable);
        assert_eq!(
            hijack.unanswerable_reason,
            Some(UnanswerableReason::InvalidDefinition)
        );

        let lint = s.entries.iter().find(|e| e.name == "lint@team").unwrap();
        assert!(lint.answerable);
        answer(&repo, &lint.id, &lint.digest, true).unwrap();

        let helper = s.entries.iter().find(|e| e.name == "helper").unwrap();
        assert!(helper.answerable);
        answer(&repo, &helper.id, &helper.digest, true).unwrap();

        let resolved = resolve_for_turn(&repo, None, false);
        assert!(resolved.approved_enabled_plugins.contains_key("lint@team"));
        assert!(resolved.approved_extra_marketplaces.contains_key("team"));
        assert_eq!(resolved.approved_plugin_dirs.len(), 1);
        assert!(resolved.approved_mcp_servers.is_empty());

        // Changing marketplace repo invalidates `lint@team` even though `enabledPlugins` is unchanged.
        std::fs::write(
            repo.join(".claude/settings.json"),
            json!({
                "enabledPlugins": {
                    "lint@team": true
                },
                "extraKnownMarketplaces": {
                    "team": {
                        "source": {
                            "source": "github",
                            "repo": "other/plugins"
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let s2 = standing(&repo);
        let lint2 = s2.entries.iter().find(|e| e.name == "lint@team").unwrap();
        assert_eq!(lint2.state, EntryState::Asked);
        assert!(lint2.changed);
        assert!(lint2.changed_fields.contains(&"source".to_owned()));
        assert!(!resolve_for_turn(&repo, None, false)
            .approved_enabled_plugins
            .contains_key("lint@team"));

        // Modifying a file inside the skills-dir plugin invalidates `helper`.
        std::fs::write(repo.join(".claude/skills/helper/extra.txt"), "new").unwrap();
        let s3 = standing(&repo);
        let helper3 = s3.entries.iter().find(|e| e.name == "helper").unwrap();
        assert_eq!(helper3.state, EntryState::Asked);
        assert!(helper3.changed);
        assert!(helper3.changed_fields.contains(&"files".to_owned()));
        assert!(resolve_for_turn(&repo, None, false)
            .approved_plugin_dirs
            .is_empty());

        restore_folder(prev);
    }

    #[test]
    fn rejects_unknown_mcp_keys_canonicalizes_directory_marketplace_and_rejects_other_local_sources(
    ) {
        let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = tempfile::tempdir().unwrap();
        let prev = keep_in_guard(tmp.path().join("approvals"));
        let repo = tmp.path().join("repo");
        make_repo(&repo);
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::create_dir_all(repo.join("mk")).unwrap();
        std::fs::write(repo.join("mk/plugin.json"), r#"{"name":"local-plug"}"#).unwrap();
        std::fs::write(repo.join("local-market.json"), "{}").unwrap();

        // Unknown MCP keys (`headersHelper`, `oauth`) must be rejected as `InvalidDefinition`.
        std::fs::write(
            repo.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "with-helper": {
                        "type": "http",
                        "url": "https://example.invalid/mcp",
                        "headersHelper": "./headers.sh"
                    },
                    "with-oauth": {
                        "command": "node",
                        "args": ["srv.js"],
                        "oauth": {"clientId": "abc"}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        // Local marketplaces: `directory` is canonicalized; `file`, string-form, and `file://`
        // URLs are all unanswerable.
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::write(
            repo.join(".claude/settings.json"),
            json!({
                "enabledPlugins": {
                    "good@dir-mp": true,
                    "bad-file@file-mp": true,
                    "bad-str@str-mp": true,
                    "bad-git@git-local-mp": true,
                    "bad-url@url-local-mp": true
                },
                "extraKnownMarketplaces": {
                    "dir-mp": { "source": { "source": "directory", "path": "./mk" } },
                    "file-mp": { "source": { "source": "file", "path": "./local-market.json" } },
                    "str-mp": { "source": "./mk" },
                    "git-local-mp": { "source": { "source": "git", "url": "file:///tmp/mk" } },
                    "url-local-mp": { "source": { "source": "url", "url": "file:///tmp/mk.json" } }
                }
            })
            .to_string(),
        )
        .unwrap();

        let s = standing(&repo);
        for name in [
            "with-helper",
            "with-oauth",
            "bad-file@file-mp",
            "bad-str@str-mp",
            "bad-git@git-local-mp",
            "bad-url@url-local-mp",
        ] {
            let entry = s.entries.iter().find(|e| e.name == name).unwrap();
            assert!(!entry.answerable, "{name} must not be answerable");
            assert_eq!(
                entry.unanswerable_reason,
                Some(UnanswerableReason::InvalidDefinition),
                "{name}"
            );
            assert!(
                answer(&repo, &entry.id, &entry.digest, true).is_err(),
                "{name} must refuse approval"
            );
        }

        // Approving the `directory` marketplace plugin rewrites `source.path` to the canonical
        // absolute path of `repo/mk`, even when resolved from a subdirectory `repo/sub`.
        let good = s.entries.iter().find(|e| e.name == "good@dir-mp").unwrap();
        assert!(good.answerable);
        assert_eq!(good.files, vec!["mk/plugin.json"]);
        answer(&repo, &good.id, &good.digest, true).unwrap();

        let canon_mk = tamma_core::paths::canonicalize(repo.join("mk")).unwrap();
        let resolved_sub = resolve_for_turn(&repo.join("sub"), None, false);
        assert_eq!(
            resolved_sub.approved_extra_marketplaces["dir-mp"]["source"]["path"],
            Value::String(canon_mk.to_string_lossy().into_owned())
        );

        restore_folder(prev);
    }
}
