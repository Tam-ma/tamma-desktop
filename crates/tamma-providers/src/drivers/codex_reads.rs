//! What a command Codex runs may not read, as Codex's permission profile wants it.
//!
//! The list is the one Tamma's own sandbox uses ([`tamma_sandbox::defaults::deny_read`]), plus the
//! `.env` files of the project, looked up before each thread and each turn. Codex keeps these
//! paths closed also for a command that was approved (from 0.161).
//!
//! Codex on macOS hands the list to the system's sandbox, which gets slow with a few hundred
//! entries and refuses a thousand: a folder with many entries becomes a few patterns
//! ([`Denied::all_but`]). A pattern that can match inside the project stops Codex from renaming
//! folders there (cargo's first build does), so the project's files are always listed one by one.
//! A list that is too long ends in a refused turn, never in a shorter list.
//!
//! Names only: nothing here opens a file, but for Git's own links from a worktree to its
//! repository.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tamma_sandbox::defaults;
use tamma_sandbox::policy::Deny;

use super::codex_git;
use super::codex_refuse::{codex_home, refuse};
use crate::driver::{DriverContext, ProviderError};

/// From this many entries a folder is written as patterns. Only macOS needs it: elsewhere Codex
/// covers each path on its own, and patterns there are looked up on the disk.
const MANY: Option<usize> = if cfg!(target_os = "macos") {
    Some(12)
} else {
    None
};
/// The longest list Codex starts with in good time (macOS: 150 paths half a second, 300 five).
const LONGEST: usize = if cfg!(target_os = "macos") {
    200
} else {
    2_000
};
/// Entries looked at in the project before the turn is refused.
const SCAN_LIMIT: usize = 1_000_000;
/// Where patterns aren't used, how far `.env` files of other folders are looked for.
const ELSEWHERE_LIMIT: usize = 100_000;
/// How many first letters of a name [`Denied::all_but`] tells apart.
const LETTERS: usize = 24;
/// Maximum number of names combined into a single macOS `{a,b,...}` brace pattern.
const BRACE_GROUP_MAX: usize = 40;
/// Maximum byte length of a single emitted macOS `{a,b,...}` brace pattern.
/// macOS `sandbox-exec` rejects string literals over 1024 bytes (`exit 65: Error reading string`);
/// keeping the raw glob pattern <= 280 bytes leaves ample headroom after regex escaping (`.` -> `\.`).
const BRACE_PATTERN_MAX_BYTES: usize = 280;
/// macOS pattern suffix closing both `.env*` files and `.env*` directories with their contents.
const MACOS_ENV_END: &str = "/**/.[eE][nN][vV]*{,/**}";
/// macOS pattern suffix closing a matched path and everything underneath it.
const MACOS_TREE_END: &str = "{,/**}";

/// Closed in the home folder besides [`defaults::deny_read`]: more sign-in folders of clouds,
/// browsers and other coding tools.
const MORE_AT_HOME: &[&str] = &[
    ".oci",
    ".terraform.d",
    ".terraformrc",
    ".vault-token",
    ".boto",
    ".s3cfg",
    ".databrickscfg",
    ".snowflake",
    ".fly",
    ".wrangler",
    ".pgpass",
    ".my.cnf",
    ".gem/credentials",
    ".bundle/config",
    ".composer/auth.json",
    ".nuget/NuGet",
    ".cursor",
    ".copilot",
    ".kimi",
    ".kimi-code",
    ".qwen",
    ".antigravity",
    ".local/share/opencode",
    ".local/share/cursor-agent",
    ".mozilla",
    ".thunderbird",
    #[cfg(target_os = "linux")]
    "snap/firefox",
    #[cfg(target_os = "macos")]
    "Library/Safari",
    #[cfg(target_os = "macos")]
    "Library/Containers",
    #[cfg(target_os = "macos")]
    "Library/Group Containers",
    #[cfg(target_os = "macos")]
    "Library/HTTPStorages",
    #[cfg(target_os = "macos")]
    "Library/Mail",
    #[cfg(target_os = "macos")]
    "Library/Messages",
    #[cfg(windows)]
    "AppData/Roaming/gcloud",
    #[cfg(windows)]
    "AppData/Roaming/GitHub CLI",
    #[cfg(windows)]
    "AppData/Roaming/NuGet",
    #[cfg(windows)]
    "AppData/Roaming/Mozilla",
    #[cfg(windows)]
    "AppData/Roaming/gnupg",
    #[cfg(windows)]
    "AppData/Roaming/Microsoft/Credentials",
    #[cfg(windows)]
    "AppData/Roaming/Microsoft/Protect",
    #[cfg(windows)]
    "AppData/Local/Microsoft/Credentials",
    #[cfg(windows)]
    "AppData/Local/Google/Chrome/User Data",
    #[cfg(windows)]
    "AppData/Local/Microsoft/Edge/User Data",
    #[cfg(windows)]
    "AppData/Local/BraveSoftware",
];

/// The paths and patterns a turn's commands may not read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Denied {
    /// As Codex reads them: what means something in a pattern is escaped ([`escape`]).
    entries: BTreeSet<String>,
    /// Git's settings for the commands ([`codex_git`]).
    git: Option<PathBuf>,
    /// Per-run temporary folder for the commands (`TMPDIR`, `TEMP`, `TMP`), writable inside the
    /// sandbox while shared `/tmp` and the host's temp folder stay closed.
    tmp_dir: Option<PathBuf>,
    /// True when `~/.npmrc` existed and was closed for this turn.
    pub(super) closed_npmrc: bool,
    /// A path isn't text, so Codex can't be told to close it: the turn is refused.
    unnamed: bool,
    /// A closed folder containing an open one could not be listed: the turn is refused.
    unreadable: bool,
}

/// Where things are for a turn.
#[derive(Clone, Copy)]
struct Places<'a> {
    /// The person's home folder(s), in `codex_home` lookup order (both `USERPROFILE` and
    /// `HOME` on Windows when they differ).
    homes: &'a [PathBuf],
    /// Tamma's own data.
    state: Option<&'a Path>,
    codex: Option<&'a Path>,
    cwd: Option<&'a Path>,
    /// Closed besides the known places.
    closed: &'a [PathBuf],
    write_roots: &'a [PathBuf],
    read_roots: &'a [PathBuf],
}

impl Denied {
    #[cfg(test)]
    pub(super) fn of(paths: &[&str]) -> Self {
        Self {
            entries: paths.iter().map(|p| (*p).to_owned()).collect(),
            git: None,
            tmp_dir: None,
            closed_npmrc: false,
            unnamed: false,
            unreadable: false,
        }
    }

    /// The per-run temporary folder opened for this turn's commands, if any.
    pub(super) fn tmp_dir(&self) -> Option<&Path> {
        self.tmp_dir.as_deref()
    }

    /// The list for a turn in `ctx`. Reads the disk: made anew for each turn.
    pub(super) fn find(ctx: &DriverContext) -> Result<Self, ProviderError> {
        let raw_homes = find_homes(ctx, cfg!(windows));
        let homes = resolve_homes(&raw_homes)?;
        let state = tamma_decide::env_floor::state_root();
        let codex = codex_home(ctx);
        let vars = |n: &str| ctx.env.get(n).map(str::to_owned);
        let (git_folder, git) = codex_git::write(ctx, &homes)?;
        let tmp_dir = per_run_tmp_dir(ctx, state.as_deref())?;
        let mut read_roots = ctx.read_roots.clone();
        read_roots.push(git_folder);
        let mut write_roots = ctx.sandbox_write_roots.clone();
        write_roots.push(tmp_dir.clone());
        let mut extra_closed = codex_git::own_files(ctx, &homes);
        extra_closed.extend(host_closed_roots(&homes, Some(&tmp_dir)));
        let mut denied = Self::build(
            &Places {
                homes: &homes,
                state: state.as_deref(),
                codex: codex.as_deref(),
                cwd: ctx.cwd.as_deref(),
                closed: &extra_closed,
                write_roots: &write_roots,
                read_roots: &read_roots,
            },
            &vars,
        )?;
        denied.git = Some(git);
        denied.tmp_dir = Some(tmp_dir);
        Ok(denied)
    }

    fn build(
        places: &Places<'_>,
        var: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ProviderError> {
        let Places {
            homes: raw_homes,
            state,
            codex,
            cwd,
            closed: more,
            write_roots,
            read_roots,
        } = *places;
        let homes = resolve_homes(raw_homes)?;
        let project = cwd.map(|c| real(c).unwrap_or_else(|| c.to_path_buf()));
        let project_root = project.as_deref().map(|p| scan_root(p, &homes));
        let mut open: Vec<PathBuf> = project.iter().cloned().collect();
        if let Some(root) = &project_root {
            if !open.contains(root) {
                open.push(root.clone());
            }
        }
        let read_roots: Vec<PathBuf> = read_roots.iter().filter_map(|r| real(r)).collect();
        open.extend(write_roots.iter().filter_map(|r| real(r)));
        open.extend(read_roots.iter().cloned());
        open.extend(project.as_deref().map(git_folders).unwrap_or_default());
        // Folders of the turn's own work: nothing in them may be closed by a pattern.
        let work: Vec<PathBuf> = open
            .iter()
            .filter(|o| !read_roots.contains(*o))
            .cloned()
            .collect();
        // Codex's commands read skills from `CODEX_HOME/skills`, and its standalone installer
        // keeps the `codex` binary (which Codex's sandbox helper re-execs) under `.codex/packages`.
        if let Some(c) = codex {
            for sub in ["skills", "packages"] {
                if let Some(dir) = real(&c.join(sub)) {
                    if !open.contains(&dir) {
                        open.push(dir);
                    }
                }
            }
        }
        for h in &homes {
            if let Some(dir) = real(&h.join(".codex/packages")) {
                if !open.contains(&dir) {
                    open.push(dir);
                }
            }
            for tc in defaults::home_toolchains(h)
                .into_iter()
                .chain(defaults::home_toolchain_links(h))
                .chain(
                    [".dotnet", ".nuget/packages", ".local/bin"]
                        .iter()
                        .filter_map(|rel| real(&h.join(rel))),
                )
            {
                if !open.contains(&tc) {
                    open.push(tc);
                }
            }
        }

        // `defaults::deny_read` names both in every rule; omit the placeholder when `state` is
        // absent so it is never listed as a closed path on macOS.
        let nowhere = Path::new("/nonexistent");
        let mut closed: Vec<PathBuf> = codex.map(Path::to_path_buf).into_iter().collect();
        closed.extend_from_slice(more);
        for h in &homes {
            closed.extend(MORE_AT_HOME.iter().map(|rel| h.join(rel)));
            for rule in defaults::deny_read(h, state.unwrap_or(nowhere)) {
                match rule {
                    Deny::Path(p) => {
                        if state.is_none() && p == nowhere {
                            continue;
                        }
                        closed.push(p);
                    }
                    Deny::Prefix(p) => closed.extend(with_prefix(&p)),
                    // The project's own are looked up below; the rest of the disk is not walked.
                    Deny::Name(_) => {}
                }
            }
            // Close the home folder itself by default so sibling projects and unlisted folders
            // are closed while `open` (project, toolchains, per-run temp dir) stays reachable.
            closed.push(h.clone());
        }
        let roots: Vec<PathBuf> = closed.iter().filter_map(|p| resolve_for_deny(p)).collect();
        for dir in var("PATH").iter().flat_map(|p| std::env::split_paths(p)) {
            let Some(dir) = dir.is_absolute().then(|| real(&dir)).flatten() else {
                continue;
            };
            // A PATH entry that is itself a closed root must never open that root.
            if roots.contains(&dir) {
                continue;
            }
            // A tool's other files are beside its `bin`, unless that parent is itself a closed
            // root (`~/.docker/bin`, `$HOME`) or a home folder with sibling data/credentials
            // (`~/.local`, `~/.cargo`, `~/go`): then only the tool's `bin` folder stays open.
            match dir.parent() {
                Some(tool)
                    if dir.file_name() == Some(OsStr::new("bin"))
                        && !roots.iter().any(|r| r == tool)
                        && !homes.iter().any(|h| {
                            tool == h.join(".local")
                                || tool == h.join(".cargo")
                                || tool == h.join("go")
                        }) =>
                {
                    open.push(tool.to_path_buf());
                }
                _ => open.push(dir),
            }
        }
        let mut denied = Self {
            closed_npmrc: homes.iter().any(|h| h.join(".npmrc").exists()),
            ..Self::default()
        };
        let mut covered: Vec<PathBuf> = Vec::new();
        for p in closed {
            if let Some(there) = resolve_for_deny(&p) {
                denied.close(&there, &open, &mut covered);
                // The link itself, when nothing open lies behind it.
                if there != p && !open.iter().any(|o| o.starts_with(&there)) {
                    denied.add(&p);
                    covered.push(p.clone());
                }
                // On macOS, a broken symlink at a closed path also closes where it points once
                // that target is resolved from its deepest existing ancestor.
                if cfg!(target_os = "macos") && real(&p).is_none() {
                    if let Ok(target) = std::fs::read_link(&p) {
                        let target = if target.is_absolute() {
                            target
                        } else {
                            p.parent().map_or(target.clone(), |dir| dir.join(&target))
                        };
                        if let Some(resolved_target) = resolve_missing(&target) {
                            denied.close(&resolved_target, &open, &mut covered);
                        }
                    }
                }
            }
        }
        let mut looked: BTreeSet<PathBuf> = read_roots.into_iter().collect();
        looked.extend(project_root.iter().cloned());
        let mut external_links: Vec<PathBuf> = Vec::new();
        for root in &looked {
            // Not twice for a folder in another one.
            if !looked.iter().any(|o| o != root && root.starts_with(o)) {
                let (found, ext) = env_files(root, &open, SCAN_LIMIT).ok_or_else(too_many)?;
                denied.close_env_files(&found, &open, &mut covered);
                external_links.extend(ext);
            }
        }
        let mut elsewhere_work = work;
        if let Some(root) = &project_root {
            if !elsewhere_work.contains(root) {
                elsewhere_work.push(root.clone());
            }
        }
        denied.close_env_elsewhere(
            project_root.as_deref(),
            &elsewhere_work,
            &homes,
            &external_links,
            &covered,
        );
        if cfg!(target_os = "macos") {
            denied.compact_macos(&elsewhere_work, &homes);
        }
        if denied.unreadable {
            return Err(unreadable_folder());
        }
        if denied.unnamed || denied.entries.len() > LONGEST {
            return Err(too_many());
        }
        Ok(denied)
    }

    /// Closes `p` with all that is in it.
    fn add(&mut self, p: &Path) {
        let Some(raw) = strip_verbatim_path(p) else {
            self.unnamed = true;
            return;
        };
        let text = escape(&raw);
        // Any escaped character makes the whole path a pattern, and Codex reads a pattern as
        // that one file or folder rather than everything inside it.
        if text != raw {
            self.entries.insert(format!("{text}/**"));
        }
        self.entries.insert(text);
    }

    /// Closes `p`, but for what lies on the way to an open folder and that folder.
    /// Records `p` in `covered` when the entire path and all descendants are closed.
    fn close(&mut self, p: &Path, open: &[PathBuf], covered: &mut Vec<PathBuf>) {
        if !open.iter().any(|o| o.starts_with(p)) {
            self.add(p);
            covered.push(p.to_path_buf());
            return;
        }
        if open.iter().any(|o| o == p) {
            return;
        }
        let Ok(dir) = std::fs::read_dir(p) else {
            self.unreadable = true;
            return;
        };
        let mut children = Vec::new();
        for entry in dir {
            match entry {
                Ok(e) => children.push(e.path()),
                Err(_) => {
                    self.unreadable = true;
                    return;
                }
            }
        }
        let (way, rest): (Vec<PathBuf>, Vec<PathBuf>) = children
            .into_iter()
            .partition(|c| open.iter().any(|o| o.starts_with(c)));
        if MANY.is_some_and(|many| rest.len() > many) {
            let ends: &[&str] = if cfg!(target_os = "macos") {
                &[MACOS_TREE_END]
            } else {
                &["", "/**"]
            };
            self.all_but(p, &way, &rest, ends);
        } else if cfg!(target_os = "macos") {
            let refs: Vec<&PathBuf> = rest.iter().collect();
            self.emit_left(p, &refs, &[MACOS_TREE_END]);
        } else {
            for c in &rest {
                self.add(c);
            }
        }
        for c in &way {
            self.close(c, open, covered);
        }
    }

    /// Closes everything in `dir` but `way`, or what `ends` names in it: names that start
    /// differently as patterns, the few that start the same grouped in braces on macOS or one by
    /// one. The patterns cover names added later too.
    fn all_but(&mut self, dir: &Path, way: &[PathBuf], rest: &[PathBuf], ends: &[&str]) {
        if way.is_empty() && ends == [MACOS_ENV_END] {
            if !rest.is_empty() {
                self.close_env_pattern_at(dir);
            }
            return;
        }
        let name = |p: &PathBuf| {
            p.file_name()
                .and_then(OsStr::to_str)
                .map(|n| n.chars().collect::<Vec<_>>())
        };
        let keep: Vec<Vec<char>> = way.iter().filter_map(name).collect();
        let mut left: Vec<&PathBuf> = rest.iter().collect();
        let mut starts: BTreeSet<Vec<char>> = BTreeSet::from([Vec::new()]);
        for at in 0..LETTERS {
            if MANY.is_none_or(|many| left.len() <= many) {
                break;
            }
            let mut next = BTreeSet::new();
            for start in &starts {
                let mut letters: BTreeSet<char> = keep
                    .iter()
                    .filter(|k| k.starts_with(start))
                    .filter_map(|k| k.get(at).copied())
                    .collect();
                // These mean something inside a list: such names stay one by one.
                if letters.is_empty() || letters.iter().any(|c| "[]{}!^\\".contains(*c)) {
                    continue;
                }
                next.extend(letters.iter().map(|c| {
                    let mut s = start.clone();
                    s.push(*c);
                    s
                }));
                // At the end `-` is that letter.
                let dash = letters.remove(&'-');
                let mut not: String = letters.iter().collect();
                not.extend(dash.then_some('-'));
                let start_text: String = start.iter().collect();
                let Some(base) = literal(&dir.join(&start_text)) else {
                    continue;
                };
                // Joining an empty name leaves the separator out on some systems.
                let base = base.trim_end_matches(['/', '\\']).to_owned();
                let gap = if start.is_empty() { "/" } else { "" };
                let macos_glob = ends
                    .iter()
                    .any(|e| matches!(*e, MACOS_TREE_END | MACOS_ENV_END));
                if macos_glob {
                    // Codex's macOS Seatbelt glob compiler does not support negated classes
                    // (`[!...]` / `[^...]`), matches paths case-insensitively, and rejects
                    // character classes with more than ~15 atoms. Emit compact positive ASCII
                    // complement classes (<= 12 atoms each, excluding both cases of every kept
                    // letter) and leave any remaining entries for `emit_left`.
                    let (classes, included) = positive_complement_classes(&letters);
                    if !classes.is_empty() {
                        for class_str in &classes {
                            for end in ends {
                                self.entries
                                    .insert(format!("{base}{gap}[{class_str}]*{end}"));
                            }
                        }
                        left.retain(|p| {
                            !name(p).is_some_and(|n| {
                                n.starts_with(start)
                                    && n.get(at).is_some_and(|c| included.contains(c))
                            })
                        });
                    }
                } else {
                    for end in ends {
                        self.entries.insert(format!("{base}{gap}[!{not}]*{end}"));
                    }
                    left.retain(|p| {
                        !name(p).is_some_and(|n| {
                            n.starts_with(start) && n.get(at).is_some_and(|c| !not.contains(*c))
                        })
                    });
                }
            }
            starts = next;
        }
        self.emit_left(dir, &left, ends);
    }

    /// Emits remaining entries in `dir`, grouping brace-safe sibling names into `{a,b,...}`
    /// patterns when `ends` uses a single macOS brace suffix (`{,/**}` or `.env*{,/**}`).
    fn emit_left(&mut self, dir: &Path, left: &[&PathBuf], ends: &[&str]) {
        if ends.len() == 1 && matches!(ends[0], MACOS_TREE_END | MACOS_ENV_END) {
            let end = ends[0];
            let dir_base = strip_verbatim_path(dir)
                .filter(|raw| is_brace_safe(raw))
                .and_then(|_| literal(dir))
                .map(|b| b.trim_end_matches(['/', '\\']).to_owned());
            let mut safe: Vec<(String, &PathBuf)> = Vec::new();
            let mut rest: Vec<&PathBuf> = Vec::new();
            for &p in left {
                if dir_base.is_some() {
                    if let Some(name) = p
                        .file_name()
                        .and_then(OsStr::to_str)
                        .filter(|n| !n.is_empty() && is_brace_safe(n))
                    {
                        safe.push((name.to_owned(), p));
                        continue;
                    }
                }
                rest.push(p);
            }
            if safe.len() >= 2 {
                if let Some(dir_base) = dir_base {
                    safe.sort();
                    // Overhead of "{dir_base}/{{{names}}}{end}".
                    let fixed = dir_base.len() + 3 + end.len();
                    let mut chunk: Vec<(String, &PathBuf)> = Vec::new();
                    let mut chunk_bytes = fixed;
                    fn flush<'a>(
                        dir_base: &str,
                        end: &str,
                        chunk: &mut Vec<(String, &'a PathBuf)>,
                        entries: &mut BTreeSet<String>,
                        rest: &mut Vec<&'a PathBuf>,
                    ) {
                        if chunk.len() == 1 {
                            rest.push(chunk[0].1);
                        } else if chunk.len() >= 2 {
                            let names: Vec<&str> = chunk.iter().map(|(n, _)| n.as_str()).collect();
                            entries.insert(format!("{dir_base}/{{{}}}{end}", names.join(",")));
                        }
                        chunk.clear();
                    }
                    for (name, p) in safe {
                        let sep = usize::from(!chunk.is_empty());
                        let next_bytes = chunk_bytes + sep + name.len();
                        if !chunk.is_empty()
                            && (chunk.len() >= BRACE_GROUP_MAX
                                || next_bytes > BRACE_PATTERN_MAX_BYTES)
                        {
                            flush(&dir_base, end, &mut chunk, &mut self.entries, &mut rest);
                            chunk_bytes = fixed;
                        }
                        if fixed + name.len() > BRACE_PATTERN_MAX_BYTES {
                            rest.push(p);
                        } else {
                            let sep = usize::from(!chunk.is_empty());
                            chunk_bytes += sep + name.len();
                            chunk.push((name, p));
                        }
                    }
                    flush(&dir_base, end, &mut chunk, &mut self.entries, &mut rest);
                }
            } else {
                rest.extend(safe.into_iter().map(|(_, p)| p));
            }
            for p in rest {
                if end == MACOS_TREE_END {
                    self.add(p);
                } else if let Some(lit) = literal(p) {
                    self.entries.insert(format!("{lit}{end}"));
                } else {
                    self.unnamed = true;
                }
            }
            return;
        }
        for p in left {
            for end in ends.iter().filter(|e| **e != "/**") {
                if end.is_empty() {
                    self.add(p);
                } else if let Some(p) = literal(p) {
                    self.entries.insert(format!("{p}{end}"));
                } else {
                    self.unnamed = true;
                }
            }
        }
    }

    fn close_env_files(&mut self, found: &[PathBuf], open: &[PathBuf], covered: &mut Vec<PathBuf>) {
        for f in found {
            if let Some(there) = real(f).filter(|t| t != f) {
                self.close(&there, open, covered);
                if !open
                    .iter()
                    .any(|o| o.starts_with(f) || o.starts_with(&there))
                {
                    self.add(f);
                }
            } else {
                self.close(f, open, covered);
            }
        }
    }

    /// The `.env` files of other projects: beside each folder on the way to the project and
    /// every other folder in `work`, from the home folder(s) on; without a project, in the home
    /// folder(s), plus folder symlink targets outside the project (`external_links`). On macOS as
    /// patterns, which never match in the turn's own folders. Elsewhere, breadth-first from the
    /// nearest non-home parents outwards first, then home folders with any remaining budget.
    fn close_env_elsewhere(
        &mut self,
        project: Option<&Path>,
        work: &[PathBuf],
        homes: &[PathBuf],
        external_links: &[PathBuf],
        covered: &[PathBuf],
    ) {
        if self.close_env_elsewhere_with_limit(
            project,
            work,
            homes,
            external_links,
            covered,
            cfg!(target_os = "macos"),
            ELSEWHERE_LIMIT,
        ) {
            tracing::warn!("not every other project's .env file is closed for Codex");
        }
    }

    /// Runs [`Self::close_env_elsewhere`] with explicit pattern mode and entry limit. Returns
    /// `true` when the non-pattern breadth-first scan reached `limit`.
    #[allow(clippy::too_many_arguments)]
    fn close_env_elsewhere_with_limit(
        &mut self,
        project: Option<&Path>,
        work: &[PathBuf],
        homes: &[PathBuf],
        external_links: &[PathBuf],
        covered: &[PathBuf],
        use_patterns: bool,
        limit: usize,
    ) -> bool {
        let mut ring_of: HashMap<PathBuf, usize> = HashMap::new();
        let record_ring = |dir: &Path, ring: usize, ring_of: &mut HashMap<PathBuf, usize>| {
            if dir.parent().is_none() || work.iter().any(|w| dir.starts_with(w)) {
                return;
            }
            ring_of
                .entry(dir.to_path_buf())
                .and_modify(|r| *r = (*r).min(ring))
                .or_insert(ring);
        };
        if let Some(p) = project {
            for (ring, a) in p
                .ancestors()
                .skip(1)
                .filter(|a| a.parent().is_some())
                .take_while(|a| !homes.iter().any(|h| h.starts_with(a) && h != a))
                .enumerate()
            {
                record_ring(a, ring, &mut ring_of);
            }
        }
        // Anchors are the homes plus any project ancestors already queued.
        let mut anchors: Vec<PathBuf> = homes.to_vec();
        for dir in ring_of.keys() {
            if !anchors.contains(dir) {
                anchors.push(dir.clone());
            }
        }
        // Every folder in `work` (including original repository Git folders and write roots)
        // makes its parents up to home (or a project ancestor) count as "on the way", starting
        // from ring 0 at the immediate parent (for a `.git` folder, the repository and its
        // parent are both at ring 0 so the original checkout's siblings share the nearest ring).
        for w in work {
            let start = if w.file_name() == Some(OsStr::new(".git")) {
                w.parent().unwrap_or(w)
            } else {
                w.as_path()
            };
            for anchor in &anchors {
                if w.starts_with(anchor) && w != anchor {
                    if start != w.as_path() && start.starts_with(anchor) {
                        record_ring(start, 0, &mut ring_of);
                    }
                    for (ring, a) in start
                        .ancestors()
                        .skip(1)
                        .take_while(|a| a.starts_with(anchor))
                        .enumerate()
                    {
                        record_ring(a, ring, &mut ring_of);
                    }
                }
            }
        }
        let home_ring = ring_of.values().copied().max().map_or(0, |m| m + 1);
        for h in homes {
            record_ring(h, home_ring, &mut ring_of);
        }

        let mut on_the_way: Vec<(usize, PathBuf)> = ring_of
            .iter()
            .map(|(dir, &ring)| (ring, dir.clone()))
            .collect();
        on_the_way.sort();
        let mut queued: HashSet<PathBuf> = ring_of.into_keys().collect();
        let mut non_home_rings: Vec<Vec<PathBuf>> = Vec::new();
        let mut home_starts: Vec<PathBuf> = Vec::new();

        // External folder symlink targets discovered in the project scan: never emit patterns
        // inside a `work` folder; treat targets containing `work` as `on_the_way`, and other
        // external targets like sibling folders (patterns on macOS, bounded ring-0 BFS elsewhere).
        let mut ext_targets: Vec<PathBuf> = Vec::new();
        for target in external_links {
            if work.iter().any(|w| target.starts_with(w))
                || covered.iter().any(|c| target.starts_with(c))
            {
                continue;
            }
            if work.iter().any(|w| w.starts_with(target)) {
                if target.parent().is_some() && queued.insert(target.clone()) {
                    on_the_way.push((0, target.clone()));
                }
            } else if !ext_targets.contains(target) {
                ext_targets.push(target.clone());
            }
        }
        if use_patterns {
            for target in &ext_targets {
                self.close_env_pattern_at(target);
            }
        } else if !ext_targets.is_empty() {
            ext_targets.sort();
            if non_home_rings.is_empty() {
                non_home_rings.push(Vec::new());
            }
            non_home_rings[0].extend(ext_targets);
        }

        let mut idx = 0;
        while idx < on_the_way.len() {
            let (ring, dir) = on_the_way[idx].clone();
            idx += 1;
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let (mut way, mut rest) = (Vec::new(), Vec::new());
            let mut link_targets: Vec<PathBuf> = Vec::new();
            for e in entries.flatten() {
                let p = e.path();
                if covered.iter().any(|c| p.starts_with(c)) {
                    continue;
                }
                let Ok(ft) = e.file_type() else {
                    continue;
                };
                let name = e.file_name();
                let name = name.to_string_lossy();
                // Check whether this folder leads to (or is) a `work` folder BEFORE matching
                // `.env*` names, so projects inside or named `.env*` stay open on the way.
                if ft.is_dir() && work.iter().any(|w| w.starts_with(&p)) {
                    way.push(p);
                } else if ft.is_symlink() {
                    if let Some(target) = real(&p) {
                        if target.is_dir()
                            && work.iter().any(|w| {
                                w.starts_with(&p) || w.starts_with(&target) || target.starts_with(w)
                            })
                        {
                            way.push(p);
                            if target.parent().is_some()
                                && !work.iter().any(|w| target.starts_with(w))
                                && queued.insert(target.clone())
                            {
                                on_the_way.push((ring, target));
                            }
                        } else if is_env_name(&name) {
                            if !(target.is_dir() && target.join("pyvenv.cfg").exists()) {
                                self.close_env_files(&[p], work, &mut Vec::new());
                            }
                        } else if target.is_dir() {
                            rest.push(p);
                            if !covered.iter().any(|c| target.starts_with(c)) {
                                link_targets.push(target);
                            }
                        }
                    } else if is_env_name(&name) {
                        self.close_env_files(&[p], work, &mut Vec::new());
                    }
                } else if is_env_name(&name) {
                    if !(ft.is_dir() && p.join("pyvenv.cfg").exists()) {
                        self.close_env_files(&[p], work, &mut Vec::new());
                    }
                } else if ft.is_dir() {
                    rest.push(p);
                }
            }
            if use_patterns {
                self.all_but(&dir, &way, &rest, &[MACOS_ENV_END]);
                for target in link_targets {
                    self.close_env_pattern_at(&target);
                }
                continue;
            }
            rest.sort();
            if homes.iter().any(|h| h == &dir) {
                home_starts.extend(rest);
            } else {
                if non_home_rings.len() <= ring {
                    non_home_rings.resize_with(ring + 1, Vec::new);
                }
                non_home_rings[ring].extend(rest);
            }
        }
        if use_patterns {
            return false;
        }
        // Scan all parents of the project, original checkout and other work folders first, so a
        // huge folder under home can never starve siblings of the project or original checkout.
        let mut visited: HashSet<PathBuf> = HashSet::new();
        let (seen, hit_non_home) =
            self.close_env_elsewhere_bfs(&non_home_rings, work, limit, &mut visited);
        if hit_non_home {
            return true;
        }
        let home_rings = [home_starts];
        let (_, hit_home) = self.close_env_elsewhere_bfs(
            &home_rings,
            work,
            limit.saturating_sub(seen),
            &mut visited,
        );
        hit_home
    }

    /// Emits a single macOS pattern closing both `.env*` files and `.env*` folders (with
    /// contents) under `target`.
    fn close_env_pattern_at(&mut self, target: &Path) {
        if let Some(base) = literal(target) {
            let base = base.trim_end_matches(['/', '\\']);
            self.entries.insert(format!("{base}{MACOS_ENV_END}"));
        } else {
            self.unnamed = true;
        }
    }

    /// Compacts the macOS deny list without opening any closed path or placing patterns inside
    /// `work` (where patterns would block renaming folders):
    /// 1. Drops entries already covered by an existing plain closed parent entry.
    /// 2. Groups plain non-`work` entries sharing a parent folder into brace patterns
    ///    (`dir/{a,b,c}{,/**}`) in chunks of up to [`BRACE_GROUP_MAX`].
    /// 3. If still above [`LONGEST`], groups remaining plain non-`work` entries under each home
    ///    folder by home-relative path, then groups external `.env*` patterns sharing a parent.
    ///    Refusal remains the final fallback.
    fn compact_macos(&mut self, work: &[PathBuf], homes: &[PathBuf]) {
        // 1. Prune entries strictly covered by an already-present plain closed path.
        let plains: Vec<String> = self
            .entries
            .iter()
            .filter(|e| !is_pattern_entry(e))
            .cloned()
            .collect();
        self.entries.retain(|e| {
            !plains.iter().any(|p| {
                e.strip_prefix(p.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            })
        });

        let work_prefixes: Vec<String> = work
            .iter()
            .filter_map(|w| strip_verbatim_path(w).map(|s| s.trim_end_matches('/').to_owned()))
            .collect();
        let in_work = |entry: &str| {
            work_prefixes.iter().any(|w| {
                entry == w
                    || entry
                        .strip_prefix(w.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        };

        // 2. Group plain non-work entries by parent folder.
        let mut by_parent: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for e in &self.entries {
            if is_pattern_entry(e) || in_work(e) {
                continue;
            }
            let Some((parent, name)) = e.rsplit_once('/') else {
                continue;
            };
            if parent.is_empty()
                || name.is_empty()
                || !is_brace_safe(parent)
                || !is_brace_safe(name)
            {
                continue;
            }
            by_parent
                .entry(parent.to_owned())
                .or_default()
                .push((name.to_owned(), e.clone()));
        }
        for (parent, mut items) in by_parent {
            if items.len() < 2 {
                continue;
            }
            items.sort();
            for (_, orig) in &items {
                self.entries.remove(orig);
            }
            push_brace_chunks(&parent, MACOS_TREE_END, items, &mut self.entries);
        }

        if self.entries.len() <= LONGEST {
            return;
        }

        // 3a. Still over `LONGEST`: group remaining plain non-work entries under each home folder
        // using home-relative paths inside braces (exact same closed set, zero broadening).
        for h in homes {
            let Some(h_str) = strip_verbatim_path(h) else {
                continue;
            };
            let h_base = h_str.trim_end_matches('/');
            if h_base.is_empty() || !is_brace_safe(h_base) {
                continue;
            }
            let mut rels: Vec<(String, String)> = Vec::new();
            for e in &self.entries {
                if is_pattern_entry(e) || in_work(e) {
                    continue;
                }
                if let Some(rest) = e.strip_prefix(h_base).and_then(|r| r.strip_prefix('/')) {
                    if !rest.is_empty() && is_brace_safe(rest) {
                        rels.push((rest.to_owned(), e.clone()));
                    }
                }
            }
            if rels.len() < 2 {
                continue;
            }
            rels.sort();
            for (_, orig) in &rels {
                self.entries.remove(orig);
            }
            push_brace_chunks(h_base, MACOS_TREE_END, rels, &mut self.entries);
        }

        if self.entries.len() <= LONGEST {
            return;
        }

        // 3b. Still over `LONGEST`: group separate external `.env*` patterns sharing a parent.
        let mut env_by_parent: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for e in &self.entries {
            let Some(prefix) = e.strip_suffix(MACOS_ENV_END) else {
                continue;
            };
            if is_pattern_entry(prefix) || in_work(prefix) {
                continue;
            }
            let Some((parent, name)) = prefix.rsplit_once('/') else {
                continue;
            };
            if parent.is_empty()
                || name.is_empty()
                || !is_brace_safe(parent)
                || !is_brace_safe(name)
            {
                continue;
            }
            env_by_parent
                .entry(parent.to_owned())
                .or_default()
                .push((name.to_owned(), e.clone()));
        }
        for (parent, mut items) in env_by_parent {
            if items.len() < 2 {
                continue;
            }
            items.sort();
            for (_, orig) in &items {
                self.entries.remove(orig);
            }
            push_brace_chunks(&parent, MACOS_ENV_END, items, &mut self.entries);
        }
    }

    /// Breadth-first scan across `rings`, adding each outward ring one wave at a time. Returns
    /// `(entries_seen, hit_limit)`. Canonicalizes only symbolic links, not regular folders.
    fn close_env_elsewhere_bfs(
        &mut self,
        rings: &[Vec<PathBuf>],
        work: &[PathBuf],
        limit: usize,
        visited: &mut HashSet<PathBuf>,
    ) -> (usize, bool) {
        let mut seen = 0usize;
        let mut frontier: VecDeque<(PathBuf, usize)> = VecDeque::new();
        let mut wave = 0usize;
        loop {
            if let Some(starts) = rings.get(wave) {
                for p in starts {
                    if literal(p).is_some_and(|t| self.entries.contains(&t)) {
                        continue;
                    }
                    let is_link =
                        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
                    let key = if is_link {
                        let Some(canon) = real(p) else {
                            continue;
                        };
                        canon
                    } else {
                        p.clone()
                    };
                    if !visited.insert(key) {
                        continue;
                    }
                    frontier.push_back((p.clone(), 0));
                }
            }
            if frontier.is_empty() {
                if wave + 1 >= rings.len() {
                    return (seen, false);
                }
                wave += 1;
                continue;
            }
            let count = frontier.len();
            let mut found = Vec::new();
            for _ in 0..count {
                let Some((dir, level)) = frontier.pop_front() else {
                    break;
                };
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let cache = level > 0
                    && dir.file_name() == Some(OsStr::new("target"))
                    && dir.join("CACHEDIR.TAG").is_file();
                for e in entries.flatten() {
                    seen += 1;
                    if seen > limit {
                        if !found.is_empty() {
                            found.sort();
                            self.close_env_files(&found, work, &mut Vec::new());
                        }
                        return (seen, true);
                    }
                    let Ok(ft) = e.file_type() else {
                        continue;
                    };
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    let path = e.path();
                    if is_env_name(&name) {
                        if !(ft.is_dir() && path.join("pyvenv.cfg").exists()) {
                            found.push(path);
                        }
                    } else if !cache && level < 3 && !matches!(&*name, "node_modules" | ".git") {
                        if ft.is_dir() {
                            if visited.insert(path.clone()) {
                                frontier.push_back((path, level + 1));
                            }
                        } else if ft.is_symlink() {
                            if let Some(target) = real(&path) {
                                if target.is_dir() && visited.insert(target) {
                                    frontier.push_back((path, level + 1));
                                }
                            }
                        }
                    }
                }
            }
            if !found.is_empty() {
                found.sort();
                self.close_env_files(&found, work, &mut Vec::new());
            }
            wave += 1;
        }
    }

    /// The profile's `filesystem` table, with `write_roots` (and the per-run temporary folder)
    /// writable besides the project.
    pub(super) fn filesystem(&self, write_roots: &[PathBuf]) -> Value {
        let mut table = Map::new();
        for r in write_roots {
            table.insert(r.to_string_lossy().into_owned(), json!("write"));
        }
        if let Some(tmp) = &self.tmp_dir {
            table.insert(tmp.to_string_lossy().into_owned(), json!("write"));
        }
        for e in &self.entries {
            table.insert(e.clone(), json!("deny"));
        }
        Value::Object(table)
    }
}

impl Denied {
    /// The environment variables the commands get.
    pub(super) fn env(&self) -> Vec<(&'static str, String)> {
        let mut out = match &self.git {
            Some(g) => vec![
                ("GIT_CONFIG_GLOBAL", g.to_string_lossy().into_owned()),
                ("GIT_CONFIG_NOSYSTEM", "1".into()),
                ("GIT_TERMINAL_PROMPT", "0".into()),
            ],
            None => Vec::new(),
        };
        if let Some(tmp) = &self.tmp_dir {
            let s = tmp.to_string_lossy().into_owned();
            out.push(("TMPDIR", s.clone()));
            out.push(("TEMP", s.clone()));
            out.push(("TMP", s));
        }
        out
    }
}

/// Returns the per-run temporary folder for Codex commands: reuses the run's scratch folder when
/// `TMPDIR`/`TEMP`/`TMP` is already inside Tamma's `state_root`, otherwise creates a private
/// folder under `ctx.profile_root/codex-tmp`.
fn per_run_tmp_dir(ctx: &DriverContext, state: Option<&Path>) -> Result<PathBuf, ProviderError> {
    if let Some(state_root) = state.and_then(real) {
        for name in ["TMPDIR", "TEMP", "TMP"] {
            if let Some(p) = ctx
                .env
                .get(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .and_then(|p| real(&p))
            {
                if p.starts_with(&state_root) && p.is_dir() {
                    return Ok(p);
                }
            }
        }
    }
    // Deterministic per-profile + per-cwd folder so `thread/resume` in the same project keeps
    // the same permission profile name unless the closed-paths list actually changes.
    let mut hasher = Sha256::new();
    if let Some(cwd) = &ctx.cwd {
        hasher.update(cwd.to_string_lossy().as_bytes());
    } else {
        hasher.update(b"no-cwd");
    }
    let tag: String = hasher.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dir = ctx.profile_root.join("codex-tmp").join(tag);
    let created = std::fs::create_dir_all(&dir);
    tamma_core::act_own::record(tamma_core::act_own::OwnAct::state_written(
        &dir,
        0,
        created.is_ok(),
    ));
    created.map_err(|_| {
        refuse(
            "Tamma did not start Codex: could not create a private temporary folder for this turn."
                .into(),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(real(&dir).unwrap_or(dir))
}

/// Host-wide roots closed by default on every Codex start and turn (other users, mounted drives,
/// shared temp folders). Re-read on every turn so newly mounted drives are closed too.
fn host_closed_roots(homes: &[PathBuf], tmp_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let sys_tmp = real(&std::env::temp_dir()).unwrap_or_else(std::env::temp_dir);
    let tmp_inside_sys = tmp_dir.is_some_and(|t| t == sys_tmp || t.starts_with(&sys_tmp));
    let push = |out: &mut Vec<PathBuf>, p: PathBuf| {
        let canon = real(&p).unwrap_or_else(|| p.clone());
        // If `tmp_dir` lives inside the host temp dir (only in tests using `tempfile::tempdir()`),
        // skip any root that contains `sys_tmp` (such as `C:\Users` on Windows) so `self.close`
        // does not walk concurrent test tempdirs.
        if tmp_inside_sys && (sys_tmp.starts_with(&p) || sys_tmp.starts_with(&canon)) {
            return;
        }
        if !out.contains(&p) {
            out.push(p);
        }
    };
    let push_temp_root = |out: &mut Vec<PathBuf>, p: PathBuf| {
        let canon = real(&p).unwrap_or_else(|| p.clone());
        let tmp_inside = tmp_dir
            .is_some_and(|t| t == p || t.starts_with(&p) || t == canon || t.starts_with(&canon));
        if !tmp_inside {
            push(out, p);
        }
    };
    #[cfg(target_os = "macos")]
    {
        for p in ["/Users", "/Volumes", "/Network"] {
            push(&mut out, PathBuf::from(p));
        }
        for p in ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"] {
            push_temp_root(&mut out, PathBuf::from(p));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for p in ["/home", "/root", "/mnt", "/media", "/srv"] {
            push(&mut out, PathBuf::from(p));
        }
        for p in ["/tmp", "/var/tmp"] {
            push_temp_root(&mut out, PathBuf::from(p));
        }
    }
    #[cfg(windows)]
    {
        let sys_drive = std::env::var("SystemDrive")
            .ok()
            .filter(|s| s.len() >= 2)
            .unwrap_or_else(|| "C:".to_owned());
        push(&mut out, PathBuf::from(format!(r"{sys_drive}\Users")));
        let sys_letter = sys_drive.bytes().next().map(|b| b.to_ascii_uppercase());
        for letter in b'A'..=b'Z' {
            if Some(letter) == sys_letter {
                continue;
            }
            let drive = PathBuf::from(format!(r"{}:\", letter as char));
            if drive.exists() {
                push(&mut out, drive);
            }
        }
    }
    if sys_tmp.is_absolute() {
        push_temp_root(&mut out, sys_tmp.clone());
    }
    let _ = homes;
    out
}

fn find_homes(ctx: &DriverContext, windows: bool) -> Vec<PathBuf> {
    let names: [&str; 2] = if windows {
        ["USERPROFILE", "HOME"]
    } else {
        ["HOME", "USERPROFILE"]
    };
    let mut out = Vec::new();
    for n in names {
        if let Some(v) = ctx.env.get(n).filter(|v| !v.is_empty()) {
            let p = PathBuf::from(v);
            if !out.contains(&p) {
                out.push(p);
            }
            if !windows {
                return out;
            }
        }
    }
    if out.is_empty() {
        if windows {
            for n in names {
                if let Some(v) = std::env::var_os(n).filter(|v| !v.is_empty()) {
                    let p = PathBuf::from(v);
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
        } else if let Some(h) = crate::env_access::home() {
            out.push(h);
        }
    }
    out
}

fn resolve_homes(raw: &[PathBuf]) -> Result<Vec<PathBuf>, ProviderError> {
    if raw.is_empty() {
        return Err(no_home());
    }
    let mut out = Vec::with_capacity(raw.len());
    for h in raw {
        let resolved = match std::fs::canonicalize(h) {
            Ok(r) => r,
            // A HOME that does not exist yet does not refuse the turn when it is an absolute path.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && h.is_absolute() => {
                resolve_missing(h).unwrap_or_else(|| h.clone())
            }
            Err(_) => return Err(no_home()),
        };
        if !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    Ok(out)
}

fn no_home() -> ProviderError {
    refuse(
        "Tamma did not start Codex: it can't find your home folder to keep your private files closed. Use another tool for this project."
            .into(),
    )
}

fn unreadable_folder() -> ProviderError {
    refuse(
        "Tamma did not start Codex: it can't read a private folder to close its files. Use another tool for this project."
            .into(),
    )
}

fn too_many() -> ProviderError {
    refuse(
        "Tamma did not start Codex: there are more private files here than it can keep closed. Use another tool for this project."
            .into(),
    )
}

/// A short mark of `profile`: Codex says which profile a thread runs by its name, so the name
/// carries what is in it.
pub(super) fn mark(profile: &Value) -> String {
    let hash = Sha256::digest(profile.to_string().as_bytes());
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn real(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// Where `p` sits: its canonical path when it exists, or on macOS its deepest existing ancestor's
/// canonical path joined with the missing tail (so Seatbelt denies paths before they exist).
fn resolve_for_deny(p: &Path) -> Option<PathBuf> {
    if let Some(r) = real(p) {
        return Some(r);
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    resolve_missing(p)
}

fn resolve_missing(p: &Path) -> Option<PathBuf> {
    let mut tail = Vec::new();
    let mut cur = p;
    loop {
        if let Some(r) = real(cur) {
            let mut out = r;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        tail.push(cur.file_name()?.to_os_string());
        cur = cur.parent()?;
    }
}

/// Removes Windows' verbatim path prefixes: `\\?\UNC\srv\share` → `\\srv\share`, `\\?\C:\x` → `C:\x`.
fn strip_verbatim(text: &str) -> Cow<'_, str> {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(text)
    }
}

fn strip_verbatim_path(p: &Path) -> Option<Cow<'_, str>> {
    Some(strip_verbatim(p.to_str()?))
}

/// `p` as Codex reads it as one path. None for a name that isn't text.
fn literal(p: &Path) -> Option<String> {
    Some(escape(&strip_verbatim_path(p)?))
}

/// `*`, `?` and `[` make a path a pattern for Codex; braces and `\` then mean something too.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '*' | '?' | '[' | '{' | '}') || (c == '\\' && !cfg!(windows)) {
            out.extend(['[', c, ']']);
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether `text` can appear verbatim inside a `{a,b,...}` brace pattern without escaping.
fn is_brace_safe(text: &str) -> bool {
    !text.contains(['*', '?', '[', ']', '{', '}', ',', '\\'])
}

/// Builds a positive glob character class (no `!` or `^` negation) covering printable ASCII
/// filename characters not in `excluded` (case-insensitively on ASCII letters), plus the exact set
/// of characters covered by that class. Any sibling whose character at this position is outside the
/// returned set stays in `left` for explicit emission.
/// Emits brace-grouped entries `{prefix}/{{{names}}}{suffix}` bounded by both
/// [`BRACE_GROUP_MAX`] and [`BRACE_PATTERN_MAX_BYTES`] so every compiled macOS Seatbelt regex
/// stays safely within `sandbox-exec`'s string literal limit. Singleton or oversized items are
/// emitted verbatim via their original entry string.
fn push_brace_chunks(
    prefix: &str,
    suffix: &str,
    items: Vec<(String, String)>,
    entries: &mut BTreeSet<String>,
) {
    let fixed = prefix.len() + 3 + suffix.len();
    let mut chunk: Vec<(String, String)> = Vec::new();
    let mut chunk_bytes = fixed;
    let flush = |chunk: &mut Vec<(String, String)>, entries: &mut BTreeSet<String>| {
        if chunk.len() == 1 {
            entries.insert(chunk[0].1.clone());
        } else if chunk.len() >= 2 {
            let names: Vec<&str> = chunk.iter().map(|(n, _)| n.as_str()).collect();
            entries.insert(format!("{prefix}/{{{}}}{suffix}", names.join(",")));
        }
        chunk.clear();
    };
    for (name, orig) in items {
        let sep = usize::from(!chunk.is_empty());
        let next_bytes = chunk_bytes + sep + name.len();
        if !chunk.is_empty()
            && (chunk.len() >= BRACE_GROUP_MAX || next_bytes > BRACE_PATTERN_MAX_BYTES)
        {
            flush(&mut chunk, entries);
            chunk_bytes = fixed;
        }
        if fixed + name.len() > BRACE_PATTERN_MAX_BYTES {
            entries.insert(orig);
        } else {
            let sep = usize::from(!chunk.is_empty());
            chunk_bytes += sep + name.len();
            chunk.push((name, orig));
        }
    }
    flush(&mut chunk, entries);
}

/// Maximum number of atoms (single characters or `a-z` ranges) placed inside one macOS
/// Seatbelt `[...]` character class; the kernel regex compiler rejects classes at 16+ atoms
/// (`sandbox_apply: Invalid argument`).
const SEATBELT_CLASS_MAX_ATOMS: usize = 12;

/// Builds compact positive character classes (each `<= SEATBELT_CLASS_MAX_ATOMS` atoms) covering
/// common ASCII filename characters (`0-9`, `A-Z`, `a-z`, `.`, `_`) except `excluded` and both
/// ASCII cases of every excluded letter (since macOS Seatbelt matches case-insensitively).
/// Hyphen `-` is intentionally omitted so it can never be misparsed as a range inside `[...]`;
/// any entry starting with `-` or another punctuation character is left for `emit_left` so
/// nothing is ever loosened.
fn positive_complement_classes(excluded: &BTreeSet<char>) -> (Vec<String>, BTreeSet<char>) {
    let mut blocked = BTreeSet::new();
    for &c in excluded {
        blocked.insert(c);
        if c.is_ascii_alphabetic() {
            blocked.insert(c.to_ascii_lowercase());
            blocked.insert(c.to_ascii_uppercase());
        }
    }
    let mut included = BTreeSet::new();
    let mut chars = Vec::new();
    for c in (b'0'..=b'9')
        .chain(b'A'..=b'Z')
        .chain(b'a'..=b'z')
        .chain(*b"._")
        .map(char::from)
    {
        if blocked.contains(&c) {
            continue;
        }
        included.insert(c);
        chars.push(c);
    }

    // Compact contiguous runs within 0-9, A-Z, a-z into range atoms (e.g. `0-9`, `A-K`, `M-Z`).
    let mut atoms: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let start = chars[i];
        let mut end_idx = i;
        let same_band = |a: char, b: char| {
            (a.is_ascii_digit() && b.is_ascii_digit())
                || (a.is_ascii_uppercase() && b.is_ascii_uppercase())
                || (a.is_ascii_lowercase() && b.is_ascii_lowercase())
        };
        while end_idx + 1 < chars.len()
            && same_band(start, chars[end_idx + 1])
            && (chars[end_idx + 1] as u8) == (chars[end_idx] as u8) + 1
        {
            end_idx += 1;
        }
        if end_idx >= i + 2 {
            atoms.push(format!("{start}-{}", chars[end_idx]));
        } else {
            for &c in &chars[i..=end_idx] {
                atoms.push(c.to_string());
            }
        }
        i = end_idx + 1;
    }

    let classes: Vec<String> = atoms
        .chunks(SEATBELT_CLASS_MAX_ATOMS)
        .map(|chunk| chunk.concat())
        .collect();
    (classes, included)
}

/// Whether `entry` contains any glob or brace pattern character.
fn is_pattern_entry(entry: &str) -> bool {
    entry.contains(['*', '?', '[', '{', '}'])
}

/// What is there beside `p` whose name starts as its own.
fn with_prefix(p: &Path) -> Vec<PathBuf> {
    let (Some(dir), Some(start)) = (p.parent(), p.file_name().and_then(OsStr::to_str)) else {
        return Vec::new();
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(start))
        .map(|e| e.path())
        .collect()
}

/// Git's folders for the project: `.git`, or for a worktree its own and the repository's.
fn git_folders(project: &Path) -> Vec<PathBuf> {
    let Some(git) = project
        .ancestors()
        .map(|a| a.join(".git"))
        .find(|g| g.exists())
    else {
        return Vec::new();
    };
    let line = |p: &Path| {
        let small = std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() < 8192);
        small.then(|| std::fs::read_to_string(p).ok()).flatten()
    };
    let mut found = Vec::new();
    if let Some(text) = line(&git) {
        if let Some(to) = text.trim().strip_prefix("gitdir:") {
            let own = git.with_file_name("").join(to.trim());
            if let Some(common) = line(&own.join("commondir")) {
                found.extend(real(&own.join(common.trim())));
            }
            found.extend(real(&own));
        }
    }
    found
}

/// Where the project's `.env` files are looked up: its repository, else its folder. Never the
/// home folder or above for a project below it.
fn scan_root(project: &Path, homes: &[PathBuf]) -> PathBuf {
    project
        .ancestors()
        .take_while(|a| !homes.iter().any(|h| h.starts_with(a)))
        .find(|a| a.join(".git").exists())
        .unwrap_or(project)
        .to_path_buf()
}

fn is_env_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(".env")
        && !matches!(
            name.as_str(),
            ".env.example" | ".env.sample" | ".env.template"
        )
}

/// Every `.env` file below `root`, plus resolved targets of folder symbolic links pointing
/// outside `root` (never walked inside the project scan so linked build outputs or datasets
/// cannot trigger the project scan limit); `None` when `root` has more than `limit` entries.
/// Folders that lead to (or are) an `open` path stay open even if named `.env*`.
/// Leaves out installed packages, Git's folder and what is below cargo's `target`.
fn env_files(root: &Path, open: &[PathBuf], limit: usize) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut found = Vec::new();
    let mut external_links = Vec::new();
    let mut seen = 0;
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        // Only by both its name and its mark: a command must not be able to hide a folder.
        let cache = dir != root
            && dir.file_name() == Some(OsStr::new("target"))
            && dir.join("CACHEDIR.TAG").is_file();
        for e in entries.flatten() {
            seen += 1;
            if seen > limit {
                return None;
            }
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let name = e.file_name();
            let name = name.to_string_lossy();
            let path = e.path();
            if ft.is_dir() && open.iter().any(|o| o.starts_with(&path)) {
                dirs.push(path);
            } else if ft.is_symlink() {
                if let Some(target) = real(&path) {
                    if target.is_dir()
                        && open.iter().any(|o| {
                            o.starts_with(&path) || o.starts_with(&target) || target.starts_with(o)
                        })
                    {
                        continue;
                    }
                    if is_env_name(&name) {
                        if !(target.is_dir() && target.join("pyvenv.cfg").exists()) {
                            found.push(path);
                        }
                    } else if !cache
                        && !matches!(&*name, "node_modules" | ".git")
                        && target.is_dir()
                        && !target.starts_with(root)
                        && !external_links.contains(&target)
                    {
                        external_links.push(target);
                    }
                } else if is_env_name(&name) {
                    found.push(path);
                }
            } else if is_env_name(&name) {
                // A Python environment can have that name.
                if !(ft.is_dir() && path.join("pyvenv.cfg").exists()) {
                    found.push(path);
                }
            } else if !cache && !matches!(&*name, "node_modules" | ".git") && ft.is_dir() {
                dirs.push(path);
            }
        }
    }
    found.sort();
    external_links.sort();
    Some((found, external_links))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    impl Home {
        fn new(files: &[&str]) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = real(tmp.path()).unwrap();
            let home = Self { _tmp: tmp, root };
            for f in files {
                home.put(f, "x");
            }
            home
        }

        fn at(&self, rel: &str) -> PathBuf {
            self.root.join(rel)
        }

        fn put(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.at(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p
        }

        fn denied_with(
            &self,
            project: &str,
            read_roots: &[PathBuf],
            var: &dyn Fn(&str) -> Option<String>,
        ) -> Denied {
            self.denied_with_writes(project, &[], read_roots, var)
        }

        fn denied_with_writes(
            &self,
            project: &str,
            write_roots: &[PathBuf],
            read_roots: &[PathBuf],
            var: &dyn Fn(&str) -> Option<String>,
        ) -> Denied {
            Denied::build(
                &Places {
                    homes: std::slice::from_ref(&self.root),
                    state: Some(&self.at(".tamma")),
                    codex: Some(&self.at(".codex")),
                    cwd: Some(&self.at(project)),
                    closed: &[],
                    write_roots,
                    read_roots,
                },
                var,
            )
            .unwrap()
        }

        fn denied(&self, project: &str) -> Denied {
            self.denied_with(project, &[], &|_| None)
        }
    }

    /// Whether Codex keeps `p` closed: an entry is the path, a folder above it or a pattern for
    /// one, where `*` stays within a name. Strips Windows verbatim prefixes before matching so
    /// stripped entries match canonical paths on Windows too.
    fn closed(d: &Denied, p: &Path) -> bool {
        let stripped = PathBuf::from(strip_verbatim(p.to_str().unwrap()).into_owned());
        d.entries.iter().any(|e| {
            let glob = globset_like(e);
            // As Codex: any pattern character anywhere in an entry makes it match only the
            // matched path itself, not descendants (unless it ends with `/**`).
            let only_it = e.contains(['*', '?', '[', '{', '}']);
            stripped
                .ancestors()
                .take(if only_it { 1 } else { usize::MAX })
                .any(|a| glob.is_match(a.to_str().unwrap()))
        })
    }

    fn globset_like(entry: &str) -> regex::Regex {
        let mut out = String::from("^");
        glob_body(entry, &mut out);
        out.push('$');
        regex::Regex::new(&out).unwrap()
    }

    fn glob_body(entry: &str, out: &mut String) {
        let mut chars = entry.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' if chars.peek() == Some(&'*') => {
                    chars.next();
                    // `**/` is also no folder at all.
                    if chars.next_if_eq(&'/').is_some() {
                        out.push_str("(.*[/\\\\])?");
                    } else {
                        out.push_str(".*");
                    }
                }
                '*' => out.push_str("[^/\\\\]*"),
                '?' => out.push_str("[^/\\\\]"),
                '[' => {
                    let set: String = chars.by_ref().take_while(|c| *c != ']').collect();
                    match set.strip_prefix('!') {
                        Some(not) => out.push_str(&format!("[^/\\\\{}]", regex::escape(not))),
                        None => {
                            out.push('[');
                            let chars_v: Vec<char> = set.chars().collect();
                            let mut idx = 0;
                            while idx < chars_v.len() {
                                if idx + 2 < chars_v.len() && chars_v[idx + 1] == '-' {
                                    out.push_str(&regex::escape(&chars_v[idx].to_string()));
                                    out.push('-');
                                    out.push_str(&regex::escape(&chars_v[idx + 2].to_string()));
                                    idx += 3;
                                } else {
                                    out.push_str(&regex::escape(&chars_v[idx].to_string()));
                                    idx += 1;
                                }
                            }
                            out.push(']');
                        }
                    }
                }
                '{' => {
                    let mut depth = 1usize;
                    let mut inner = String::new();
                    for ch in chars.by_ref() {
                        match ch {
                            '{' => {
                                depth += 1;
                                inner.push(ch);
                            }
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                                inner.push(ch);
                            }
                            _ => inner.push(ch),
                        }
                    }
                    out.push_str("(?:");
                    let mut alt = String::new();
                    let mut sub_depth = 0usize;
                    let mut first = true;
                    for ch in inner.chars() {
                        match ch {
                            '{' => {
                                sub_depth += 1;
                                alt.push(ch);
                            }
                            '}' => {
                                sub_depth = sub_depth.saturating_sub(1);
                                alt.push(ch);
                            }
                            ',' if sub_depth == 0 => {
                                if !first {
                                    out.push('|');
                                }
                                first = false;
                                glob_body(&alt, out);
                                alt.clear();
                            }
                            _ => alt.push(ch),
                        }
                    }
                    if !first {
                        out.push('|');
                    }
                    glob_body(&alt, out);
                    out.push(')');
                }
                // On Windows the two separators are one in a pattern and in a path.
                '/' | '\\' if cfg!(windows) => out.push_str("[/\\\\]"),
                c => out.push_str(&regex::escape(&c.to_string())),
            }
        }
    }

    #[test]
    fn keys_sign_ins_and_env_files_are_closed_and_the_project_is_not() {
        let h = Home::new(&[
            ".ssh/id",
            ".npmrc",
            ".claude-work/a",
            ".claude.json",
            ".config/gh/hosts.yml",
            ".config/git/config",
            ".gitconfig",
            ".codex/auth.json",
            ".codex/skills/a/SKILL.md",
            ".codex/packages/standalone/current/bin/codex",
            ".tamma/tamma.db",
            "code/app/.git/HEAD",
            "code/app/.env",
            "code/app/api/.env.local",
            "code/app/api/.envrc",
            "code/app/.env.example",
            "code/app/src/main.rs",
            "code/app/web/.env/pyvenv.cfg",
            "code/app/node_modules/x/.env",
        ]);
        // From a folder inside the repository too.
        for project in ["code/app", "code/app/src"] {
            let d = h.denied(project);
            for p in [
                ".ssh/id",
                ".npmrc",
                ".claude-work/a",
                ".claude.json",
                ".config/gh/hosts.yml",
                ".config/git/config",
                ".gitconfig",
                ".codex/auth.json",
                ".tamma/tamma.db",
                "code/app/.env",
                "code/app/api/.env.local",
                "code/app/api/.envrc",
            ] {
                assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
            }
            for p in [
                ".codex/skills/a/SKILL.md",
                ".codex/packages/standalone/current/bin/codex",
                "code/app/.env.example",
                "code/app/src/main.rs",
                "code/app/web/.env/pyvenv.cfg",
            ] {
                assert!(!closed(&d, &h.at(p)), "{p}: {d:?}");
            }
        }
    }

    /// A project inside a closed folder: its way stays open, everything beside it is closed.
    #[test]
    fn a_project_inside_a_closed_folder_stays_open() {
        let h = Home::new(&[".tamma/tamma.db", ".tamma/worktrees/p/w/a.rs"]);
        for i in 0..40 {
            h.put(&format!(".tamma/k{i}/x"), "x");
            h.put(&format!(".tamma/work-{i}/x"), "x");
        }
        h.put(".tamma/runs/r1/evidence/a.txt", "x");
        h.put(".tamma/runs/r2/evidence/a.txt", "x");
        let evidence = h.at(".tamma/runs/r1/evidence");
        let project = ".tamma/worktrees/p/w";
        let d = h.denied_with(project, std::slice::from_ref(&evidence), &|_| None);
        for p in [
            ".tamma/tamma.db",
            ".tamma/k7/x",
            ".tamma/work-7/x",
            ".tamma/runs/r2/evidence/a.txt",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        for p in [".tamma/worktrees/p/w/a.rs", ".tamma/runs/r1/evidence/a.txt"] {
            assert!(!closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        if cfg!(target_os = "macos") {
            let tamma_entries = d.entries.iter().filter(|e| e.contains("/.tamma/")).count();
            assert!(tamma_entries < 30, "{tamma_entries}: {d:?}");
            assert!(d.entries.len() <= LONGEST, "{}: {d:?}", d.entries.len());
            // Also what is added while the turn runs.
            assert!(closed(&d, &h.at(".tamma/new/x")), "{d:?}");
        }
    }

    #[test]
    fn tools_on_the_search_path_stay_open() {
        let h = Home::new(&[
            ".config/nvm/v1/bin/node",
            ".config/nvm/v1/lib/npm.js",
            ".config/other/token",
            ".docker/bin/docker",
            ".docker/config.json",
            "app/a",
        ]);
        let path = std::env::join_paths([h.at(".config/nvm/v1/bin"), h.at(".docker/bin")]).unwrap();
        let path = path.into_string().unwrap();
        let d = h.denied_with("app", &[], &|n| (n == "PATH").then(|| path.clone()));
        for (p, want) in [
            (".config/nvm/v1/bin/node", false),
            (".config/nvm/v1/lib/npm.js", false),
            (".docker/bin/docker", false),
            (".config/other/token", true),
            (".docker/config.json", true),
        ] {
            assert_eq!(closed(&d, &h.at(p)), want, "{p}: {d:?}");
        }
    }

    /// The original checkout of a worktree: its files are read, its `.env` is not, and Git's
    /// folder of the repository stays open wherever it is.
    #[test]
    fn a_worktree_keeps_its_repository_and_closes_the_original_env_file() {
        let h = Home::new(&[
            ".tamma/src/app/.git/worktrees/w/HEAD",
            ".tamma/src/app/.env",
            ".tamma/src/other/a",
            "w/a",
        ]);
        let own = h.at(".tamma/src/app/.git/worktrees/w");
        h.put("w/.git", &format!("gitdir: {}\n", own.display()));
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        let app = h.at(".tamma/src/app");
        let d = h.denied_with("w", std::slice::from_ref(&app), &|_| None);
        for (p, want) in [
            (".tamma/src/app/.git/worktrees/w/HEAD", false),
            (".tamma/src/app/.git/config", false),
            (".tamma/src/app/.env", true),
            (".tamma/src/other/a", true),
        ] {
            assert_eq!(closed(&d, &h.at(p)), want, "{p}: {d:?}");
        }
    }

    /// Codex takes `[`, `*` and `?` in a path as a pattern: `app/[id]/.env` would not be closed.
    #[test]
    fn a_name_that_looks_like_a_pattern_is_that_name() {
        assert_eq!(escape("/a/[id]/*?/.env"), "/a/[[]id]/[*][?]/.env");
        assert_eq!(escape("/[a]{b,c}/.env"), "/[[]a][{]b,c[}]/.env");
        #[cfg(unix)]
        assert_eq!(escape(r"/[a]\b"), r"/[[]a][\]b");
        let h = Home::new(&[
            "app/[id]/.env",
            "app/[id]{x,y}/.env",
            "app/i/ok",
            ".ssh/[old]{1}/id",
        ]);
        // On the way to an open folder the others are closed one by one.
        std::fs::create_dir_all(h.at(".ssh/open")).unwrap();
        let d = h.denied_with("app", &[h.at(".ssh/open")], &|_| None);
        for p in ["app/[id]/.env", "app/[id]{x,y}/.env", ".ssh/[old]{1}/id"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        assert!(!closed(&d, &h.at(".ssh/open/a")), "{d:?}");
        assert!(!closed(&d, &h.at("app/i/ok")), "{d:?}");
    }

    /// A command can't hide a file from the next look by marking its folder as a cache.
    #[test]
    fn only_cargos_own_folder_is_passed_over() {
        let h = Home::new(&[
            "app/CACHEDIR.TAG",
            "app/api/CACHEDIR.TAG",
            "app/api/v1/.env",
            "app/target/CACHEDIR.TAG",
            "app/target/debug/.env",
            "app/target/.env",
            "app/web/target/v1/.env",
        ]);
        let (found, ext) = env_files(&h.at("app"), &[], 1_000).unwrap();
        let want = [
            "app/api/v1/.env",
            "app/target/.env",
            "app/web/target/v1/.env",
        ];
        assert_eq!(found, want.map(|p| h.at(p)));
        assert!(ext.is_empty());
        assert_eq!(env_files(&h.at("app"), &[], 3), None);
    }

    /// Other projects' `.env` files are closed too, by patterns that can't match in the project:
    /// there they would stop Codex from renaming a folder.
    #[test]
    fn without_a_project_env_files_below_home_are_closed() {
        let h = Home::new(&[
            "code/app/.env",
            "other/.env.local",
            "notes.txt",
            ".tool/.env",
            ".tool/settings.json",
        ]);
        let places = Places {
            homes: std::slice::from_ref(&h.root),
            state: Some(&h.at(".tamma")),
            codex: None,
            cwd: None,
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        let d = Denied::build(&places, &|_| None).unwrap();
        for p in [
            "code/app/.env",
            "other/.env.local",
            ".tool/.env",
            "notes.txt",
            ".tool/settings.json",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
    }

    #[test]
    fn env_files_of_other_projects_are_closed() {
        let h = Home::new(&[
            ".env",
            "code/app/src/a.rs",
            "code/app-2/.env",
            "code/app-2/README",
            "code/-x/web/.env.local",
            "other/.env",
        ]);
        for i in 0..30 {
            h.put(&format!("code/p{i}/api/.env"), "x");
            h.put(&format!("code/app-old{i}/.env"), "x");
        }
        let d = h.denied("code/app");
        for p in [
            ".env",
            "code/app-2/.env",
            "code/-x/web/.env.local",
            "other/.env",
            "code/p7/api/.env",
            "code/app-old7/.env",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        assert!(closed(&d, &h.at("code/app-2/README")), "{d:?}");
        if cfg!(target_os = "macos") {
            assert!(!closed(&d, &h.at("code/app/src/.env")), "{d:?}");
            let code_entries = d.entries.iter().filter(|e| e.contains("/code/")).count();
            assert!(code_entries < 20, "{code_entries}: {d:?}");
            assert!(d.entries.len() <= LONGEST, "{}: {d:?}", d.entries.len());
        }
    }

    /// Never a shorter list.
    #[test]
    fn a_list_that_is_too_long_refuses_the_turn() {
        let h = Home::new(&[]);
        for i in 0..=LONGEST {
            h.put(&format!("app/s{i}/.env"), "x");
        }
        let places = Places {
            homes: std::slice::from_ref(&h.root),
            state: None,
            codex: None,
            cwd: Some(&h.at("app")),
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        let e = Denied::build(&places, &|_| None).unwrap_err();
        assert!(e.message.contains("more private files"), "{e:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_closed_with_what_it_leads_to() {
        let h = Home::new(&["store/keys/id", "store/env", "app/a"]);
        std::os::unix::fs::symlink(h.at("store/keys"), h.at(".ssh")).unwrap();
        std::os::unix::fs::symlink(h.at("store/env"), h.at("app/.env")).unwrap();
        let d = h.denied("app");
        for p in [".ssh/id", "store/keys/id", "app/.env", "store/env"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        assert!(!closed(&d, &h.at("app/a")));
    }

    /// Worktree under `.tamma/worktrees` with its original checkout under `code/app`:
    /// `code/shop/.env` beside the original checkout and siblings of write roots stay closed.
    #[test]
    fn worktree_original_checkout_and_write_root_sibling_envs_are_closed() {
        let h = Home::new(&[
            "code/app/.git/worktrees/w/HEAD",
            "code/app/.env",
            "code/shop/.env",
            "code/shop/README",
            ".tamma/worktrees/p/w/a.rs",
            "out/run1/artifact.txt",
            "out/other/.env",
        ]);
        let own = h.at("code/app/.git/worktrees/w");
        h.put(
            ".tamma/worktrees/p/w/.git",
            &format!("gitdir: {}\n", own.display()),
        );
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        let app = h.at("code/app");
        let out_run = h.at("out/run1");
        let d = h.denied_with_writes(
            ".tamma/worktrees/p/w",
            std::slice::from_ref(&out_run),
            std::slice::from_ref(&app),
            &|_| None,
        );
        for p in [
            "code/app/.env",
            "code/shop/.env",
            "code/shop/README",
            "out/other/.env",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        for p in [
            "code/app/.git/worktrees/w/HEAD",
            "code/app/.git/config",
            ".tamma/worktrees/p/w/a.rs",
            "out/run1/artifact.txt",
        ] {
            assert!(!closed(&d, &h.at(p)), "{p}: {d:?}");
        }
    }

    #[test]
    fn missing_or_unresolvable_home_refuses_but_nonexistent_absolute_home_does_not() {
        let h = Home::new(&["app/a"]);
        let empty = Places {
            homes: &[],
            state: None,
            codex: None,
            cwd: Some(&h.at("app")),
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        let e = Denied::build(&empty, &|_| None).unwrap_err();
        assert!(e.message.contains("home folder"), "{e:?}");

        // A relative home path cannot be resolved safely and refuses.
        let rel = [PathBuf::from("relative-home")];
        let bad_rel = Places {
            homes: &rel,
            state: None,
            codex: None,
            cwd: Some(&h.at("app")),
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        let e = Denied::build(&bad_rel, &|_| None).unwrap_err();
        assert!(e.message.contains("home folder"), "{e:?}");

        // A nonexistent absolute HOME does not refuse the turn.
        let missing = [h.at("missing-home")];
        let ok = Places {
            homes: &missing,
            state: None,
            codex: None,
            cwd: Some(&h.at("app")),
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        assert!(Denied::build(&ok, &|_| None).is_ok());

        // An unresolvable symlink loop home still refuses.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(h.at("loop-home"), h.at("loop-home")).unwrap();
            let loop_home = [h.at("loop-home")];
            let bad_loop = Places {
                homes: &loop_home,
                state: None,
                codex: None,
                cwd: Some(&h.at("app")),
                closed: &[],
                write_roots: &[],
                read_roots: &[],
            };
            let e = Denied::build(&bad_loop, &|_| None).unwrap_err();
            assert!(e.message.contains("home folder"), "{e:?}");
        }
    }

    #[test]
    fn two_home_folders_close_private_files_under_both() {
        let h1 = Home::new(&[".ssh/id", ".npmrc", ".oci/config", "other1/.env"]);
        let h2 = Home::new(&[
            ".ssh/id",
            ".npmrc",
            ".fly/config.yml",
            "other2/.env",
            "app/a",
        ]);
        let homes = [h1.root.clone(), h2.root.clone()];
        let places = Places {
            homes: &homes,
            state: None,
            codex: None,
            cwd: Some(&h2.at("app")),
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        let d = Denied::build(&places, &|_| None).unwrap();
        for p in [
            h1.at(".ssh/id"),
            h1.at(".npmrc"),
            h1.at(".oci/config"),
            h1.at("other1/.env"),
            h2.at(".ssh/id"),
            h2.at(".npmrc"),
            h2.at(".fly/config.yml"),
            h2.at("other2/.env"),
        ] {
            assert!(closed(&d, &p), "{}: {d:?}", p.display());
        }
        assert!(!closed(&d, &h2.at("app/a")));
    }

    #[test]
    fn home_lookup_order_matches_codex_home() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::System,
                    instance_id: "codex".into(),
                    driver: "codex".into(),
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let home_a = tmp.path().join("home-a");
        let home_b = tmp.path().join("home-b");
        let env = crate::launch_env::LaunchEnv::build(
            &inst,
            &profile,
            &[
                ("HOME".into(), home_a.to_string_lossy().into_owned()),
                ("USERPROFILE".into(), home_b.to_string_lossy().into_owned()),
            ],
            None,
        );
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: None,
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        assert_eq!(find_homes(&ctx, true), vec![home_b, home_a.clone()]);
        assert_eq!(find_homes(&ctx, false), vec![home_a]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_folders_are_covered_without_walking_large_links_in_project_scan() {
        let h = Home::new(&[
            "app/src/a.rs",
            "ext-in-proj/.env",
            "ext-other/.env",
            "ext-other/README",
            "loop-root/sub/.env",
        ]);
        std::os::unix::fs::symlink(h.at("ext-in-proj"), h.at("app/linked")).unwrap();
        std::os::unix::fs::symlink(h.at("ext-other"), h.at("code-link")).unwrap();
        // Self-loop must terminate cleanly.
        std::os::unix::fs::symlink(h.at("loop-root"), h.at("loop-root/sub/back")).unwrap();
        std::os::unix::fs::symlink(h.at("loop-root"), h.at("app/loop-entry")).unwrap();

        let d = h.denied("app");
        for p in ["ext-in-proj/.env", "ext-other/.env", "loop-root/sub/.env"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        assert!(!closed(&d, &h.at("app/src/a.rs")));
        assert!(closed(&d, &h.at("ext-other/README")));

        // A large external folder linked from inside the project (such as Bazel outputs or a
        // dataset) must NOT be walked by the project scan or trigger its refusal limit, while its
        // target is still returned as an external link for bounded/pattern handling.
        let h_lim = Home::new(&["proj/ok", "big-dataset/.env"]);
        for i in 0..20 {
            h_lim.put(&format!("big-dataset/f{i}"), "x");
        }
        std::os::unix::fs::symlink(h_lim.at("big-dataset"), h_lim.at("proj/bazel-out")).unwrap();
        let (found, ext) =
            env_files(&h_lim.at("proj"), &[], 5).expect("project scan ignores link size");
        assert!(found.is_empty());
        assert_eq!(ext, vec![h_lim.at("big-dataset")]);
        // And in the bounded non-pattern BFS scan, entries inside a linked folder count toward
        // the elsewhere limit and terminate on loops.
        let mut bfs = Denied::default();
        let hit = bfs.close_env_elsewhere_with_limit(
            Some(&h_lim.at("proj")),
            &[h_lim.at("proj")],
            std::slice::from_ref(&h_lim.root),
            &ext,
            &[],
            false,
            5,
        );
        assert!(hit);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_pointing_inside_project_or_write_root_emits_no_pattern_there() {
        let h = Home::new(&["code/app/sub/ok.rs", "out/run1/a.txt"]);
        std::os::unix::fs::symlink(h.at("code/app/sub"), h.at("shortcut-proj")).unwrap();
        std::os::unix::fs::symlink(h.at("out/run1"), h.at("shortcut-out")).unwrap();
        let out_run = h.at("out/run1");
        let d = h.denied_with_writes("code/app", std::slice::from_ref(&out_run), &[], &|_| None);
        // No pattern may match inside `code/app` or `out/run1` (that would break folder renames).
        assert!(!closed(&d, &h.at("code/app/sub/.env")), "{d:?}");
        assert!(!closed(&d, &h.at("out/run1/.env")), "{d:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_closed_folder_with_open_child_refuses_the_turn() {
        use std::os::unix::fs::PermissionsExt;

        let h = Home::new(&[".config/locked/open/ok", ".config/locked/secret", "app/a"]);
        let locked = h.at(".config/locked");
        // Searchable (`+x`) so `canonicalize` on `open` succeeds, but unreadable (`-r`) so
        // `read_dir` on `locked` fails.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o111)).unwrap();
        let read_failed = std::fs::read_dir(&locked).is_err();
        let open_child = h.at(".config/locked/open");
        let res = Denied::build(
            &Places {
                homes: std::slice::from_ref(&h.root),
                state: Some(&h.at(".tamma")),
                codex: None,
                cwd: Some(&h.at("app")),
                closed: &[],
                write_roots: &[],
                read_roots: std::slice::from_ref(&open_child),
            },
            &|_| None,
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if read_failed {
            let e = res.unwrap_err();
            assert!(e.message.contains("private folder"), "{e:?}");
        }
    }

    #[test]
    fn nonexistent_closed_paths_are_resolved_and_listed_on_macos() {
        let h = Home::new(&["app/a"]);
        assert_eq!(
            resolve_missing(&h.at(".aws/nested/credentials")),
            Some(h.at(".aws/nested/credentials"))
        );
        let d = h.denied("app");
        if cfg!(target_os = "macos") {
            for p in [".aws/credentials", ".npmrc", ".oci/config"] {
                assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
            }
            assert!(!d.entries.iter().any(|e| e == "/nonexistent"));
        }
    }

    #[test]
    fn parent_folder_with_pattern_chars_closes_everything_inside() {
        let names: &[&str] = if cfg!(unix) {
            &["[work]", "{a,b}", "a*b"]
        } else {
            &["[work]", "{a,b}"]
        };
        for name in names {
            let tmp = tempfile::tempdir().unwrap();
            let home_dir = tmp.path().join(name);
            let ssh_id = home_dir.join(".ssh/id");
            let app_a = home_dir.join("app/a");
            std::fs::create_dir_all(ssh_id.parent().unwrap()).unwrap();
            std::fs::create_dir_all(app_a.parent().unwrap()).unwrap();
            std::fs::write(&ssh_id, "x").unwrap();
            std::fs::write(&app_a, "x").unwrap();
            let home_real = real(&home_dir).unwrap();
            let d = Denied::build(
                &Places {
                    homes: std::slice::from_ref(&home_real),
                    state: None,
                    codex: None,
                    cwd: Some(&home_real.join("app")),
                    closed: &[],
                    write_roots: &[],
                    read_roots: &[],
                },
                &|_| None,
            )
            .unwrap();
            assert!(closed(&d, &home_real.join(".ssh/id")), "{name}: {d:?}");
            assert!(!closed(&d, &home_real.join("app/a")), "{name}: {d:?}");
        }
    }

    #[test]
    fn verbatim_unc_and_drive_prefixes_are_stripped() {
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share"), r"\\srv\share");
        assert_eq!(
            strip_verbatim(r"\\?\UNC\srv\share\dir\file"),
            r"\\srv\share\dir\file"
        );
        assert_eq!(strip_verbatim(r"\\?\C:\dir\file"), r"C:\dir\file");
        assert_eq!(strip_verbatim("/a/b"), "/a/b");
    }

    #[test]
    fn path_entry_equal_to_closed_root_never_opens_it() {
        let h = Home::new(&[".ssh/id", ".docker/config.json", "app/a"]);
        let path = std::env::join_paths([h.at(".ssh"), h.at(".docker")]).unwrap();
        let path = path.into_string().unwrap();
        let d = h.denied_with("app", &[], &|n| (n == "PATH").then(|| path.clone()));
        for p in [".ssh/id", ".docker/config.json"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
    }

    #[test]
    fn uppercase_env_hidden_folders_and_env_dirs_are_closed() {
        let h = Home::new(&[
            "code/app/a.rs",
            "code/shop/.ENV",
            "code/shop/.Env.local",
            "code/shop/.env.d/prod",
            "code/shop/README",
            ".hidden-proj/.env",
            ".hidden-proj/settings.json",
        ]);
        let d = h.denied("code/app");
        for p in [
            "code/shop/.ENV",
            "code/shop/.Env.local",
            "code/shop/.env.d/prod",
            "code/shop/README",
            ".hidden-proj/.env",
            ".hidden-proj/settings.json",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
    }

    #[test]
    fn closed_npmrc_flag_reflects_whether_home_npmrc_exists() {
        let without = Home::new(&["app/a"]);
        assert!(!without.denied("app").closed_npmrc);

        let with = Home::new(&[".npmrc", "app/a"]);
        assert!(with.denied("app").closed_npmrc);
    }

    #[test]
    fn every_more_at_home_entry_is_closed() {
        let h = Home::new(&["app/a"]);
        for &entry in MORE_AT_HOME {
            h.put(entry, "x");
        }
        let d = h.denied("app");
        for &entry in MORE_AT_HOME {
            assert!(closed(&d, &h.at(entry)), "{entry}: {d:?}");
            assert!(
                closed(&d, &h.at(entry).join("inner")),
                "{entry}/inner: {d:?}"
            );
        }
        assert!(!closed(&d, &h.at("app/a")));
    }

    /// Breadth-first nearest-first scan: all parents of the project and of its original checkout
    /// (including nested `.env` files inside siblings) are scanned BEFORE home folders, so a huge
    /// home folder hitting the limit never stops the original checkout's siblings from closing.
    #[test]
    fn elsewhere_bfs_closes_siblings_before_farther_large_folder_hits_limit() {
        let h = Home::new(&[
            "code/app/.git/worktrees/w/HEAD",
            "code/shop/.env",
            "code/shop/a/b/.env",
            ".tamma/worktrees/p/w/a.rs",
            ".tamma/worktrees/p/other/.env",
        ]);
        for i in 0..80 {
            h.put(&format!("huge-home/file-{i}"), "x");
        }
        let work = vec![
            h.at(".tamma/worktrees/p/w"),
            h.at("code/app/.git/worktrees/w"),
            h.at("code/app/.git"),
        ];
        let mut d = Denied::default();
        let hit_limit = d.close_env_elsewhere_with_limit(
            Some(&h.at(".tamma/worktrees/p/w")),
            &work,
            std::slice::from_ref(&h.root),
            &[],
            &[],
            false,
            30,
        );
        assert!(hit_limit, "small limit must be hit in huge home folder");
        for p in [
            "code/shop/.env",
            "code/shop/a/b/.env",
            ".tamma/worktrees/p/other/.env",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
    }

    /// A home with every closed path existing AND one with none existing, alongside 80 sibling
    /// projects with `.env` files and a linked worktree under `.t3`, must stay well under
    /// `LONGEST` on macOS while keeping the exact same sample paths closed as an uncompacted list.
    #[test]
    fn macos_compaction_stays_compact_and_preserves_every_closed_path() {
        let default_rels: &[&str] = &[
            ".tamma",
            ".ssh",
            ".aws",
            ".gnupg",
            ".azure",
            ".kube",
            ".docker",
            ".config",
            ".netrc",
            ".npmrc",
            ".yarnrc",
            ".pypirc",
            ".git-credentials",
            ".gitconfig",
            ".t3",
            ".codex",
            ".gemini",
            ".local/share/keyrings",
            ".password-store",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".cargo/config",
            ".cargo/config.toml",
            ".gradle/gradle.properties",
            ".m2/settings.xml",
            ".m2/settings-security.xml",
            "Library/Keychains",
            "Library/Application Support",
            "Library/Cookies",
            ".claude",
            ".claude.json",
        ];
        let file_rels: &[&str] = &[
            ".netrc",
            ".npmrc",
            ".yarnrc",
            ".pypirc",
            ".git-credentials",
            ".gitconfig",
            ".claude.json",
            ".vault-token",
            ".terraformrc",
            ".boto",
            ".s3cfg",
            ".databrickscfg",
            ".pgpass",
            ".my.cnf",
            ".gem/credentials",
            ".bundle/config",
            ".composer/auth.json",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".cargo/config",
            ".cargo/config.toml",
            ".gradle/gradle.properties",
            ".m2/settings.xml",
            ".m2/settings-security.xml",
        ];

        for all_exist in [true, false] {
            let h = Home::new(&[
                "code/app/.git/worktrees/w/HEAD",
                "code/app/.env",
                "code/app/README.md",
                ".t3/worktrees/p/w/src/main.rs",
                ".t3/worktrees/p/w/.env",
                ".t3/worktrees/p/w/.env.example",
                ".t3/userdata/db.sqlite",
                ".codex/skills/a/SKILL.md",
                ".codex/packages/standalone/bin/codex",
                ".codex/auth.json",
            ]);
            let own = h.at("code/app/.git/worktrees/w");
            h.put(
                ".t3/worktrees/p/w/.git",
                &format!("gitdir: {}", own.display()),
            );
            h.put("code/app/.git/worktrees/w/commondir", "../..");
            let mut active_rels: Vec<&str> = MORE_AT_HOME
                .iter()
                .chain(default_rels.iter())
                .copied()
                .collect();
            if all_exist {
                active_rels.push(".claude-work");
                for &rel in &active_rels {
                    if file_rels.contains(&rel) {
                        h.put(rel, "x");
                    } else {
                        h.put(&format!("{rel}/secret"), "x");
                    }
                }
            }
            for i in 0..60 {
                h.put(&format!("code/proj-{i:02}/.env"), "x");
                h.put(&format!("code/proj-{i:02}/.env.dir/s"), "x");
                h.put(&format!("code/proj-{i:02}/README.md"), "x");
            }
            for i in 0..20 {
                h.put(&format!("code/app-{i:02}/.env"), "x");
                h.put(&format!("code/app-{i:02}/README.md"), "x");
            }

            let d = h.denied(".t3/worktrees/p/w");
            if cfg!(target_os = "macos") {
                assert!(
                    d.entries.len() <= 100,
                    "all_exist={all_exist}: expected compact list <= 100, got {}: {d:?}",
                    d.entries.len()
                );
            }

            // Build an uncompacted reference list of the expected closed paths and verify every
            // sample path gets the exact same decision from both lists.
            let mut baseline = Denied::default();
            for &rel in &active_rels {
                if rel != ".t3" && rel != ".codex" {
                    let p = h.at(rel);
                    if cfg!(target_os = "macos") || p.exists() {
                        baseline.add(&p);
                    }
                }
            }
            baseline.add(&h.at(".t3/userdata/db.sqlite"));
            baseline.add(&h.at(".codex/auth.json"));
            baseline.add(&h.at(".t3/worktrees/p/w/.env"));
            baseline.add(&h.at("code/app/.env"));
            baseline.add(&h.at("code/app/README.md"));
            for i in 0..60 {
                baseline.add(&h.at(&format!("code/proj-{i:02}/.env")));
                baseline.add(&h.at(&format!("code/proj-{i:02}/.env.dir/s")));
                baseline.add(&h.at(&format!("code/proj-{i:02}/README.md")));
            }
            for i in 0..20 {
                baseline.add(&h.at(&format!("code/app-{i:02}/.env")));
                baseline.add(&h.at(&format!("code/app-{i:02}/README.md")));
            }

            let mut closed_samples: Vec<String> = vec![
                ".t3/userdata/db.sqlite".into(),
                ".codex/auth.json".into(),
                ".t3/worktrees/p/w/.env".into(),
                "code/app/.env".into(),
                "code/proj-00/.env".into(),
                "code/proj-37/.env.dir/s".into(),
                "code/proj-59/.env".into(),
                "code/app-00/.env".into(),
                "code/app-19/.env".into(),
            ];
            for &rel in &active_rels {
                if rel == ".t3" || rel == ".codex" {
                    continue;
                }
                let p = h.at(rel);
                if cfg!(target_os = "macos") || p.exists() {
                    closed_samples.push(rel.to_owned());
                    if !file_rels.contains(&rel) {
                        closed_samples.push(format!("{rel}/inner"));
                    }
                }
            }
            let open_samples = [
                ".t3/worktrees/p/w/src/main.rs",
                ".t3/worktrees/p/w/.env.example",
                ".codex/skills/a/SKILL.md",
                ".codex/packages/standalone/bin/codex",
                "code/app/.git/HEAD",
            ];
            for sample in [
                "code/app/README.md",
                "code/proj-00/README.md",
                "code/app-19/README.md",
            ] {
                closed_samples.push(sample.to_owned());
            }
            for sample in &closed_samples {
                let p = h.at(sample);
                assert_eq!(
                    closed(&d, &p),
                    closed(&baseline, &p),
                    "all_exist={all_exist} sample={sample}: {d:?}"
                );
                assert!(closed(&d, &p), "all_exist={all_exist} must close {sample}");
            }
            for sample in open_samples {
                let p = h.at(sample);
                assert_eq!(
                    closed(&d, &p),
                    closed(&baseline, &p),
                    "all_exist={all_exist} open sample={sample}: {d:?}"
                );
                assert!(
                    !closed(&d, &p),
                    "all_exist={all_exist} must keep open {sample}"
                );
            }
        }
    }

    /// When many single-file closed paths under home would otherwise exceed `LONGEST` on macOS,
    /// home-relative brace compaction keeps the list under `LONGEST` without opening any of them.
    #[test]
    fn macos_fallback_compaction_handles_many_home_singletons() {
        if !cfg!(target_os = "macos") {
            return;
        }
        let h = Home::new(&["app/main.rs"]);
        let mut extra = Vec::new();
        for i in 0..=LONGEST {
            let rel = format!("nested-{i:03}/secret.cfg");
            h.put(&rel, "x");
            h.put(&format!("nested-{i:03}/open.txt"), "ok");
            extra.push(h.at(&rel));
        }
        let d = Denied::build(
            &Places {
                homes: std::slice::from_ref(&h.root),
                state: Some(&h.at(".tamma")),
                codex: None,
                cwd: Some(&h.at("app")),
                closed: &extra,
                write_roots: &[],
                read_roots: &[],
            },
            &|_| None,
        )
        .unwrap();
        assert!(d.entries.len() <= LONGEST, "{}: {d:?}", d.entries.len());
        for i in [0, 50, 150, LONGEST] {
            assert!(closed(&d, &h.at(&format!("nested-{i:03}/secret.cfg"))));
            assert!(closed(&d, &h.at(&format!("nested-{i:03}/open.txt"))));
        }
        assert!(!closed(&d, &h.at("app/main.rs")));
    }

    /// A folder named `.env*` that leads to the project, or is the project itself, must stay open
    /// across `close_env_elsewhere`, `env_files`, and `close_env_files`, while sibling `.env*`
    /// names beside it stay closed.
    #[test]
    fn project_in_or_named_dot_env_folder_stays_open_while_sibling_envs_close() {
        // 1. Project under a `.env*` parent folder (`code/.envs/myproj`).
        let h1 = Home::new(&[
            "code/.envs/myproj/src/main.rs",
            "code/.envs/myproj/.env",
            "code/.envs/myproj/.env.example",
            "code/.envs/.env",
            "code/.envs/other/.env",
            "code/.env",
            "code/.env-sibling/secret",
            "code/other/.env",
        ]);
        let d1 = h1.denied("code/.envs/myproj");
        for p in [
            "code/.envs/myproj/src/main.rs",
            "code/.envs/myproj/.env.example",
        ] {
            assert!(!closed(&d1, &h1.at(p)), "parent .envs open {p}: {d1:?}");
        }
        for p in [
            "code/.envs/myproj/.env",
            "code/.envs/.env",
            "code/.envs/other/.env",
            "code/.env",
            "code/.env-sibling/secret",
            "code/other/.env",
        ] {
            assert!(closed(&d1, &h1.at(p)), "parent .envs closed {p}: {d1:?}");
        }
        // Same check on the non-pattern (Linux/Windows) BFS path.
        let mut d1_bfs = Denied::default();
        d1_bfs.close_env_elsewhere_with_limit(
            Some(&h1.at("code/.envs/myproj")),
            &[h1.at("code/.envs/myproj")],
            std::slice::from_ref(&h1.root),
            &[],
            &[],
            false,
            1_000,
        );
        assert!(
            !closed(&d1_bfs, &h1.at("code/.envs/myproj/src/main.rs")),
            "bfs parent .envs open: {d1_bfs:?}"
        );
        for p in [
            "code/.envs/.env",
            "code/.envs/other/.env",
            "code/.env",
            "code/.env-sibling/secret",
            "code/other/.env",
        ] {
            assert!(
                closed(&d1_bfs, &h1.at(p)),
                "bfs parent .envs closed {p}: {d1_bfs:?}"
            );
        }

        // 2. Project folder itself named `.env-tools`.
        let h2 = Home::new(&[
            "code/.env-tools/src/lib.rs",
            "code/.env-tools/.env",
            "code/.env-tools/.env.example",
            "code/.env",
            "code/.env-other/secret",
            "code/shop/.env",
        ]);
        let d2 = h2.denied("code/.env-tools");
        for p in ["code/.env-tools/src/lib.rs", "code/.env-tools/.env.example"] {
            assert!(!closed(&d2, &h2.at(p)), "self .env-tools open {p}: {d2:?}");
        }
        for p in [
            "code/.env-tools/.env",
            "code/.env",
            "code/.env-other/secret",
            "code/shop/.env",
        ] {
            assert!(closed(&d2, &h2.at(p)), "self .env-tools closed {p}: {d2:?}");
        }

        // 3. Project subfolder under `.envs` inside a Git repository (`env_files` scan root is `repo`).
        let h3 = Home::new(&[
            "repo/.git/HEAD",
            "repo/.envs/subproj/src/app.rs",
            "repo/.envs/subproj/.env",
            "repo/.envs/.env",
            "repo/.envs/other/.env",
            "repo/.env",
            "repo/.env-other/secret",
        ]);
        let d3 = h3.denied("repo/.envs/subproj");
        assert!(
            !closed(&d3, &h3.at("repo/.envs/subproj/src/app.rs")),
            "repo .envs open: {d3:?}"
        );
        for p in [
            "repo/.envs/subproj/.env",
            "repo/.envs/.env",
            "repo/.envs/other/.env",
            "repo/.env",
            "repo/.env-other/secret",
        ] {
            assert!(closed(&d3, &h3.at(p)), "repo .envs closed {p}: {d3:?}");
        }

        // 4. `close_env_files` itself keeps open paths inside a `.env*` folder open.
        let mut d4 = Denied::default();
        d4.close_env_files(
            &[h1.at("code/.envs")],
            &[h1.at("code/.envs/myproj")],
            &mut Vec::new(),
        );
        assert!(
            !closed(&d4, &h1.at("code/.envs/myproj/src/main.rs")),
            "close_env_files open: {d4:?}"
        );
        assert!(
            closed(&d4, &h1.at("code/.envs/.env")),
            "close_env_files sibling .env: {d4:?}"
        );
        assert!(
            closed(&d4, &h1.at("code/.envs/other/.env")),
            "close_env_files sibling other: {d4:?}"
        );
    }

    #[test]
    fn default_deny_closes_sibling_projects_and_keeps_toolchains_open_without_tokens() {
        let h = Home::new(&[
            "code/app/src/main.rs",
            "code/app/.env",
            "code/other/secret.txt",
            "Documents/notes.txt",
            ".npmrc",
            ".cargo/bin/cargo",
            ".cargo/registry/cache/a.crate",
            ".cargo/config.toml",
            ".cargo/credentials.toml",
            ".nvm/versions/node/v22/bin/node",
            ".local/bin/codex",
            ".local/share/opencode/auth.json",
        ]);
        let d = h.denied("code/app");
        for p in [
            "code/other/secret.txt",
            "Documents/notes.txt",
            "code/app/.env",
            ".npmrc",
            ".cargo/config.toml",
            ".cargo/credentials.toml",
            ".local/share/opencode/auth.json",
        ] {
            assert!(closed(&d, &h.at(p)), "must close {p}: {d:?}");
        }
        for p in [
            "code/app/src/main.rs",
            ".cargo/bin/cargo",
            ".cargo/registry/cache/a.crate",
            ".nvm/versions/node/v22/bin/node",
            ".local/bin/codex",
        ] {
            assert!(!closed(&d, &h.at(p)), "must keep open {p}: {d:?}");
        }
    }

    #[test]
    fn host_closed_roots_includes_drives_and_shared_temp() {
        let roots = host_closed_roots(&[], None);
        #[cfg(target_os = "macos")]
        for expected in [
            "/Users",
            "/Volumes",
            "/Network",
            "/tmp",
            "/private/tmp",
            "/var/tmp",
            "/private/var/tmp",
        ] {
            assert!(
                roots.contains(&PathBuf::from(expected)),
                "missing {expected} in {roots:?}"
            );
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        for expected in [
            "/home", "/root", "/mnt", "/media", "/srv", "/tmp", "/var/tmp",
        ] {
            assert!(
                roots.contains(&PathBuf::from(expected)),
                "missing {expected} in {roots:?}"
            );
        }
    }

    #[test]
    fn incoming_tmpdir_env_never_reopens_closed_temp_dir() {
        let h = Home::new(&["code/app/src/main.rs", "shared_tmp/other.txt"]);
        let shared = h.at("shared_tmp");
        let shared_s = shared.to_string_lossy().into_owned();
        let d = Denied::build(
            &Places {
                homes: std::slice::from_ref(&h.root),
                state: Some(&h.at(".tamma")),
                codex: Some(&h.at(".codex")),
                cwd: Some(&h.at("code/app")),
                closed: std::slice::from_ref(&shared),
                write_roots: &[],
                read_roots: &[],
            },
            &|k| matches!(k, "TMPDIR" | "TEMP" | "TMP").then(|| shared_s.clone()),
        )
        .unwrap();
        assert!(
            closed(&d, &shared.join("other.txt")),
            "incoming TMPDIR must not reopen closed shared temp dir: {d:?}"
        );
        #[cfg(unix)]
        {
            let link = h.root.join("tmp_link");
            std::os::unix::fs::symlink(&shared, &link).unwrap();
            let link_s = link.to_string_lossy().into_owned();
            let d2 = Denied::build(
                &Places {
                    homes: std::slice::from_ref(&h.root),
                    state: Some(&h.at(".tamma")),
                    codex: Some(&h.at(".codex")),
                    cwd: Some(&h.at("code/app")),
                    closed: std::slice::from_ref(&shared),
                    write_roots: &[],
                    read_roots: &[],
                },
                &|k| (k == "TMPDIR").then(|| link_s.clone()),
            )
            .unwrap();
            assert!(
                closed(&d2, &shared.join("other.txt")),
                "symlink TMPDIR must not reopen closed shared temp dir: {d2:?}"
            );
        }
    }

    /// Times `Denied::find` before a turn on this machine, printing only numbers (no file names).
    #[ignore = "times Denied::find on the local machine; execute with --ignored --nocapture"]
    #[test]
    fn time_denied_find_on_this_machine() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::System,
                    instance_id: "codex-time".into(),
                    driver: "codex".into(),
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let ambient: Vec<(String, String)> = std::env::vars().collect();
        let env = crate::launch_env::LaunchEnv::build(&inst, &profile, &ambient, None);
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(std::env::current_dir().unwrap()),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let t0 = std::time::Instant::now();
        let res = Denied::find(&ctx);
        let elapsed_ms = t0.elapsed().as_millis();
        match res {
            Ok(d) => {
                println!(
                    "TIMING_RESULT elapsed_ms={elapsed_ms} entries={}",
                    d.entries.len()
                );
            }
            Err(e) => {
                println!(
                    "TIMING_RESULT elapsed_ms={elapsed_ms} refused=true reason={:?}",
                    e.message
                );
            }
        }
    }

    #[test]
    fn positive_complement_class_excludes_both_cases_and_never_negates() {
        let excluded: BTreeSet<char> = ['b', 'c', 'l', '-'].into_iter().collect();
        let (classes, included) = positive_complement_classes(&excluded);
        assert!(!classes.is_empty());
        for class_str in &classes {
            assert!(!class_str.is_empty());
            assert!(!class_str.starts_with('!'));
            assert!(!class_str.starts_with('^'));
        }
        for ch in ['b', 'B', 'c', 'C', 'l', 'L', '-'] {
            assert!(!included.contains(&ch), "{ch} must be excluded");
        }
        for ch in ['a', 'A', 's', 'S', '0', '9', '_'] {
            assert!(included.contains(&ch), "{ch} must be included");
        }
    }

    #[test]
    fn macos_brace_groups_stay_within_seatbelt_string_budget_and_cover_all_files() {
        let mut names = vec!["code/app/src/main.rs".to_owned()];
        for i in 0..60 {
            names.push(format!(".claude.json.tmp.{i:05}.a1b2c3d4e5f6"));
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let h = Home::new(&refs);
        let d = Denied::build(
            &Places {
                homes: std::slice::from_ref(&h.root),
                state: Some(&h.at(".tamma")),
                codex: Some(&h.at(".codex")),
                cwd: Some(&h.at("code/app")),
                closed: &[],
                write_roots: &[],
                read_roots: &[],
            },
            &|_| None,
        )
        .unwrap();
        for entry in &d.entries {
            if entry.contains('{') && entry.contains(',') {
                assert!(
                    entry.len() <= BRACE_PATTERN_MAX_BYTES,
                    "brace pattern exceeds budget ({} > {}): {entry}",
                    entry.len(),
                    BRACE_PATTERN_MAX_BYTES
                );
            }
            #[cfg(target_os = "macos")]
            assert!(
                !entry.contains("[!") && !entry.contains("[^"),
                "macOS pattern must not use negated class: {entry}"
            );
        }
        for i in 0..60 {
            let fname = format!(".claude.json.tmp.{i:05}.a1b2c3d4e5f6");
            assert!(
                d.entries.iter().any(|e| e.contains(&fname))
                    || d.entries
                        .iter()
                        .any(|e| e.contains(".[") && e.contains('c')),
                "missing coverage for {fname}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_generated_profile_loads_in_real_sandbox_exec() {
        let mut names = vec![
            "code/app/src/main.rs".to_owned(),
            ".local/bin/codex".to_owned(),
        ];
        for i in 0..60 {
            names.push(format!(".claude.json.tmp.{i:05}.a1b2c3d4e5f6"));
        }
        for p in [".aws/credentials", ".ssh/id_ed25519", ".secret/token"] {
            names.push(p.to_owned());
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let h = Home::new(&refs);
        let d = Denied::build(
            &Places {
                homes: std::slice::from_ref(&h.root),
                state: Some(&h.at(".tamma")),
                codex: Some(&h.at(".codex")),
                cwd: Some(&h.at("code/app")),
                closed: &[],
                write_roots: &[],
                read_roots: &[],
            },
            &|_| None,
        )
        .unwrap();

        fn glob_to_seatbelt_regex(pat: &str) -> String {
            let mut out = String::from("^");
            let chars: Vec<char> = pat.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                match chars[i] {
                    '*' if i + 1 < chars.len() && chars[i + 1] == '*' => {
                        out.push_str(".*");
                        i += 2;
                    }
                    '*' => {
                        out.push_str("[^/]*");
                        i += 1;
                    }
                    '{' => {
                        if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '}') {
                            let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                            let alts: Vec<String> = inner
                                .split(',')
                                .map(|part| {
                                    if part == "/**" {
                                        "/.*".to_owned()
                                    } else {
                                        part.replace('.', "\\.").replace('*', "[^/]*")
                                    }
                                })
                                .collect();
                            out.push('(');
                            out.push_str(&alts.join("|"));
                            out.push(')');
                            i += rel_end + 2;
                        } else {
                            out.push_str("\\{");
                            i += 1;
                        }
                    }
                    '[' => {
                        if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == ']') {
                            let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                            out.push('[');
                            out.push_str(&inner);
                            out.push(']');
                            i += rel_end + 2;
                        } else {
                            out.push_str("\\[");
                            i += 1;
                        }
                    }
                    '.' | '+' | '?' | '(' | ')' | '^' | '$' | '|' | '\\' => {
                        out.push('\\');
                        out.push(chars[i]);
                        i += 1;
                    }
                    c => {
                        out.push(c);
                        i += 1;
                    }
                }
            }
            out.push('$');
            out
        }

        let mut profile = String::from("(version 1)\n(allow default)\n");
        for entry in &d.entries {
            if entry.contains(['*', '?', '[', '{']) {
                let re = glob_to_seatbelt_regex(entry);
                assert!(
                    re.len() < 1000,
                    "compiled Seatbelt regex too long ({} bytes): {entry}",
                    re.len()
                );
                profile.push_str(&format!("(deny file-read* (regex #\"{re}\"))\n"));
            } else {
                profile.push_str(&format!("(deny file-read* (subpath \"{entry}\"))\n"));
            }
        }
        let status = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &profile, "/usr/bin/true"])
            .output()
            .expect("sandbox-exec must run on macOS");
        assert!(
            status.status.success(),
            "sandbox-exec rejected generated profile (code={:?}): {}",
            status.status.code(),
            String::from_utf8_lossy(&status.stderr)
        );
        // Verify open paths remain readable and closed paths are actually denied by Seatbelt.
        for open_rel in ["code/app/src/main.rs", ".local/bin/codex"] {
            let p = h.at(open_rel);
            let out = std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &profile, "/bin/cat"])
                .arg(&p)
                .output()
                .expect("sandbox-exec cat open path");
            assert!(
                out.status.success(),
                "expected open path {open_rel} to be readable under Seatbelt, stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        for closed_rel in [
            ".aws/credentials",
            ".ssh/id_ed25519",
            ".secret/token",
            ".claude.json.tmp.00000.a1b2c3d4e5f6",
            ".claude.json.tmp.00059.a1b2c3d4e5f6",
        ] {
            let p = h.at(closed_rel);
            let out = std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &profile, "/bin/cat"])
                .arg(&p)
                .output()
                .expect("sandbox-exec cat closed path");
            assert!(
                !out.status.success(),
                "expected closed path {closed_rel} ({}) to be denied under Seatbelt; entries={:?}",
                p.display(),
                d.entries
            );
        }
    }
}
