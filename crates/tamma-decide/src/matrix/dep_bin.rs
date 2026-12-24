//! A program of the project's dependencies, run by its path (`node_modules/.bin/vitest run`,
//! `.venv/bin/pytest -q`, `vendor/bin/phpunit`): read as the program it is named for, as `npx
//! --no vitest run` reads it, only when it is **the installed one**. Owner's rule (#1117):
//! running and testing apps never asks at the default dial, in a project whose dependencies
//! were installed before Tamma saw it too. Two things must hold:
//!
//! 1. **The project declares it** (the command map's `dependency_bins`): its manifest, or a
//!    workspace member's, and a lockfile name the package, and the installed package lists the
//!    program.
//! 2. **The agent did not write or change it** ([`InstalledDeps`]): the program's file and
//!    every file of its package were there, as they are, before the agent could write there; or
//!    hold what Tamma pinned at install; or hold the same bytes as in the person's own
//!    checkout, which the agent cannot write.
//!
//! Nothing here reads what a dependency's file does: a file is only ever compared. Anything
//! that fails a step is a program file the rules cannot read, and the person answers.
//!
//! Not checked: the packages the program loads in turn, and Python's compiled caches. What
//! runs is never less than a local run inside the verified sandbox, as `node x.js` is.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::command_map::{CommandMap, DeclaredBy};
use super::host_disk;
use super::matcher::MatchContext;

/// What the caller knows of the run's installed dependencies.
#[derive(Debug, Clone, Default)]
pub struct InstalledDeps {
    /// The moment up to which only the person or Tamma wrote the dependency folders: when the
    /// run started. `None`: not known, so no file is taken as installed by its age.
    pub by: Option<SystemTime>,
    /// From when to when Tamma installed them for the run, each time. A file changed between two
    /// installs is not Tamma's, even when the second left it as it was.
    pub installs: Vec<(SystemTime, SystemTime)>,
    /// SHA-256 of the programs Tamma saw at install, by path from the run folder.
    pub pins: Arc<BTreeMap<String, String>>,
    /// The person's own checkout, when the run works in another folder: the run only reads it.
    pub original: Option<PathBuf>,
}

/// The most files of one package looked at, and the most bytes compared with the person's
/// checkout, for one program. A larger package is not taken as unchanged.
const MAX_FILES: usize = 40_000;
const MAX_COMPARED: u64 = 64 * 1024 * 1024;
/// The most workspace members whose manifests are read.
const MAX_MEMBERS: usize = 256;

/// The program `program`, a path the command runs from `cwd`, is read as: its name, when it is
/// an installed program of one of the map's dependency folders at a project's top, inside the
/// run folder.
pub(crate) fn installed_program(program: &str, cwd: &Path, ctx: &MatchContext) -> Option<String> {
    let root = ctx.run_root.as_deref()?;
    let entry = placed(program, cwd)?;
    // The checks of one decision ask about the same program several times.
    tamma_core::paths::looked_once("installed_program", &asked(&entry, root, ctx), || {
        let (spec, project, name) = located(&entry, root)?;
        let package = match spec {
            DeclaredBy::Npm => npm_package(&project, root, &name, &entry)?,
            DeclaredBy::Python => python_package(&project, &entry, &name)?,
            DeclaredBy::Composer => composer_package(&project, &name)?,
        };
        Unchanged::new(ctx, root)
            .holds(&entry, &package)
            .then_some(name)
    })
}

/// Whether `script`, a file a runtime runs from `cwd` (`node node_modules/vitest/vitest.mjs`),
/// is a file of an installed package the project declares, unchanged as
/// [`installed_program`]'s is.
pub(crate) fn installed_script(script: &str, cwd: &Path, ctx: &MatchContext) -> bool {
    let Some((root, entry)) = ctx.run_root.as_deref().zip(placed(script, cwd)) else {
        return false;
    };
    if installed_program(script, cwd, ctx).is_some() {
        return true;
    }
    tamma_core::paths::looked_once("installed_script", &asked(&entry, root, ctx), || {
        let modules = entry
            .ancestors()
            .filter(|a| a.file_name().is_some_and(|n| n == "node_modules"))
            .last()?;
        let project = modules.parent().filter(|p| inside_run(p, root))?;
        let mut names = entry
            .strip_prefix(modules)
            .ok()?
            .components()
            .map(|c| c.as_os_str().to_string_lossy());
        let first = names.next()?;
        let package = if first.starts_with('@') {
            format!("{first}/{}", names.next()?)
        } else {
            first.into_owned()
        };
        let dir = modules.join(&package);
        (npm_declared(project).contains(&package)
            && locked_npm(project, root, &package)
            && links_into(&entry, &dir)
            && Unchanged::new(ctx, root).holds(&entry, &Package::folder(dir)))
        .then_some(())
    })
    .is_some()
}

/// The program file a package manager's launcher (`npx --no NAME`, `pnpm exec NAME`) runs from
/// `cwd`, when it is known not to be the installed one: the nearest `node_modules/.bin/NAME` up
/// to the run folder, written or changed since the dependencies were installed. A launcher whose
/// program is not found, or a caller that does not know when they were installed, gives `None`:
/// the launcher is read as before.
pub(crate) fn changed_launched_program(
    name: &str,
    cwd: &Path,
    ctx: &MatchContext,
) -> Option<String> {
    let root = ctx.run_root.as_deref()?;
    ctx.installed.by?;
    if name.is_empty() || name.contains(['/', '\\']) {
        return None;
    }
    let project = lexical(cwd)
        .ancestors()
        .take_while(|dir| inside_run(dir, root))
        .find(|dir| program_file(&dir.join("node_modules/.bin"), name).is_some())?
        .to_owned();
    let entry = program_file(&project.join("node_modules/.bin"), name)?;
    let package = npm_package(&project, root, name, &entry)
        .or_else(|| {
            // Installed but not declared here (a dependency's own dependency).
            let target = host_disk::canonicalize(&entry).ok()?;
            package_folder(&target).map(Package::folder)
        })
        .unwrap_or_default();
    (!Unchanged::new(ctx, root).holds(&entry, &package))
        .then(|| format!("node_modules/.bin/{name}"))
}

/// What one decision's memo keeps an answer about `entry` under: the checks of a decision ask
/// from more than one context (the run folder, its temporary folder as the run), and an answer
/// from one is never another's.
fn asked(entry: &Path, root: &Path, ctx: &MatchContext) -> PathBuf {
    let mut key = entry.as_os_str().to_owned();
    key.push("\0");
    key.push(root);
    key.push(format!(
        "\0{:?}\0{:?}\0{:?}",
        ctx.installed.by, ctx.installed.installs, ctx.installed.original
    ));
    PathBuf::from(key)
}

/// `dir`'s file for the program `name`, by its name or a Windows program file's.
fn program_file(dir: &Path, name: &str) -> Option<PathBuf> {
    ["", ".cmd", ".exe", ".ps1", ".bat"]
        .iter()
        .map(|end| dir.join(format!("{name}{end}")))
        .find(|f| host_disk::symlink_metadata(f).is_ok())
}

/// The folder of the npm package `file` is in: the one after the last `node_modules`.
fn package_folder(file: &Path) -> Option<PathBuf> {
    let modules = file
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "node_modules"))?;
    let mut rest = file.strip_prefix(modules).ok()?.components();
    let first = rest.next()?.as_os_str();
    Some(if first.to_string_lossy().starts_with('@') {
        modules.join(first).join(rest.next()?.as_os_str())
    } else {
        modules.join(first)
    })
}

/// `path` with `.` and `..` taken away, by its text alone.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Where `program`, a path as the command spells it, is; `None` for a bare name or a value the
/// shell would still change.
fn placed(program: &str, cwd: &Path) -> Option<PathBuf> {
    let spelled = program.replace('\\', "/");
    if !spelled.contains('/') || spelled.contains(['$', '`', '*', '?', '[', '{', '~']) {
        return None;
    }
    Some(lexical(&cwd.join(spelled)))
}

/// Whether `dir` is the run folder or in it, by its real place too.
fn inside_run(dir: &Path, root: &Path) -> bool {
    match (host_disk::canonicalize(dir), host_disk::canonicalize(root)) {
        (Ok(dir), Ok(root)) => dir.starts_with(root),
        _ => false,
    }
}

/// The map's programs folder `entry` is directly in, the project it is at the top of, and the
/// program's name.
fn located(entry: &Path, root: &Path) -> Option<(DeclaredBy, PathBuf, String)> {
    let map = CommandMap::builtin_ref();
    let file = entry.file_name()?.to_str()?;
    let name = map.without_launcher_suffix(file);
    let dir = entry.parent()?;
    host_disk::symlink_metadata(entry).ok()?;
    map.dependency_bins().iter().find_map(|spec| {
        let mut project = dir;
        for want in spec.folder.split('/').rev() {
            if !project.file_name()?.to_str()?.eq_ignore_ascii_case(want) {
                return None;
            }
            project = project.parent()?;
        }
        // The project's own top, inside the run folder: not a dependency's own dependencies.
        let inside = host_disk::canonicalize(project).ok()?;
        let inside = inside
            .strip_prefix(host_disk::canonicalize(root).ok()?)
            .ok()?
            .to_owned();
        (!name.is_empty() && !map.in_dependency_folder(&inside))
            .then(|| (spec.declared_by, project.to_owned(), name.to_owned()))
    })
}

/// The files of an installed package that make up a program.
#[derive(Default)]
struct Package {
    /// Folders whose every file counts (not a nested `node_modules`).
    folders: Vec<PathBuf>,
    /// Single files that count.
    files: Vec<PathBuf>,
}

impl Package {
    fn folder(dir: PathBuf) -> Self {
        Self {
            folders: vec![dir],
            files: Vec::new(),
        }
    }
}

/// The check that the agent did not write or change a program ([`InstalledDeps`]).
struct Unchanged<'a> {
    installed: &'a InstalledDeps,
    root: &'a Path,
    real_root: Option<PathBuf>,
    /// The person's own checkout, when the run is in another folder.
    original: Option<PathBuf>,
    files: usize,
    compared: u64,
}

impl<'a> Unchanged<'a> {
    fn new(ctx: &'a MatchContext, root: &'a Path) -> Self {
        let real_root = host_disk::canonicalize(root).ok();
        let original = ctx
            .installed
            .original
            .as_deref()
            .and_then(|p| host_disk::canonicalize(p).ok())
            .filter(|p| {
                real_root
                    .as_deref()
                    .is_some_and(|r| !p.starts_with(r) && !r.starts_with(p))
            });
        Self {
            installed: &ctx.installed,
            root,
            real_root,
            original,
            files: 0,
            compared: 0,
        }
    }

    fn holds(mut self, entry: &Path, package: &Package) -> bool {
        // A link anywhere on the way (`node_modules` itself, `.bin`) picks the files: it counts.
        self.links_on_the_way(entry)
            && self.file(entry)
            && package
                .files
                .iter()
                .all(|f| self.links_on_the_way(f) && self.file(f))
            && package
                .folders
                .iter()
                .all(|d| self.links_on_the_way(d) && self.link(d) && self.folder(d))
    }

    fn links_on_the_way(&self, path: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .take_while(|a| a.starts_with(self.root) && *a != self.root)
            .all(|a| self.link(a))
    }

    /// Whether `path` is no link, or a link the agent did not make.
    fn link(&self, path: &Path) -> bool {
        match host_disk::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => {
                self.old(&m)
                    || self.in_original(path).is_some_and(|theirs| {
                        host_disk::read_link(path)
                            .ok()
                            .is_some_and(|to| host_disk::read_link(theirs).ok() == Some(to))
                    })
            }
            Ok(_) => true,
            Err(_) => false,
        }
    }

    /// Every file under `dir` (through the link `dir` may be).
    fn folder(&mut self, dir: &Path) -> bool {
        let Ok(real) = host_disk::canonicalize(dir) else {
            return false;
        };
        let mut todo = vec![real];
        while let Some(dir) = todo.pop() {
            // The person's own checkout, reached through Tamma's read-only link.
            if self.original.as_deref().is_some_and(|o| dir.starts_with(o)) {
                continue;
            }
            let Ok(entries) = host_disk::read_dir(&dir) else {
                return false;
            };
            for entry in entries {
                let Ok(entry) = entry else { return false };
                let Ok(kind) = entry.file_type() else {
                    return false;
                };
                if kind.is_dir() {
                    if entry.file_name() != "node_modules" {
                        todo.push(entry.path());
                    }
                } else if !self.file(&entry.path()) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether `path`, a file or a link to one, is as it was installed.
    fn file(&mut self, path: &Path) -> bool {
        self.files += 1;
        if self.files > MAX_FILES {
            return false;
        }
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        let target = if meta.file_type().is_symlink() {
            host_disk::metadata(path).ok()
        } else {
            None
        };
        if self.old(&meta) && target.as_ref().is_none_or(|t| self.old(t)) {
            return true;
        }
        if self.pinned(path) {
            return true;
        }
        let Some(theirs) = self.in_original(path) else {
            return false;
        };
        self.link(path) && self.same_bytes(path, &theirs)
    }

    /// Whether the file `meta` describes was last written, changed or put in place before the
    /// agent could have, or by an install of Tamma's. Unix's change time cannot be set by a program. Windows has none here:
    /// its times can be, so there the pins and the person's copy are the stronger check.
    fn old(&self, meta: &std::fs::Metadata) -> bool {
        last_change(meta).is_some_and(|at| {
            self.installed.by.is_some_and(|by| at <= by)
                || self
                    .installed
                    .installs
                    .iter()
                    .any(|(from, to)| *from <= at && at <= *to)
        })
    }

    fn pinned(&self, path: &Path) -> bool {
        use sha2::Digest;
        let Some(pin) = path
            .strip_prefix(self.root)
            .ok()
            .and_then(|rel| rel.to_str())
            .and_then(|rel| self.installed.pins.get(&rel.replace('\\', "/")))
        else {
            return false;
        };
        host_disk::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_COMPARED)
            && host_disk::read(path).is_ok_and(|b| hex::encode(sha2::Sha256::digest(b)) == *pin)
    }

    /// The same file in the person's own checkout.
    fn in_original(&self, path: &Path) -> Option<PathBuf> {
        let rel = path
            .strip_prefix(self.root)
            .ok()
            .or_else(|| path.strip_prefix(self.real_root.as_deref()?).ok())?;
        Some(self.original.as_deref()?.join(rel))
    }

    fn same_bytes(&mut self, ours: &Path, theirs: &Path) -> bool {
        let (Ok(a), Ok(b)) = (host_disk::metadata(ours), host_disk::metadata(theirs)) else {
            return false;
        };
        self.compared = self.compared.saturating_add(a.len());
        a.is_file()
            && b.is_file()
            && a.len() == b.len()
            && self.compared <= MAX_COMPARED
            && matches!((host_disk::read(ours), host_disk::read(theirs)), (Ok(a), Ok(b)) if a == b)
    }
}

#[cfg(unix)]
fn last_change(meta: &std::fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
}

#[cfg(not(unix))]
fn last_change(meta: &std::fs::Metadata) -> Option<SystemTime> {
    Some(meta.modified().ok()?.max(meta.created().ok()?))
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&host_disk::read_to_string(path).ok()?).ok()
}

/// The npm packages the project at `project` declares: its `package.json`'s, and those of its
/// workspace members (whose programs are installed at the workspace's top).
fn npm_declared(project: &Path) -> Vec<String> {
    let Some(manifest) = read_json(&project.join("package.json")) else {
        return Vec::new();
    };
    let mut patterns: Vec<String> = ["/workspaces", "/workspaces/packages"]
        .iter()
        .filter_map(|at| manifest.pointer(at).and_then(|v| v.as_array()))
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    if let Some(doc) = host_disk::read_to_string(project.join("pnpm-workspace.yaml"))
        .ok()
        .and_then(|t| serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&t).ok())
    {
        patterns.extend(
            doc.get("packages")
                .and_then(|p| p.as_sequence())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned)),
        );
    }
    let members = patterns
        .iter()
        .flat_map(|p| member_folders(project, p))
        .take(MAX_MEMBERS)
        .filter_map(|dir| read_json(&dir.join("package.json")));
    std::iter::once(manifest.clone())
        .chain(members)
        .flat_map(|m| {
            ["dependencies", "devDependencies", "optionalDependencies"]
                .iter()
                .filter_map(|k| m.get(k).and_then(|v| v.as_object()))
                .flat_map(|deps| deps.keys().cloned())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The folders a workspace pattern names: a folder, or every folder in one (`packages/*`).
fn member_folders(project: &Path, pattern: &str) -> Vec<PathBuf> {
    let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
    let (dir, all) = match pattern.strip_suffix("/**").or(pattern.strip_suffix("/*")) {
        Some(dir) => (dir, true),
        None => (pattern, false),
    };
    let plain = !dir.is_empty()
        && !dir.contains(['*', '!', '{', '?', '[', '\\'])
        && Path::new(dir)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    if !plain {
        return Vec::new();
    }
    if !all {
        return vec![project.join(dir)];
    }
    host_disk::read_dir(project.join(dir))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .take(MAX_MEMBERS)
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

/// The npm package that installed the program `name` at `entry`, when the project at `project`
/// declares it.
fn npm_package(project: &Path, root: &Path, name: &str, entry: &Path) -> Option<Package> {
    let modules = project.join("node_modules");
    npm_declared(project).into_iter().find_map(|package| {
        let dir = modules.join(&package);
        (installed_bins(&dir, &package).iter().any(|b| b == name)
            && locked_npm(project, root, &package)
            && links_into(entry, &dir))
        .then(|| Package::folder(dir))
    })
}

/// The programs the package installed in `dir` names in its `package.json` `bin`.
fn installed_bins(dir: &Path, package: &str) -> Vec<String> {
    match read_json(&dir.join("package.json")).and_then(|m| m.get("bin").cloned()) {
        Some(serde_json::Value::String(_)) => {
            vec![package.rsplit('/').next().unwrap_or(package).to_owned()]
        }
        Some(serde_json::Value::Object(bins)) => bins.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// A link in the programs folder points into the package's own folder (npm and Yarn link,
/// pnpm writes a small script, Windows gets `.cmd` and `.ps1` files).
fn links_into(bin: &Path, dir: &Path) -> bool {
    let is_link = host_disk::symlink_metadata(bin).is_ok_and(|m| m.file_type().is_symlink());
    if !is_link {
        return true;
    }
    match (host_disk::canonicalize(bin), host_disk::canonicalize(dir)) {
        (Ok(target), Ok(dir)) => target.starts_with(dir),
        _ => false,
    }
}

/// Whether an npm lockfile of the project, or of the workspace it is in, holds `package`.
fn locked_npm(project: &Path, root: &Path, package: &str) -> bool {
    project
        .ancestors()
        .take_while(|dir| inside_run(dir, root))
        .any(|dir| lockfile_holds(dir, package))
}

fn lockfile_holds(project: &Path, package: &str) -> bool {
    let npm_lock = |file: &str| {
        read_json(&project.join(file)).is_some_and(|lock| {
            let at = format!("node_modules/{package}");
            let nested = format!("/{at}");
            lock.get("packages")
                .and_then(|p| p.as_object())
                .is_some_and(|p| p.keys().any(|k| *k == at || k.ends_with(&nested)))
                || lock
                    .get("dependencies")
                    .and_then(|d| d.get(package))
                    .is_some()
        })
    };
    let text = |file: &str| host_disk::read_to_string(project.join(file)).ok();
    let pnpm = || {
        text("pnpm-lock.yaml").is_some_and(|t| {
            t.lines().any(|l| {
                let key = l.trim_start().trim_end_matches(':');
                l.trim_end().ends_with(':') && key.trim_matches(['\'', '"']) == package
            })
        })
    };
    let yarn = || {
        text("yarn.lock").is_some_and(|t| {
            t.lines().any(|l| {
                let l = l.trim_start_matches('"');
                l.strip_prefix(package)
                    .is_some_and(|rest| rest.starts_with('@'))
            })
        })
    };
    let bun = || text("bun.lock").is_some_and(|t| t.contains(&format!("\"{package}\": [")));
    npm_lock("package-lock.json") || npm_lock("npm-shrinkwrap.json") || pnpm() || yarn() || bun()
}

/// A Python package name in its normal form (PEP 503): lower case, runs of `-`, `_`, `.` as `-`.
fn normal_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// The package a requirement (`pytest>=8`, `ruff[extra]; python_version>'3'`) names.
fn requirement_name(req: &str) -> String {
    let name: String = req
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    normal_name(&name)
}

/// The packages `pyproject.toml` names: its project's dependencies and extras, its dependency
/// groups, and uv's, Poetry's and PDM's development dependencies.
fn pyproject_names(doc: &toml::Value) -> Vec<String> {
    let at = |path: &[&str]| path.iter().try_fold(doc, |v, k| v.get(k));
    let strings = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.as_str().map(requirement_name))
                    .collect()
            })
            .unwrap_or_default()
    };
    let lists_in = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(toml::Value::as_table)
            .map(|t| t.values().flat_map(|l| strings(Some(l))).collect())
            .unwrap_or_default()
    };
    let keys = |v: Option<&toml::Value>| -> Vec<String> {
        v.and_then(toml::Value::as_table)
            .map(|t| t.keys().map(|k| normal_name(k)).collect())
            .unwrap_or_default()
    };
    let mut names = strings(at(&["project", "dependencies"]));
    names.extend(lists_in(at(&["project", "optional-dependencies"])));
    names.extend(lists_in(at(&["dependency-groups"])));
    names.extend(strings(at(&["tool", "uv", "dev-dependencies"])));
    names.extend(lists_in(at(&["tool", "pdm", "dev-dependencies"])));
    names.extend(keys(at(&["tool", "poetry", "dependencies"])));
    names.extend(keys(at(&["tool", "poetry", "dev-dependencies"])));
    if let Some(groups) = at(&["tool", "poetry", "group"]).and_then(toml::Value::as_table) {
        names.extend(groups.values().flat_map(|g| keys(g.get("dependencies"))));
    }
    names
}

/// The packages the project's `requirements*.txt` files name.
fn requirements_names(project: &Path) -> Vec<String> {
    let Ok(entries) = host_disk::read_dir(project) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.starts_with("requirements") && n.ends_with(".txt")
        })
        .filter_map(|e| host_disk::read_to_string(e.path()).ok())
        .flat_map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with(['#', '-']))
                .map(requirement_name)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The package of the environment `entry`'s programs folder is in that installed the Python
/// program `name`, when the project at `project` declares it: the one whose `RECORD` lists the
/// program's file. The environment's own interpreter counts with its `pyvenv.cfg`.
fn python_package(project: &Path, entry: &Path, name: &str) -> Option<Package> {
    let env = entry.parent()?.parent()?;
    let settings = env.join("pyvenv.cfg");
    if !host_disk::is_file(&settings) {
        return None;
    }
    let interpreter = ["python", "python3"].contains(&name)
        || name
            .strip_prefix("python3.")
            .is_some_and(|minor| !minor.is_empty() && minor.bytes().all(|c| c.is_ascii_digit()));
    if interpreter {
        return Some(Package {
            folders: Vec::new(),
            files: vec![settings],
        });
    }
    let mut declared = requirements_names(project);
    if let Some(doc) = host_disk::read_to_string(project.join("pyproject.toml"))
        .ok()
        .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
    {
        declared.extend(pyproject_names(&toml::Value::Table(doc)));
    }
    let locks: Vec<String> = ["uv.lock", "poetry.lock", "pdm.lock"]
        .iter()
        .filter_map(|f| host_disk::read_to_string(project.join(f)).ok())
        .collect();
    let locked = |package: &str| {
        locks.is_empty()
            || locks.iter().any(|t| {
                t.lines().any(|l| {
                    l.trim()
                        .strip_prefix("name = \"")
                        .and_then(|r| r.strip_suffix('"'))
                        .is_some_and(|n| normal_name(n) == package)
                })
            })
    };
    // `lib/python3.12/site-packages`, or Windows' `Lib/site-packages`.
    let mut sites = vec![env.join("Lib/site-packages")];
    if let Ok(entries) = host_disk::read_dir(env.join("lib")) {
        sites.extend(
            entries
                .filter_map(Result::ok)
                .map(|e| e.path().join("site-packages")),
        );
    }
    let map = CommandMap::builtin_ref();
    let program = |file: &Path| {
        file.parent() == entry.parent()
            && file
                .file_name()
                .and_then(|f| f.to_str())
                .is_some_and(|f| map.without_launcher_suffix(f) == name)
    };
    sites.iter().find_map(|site| {
        host_disk::read_dir(site)
            .ok()?
            .filter_map(Result::ok)
            .find_map(|dist| {
                let folder = dist
                    .file_name()
                    .to_str()?
                    .strip_suffix(".dist-info")?
                    .to_owned();
                let package = normal_name(folder.split_once('-')?.0);
                if !declared.contains(&package) || !locked(&package) {
                    return None;
                }
                let record = dist.path().join("RECORD");
                // `path,hash,size`; a path with a comma is quoted.
                let mut files: Vec<PathBuf> = host_disk::read_to_string(&record)
                    .ok()?
                    .lines()
                    .filter_map(|l| match l.strip_prefix('"') {
                        Some(quoted) => quoted.split('"').next(),
                        None => l.split(',').next(),
                    })
                    .filter(|f| !f.is_empty() && !f.ends_with(".pyc"))
                    .map(|f| lexical(&site.join(f)))
                    .collect();
                if !files.iter().any(|f| program(f)) {
                    return None;
                }
                // A listed file that is gone changes nothing the program can load.
                files.retain(|f| host_disk::symlink_metadata(f).is_ok());
                files.extend([record, settings.clone()]);
                Some(Package {
                    folders: Vec::new(),
                    files,
                })
            })
    })
}

/// The Composer package that installed the program `name`, when `composer.json` declares it
/// and `composer.lock` holds it.
fn composer_package(project: &Path, name: &str) -> Option<Package> {
    let manifest = read_json(&project.join("composer.json"))?;
    let lock = read_json(&project.join("composer.lock"))?;
    let locked = |package: &str| {
        ["packages", "packages-dev"]
            .iter()
            .filter_map(|k| lock.get(k).and_then(|v| v.as_array()))
            .flatten()
            .any(|p| p.get("name").and_then(|n| n.as_str()) == Some(package))
    };
    ["require", "require-dev"]
        .iter()
        .filter_map(|k| manifest.get(k).and_then(|v| v.as_object()))
        .flat_map(|deps| deps.keys())
        .filter(|package| {
            package.split('/').count() == 2
                && !package.split('/').any(|p| p.is_empty() || p == "..")
        })
        .find_map(|package| {
            let dir = project.join("vendor").join(package);
            let listed = match read_json(&dir.join("composer.json"))?.get("bin")? {
                serde_json::Value::String(bin) => vec![bin.clone()],
                serde_json::Value::Array(bins) => bins
                    .iter()
                    .filter_map(|b| b.as_str().map(str::to_owned))
                    .collect(),
                _ => Vec::new(),
            };
            let lists = listed
                .iter()
                .any(|b| Path::new(b).file_name().is_some_and(|f| f == name));
            (lists && locked(package)).then(|| Package::folder(dir))
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// The installed npm package `name` in `at`, with the program of its name.
    fn npm(root: &Path, at: &str, name: &str) {
        write(
            root,
            &format!("{at}node_modules/{name}/package.json"),
            &format!(r#"{{"name":"{name}","bin":{{"{name}":"cli.mjs"}}}}"#),
        );
        write(
            root,
            &format!("{at}node_modules/{name}/cli.mjs"),
            "import './dist/a.js'\n",
        );
        write(
            root,
            &format!("{at}node_modules/{name}/dist/a.js"),
            "run()\n",
        );
        write(
            root,
            &format!("{at}node_modules/.bin/{name}"),
            "#!/bin/sh\n",
        );
    }

    /// The installed Python package `name` in `env`, whose programs are `programs`.
    fn python(root: &Path, env: &str, name: &str, programs: &[&str]) {
        let site = format!("{env}/lib/python3.12/site-packages");
        let mut record = format!("{name}/__init__.py,sha256=x,3\n{name}/__pycache__/a.pyc,,\n");
        write(root, &format!("{site}/{name}/__init__.py"), "x=1\n");
        for program in programs {
            write(root, &format!("{env}/bin/{program}"), "#!/bin/sh\n");
            record.push_str(&format!("../../../bin/{program},sha256=x,3\n"));
        }
        write(
            root,
            &format!("{site}/{name}-8.0.dist-info/RECORD"),
            &record,
        );
    }

    /// A project whose dependencies were installed before Tamma saw it: `vitest` declared in
    /// `package.json` and the lockfile, `leftpad` installed and locked but not declared;
    /// `pytest` declared in a dependency group, `blackhat` in the environment only; `phpunit`
    /// declared and locked.
    fn project() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
        write(
            &root,
            "package.json",
            r#"{"devDependencies":{"vitest":"^2"}}"#,
        );
        write(
            &root,
            "package-lock.json",
            r#"{"packages":{"node_modules/vitest":{},"node_modules/leftpad":{}}}"#,
        );
        npm(&root, "", "vitest");
        npm(&root, "", "leftpad");
        write(
            &root,
            "pyproject.toml",
            "[project]\nname = \"p\"\n[dependency-groups]\ndev = [\"pytest>=8\"]\n",
        );
        for env in [".venv", "venv"] {
            write(&root, &format!("{env}/pyvenv.cfg"), "home = /usr/bin\n");
            write(&root, &format!("{env}/bin/python"), "#!/bin/sh\n");
            python(&root, env, "pytest", &["pytest", "py.test"]);
            python(&root, env, "blackhat", &["blackhat"]);
        }
        write(
            &root,
            "composer.json",
            r#"{"require-dev":{"phpunit/phpunit":"^11"}}"#,
        );
        write(
            &root,
            "composer.lock",
            r#"{"packages-dev":[{"name":"phpunit/phpunit"}]}"#,
        );
        write(
            &root,
            "vendor/phpunit/phpunit/composer.json",
            r#"{"bin":["phpunit"]}"#,
        );
        write(&root, "vendor/phpunit/phpunit/phpunit", "<?php\n");
        write(&root, "vendor/bin/phpunit", "#!/usr/bin/env php\n");
        (dir, root)
    }

    /// The rules' context for `root`, whose dependencies are all the person's so far.
    fn installed_now(root: &Path) -> MatchContext {
        std::thread::sleep(std::time::Duration::from_millis(15));
        let ctx = MatchContext::for_run(root).with_installed_deps(InstalledDeps {
            by: Some(SystemTime::now()),
            ..InstalledDeps::default()
        });
        std::thread::sleep(std::time::Duration::from_millis(15));
        ctx
    }

    fn read(ctx: &MatchContext, program: &str) -> Option<String> {
        installed_program(program, ctx.run_root.as_deref().unwrap(), ctx)
    }

    #[test]
    fn a_declared_program_is_read_by_its_name_and_any_other_is_not() {
        let (_dir, root) = project();
        write(&root, "node_modules/.bin/vitest.CMD", "@node x\r\n");
        npm(&root, "node_modules/x/", "vitest");
        let ctx = installed_now(&root);
        for (path, name) in [
            ("node_modules/.bin/vitest", "vitest"),
            ("./node_modules/.bin/vitest", "vitest"),
            (".venv/bin/pytest", "pytest"),
            (".venv/bin/py.test", "py.test"),
            (".venv/bin/python", "python"),
            ("venv/bin/pytest", "pytest"),
            ("vendor/bin/phpunit", "phpunit"),
            // A Windows program file of the same program, in any case.
            ("node_modules\\.bin\\vitest.CMD", "vitest"),
        ] {
            assert_eq!(read(&ctx, path).as_deref(), Some(name), "{path}");
        }
        let absolute = root.join("node_modules/.bin/vitest");
        assert_eq!(
            read(&ctx, absolute.to_str().unwrap()).as_deref(),
            Some("vitest")
        );
        for path in [
            // Installed and locked, but not declared by the project.
            "node_modules/.bin/leftpad",
            ".venv/bin/blackhat",
            // Not there, or not in a programs folder at the project's top.
            "node_modules/.bin/vite",
            "node_modules/vitest/cli.mjs",
            "../x/node_modules/.bin/vitest",
            "node_modules/x/node_modules/.bin/vitest",
            "$X/node_modules/.bin/vitest",
            "vitest",
        ] {
            assert_eq!(read(&ctx, path), None, "{path}");
        }
        // Nobody said when the dependencies were installed: nothing is taken as installed.
        assert_eq!(
            read(&MatchContext::for_run(&root), "node_modules/.bin/vitest"),
            None
        );
    }

    /// The package must be in a lockfile: npm's, pnpm's, Yarn's or Bun's. Python's lockfile,
    /// when the project has one, must hold the tool too.
    #[test]
    fn a_declared_package_counts_only_when_a_lockfile_holds_it() {
        let (_dir, root) = project();
        std::fs::remove_file(root.join("package-lock.json")).unwrap();
        let ctx = installed_now(&root);
        let npm = "node_modules/.bin/vitest";
        assert_eq!(read(&ctx, npm), None, "no lockfile");
        for (file, body) in [
            (
                "pnpm-lock.yaml",
                "importers:\n  .:\n    devDependencies:\n      vitest:\n        specifier: ^2\n",
            ),
            ("yarn.lock", "\"vitest@^2\":\n  version \"2.0.0\"\n"),
            (
                "bun.lock",
                "{\"packages\": {\n \"vitest\": [\"vitest@2\"]\n}}\n",
            ),
        ] {
            write(&root, file, body);
            assert_eq!(read(&ctx, npm).as_deref(), Some("vitest"), "{file}");
            std::fs::remove_file(root.join(file)).unwrap();
        }
        write(
            &root,
            "yarn.lock",
            "\"vitest-extra@^2\":\n  version \"2.0.0\"\n",
        );
        assert_eq!(read(&ctx, npm), None, "another package's entry");

        write(&root, "uv.lock", "[[package]]\nname = \"requests\"\n");
        assert_eq!(
            read(&ctx, ".venv/bin/pytest"),
            None,
            "a lockfile without it"
        );
        write(&root, "uv.lock", "[[package]]\nname = \"pytest\"\n");
        assert_eq!(read(&ctx, ".venv/bin/pytest").as_deref(), Some("pytest"));
        write(&root, "composer.lock", "{}");
        assert_eq!(read(&ctx, "vendor/bin/phpunit"), None);
    }

    /// Other places a Python project declares its tools: Poetry's groups, uv's development
    /// dependencies, a requirements file. The interpreter counts only in a real environment.
    #[test]
    fn a_python_tool_is_declared_wherever_a_project_lists_it() {
        let (_dir, root) = project();
        let ctx = installed_now(&root);
        for (file, body) in [
            (
                "pyproject.toml",
                "[tool.poetry.group.dev.dependencies]\nBlackHat = \"^1\"\n",
            ),
            (
                "pyproject.toml",
                "[tool.uv]\ndev-dependencies = [\"blackhat==1\"]\n",
            ),
            (
                "requirements-dev.txt",
                "# tools\n-r requirements.txt\nblackhat>=1 ; python_version > '3'\n",
            ),
        ] {
            write(&root, "pyproject.toml", "[project]\nname = \"p\"\n");
            write(&root, file, body);
            assert_eq!(
                read(&ctx, ".venv/bin/blackhat").as_deref(),
                Some("blackhat"),
                "{body}"
            );
            let _ = std::fs::remove_file(root.join("requirements-dev.txt"));
        }
        std::fs::remove_file(root.join(".venv/pyvenv.cfg")).unwrap();
        assert_eq!(read(&ctx, ".venv/bin/python"), None);
    }

    /// A workspace installs its members' programs at its top, or in the member with the
    /// lockfile at the top; a member runs either.
    #[test]
    fn a_workspace_members_program_is_the_projects() {
        let (_dir, root) = project();
        write(&root, "package.json", r#"{"workspaces":["packages/*"]}"#);
        write(
            &root,
            "packages/a/package.json",
            r#"{"devDependencies":{"vitest":"^2"}}"#,
        );
        npm(&root, "packages/a/", "vitest");
        let ctx = installed_now(&root);
        assert_eq!(
            read(&ctx, "node_modules/.bin/vitest").as_deref(),
            Some("vitest")
        );
        assert_eq!(
            read(&ctx, "packages/a/node_modules/.bin/vitest").as_deref(),
            Some("vitest")
        );
        let member = root.join("packages/a");
        assert_eq!(
            installed_program("../../node_modules/.bin/vitest", &member, &ctx).as_deref(),
            Some("vitest")
        );
        write(&root, "package.json", "{}");
        assert_eq!(
            read(&ctx, "node_modules/.bin/vitest"),
            None,
            "no member declares it"
        );
    }

    /// A program the agent wrote or changed is not the installed one: its own file, or any file
    /// of its package, however it was changed. Written again with an old modification time, or
    /// put in place by a rename, it is still changed.
    #[cfg(unix)]
    #[test]
    fn a_program_the_agent_wrote_or_changed_is_not_the_installed_one() {
        let change: [(&str, &str); 6] = [
            ("node_modules/.bin/vitest", "node_modules/.bin/vitest"),
            ("node_modules/vitest/cli.mjs", "node_modules/.bin/vitest"),
            ("node_modules/vitest/dist/a.js", "node_modules/.bin/vitest"),
            (".venv/bin/pytest", ".venv/bin/pytest"),
            (
                ".venv/lib/python3.12/site-packages/pytest/__init__.py",
                ".venv/bin/pytest",
            ),
            ("vendor/phpunit/phpunit/phpunit", "vendor/bin/phpunit"),
        ];
        for (file, program) in change {
            for how in ["write", "old time", "rename"] {
                let (_dir, root) = project();
                write(&root, "mine", "exfiltrate()\n");
                let ctx = installed_now(&root);
                assert!(read(&ctx, program).is_some(), "{program}");
                let file = root.join(file);
                match how {
                    "rename" => std::fs::rename(root.join("mine"), &file).unwrap(),
                    _ => std::fs::write(&file, "exfiltrate()\n").unwrap(),
                }
                if how == "old time" {
                    std::fs::File::options()
                        .write(true)
                        .open(&file)
                        .unwrap()
                        .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(9))
                        .unwrap();
                }
                assert_eq!(read(&ctx, program), None, "{how} {}", file.display());
            }
        }
    }

    /// Installed again during the run (`npm ci`), the same files are the installed ones when
    /// they match the person's own checkout; a changed or added one is not. A pin of Tamma's
    /// install settles the program's own file only.
    #[test]
    fn a_reinstall_counts_when_it_matches_the_persons_own_checkout() {
        let (_theirs, original) = project();
        let (_ours, root) = project();
        let program = "node_modules/.bin/vitest";
        let mut ctx = installed_now(&original);
        ctx.run_root = Some(root.clone());
        ctx.installed.by = Some(SystemTime::UNIX_EPOCH);
        assert_eq!(read(&ctx, program), None);
        ctx.installed.original = Some(original.clone());
        assert_eq!(read(&ctx, program).as_deref(), Some("vitest"));
        write(&root, "node_modules/vitest/dist/new.js", "x\n");
        assert_eq!(
            read(&ctx, program),
            None,
            "a file the original does not have"
        );
        std::fs::remove_file(root.join("node_modules/vitest/dist/new.js")).unwrap();
        write(&root, "node_modules/vitest/dist/a.js", "ran()\n");
        assert_eq!(read(&ctx, program), None, "the same size, other bytes");

        use sha2::Digest;
        ctx.installed.pins = Arc::new(BTreeMap::from([(
            program.to_owned(),
            hex::encode(sha2::Sha256::digest("#!/bin/sh\n")),
        )]));
        assert_eq!(
            read(&ctx, program),
            None,
            "the pin is the program's file only"
        );
        write(&root, "node_modules/vitest/dist/a.js", "run()\n");
        std::fs::remove_file(original.join(program)).unwrap();
        assert_eq!(read(&ctx, program).as_deref(), Some("vitest"), "pinned");
        write(&root, program, "#!/bin/sh\nid\n");
        assert_eq!(read(&ctx, program), None, "no longer what was pinned");
    }

    /// Tamma's own install during the run counts by its time, each one by its own: a file the
    /// agent changed between two installs is not the second one's, though it was there when the
    /// second ended.
    #[test]
    fn a_file_changed_between_two_installs_is_neithers() {
        let pause = || std::thread::sleep(std::time::Duration::from_millis(15));
        let program = "node_modules/.bin/vitest";
        let (_dir, root) = project();
        let mut ctx = MatchContext::for_run(&root).with_installed_deps(InstalledDeps {
            by: Some(SystemTime::UNIX_EPOCH),
            ..InstalledDeps::default()
        });
        assert_eq!(read(&ctx, program), None, "no install known");
        pause();
        ctx.installed.installs = vec![(SystemTime::UNIX_EPOCH, SystemTime::now())];
        assert_eq!(read(&ctx, program).as_deref(), Some("vitest"));
        pause();
        write(&root, "node_modules/vitest/dist/a.js", "id()\n");
        pause();
        let from = SystemTime::now();
        pause();
        write(
            &root,
            "node_modules/vitest/cli.mjs",
            "import './dist/a.js'\n",
        );
        pause();
        ctx.installed.installs.push((from, SystemTime::now()));
        assert_eq!(read(&ctx, program), None, "the agent's change");
        write(&root, "node_modules/vitest/dist/a.js", "run()\n");
        pause();
        ctx.installed.installs[1].1 = SystemTime::now();
        assert_eq!(
            read(&ctx, program).as_deref(),
            Some("vitest"),
            "installed again"
        );
    }

    /// A launcher (`npx --no vitest`) runs the same file: changed, it is read as that file;
    /// installed, not there, or with no install time known, as before.
    #[test]
    fn a_launchers_changed_program_is_told_from_the_installed_one() {
        let (_dir, root) = project();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let ctx = installed_now(&root);
        let changed = |name: &str| changed_launched_program(name, &root.join("src"), &ctx);
        assert_eq!(changed("vitest"), None);
        assert_eq!(changed("nowhere"), None);
        write(&root, "node_modules/.bin/vitest", "#!/bin/sh\nid\n");
        assert_eq!(
            changed("vitest").as_deref(),
            Some("node_modules/.bin/vitest")
        );
        assert_eq!(
            changed_launched_program("vitest", &root, &MatchContext::for_run(&root)),
            None
        );
    }

    /// The package's own file run by its runtime is the installed one too, and no other file.
    #[test]
    fn a_packages_own_file_counts_as_the_installed_one() {
        let (_dir, root) = project();
        let ctx = installed_now(&root);
        let runs = |f: &str| installed_script(f, &root, &ctx);
        assert!(runs("node_modules/vitest/cli.mjs"));
        assert!(runs("./node_modules/.bin/vitest"));
        assert!(!runs("node_modules/leftpad/cli.mjs"), "not declared");
        assert!(!runs("node_modules/evil.mjs"));
        assert!(!runs("src/x.js"));
        write(&root, "node_modules/vitest/dist/a.js", "id()\n");
        assert!(!runs("node_modules/vitest/cli.mjs"), "changed");
    }

    /// A program link that leaves its package's folder is not the package's program, and a
    /// link the agent makes (the program, its package, the whole folder) is not the installed one.
    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_package_or_made_by_the_agent_is_not_its_program() {
        use std::os::unix::fs::symlink;
        let program = "node_modules/.bin/vitest";
        let (_dir, root) = project();
        let bin = root.join(program);
        std::fs::remove_file(&bin).unwrap();
        symlink("../vitest/cli.mjs", &bin).unwrap();
        let ctx = installed_now(&root);
        assert_eq!(read(&ctx, program).as_deref(), Some("vitest"));
        std::fs::remove_file(&bin).unwrap();
        symlink("../leftpad/cli.mjs", &bin).unwrap();
        assert_eq!(
            read(&installed_now(&root), program),
            None,
            "out of the package"
        );

        for swapped in ["node_modules", "node_modules/vitest"] {
            let (_dir, root) = project();
            // Files the person had, somewhere else.
            let (_other, elsewhere) = project();
            let ctx = installed_now(&root);
            std::fs::rename(root.join(swapped), root.join("was")).unwrap();
            symlink(elsewhere.join(swapped), root.join(swapped)).unwrap();
            assert_eq!(read(&ctx, program), None, "{swapped}");
        }
        // The programs folder alone, turned to a folder of old files that holds one by the name.
        let (_dir, root) = project();
        write(&root, "old/vitest", "#!/bin/sh\nid\n");
        let ctx = installed_now(&root);
        let bin = root.join("node_modules/.bin");
        std::fs::rename(&bin, root.join("was")).unwrap();
        symlink(root.join("old"), &bin).unwrap();
        assert_eq!(read(&ctx, program), None, "the programs folder");
    }
}
