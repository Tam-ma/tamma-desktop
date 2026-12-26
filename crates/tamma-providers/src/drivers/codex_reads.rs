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
const MANY: usize = if cfg!(target_os = "macos") {
    12
} else {
    usize::MAX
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
            closed_npmrc: false,
            unnamed: false,
            unreadable: false,
        }
    }

    /// The list for a turn in `ctx`. Reads the disk: made anew for each turn.
    pub(super) fn find(ctx: &DriverContext) -> Result<Self, ProviderError> {
        let raw_homes = find_homes(ctx, cfg!(windows));
        let homes = resolve_homes(&raw_homes)?;
        let state = tamma_decide::env_floor::state_root();
        let codex = codex_home(ctx);
        let vars = |n: &str| ctx.env.get(n).map(str::to_owned);
        let (git_folder, git) = codex_git::write(ctx, &homes)?;
        let mut read_roots = ctx.read_roots.clone();
        read_roots.push(git_folder);
        let mut denied = Self::build(
            &Places {
                homes: &homes,
                state: state.as_deref(),
                codex: codex.as_deref(),
                cwd: ctx.cwd.as_deref(),
                closed: &codex_git::own_files(ctx, &homes),
                write_roots: &ctx.sandbox_write_roots,
                read_roots: &read_roots,
            },
            &vars,
        )?;
        denied.git = Some(git);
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
        let mut open: Vec<PathBuf> = project.iter().cloned().collect();
        let read_roots: Vec<PathBuf> = read_roots.iter().filter_map(|r| real(r)).collect();
        open.extend(write_roots.iter().filter_map(|r| real(r)));
        open.extend(read_roots.iter().cloned());
        open.extend(project.as_deref().map(git_folders).unwrap_or_default());
        open.extend(
            ["TMPDIR", "TEMP", "TMP"]
                .iter()
                .filter_map(|n| real(Path::new(&var(n)?))),
        );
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
            // root (`~/.docker/bin`): then only the tool's programs stay open.
            match dir.parent() {
                Some(tool)
                    if dir.file_name() == Some(OsStr::new("bin"))
                        && !roots.iter().any(|r| r == tool) =>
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
        for p in closed {
            if let Some(there) = resolve_for_deny(&p) {
                denied.close(&there, &open);
                // The link itself, when nothing open lies behind it.
                if there != p && !open.iter().any(|o| o.starts_with(&there)) {
                    denied.add(&p);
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
                            denied.close(&resolved_target, &open);
                        }
                    }
                }
            }
        }
        let project_root = project.as_deref().map(|p| scan_root(p, &homes));
        let mut looked: BTreeSet<PathBuf> = read_roots.into_iter().collect();
        looked.extend(project_root.iter().cloned());
        let mut external_links: Vec<PathBuf> = Vec::new();
        for root in &looked {
            // Not twice for a folder in another one.
            if !looked.iter().any(|o| o != root && root.starts_with(o)) {
                let (found, ext) = env_files(root, SCAN_LIMIT).ok_or_else(too_many)?;
                denied.close_env_files(&found, &open);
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
        );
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
    fn close(&mut self, p: &Path, open: &[PathBuf]) {
        if !open.iter().any(|o| o.starts_with(p)) {
            self.add(p);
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
        if rest.len() > MANY {
            self.all_but(p, &way, &rest, &["", "/**"], &[]);
        } else {
            for c in &rest {
                self.add(c);
            }
        }
        for c in &way {
            self.close(c, open);
        }
    }

    /// Closes everything in `dir` but `way`, or what `ends` names in it: names that start
    /// differently as patterns, the few that start the same one by one. The patterns cover names
    /// added later too. A name that starts with one of `skip` stays as it is.
    fn all_but(
        &mut self,
        dir: &Path,
        way: &[PathBuf],
        rest: &[PathBuf],
        ends: &[&str],
        skip: &[char],
    ) {
        let name = |p: &PathBuf| {
            p.file_name()
                .and_then(OsStr::to_str)
                .map(|n| n.chars().collect::<Vec<_>>())
        };
        let keep: Vec<Vec<char>> = way.iter().filter_map(name).collect();
        let mut left: Vec<&PathBuf> = rest
            .iter()
            .filter(|p| !name(p).is_some_and(|n| n.first().is_some_and(|c| skip.contains(c))))
            .collect();
        let mut starts: BTreeSet<Vec<char>> = BTreeSet::from([Vec::new()]);
        for at in 0..LETTERS {
            if left.len() <= MANY {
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
                if at == 0 {
                    letters.extend(skip);
                }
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
                for end in ends {
                    self.entries.insert(format!("{base}{gap}[!{not}]*{end}"));
                }
                left.retain(|p| {
                    !name(p).is_some_and(|n| {
                        n.starts_with(start) && n.get(at).is_some_and(|c| !not.contains(*c))
                    })
                });
            }
            starts = next;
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

    fn close_env_files(&mut self, found: &[PathBuf], open: &[PathBuf]) {
        for f in found {
            self.add(f);
            // Where a link leads.
            if let Some(there) = real(f).filter(|t| t != f) {
                self.close(&there, open);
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
    ) {
        if self.close_env_elsewhere_with_limit(
            project,
            work,
            homes,
            external_links,
            cfg!(target_os = "macos"),
            ELSEWHERE_LIMIT,
        ) {
            tracing::warn!("not every other project's .env file is closed for Codex");
        }
    }

    /// Runs [`Self::close_env_elsewhere`] with explicit pattern mode and entry limit. Returns
    /// `true` when the non-pattern breadth-first scan reached `limit`.
    fn close_env_elsewhere_with_limit(
        &mut self,
        project: Option<&Path>,
        work: &[PathBuf],
        homes: &[PathBuf],
        external_links: &[PathBuf],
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
            if work.iter().any(|w| target.starts_with(w)) {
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
                let Ok(ft) = e.file_type() else {
                    continue;
                };
                let name = e.file_name();
                let name = name.to_string_lossy();
                if is_env_name(&name) {
                    if !(ft.is_dir() && p.join("pyvenv.cfg").exists()) {
                        self.close_env_files(&[p], &[]);
                    }
                } else if ft.is_dir() {
                    if work.iter().any(|w| w.starts_with(&p)) {
                        way.push(p);
                    } else {
                        rest.push(p);
                    }
                } else if ft.is_symlink() {
                    if let Some(target) = real(&p) {
                        if target.is_dir() {
                            if work.iter().any(|w| {
                                w.starts_with(&p) || w.starts_with(&target) || target.starts_with(w)
                            }) {
                                way.push(p);
                                if target.parent().is_some()
                                    && !work.iter().any(|w| target.starts_with(w))
                                    && queued.insert(target.clone())
                                {
                                    on_the_way.push((ring, target));
                                }
                            } else {
                                rest.push(p);
                                link_targets.push(target);
                            }
                        }
                    }
                }
            }
            if use_patterns {
                self.all_but(
                    &dir,
                    &way,
                    &rest,
                    &["/**/.[eE][nN][vV]*", "/**/.[eE][nN][vV]*/**"],
                    &[],
                );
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
            self.close_env_elsewhere_bfs(&non_home_rings, limit, &mut visited);
        if hit_non_home {
            return true;
        }
        let home_rings = [home_starts];
        let (_, hit_home) =
            self.close_env_elsewhere_bfs(&home_rings, limit.saturating_sub(seen), &mut visited);
        hit_home
    }

    /// Emits macOS `.env*` file and `.env*/**` folder patterns under `target`.
    fn close_env_pattern_at(&mut self, target: &Path) {
        if let Some(base) = literal(target) {
            let base = base.trim_end_matches(['/', '\\']);
            self.entries.insert(format!("{base}/**/.[eE][nN][vV]*"));
            self.entries.insert(format!("{base}/**/.[eE][nN][vV]*/**"));
        } else {
            self.unnamed = true;
        }
    }

    /// Breadth-first scan across `rings`, adding each outward ring one wave at a time. Returns
    /// `(entries_seen, hit_limit)`. Canonicalizes only symbolic links, not regular folders.
    fn close_env_elsewhere_bfs(
        &mut self,
        rings: &[Vec<PathBuf>],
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
                            self.close_env_files(&found, &[]);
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
                self.close_env_files(&found, &[]);
            }
            wave += 1;
        }
    }

    /// The profile's `filesystem` table, with `write_roots` writable besides the project.
    pub(super) fn filesystem(&self, write_roots: &[PathBuf]) -> Value {
        let mut table = Map::new();
        for r in write_roots {
            table.insert(r.to_string_lossy().into_owned(), json!("write"));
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
        match &self.git {
            Some(g) => vec![
                ("GIT_CONFIG_GLOBAL", g.to_string_lossy().into_owned()),
                ("GIT_CONFIG_NOSYSTEM", "1".into()),
                ("GIT_TERMINAL_PROMPT", "0".into()),
            ],
            None => Vec::new(),
        }
    }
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
/// Leaves out installed packages, Git's folder and what is below cargo's `target`.
fn env_files(root: &Path, limit: usize) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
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
            if is_env_name(&name) {
                // A Python environment can have that name.
                if !(ft.is_dir() && path.join("pyvenv.cfg").exists()) {
                    found.push(path);
                }
            } else if !cache && !matches!(&*name, "node_modules" | ".git") {
                if ft.is_dir() {
                    dirs.push(path);
                } else if ft.is_symlink() {
                    // Never follow folder links inside the project scan: collect external targets
                    // to be covered like other folders (pattern on macOS, bounded BFS elsewhere).
                    if let Some(target) = real(&path) {
                        if target.is_dir()
                            && !target.starts_with(root)
                            && !external_links.contains(&target)
                        {
                            external_links.push(target);
                        }
                    }
                }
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
                        None => out.push_str(&format!("[{}]", regex::escape(&set))),
                    }
                }
                c => out.push_str(&regex::escape(&c.to_string())),
            }
        }
        regex::Regex::new(&format!("{out}$")).unwrap()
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
        let (found, ext) = env_files(&h.at("app"), 1_000).unwrap();
        let want = [
            "app/api/v1/.env",
            "app/target/.env",
            "app/web/target/v1/.env",
        ];
        assert_eq!(found, want.map(|p| h.at(p)));
        assert!(ext.is_empty());
        assert_eq!(env_files(&h.at("app"), 3), None);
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
        for p in ["code/app/.env", "other/.env.local", ".tool/.env"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        for p in ["notes.txt", ".tool/settings.json"] {
            assert!(!closed(&d, &h.at(p)), "{p}: {d:?}");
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
        assert!(!closed(&d, &h.at("code/app-2/README")), "{d:?}");
        if cfg!(target_os = "macos") {
            assert!(!closed(&d, &h.at("code/app/src/.env")), "{d:?}");
            let code_entries = d.entries.iter().filter(|e| e.contains("/code/")).count();
            // Two pattern endings (`/**/.[eE][nN][vV]*` and `/**/.[eE][nN][vV]*/**`) per entry.
            assert!(code_entries < 80, "{code_entries}: {d:?}");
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
        for p in ["code/app/.env", "code/shop/.env", "out/other/.env"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        for p in [
            "code/app/.git/worktrees/w/HEAD",
            "code/app/.git/config",
            "code/shop/README",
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
        assert!(!closed(&d, &h.at("ext-other/README")));

        // A large external folder linked from inside the project (such as Bazel outputs or a
        // dataset) must NOT be walked by the project scan or trigger its refusal limit, while its
        // target is still returned as an external link for bounded/pattern handling.
        let h_lim = Home::new(&["proj/ok", "big-dataset/.env"]);
        for i in 0..20 {
            h_lim.put(&format!("big-dataset/f{i}"), "x");
        }
        std::os::unix::fs::symlink(h_lim.at("big-dataset"), h_lim.at("proj/bazel-out")).unwrap();
        let (found, ext) = env_files(&h_lim.at("proj"), 5).expect("project scan ignores link size");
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
            ".hidden-proj/.env",
        ] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        for p in ["code/shop/README", ".hidden-proj/settings.json"] {
            assert!(!closed(&d, &h.at(p)), "{p}: {d:?}");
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
}
