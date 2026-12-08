//! Build caches (#200): build outputs Tamma knows can be rebuilt, and package managers' global
//! download caches. A full build disk (hundreds of GB of cargo `target` folders) blocks work;
//! this is the section that clears it.
//!
//! | Row (category) | What | Action |
//! |---|---|---|
//! | `cargo_target` | a `target` folder next to a `Cargo.toml`, with cargo's `CACHEDIR.TAG` or `.rustc_info.json` | `cache.clear.rebuildable` (30) |
//! | `node_modules` | a `node_modules` folder next to a `package.json` | `cache.clear.rebuildable` |
//! | `web_build` | a `.next`, `dist` or `build` folder next to a `package.json` | `cache.clear.rebuildable` |
//! | `cargo_shared_build` | a shared cargo build folder **Tamma recorded as its own** | `cache.clear.rebuildable` |
//! | `xcode_derived_data` | Xcode DerivedData of Tamma's own builds (recorded as its own) | `cache.clear.rebuildable` |
//! | `cargo_registry`, `pnpm_store`, `gradle_caches` | package managers' global caches | `cache.clear.package_global` (60) |
//!
//! Tamma's own run scratch is the `scratch` section's (`storage.clear.scratch`), which the
//! Free space flow offers next to these rows.
//!
//! What may go, all of it checked again for every item right before it is removed:
//!
//! - Only folders on the list above, found by name **and** by the marker beside them, and only
//!   under a tracked project, one of its run worktrees, or a folder Tamma recorded as its own.
//! - A project's or worktree's folder only when git ignores it and tracks nothing in it: never a
//!   source file, never an untracked file the person keeps there. Outside a git repository, or
//!   when git can't answer, nothing in that folder is cleared.
//! - Never a symlink, and never through one: discovery does not follow links, and removal goes
//!   through held folder handles that refuse a link on the way ([`walk::remove_item`]).
//! - A shared folder other tools or sessions use (a global cargo `build-dir`, a folder named
//!   `cargo-build` or `target` anywhere else) is never cleared because of its name. Only one
//!   under `R/caches/` or listed in `R/caches/owned.json` (written by the feature that set it
//!   up) is Tamma's own, and one of those that would reach a home folder, Tamma's folder or a
//!   project is refused.
//! - A worktree's caches go only once its run is finished; a project's own and Tamma's shared
//!   ones only while no agent runs.
//!
//! The receipt, its events and anything Brain may read carry the category, bytes freed and
//! counts, never a path ([`ClearAct::pathless`]).

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;

use super::sections::Locations;
use super::walk::{self, Cancelled};
use super::{ClearAct, ClearError, ClearPlan, Clearing, Freed, Gates, Held, Row, Section};
use super::{SectionReport, SectionStatus};

/// The section's id.
pub(crate) const SECTION: &str = "build_caches";
/// Clears build outputs Tamma knows can be rebuilt.
pub(crate) const CLEAR_REBUILDABLE: &str = tamma_core::disk_full::CLEANUP_ACTION;
/// Empties a package manager's global cache (every project shares it; refilling downloads).
pub(crate) const CLEAR_PACKAGE_GLOBAL: &str = "cache.clear.package_global";

/// Folders below a project or worktree root looked at for caches (the root's children are 1).
const MAX_DEPTH: usize = 4;
/// Folders read per root at most: a huge tree is measured in part, never walked whole.
const MAX_DIRS: usize = 20_000;
/// Never entered while looking: caches themselves and git's own folder.
const NEVER_ENTER: &[&str] = &["node_modules", "target", ".git"];

/// What kind of cache a folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Category {
    CargoTarget,
    NodeModules,
    WebBuild,
    CargoSharedBuild,
    XcodeDerivedData,
    CargoRegistry,
    PnpmStore,
    GradleCaches,
}

impl Category {
    pub(crate) const ALL: [Category; 8] = [
        Category::CargoTarget,
        Category::NodeModules,
        Category::WebBuild,
        Category::CargoSharedBuild,
        Category::XcodeDerivedData,
        Category::CargoRegistry,
        Category::PnpmStore,
        Category::GradleCaches,
    ];

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Category::CargoTarget => "cargo_target",
            Category::NodeModules => "node_modules",
            Category::WebBuild => "web_build",
            Category::CargoSharedBuild => "cargo_shared_build",
            Category::XcodeDerivedData => "xcode_derived_data",
            Category::CargoRegistry => "cargo_registry",
            Category::PnpmStore => "pnpm_store",
            Category::GradleCaches => "gradle_caches",
        }
    }

    /// A package manager's global cache, which every project on this computer shares.
    pub(crate) const fn package_global(self) -> bool {
        matches!(
            self,
            Category::CargoRegistry | Category::PnpmStore | Category::GradleCaches
        )
    }

    pub(crate) const fn action(self) -> &'static str {
        if self.package_global() {
            CLEAR_PACKAGE_GLOBAL
        } else {
            CLEAR_REBUILDABLE
        }
    }

    pub(crate) fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }
}

/// Tracked projects' folders (the threads service's project list).
pub(crate) type ProjectFolders = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;
/// Package managers' global caches on this computer.
pub(crate) type PackageCaches = Arc<dyn Fn() -> Vec<(Category, PathBuf)> + Send + Sync>;

/// The home folder, from the environment.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Where this computer's package managers keep their global caches: `$CARGO_HOME/registry`
/// (else `~/.cargo/registry`), the pnpm store in its default place for this system, and
/// `$GRADLE_USER_HOME/caches` (else `~/.gradle/caches`). Only those that exist.
pub(crate) fn package_caches_from_env() -> Vec<(Category, PathBuf)> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let mut out = vec![
        (
            Category::CargoRegistry,
            env("CARGO_HOME")
                .unwrap_or_else(|| home.join(".cargo"))
                .join("registry"),
        ),
        (
            Category::GradleCaches,
            env("GRADLE_USER_HOME")
                .unwrap_or_else(|| home.join(".gradle"))
                .join("caches"),
        ),
    ];
    let pnpm = if cfg!(target_os = "macos") {
        home.join("Library").join("pnpm").join("store")
    } else if cfg!(windows) {
        env("LOCALAPPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join("pnpm")
            .join("store")
    } else {
        env("XDG_DATA_HOME")
            .unwrap_or_else(|| home.join(".local").join("share"))
            .join("pnpm")
            .join("store")
    };
    out.push((Category::PnpmStore, pnpm));
    out.retain(|(_, p)| real_dir(p));
    out
}

/// Who must be done before an entry may go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    /// A run's worktree: once that run is finished.
    Run(String),
    /// A project's own folder, or a cache every agent may use: while no agent runs.
    AgentsIdle,
}

impl Owner {
    fn free(&self, now: &Held<'_>) -> bool {
        match self {
            Owner::Run(id) => now.finished_runs.contains(id),
            Owner::AgentsIdle => now.agents_idle,
        }
    }
}

/// How an entry is cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// The folder goes (a project's `target`, `node_modules`, …).
    Remove,
    /// What is inside goes; the folder stays (a shared or global cache its tool expects).
    Empty,
}

/// One cache folder that may be cleared.
#[derive(Debug, Clone)]
struct Entry {
    category: Category,
    /// The folder the removal is held below (a project, a worktree, or the cache's parent).
    root: PathBuf,
    path: PathBuf,
    op: Op,
    owner: Owner,
}

/// A real folder (not a link, not a file).
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Which cache `name` (a real folder inside `parent`) is, by its name and the marker beside or
/// inside it.
fn candidate(parent: &Path, name: &str, path: &Path) -> Option<Category> {
    match name {
        "target"
            if parent.join("Cargo.toml").is_file()
                && (path.join("CACHEDIR.TAG").is_file()
                    || path.join(".rustc_info.json").is_file()) =>
        {
            Some(Category::CargoTarget)
        }
        "node_modules" if parent.join("package.json").is_file() => Some(Category::NodeModules),
        ".next" | "dist" | "build" if parent.join("package.json").is_file() => {
            Some(Category::WebBuild)
        }
        _ => None,
    }
}

/// The cache folders below `root`, by name and marker only (git has not been asked yet). Links
/// are never followed: a link is not a real folder, so it is neither a cache nor entered.
fn scan(root: &Path, cancel: &AtomicBool) -> Result<Vec<(Category, PathBuf)>, Cancelled> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut read = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled);
        }
        read += 1;
        if read > MAX_DIRS {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // `file_type` is the entry's own: a link reads as a link, never as its target.
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let path = entry.path();
            if let Some(category) = candidate(&dir, name, &path) {
                out.push((category, path));
            } else if depth + 1 < MAX_DEPTH
                && !name.starts_with('.')
                && !NEVER_ENTER.contains(&name)
            {
                stack.push((path, depth + 1));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// `path` below `root` as git names it (`a/b`), or `None` when it isn't strictly inside or a
/// part isn't plain.
fn rel_slash(root: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rest
        .components()
        .map(|c| match c {
            Component::Normal(p) => p.to_str(),
            _ => None,
        })
        .collect();
    let parts = parts.filter(|p| !p.is_empty())?;
    Some(parts.join("/"))
}

fn split_nul(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// For each of `candidates` (folders below `root`), whether git ignores it and tracks nothing
/// in it. Any doubt (not a repository, git failing) answers `false` for all.
fn git_allows(git: &tamma_git::Git, root: &Path, candidates: &[PathBuf]) -> Vec<bool> {
    let none = || vec![false; candidates.len()];
    let rels: Vec<Option<String>> = candidates.iter().map(|p| rel_slash(root, p)).collect();
    let listed: Vec<&str> = rels.iter().flatten().map(String::as_str).collect();
    if listed.is_empty() {
        return none();
    }
    // Read-only queries (`check-ignore`, `ls-files`): they change nothing.
    let mut input = Vec::new();
    for r in &listed {
        input.extend_from_slice(r.as_bytes());
        input.push(0);
    }
    // `check-ignore` refuses the literal-pathspec mode the runner sets for every command; it
    // takes each line as one path anyway.
    let ignored = match git
        .cmd(root)
        .env("GIT_LITERAL_PATHSPECS", "0")
        .args(["check-ignore", "-z", "--stdin"])
        .stdin(input)
        .run_allow_fail()
    {
        // 0: some are ignored, 1: none is. Anything else (128: not a repository) is doubt.
        Ok(out) if matches!(out.code, Some(0 | 1)) => {
            split_nul(&out.stdout).into_iter().collect::<HashSet<_>>()
        }
        _ => return none(),
    };
    // The runner sets literal pathspecs: a folder named `[a]` is that folder, not a pattern.
    let tracked = match git
        .cmd(root)
        .args(["ls-files", "-z", "--"])
        .args(&listed)
        .run_allow_fail()
    {
        Ok(out) if out.success() => split_nul(&out.stdout),
        _ => return none(),
    };
    rels.iter()
        .map(|r| {
            r.as_ref().is_some_and(|r| {
                let inside = format!("{r}/");
                ignored.contains(r) && !tracked.iter().any(|t| t == r || t.starts_with(&inside))
            })
        })
        .collect()
}

/// `R/caches/owned.json`: shared cache folders a Tamma feature set up outside Tamma's folder
/// and recorded as its own when it did.
#[derive(Debug, Default, Deserialize)]
struct OwnedRecord {
    #[serde(default)]
    caches: Vec<OwnedCache>,
}

#[derive(Debug, Deserialize)]
struct OwnedCache {
    category: String,
    path: PathBuf,
}

/// Where Tamma keeps the shared caches it sets up itself, and the record of those it set up
/// elsewhere.
pub(crate) fn owned_dir(root: &Path) -> PathBuf {
    root.join("caches")
}

/// Tamma's own shared caches inside its folder: `R/caches/<name>`.
const OWN_FOLDERS: &[(&str, Category)] = &[
    ("cargo-build", Category::CargoSharedBuild),
    ("xcode-derived-data", Category::XcodeDerivedData),
];

/// The real path of `p`, or `p` as it is when it can't be resolved.
fn real(p: &Path) -> PathBuf {
    tamma_core::paths::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// What a shared or global cache must stay clear of, by real path: the home folder, Tamma's
/// folder, and every tracked project and worktree.
struct Fences {
    home: Option<PathBuf>,
    root: PathBuf,
    roots: Vec<PathBuf>,
}

/// Whether a recorded folder would reach something that isn't a cache: a folder with no parent
/// or directly under one, a home folder or one above it, Tamma's folder or one above it, or
/// anything that is, holds or lies in a tracked project or worktree.
/// `path` is a real path.
fn too_broad(path: &Path, fences: &Fences) -> bool {
    let normal = path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    normal < 2
        || fences.home.as_ref().is_some_and(|h| h.starts_with(path))
        || fences.root.starts_with(path)
        || fences
            .roots
            .iter()
            .any(|r| r.starts_with(path) || path.starts_with(r))
}

/// The shared caches Tamma recorded as its own.
fn owned_entries(loc: &Locations, fences: &Fences) -> Vec<Entry> {
    let dir = owned_dir(&loc.root);
    let mut out: Vec<Entry> = OWN_FOLDERS
        .iter()
        .map(|(name, category)| (dir.join(name), *category))
        .filter(|(p, _)| real_dir(p))
        .map(|(path, category)| Entry {
            category,
            root: loc.root.clone(),
            path,
            op: Op::Empty,
            owner: Owner::AgentsIdle,
        })
        .collect();
    let record: OwnedRecord = std::fs::read(dir.join("owned.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    for c in record.caches {
        let category = match Category::parse(&c.category) {
            Some(cat @ (Category::CargoSharedBuild | Category::XcodeDerivedData)) => cat,
            _ => continue,
        };
        // The recorded folder itself must be a real folder (not a link); its real path is what
        // is compared, so another spelling of a home, Tamma's or a project's folder is refused.
        if !c.path.is_absolute() || !real_dir(&c.path) {
            continue;
        }
        let Ok(path) = tamma_core::paths::canonicalize(&c.path) else {
            continue;
        };
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            continue;
        };
        if too_broad(&path, fences) {
            continue;
        }
        out.push(Entry {
            category,
            root: parent,
            path,
            op: Op::Empty,
            owner: Owner::AgentsIdle,
        });
    }
    out
}

/// Every cache folder that may be cleared now or once its owner is done, each checked against
/// the rules at the top of this file.
fn discover(loc: &Locations, cancel: &AtomicBool) -> Result<Vec<Entry>, Cancelled> {
    // Projects (while no agent runs) and run worktrees (once their run is finished).
    let mut roots: Vec<(PathBuf, Owner)> = (loc.projects)()
        .into_iter()
        .map(|p| (p, Owner::AgentsIdle))
        .collect();
    roots.extend(
        loc.worktree_records()
            .into_values()
            .map(|r| (r.worktree_path, Owner::Run(r.workflow_id))),
    );
    let mut seen = HashSet::new();
    let roots: Vec<(PathBuf, Owner)> = roots
        .into_iter()
        .filter_map(|(p, owner)| {
            let canon = tamma_core::paths::canonicalize(&p).ok()?;
            (canon.is_dir() && seen.insert(canon.clone())).then_some((canon, owner))
        })
        .collect();
    let root_paths: Vec<PathBuf> = roots.iter().map(|(p, _)| p.clone()).collect();

    let mut out = Vec::new();
    // Without git nothing tells a cache from a person's files: no project cache is offered.
    if let Some(ws) = loc.workspace.as_ref() {
        for (root, owner) in &roots {
            let found = scan(root, cancel)?;
            let paths: Vec<PathBuf> = found.iter().map(|(_, p)| p.clone()).collect();
            let allowed = git_allows(ws.git(), root, &paths);
            for ((category, path), ok) in found.into_iter().zip(allowed) {
                if ok {
                    out.push(Entry {
                        category,
                        root: root.clone(),
                        path,
                        op: Op::Remove,
                        owner: owner.clone(),
                    });
                }
            }
        }
    }
    let fences = Fences {
        home: home_dir().map(|h| real(&h)),
        root: real(&loc.root),
        roots: root_paths,
    };
    out.extend(owned_entries(loc, &fences));
    for (category, path) in (loc.package_caches)() {
        if !category.package_global() || !real_dir(&path) {
            continue;
        }
        let path = real(&path);
        let Some(parent) = path.parent().map(Path::to_path_buf) else {
            continue;
        };
        if too_broad(&path, &fences) {
            continue;
        }
        out.push(Entry {
            category,
            root: parent,
            path,
            op: Op::Empty,
            owner: Owner::AgentsIdle,
        });
    }
    // One folder once, and never one inside another listed one (it would count twice).
    out.sort_by(|a, b| a.path.cmp(&b.path));
    let mut kept: Vec<Entry> = Vec::with_capacity(out.len());
    for e in out {
        if !kept.iter().any(|k| e.path.starts_with(&k.path)) {
            kept.push(e);
        }
    }
    Ok(kept)
}

/// The rebuildable and package-global caches, one row per category.
#[derive(Debug)]
pub(crate) struct BuildCaches(pub(crate) Arc<Locations>);

impl BuildCaches {
    /// Finished runs and whether agents are idle, read now (outside the gates).
    fn now(&self) -> (HashSet<String>, bool) {
        ((self.0.finished)(), !(self.0.agents_busy)())
    }

    fn category(row: &str) -> Result<Category, ClearError> {
        Category::parse(row)
            .ok_or_else(|| ClearError::Unknown(format!("no row `{row}` in `{SECTION}`")))
    }
}

impl Section for BuildCaches {
    fn id(&self) -> &'static str {
        SECTION
    }

    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled> {
        let entries = discover(&self.0, cancel)?;
        let (finished, idle) = self.now();
        let held = Held {
            finished_runs: &finished,
            agents_idle: idle,
        };
        let mut rows = Vec::with_capacity(Category::ALL.len());
        let mut counts = serde_json::Map::new();
        for category in Category::ALL {
            let mine: Vec<&Entry> = entries.iter().filter(|e| e.category == category).collect();
            let paths: Vec<PathBuf> = mine.iter().map(|e| e.path.clone()).collect();
            let mut row = Row::new(
                category.id(),
                category.id(),
                walk::usage_all(&paths, cancel)?,
            );
            if !mine.is_empty() {
                row = row.clearable(category.action());
                if !mine.iter().any(|e| e.owner.free(&held)) {
                    row = row.noted("in_use");
                }
            }
            counts.insert(category.id().into(), json!(mine.len()));
            rows.push(row);
        }
        let mut report = SectionReport::measured(SECTION, rows);
        report.detail = json!({ "folders": counts });
        if self.0.workspace.is_none() {
            // Project caches need git to be told from the person's files.
            report.status = SectionStatus::Unavailable;
        }
        Ok(report)
    }

    fn clearing(&self) -> Option<&dyn Clearing> {
        Some(self)
    }
}

/// Refused: every folder of the row belongs to something still running.
fn in_use(category: Category) -> ClearError {
    ClearError::Active(format!(
        "every `{}` folder is in use by a running agent or an active run; try again when it is done",
        category.id()
    ))
}

impl Clearing for BuildCaches {
    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        let category = Self::category(row)?;
        let entries: Vec<Entry> = discover(&self.0, &AtomicBool::new(false))
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e.category == category)
            .collect();
        let (finished, idle) = self.now();
        let now = Held {
            finished_runs: &finished,
            agents_idle: idle,
        };
        let free: Vec<PathBuf> = entries
            .iter()
            .filter(|e| e.owner.free(&now))
            .map(|e| e.path.clone())
            .collect();
        if free.is_empty() && !entries.is_empty() {
            return Err(in_use(category));
        }
        let usage = walk::usage_all(&free, &AtomicBool::new(false)).unwrap_or_default();
        Ok(ClearPlan {
            token: String::new(),
            section: SECTION,
            row: row.to_owned(),
            kind: category.id(),
            action: category.action(),
            // Local only: shown on the confirm step, never in an event.
            paths: free.iter().map(|p| p.display().to_string()).collect(),
            bytes: usage.bytes,
            files: usage.files,
        })
    }

    fn clear(&self, plan: &ClearPlan, gates: &Gates, act: &ClearAct) -> Result<Freed, ClearError> {
        let category = Self::category(&plan.row)?;
        let act = act.pathless(category.id());
        let mut freed = Freed::default();
        let previewed: HashSet<&str> = plan.paths.iter().map(String::as_str).collect();
        // Found again with every rule checked again (git asked again): only what the preview
        // listed and is still a cache goes.
        let entries = discover(&self.0, &AtomicBool::new(false)).unwrap_or_default();
        for e in entries.into_iter().filter(|e| e.category == category) {
            if !previewed.contains(e.path.display().to_string().as_str()) {
                continue;
            }
            let gone = gates.hold(|held| {
                e.owner.free(held).then(|| match e.op {
                    Op::Remove => walk::remove_item(&e.root, &e.path, &act),
                    Op::Empty => walk::empty_folder(&e.root, &e.path, &act),
                })
            });
            match gone {
                // Its run came back or an agent started: kept, nothing recorded.
                None => {}
                Some(Ok(usage)) => freed.removed(usage.bytes),
                // The receipt names the category and the kind of failure, never the path.
                Some(Err(part)) => freed.partly(
                    part.freed.bytes,
                    format!(
                        "{}: a folder could not be cleared ({:?})",
                        category.id(),
                        part.error.kind()
                    ),
                ),
            }
        }
        Ok(freed)
    }
}
