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

use std::collections::BTreeSet;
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
    "snap/firefox",
    "Library/Safari",
    "Library/Containers",
    "Library/Group Containers",
    "Library/HTTPStorages",
    "Library/Mail",
    "Library/Messages",
    "AppData/Roaming/gcloud",
    "AppData/Roaming/GitHub CLI",
    "AppData/Roaming/NuGet",
    "AppData/Roaming/Mozilla",
    "AppData/Roaming/gnupg",
    "AppData/Roaming/Microsoft/Credentials",
    "AppData/Roaming/Microsoft/Protect",
    "AppData/Local/Microsoft/Credentials",
    "AppData/Local/Google/Chrome/User Data",
    "AppData/Local/Microsoft/Edge/User Data",
    "AppData/Local/BraveSoftware",
];

/// The paths and patterns a turn's commands may not read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Denied {
    /// As Codex reads them: what means something in a pattern is escaped ([`escape`]).
    entries: BTreeSet<String>,
    /// Git's settings for the commands ([`codex_git`]).
    git: Option<PathBuf>,
    /// A path isn't text, so Codex can't be told to close it: the turn is refused.
    unnamed: bool,
}

/// Where things are for a turn.
#[derive(Clone, Copy)]
struct Places<'a> {
    home: Option<&'a Path>,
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
            unnamed: false,
        }
    }

    /// The list for a turn in `ctx`. Reads the disk: made anew for each turn.
    pub(super) fn find(ctx: &DriverContext) -> Result<Self, ProviderError> {
        let home = ["HOME", "USERPROFILE"]
            .iter()
            .find_map(|n| ctx.env.get(n).filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .or_else(crate::env_access::home);
        let state = tamma_decide::env_floor::state_root();
        let codex = codex_home(ctx);
        let vars = |n: &str| ctx.env.get(n).map(str::to_owned);
        let (git_folder, git) = codex_git::write(ctx, home.as_deref())?;
        let mut read_roots = ctx.read_roots.clone();
        read_roots.push(git_folder);
        let mut denied = Self::build(
            &Places {
                home: home.as_deref(),
                state: state.as_deref(),
                codex: codex.as_deref(),
                cwd: ctx.cwd.as_deref(),
                closed: &codex_git::own_files(ctx, home.as_deref()),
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
            home,
            state,
            codex,
            cwd,
            closed: more,
            write_roots,
            read_roots,
        } = *places;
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
        // Codex's commands read the skills there.
        open.extend(codex.and_then(|c| real(&c.join("skills"))));
        for dir in var("PATH").iter().flat_map(|p| std::env::split_paths(p)) {
            let Some(dir) = dir.is_absolute().then(|| real(&dir)).flatten() else {
                continue;
            };
            // A tool's other files are beside its `bin`.
            match dir.parent() {
                Some(tool) if dir.file_name() == Some(OsStr::new("bin")) => {
                    open.push(tool.to_path_buf());
                }
                _ => open.push(dir),
            }
        }

        // `defaults::deny_read` names both in every rule; a missing one names nothing here.
        let nowhere = Path::new("/nonexistent");
        let rules = defaults::deny_read(home.unwrap_or(nowhere), state.unwrap_or(nowhere));
        let mut closed: Vec<PathBuf> = codex.map(Path::to_path_buf).into_iter().collect();
        closed.extend_from_slice(more);
        closed.extend(
            home.iter()
                .flat_map(|h| MORE_AT_HOME.iter().map(|rel| h.join(rel))),
        );
        for rule in rules {
            match rule {
                Deny::Path(p) => closed.push(p),
                Deny::Prefix(p) => closed.extend(with_prefix(&p)),
                // The project's own are looked up below; the rest of the disk is not walked.
                Deny::Name(_) => {}
            }
        }
        // The folder of a tool on the search path may be one of the closed ones itself
        // (`~/.docker/bin`): then only the tool's programs stay open.
        let roots: Vec<PathBuf> = closed.iter().filter_map(|p| real(p)).collect();
        for o in &mut open {
            if roots.contains(o) && Some(&*o) != project.as_ref() && o.join("bin").is_dir() {
                o.push("bin");
            }
        }
        let mut denied = Self::default();
        for p in closed {
            if let Some(there) = real(&p) {
                denied.close(&there, &open);
                // The link itself, when nothing open lies behind it.
                if there != p && !open.iter().any(|o| o.starts_with(&there)) {
                    denied.add(&p);
                }
            }
        }
        let mut looked: BTreeSet<PathBuf> = read_roots.into_iter().collect();
        looked.extend(project.as_deref().map(|p| scan_root(p, home)));
        for root in &looked {
            // Not twice for a folder in another one.
            if !looked.iter().any(|o| o != root && root.starts_with(o)) {
                let found = env_files(root, SCAN_LIMIT).ok_or_else(too_many)?;
                denied.close_env_files(&found, &open);
            }
        }
        denied.close_env_elsewhere(project.as_deref(), &work, home.and_then(real).as_deref());
        if denied.unnamed || denied.entries.len() > LONGEST {
            return Err(too_many());
        }
        Ok(denied)
    }

    /// Closes `p` with all that is in it.
    fn add(&mut self, p: &Path) {
        let Some(text) = literal(p) else {
            self.unnamed = true;
            return;
        };
        // An escaped name is a pattern, and Codex reads a pattern as that one file or folder.
        let pattern = p.file_name().is_some_and(|n| {
            let n = n.to_string_lossy();
            escape(&n) != *n
        });
        if pattern {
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
            return;
        };
        let (way, rest): (Vec<PathBuf>, Vec<PathBuf>) = dir
            .flatten()
            .map(|e| e.path())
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

    /// The `.env` files of other projects: beside each folder on the way to the project, from
    /// the home folder on; without a project, in the home folder. On macOS as patterns, which never match in the turn's own folders.
    fn close_env_elsewhere(
        &mut self,
        project: Option<&Path>,
        work: &[PathBuf],
        home: Option<&Path>,
    ) {
        let mut on_the_way: Vec<&Path> = project
            .into_iter()
            .flat_map(|p| p.ancestors().skip(1))
            .filter(|a| a.parent().is_some())
            .take_while(|a| !home.is_some_and(|h| h.starts_with(a) && h != *a))
            .collect();
        if let Some(home) = home.filter(|h| !on_the_way.contains(h) && Some(*h) != project) {
            on_the_way.push(home);
        }
        for dir in on_the_way {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let (mut way, mut rest) = (Vec::new(), Vec::new());
            for e in entries.flatten() {
                let p = e.path();
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    if work.iter().any(|w| w.starts_with(&p)) {
                        way.push(p);
                    } else {
                        rest.push(p);
                    }
                } else if is_env_name(&e.file_name().to_string_lossy()) {
                    self.close_env_files(&[p], &[]);
                }
            }
            // Tools keep their own files in hidden folders there.
            let hidden: &[char] = if Some(dir) == home { &['.'] } else { &[] };
            if cfg!(target_os = "macos") {
                self.all_but(dir, &way, &rest, &["/**/.env*"], hidden);
                continue;
            }
            let mut left = ELSEWHERE_LIMIT;
            for p in rest {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                if name.starts_with(hidden) {
                    continue;
                }
                match env_files_to(&p, left, 3) {
                    Some((found, seen)) => {
                        left -= seen;
                        self.close_env_files(&found, &[]);
                    }
                    None => {
                        tracing::warn!("not every other project's .env file is closed for Codex");
                        break;
                    }
                }
            }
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
        self.git
            .iter()
            .map(|g| ("GIT_CONFIG_GLOBAL", g.to_string_lossy().into_owned()))
            .collect()
    }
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

/// `p` as Codex reads it as one path. None for a name that isn't text.
fn literal(p: &Path) -> Option<String> {
    // Windows gives a full path in a form of its own.
    let text = p.to_str()?;
    Some(escape(text.strip_prefix(r"\\?\").unwrap_or(text)))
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
fn scan_root(project: &Path, home: Option<&Path>) -> PathBuf {
    let home = home.and_then(real);
    project
        .ancestors()
        .take_while(|a| !home.as_deref().is_some_and(|h| h.starts_with(a)))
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

/// Every `.env` file below `root`; none when it has more than `limit` entries. Leaves out
/// installed packages, Git's folder and what is below cargo's `target`.
fn env_files(root: &Path, limit: usize) -> Option<Vec<PathBuf>> {
    env_files_to(root, limit, usize::MAX).map(|(found, _)| found)
}

/// [`env_files`] down to `depth` folders, with how many entries it looked at.
fn env_files_to(root: &Path, limit: usize, depth: usize) -> Option<(Vec<PathBuf>, usize)> {
    let mut found = Vec::new();
    let mut seen = 0;
    let mut dirs = vec![(root.to_path_buf(), 0)];
    while let Some((dir, level)) = dirs.pop() {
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
            let name = e.file_name();
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            let name = name.to_string_lossy();
            if is_env_name(&name) {
                // A Python environment can have that name.
                if !(is_dir && e.path().join("pyvenv.cfg").exists()) {
                    found.push(e.path());
                }
            } else if is_dir
                && !cache
                && level < depth
                && !matches!(&*name, "node_modules" | ".git")
            {
                dirs.push((e.path(), level + 1));
            }
        }
    }
    found.sort();
    Some((found, seen))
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
            Denied::build(
                &Places {
                    home: Some(&self.root),
                    state: Some(&self.at(".tamma")),
                    codex: Some(&self.at(".codex")),
                    cwd: Some(&self.at(project)),
                    closed: &[],
                    write_roots: &[],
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
    /// one, where `*` stays within a name.
    fn closed(d: &Denied, p: &Path) -> bool {
        d.entries.iter().any(|e| {
            let glob = globset_like(e);
            // As Codex: a last name that is a pattern stands for that file or folder only.
            let only_it = e.rsplit('/').next().unwrap().contains(['*', '?', '[']);
            p.ancestors()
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
                        out.push_str("(.*/)?");
                    } else {
                        out.push_str(".*");
                    }
                }
                '*' => out.push_str("[^/]*"),
                '?' => out.push_str("[^/]"),
                '[' => {
                    let set: String = chars.by_ref().take_while(|c| *c != ']').collect();
                    match set.strip_prefix('!') {
                        Some(not) => out.push_str(&format!("[^/{}]", regex::escape(not))),
                        None => out.push_str(&regex::escape(&set)),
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
            assert!(d.entries.len() < 40, "{}: {d:?}", d.entries.len());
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
        let found = env_files(&h.at("app"), 1_000).unwrap();
        let want = [
            "app/api/v1/.env",
            "app/target/.env",
            "app/web/target/v1/.env",
        ];
        assert_eq!(found, want.map(|p| h.at(p)));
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
        ]);
        let places = Places {
            home: Some(&h.root),
            state: Some(&h.at(".tamma")),
            codex: None,
            cwd: None,
            closed: &[],
            write_roots: &[],
            read_roots: &[],
        };
        let d = Denied::build(&places, &|_| None).unwrap();
        for p in ["code/app/.env", "other/.env.local"] {
            assert!(closed(&d, &h.at(p)), "{p}: {d:?}");
        }
        assert!(!closed(&d, &h.at("notes.txt")), "{d:?}");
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
            assert!(d.entries.len() < 60, "{}: {d:?}", d.entries.len());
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
            home: Some(&h.root),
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
}
