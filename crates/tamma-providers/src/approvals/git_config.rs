//! The git configuration a folder sees, for the approval checks that ask what programs git
//! would start there ([`super::git_programs`], [`super::configured_filter_disable_args`]).
//!
//! An approval asks it from many places: each pass over a shell command (classification, the
//! refusal check, the Orchestrator's answer, the recheck at dispatch) and each part of it.
//! Asking `git config` each time cost two processes a time, 40 for one `git diff && git
//! status` (gridcalc v0.1.54: 14,288 `git config` processes, half the automatic approvals over
//! 100 ms). So the files are read here, in-process, and what was read is kept until any of them
//! changes:
//!
//! - **Read here.** The files git reads, in its order: its built-in file (Apple's Git reads one
//!   from Xcode), the system file, the global ones (as `git var` and `git config
//!   --show-origin` name them, asked once per process and environment), the repository's
//!   `config`, and its `config.worktree` when `extensions.worktreeConfig` is on; each with
//!   what it includes. Parsed as git's own parser does (`config.c`).
//! - **Kept, checked on every ask.** Each file git reads or would read (a missing one too),
//!   each `.git` on the way up from the folder, `HEAD`, `commondir`, and Tamma's environment
//!   are fingerprinted (device, inode, size, modified and changed times; the changed time can't
//!   be set back). Any difference reads again. A file changed in the last two seconds is never
//!   kept (a change within the clock's resolution would not show), so `git config
//!   filter.x.clean ...` between two approvals, by anyone, is seen at the next one. Off Unix
//!   nothing is kept past one decision.
//! - **Once per decision.** Within one approval the answer is asked once
//!   ([`tamma_core::paths::DiskScope`]); the recheck at dispatch is a decision of its own.
//! - **Asked of git, once per decision.** What this reader does not model exactly is asked of
//!   git, as before (`git config --list`), and kept for that decision only (what git read is not
//!   all among the sources): an `includeIf` (its condition), a value or subsection with a tab or
//!   control character, a parse error, an unknown repository extension, a folder owned by
//!   someone else (`safe.directory`), a bare repository, a file that cannot be read or is not a
//!   small regular file. So is everything when the files cannot be known (an environment
//!   variable that moves them, `git var` unavailable, off Unix).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One setting as `git config --show-scope --null --list` prints it: its scope (`system`,
/// `global`, `local`, `worktree`, ...), its key in git's canonical case (section and name in
/// lower case, a subsection as written), and its value (empty when it has none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Entry {
    pub scope: Box<str>,
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

/// Every setting git reads in `cwd`, in git's order, read with Tamma's environment
/// (`preflight` false) or with the preflight probes' scrubbed one (`preflight` true). `None`
/// when git can't tell.
pub(super) fn entries(cwd: &Path, preflight: bool) -> Option<Arc<Vec<Entry>>> {
    // Checked once per decision ([`tamma_core::paths::DiskScope`]): every pass over a
    // command, and every part of it, asks.
    let kind = if preflight {
        "git_config_preflight"
    } else {
        "git_config"
    };
    tamma_core::paths::looked_once(kind, cwd, || look(cwd, preflight))
}

fn look(cwd: &Path, preflight: bool) -> Option<Arc<Vec<Entry>>> {
    let env = Env::current();
    // Kept by the real folder, resolved now: a link to it moved to another repository is
    // another folder. What can't be resolved is asked of git.
    let Ok(cwd) = std::fs::canonicalize(cwd) else {
        return probe(cwd, preflight).map(Arc::new);
    };
    let cwd = cwd.as_path();
    let key = (cwd.to_path_buf(), preflight);
    if env.supported {
        // Looked at outside the lock: each check stats files.
        let kept = cache()
            .get(&key)
            .filter(|k| k.env == env.hash)
            .map(|k| (k.sources.clone(), k.entries.clone()));
        if let Some((sources, entries)) = kept {
            if sources.iter().all(Source::unchanged) {
                return Some(entries);
            }
        }
    }
    let read = env.supported.then(|| read(cwd, &env)).flatten();
    let (entries, sources) = match read {
        Some(Read {
            exact: true,
            entries,
            sources,
        }) => (Arc::new(entries), Some(sources)),
        // What git read beyond what is modelled here is not all among the sources: asked of
        // git, and kept for this decision only.
        Some(Read { exact: false, .. }) | None => (Arc::new(probe(cwd, preflight)?), None),
    };
    // Kept only when every source is still as it was before it was read (and the probe ran),
    // and none changed within the clock's resolution.
    if let Some(sources) = sources {
        if sources.iter().all(|s| s.unchanged() && !s.recent()) {
            let mut cache = cache();
            if cache.len() >= MAX_KEPT {
                cache.clear();
            }
            cache.insert(
                key,
                Kept {
                    env: env.hash,
                    sources: Arc::new(sources),
                    entries: entries.clone(),
                },
            );
        }
    }
    Some(entries)
}

/// Asks git for the system and global file names once per environment on a background thread,
/// off the synchronous turn-registration and approval paths (three probes could otherwise add
/// up to 3 × `GIT_PROBE_TIMEOUT` on a slow/stalled host). Captures the full environment snapshot
/// on the calling thread and passes it to the worker so later mutations (e.g. `HOME=A→B→A`) can
/// never cache one environment's paths under another's hash. If an approval runs before the
/// background warm finishes, [`entries`] lazily calls [`config_paths`].
pub(crate) fn warm() {
    let env = Env::current();
    if !env.supported {
        return;
    }
    static WARMED_ENVS: std::sync::OnceLock<Mutex<std::collections::HashSet<u64>>> =
        std::sync::OnceLock::new();
    let slot = WARMED_ENVS.get_or_init(Default::default);
    let hash = env.hash;
    {
        let mut seen = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.contains(&hash) {
            return;
        }
        if seen.len() >= MAX_KNOWN_ENVS {
            seen.clear();
        }
        seen.insert(hash);
    }
    if std::thread::Builder::new()
        .name("git-config-warm".into())
        .spawn(move || {
            let _ = config_paths(&env);
        })
        .is_err()
    {
        let mut seen = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        seen.remove(&hash);
    }
}

/// Distinct environment snapshots kept at most in `KNOWN` / `WARMED_ENVS`.
const MAX_KNOWN_ENVS: usize = 16;

/// Folders kept at most; past it, all are read again.
const MAX_KEPT: usize = 256;

/// git's own limit on nested includes (`MAX_INCLUDE_DEPTH`).
const MAX_INCLUDE_DEPTH: usize = 10;

struct Kept {
    env: u64,
    sources: Arc<Vec<Source>>,
    entries: Arc<Vec<Entry>>,
}

type Cache = HashMap<(PathBuf, bool), Kept>;

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    static CACHE: std::sync::OnceLock<Mutex<Cache>> = std::sync::OnceLock::new();
    CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `git config --list` in `cwd`, as git reads it.
fn probe(cwd: &Path, preflight: bool) -> Option<Vec<Entry>> {
    let list = ["config", "--includes", "--show-scope", "--null", "--list"];
    let (_, stdout) = if preflight {
        let mut args = vec!["--no-optional-locks", "-c", "core.fsmonitor=false"];
        args.extend(list);
        super::git_preflight_output(cwd, &args, &[0])?
    } else {
        super::git_output(cwd, &list, &[0])?
    };
    parse_listing(&stdout)
}

/// `scope\0key\nvalue\0` (or `scope\0key\0` with no value), as `--show-scope --null` prints.
pub(super) fn parse_listing(stdout: &[u8]) -> Option<Vec<Entry>> {
    let mut out = Vec::new();
    let mut fields = stdout.split(|b| *b == 0);
    while let Some(scope) = fields.next() {
        if scope.is_empty() {
            continue;
        }
        let scope = std::str::from_utf8(scope).ok()?;
        let entry = fields.next()?;
        let (key, value) = match entry.iter().position(|b| *b == b'\n') {
            Some(at) => (&entry[..at], &entry[at + 1..]),
            None => (entry, &[][..]),
        };
        out.push(Entry {
            scope: scope.into(),
            key: key.to_vec(),
            value: value.to_vec(),
        });
    }
    Some(out)
}

/// Tamma's environment snapshot: the exact variables captured at lookup/warm time, a hash of
/// all of them, and whether they leave git's files where this reader looks for them (no `GIT_*`
/// variable that moves, adds or scopes configuration, or moves the repository).
struct Env {
    hash: u64,
    supported: bool,
    vars: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

/// `GIT_*` variables that change nothing git reads as configuration, or where.
const UNRELATED_GIT_ENV: &[&str] = &[
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_TERMINAL_PROMPT",
    "GIT_OPTIONAL_LOCKS",
    // Read by `git_programs` itself, from the environment.
    "GIT_EXTERNAL_DIFF",
    "GIT_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
    "GIT_MERGE_AUTOEDIT",
    "GIT_LFS_SKIP_SMUDGE",
];

impl Env {
    fn current() -> Self {
        Self::from_vars(std::env::vars_os().collect())
    }

    fn from_vars(mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)>) -> Self {
        use std::hash::{Hash, Hasher};
        vars.sort();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        vars.hash(&mut hasher);
        let supported = vars.iter().all(|(k, _)| {
            let k = k.to_string_lossy().to_ascii_uppercase();
            !k.starts_with("GIT_") || UNRELATED_GIT_ENV.contains(&k.as_str())
        });
        Self {
            hash: hasher.finish(),
            supported,
            vars,
        }
    }

    fn var_os(&self, name: &str) -> Option<&std::ffi::OsStr> {
        self.vars
            .iter()
            .find(|(k, _)| k.as_os_str() == name)
            .map(|(_, v)| v.as_os_str())
    }
}

/// The files git reads before a repository's own, in its order: its built-in file (Apple's
/// Git reads one from Xcode, listed with scope `unknown`), the system file and the global
/// files, as `git var` names them (git 2.42 or later) and `git config --show-origin` lists
/// them. `None` when git can't say.
#[derive(Debug, Clone)]
struct ConfigPaths {
    builtin: Option<PathBuf>,
    system: Option<PathBuf>,
    global: Vec<PathBuf>,
}

/// A neutral non-repository directory for reading system/global git config paths.
///
/// On Unix, `/` avoids `std::env::temp_dir()` (`TMPDIR`) pointing at a macOS removable or
/// TCC-protected volume (where `git`'s startup `getcwd()` pauses indefinitely in the kernel
/// waiting for TCC permission) or inside a repository.
fn neutral_dir() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir()
    }
}

fn config_paths(env: &Env) -> Option<ConfigPaths> {
    type Known = Mutex<HashMap<u64, Option<ConfigPaths>>>;
    static KNOWN: std::sync::OnceLock<Known> = std::sync::OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    if let Some(paths) = known
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&env.hash)
    {
        return paths.clone();
    }
    let dir = neutral_dir();
    let var = |name: &str| -> Option<Vec<PathBuf>> {
        let (_, out) = super::git_output_with_env(&dir, &["var", name], &[0], &env.vars)?;
        let text = String::from_utf8(out).ok()?;
        Some(
            text.lines()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect(),
        )
    };
    let paths = (|| {
        let system = var("GIT_CONFIG_SYSTEM")?;
        let global = var("GIT_CONFIG_GLOBAL")?;
        if system.len() > 1
            || global.is_empty()
            || system.iter().chain(&global).any(|p| !p.is_absolute())
        {
            return None;
        }
        let system = system.into_iter().next();
        // Every file outside a repository that git lists a setting from: its built-in one, or
        // one the system or global files include (read here from those).
        let (_, listing) = super::git_output_with_env(
            &dir,
            &[
                "config",
                "--show-origin",
                "--show-scope",
                "--null",
                "--list",
            ],
            &[0],
            &env.vars,
        )?;
        let mut builtin: Option<PathBuf> = None;
        let mut fields = listing.split(|b| *b == 0);
        while let Some(scope) = fields.next() {
            if scope.is_empty() {
                continue;
            }
            let origin = std::str::from_utf8(fields.next()?).ok()?;
            fields.next()?;
            let file = PathBuf::from(origin.strip_prefix("file:")?);
            match scope {
                b"unknown" => {
                    if builtin.get_or_insert_with(|| file.clone()) != &file {
                        return None;
                    }
                }
                b"system" | b"global" => {}
                // A repository around the temp folder, or anything else: not modelled.
                _ => return None,
            }
        }
        Some(ConfigPaths {
            builtin,
            system,
            global,
        })
    })();
    let mut map = known
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= MAX_KNOWN_ENVS {
        map.clear();
    }
    map.insert(env.hash, paths.clone());
    paths
}

/// What a file (or folder) was when it was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    path: PathBuf,
    stat: Option<Stat>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stat {
    dev: u64,
    ino: u64,
    len: u64,
    /// Nanoseconds since the epoch; zero for a folder (only its identity counts).
    modified: i128,
    changed: i128,
    dir: bool,
}

/// How recently a file may have changed and still be kept: a change within the clock's
/// resolution leaves the times as they were.
const RACY_NS: i128 = 2_000_000_000;

impl Source {
    /// Looks at `path` now. `Err` when it can't be looked at.
    fn look(path: &Path) -> Result<Self, ()> {
        let stat = match std::fs::metadata(path) {
            Ok(m) => Some(Stat::of(&m)),
            Err(e) if missing(&e) => None,
            Err(_) => return Err(()),
        };
        Ok(Self {
            path: path.to_path_buf(),
            stat,
        })
    }

    fn unchanged(&self) -> bool {
        Self::look(&self.path).is_ok_and(|now| now == *self)
    }

    /// Whether what was read from it may not be kept: changed within the clock's resolution,
    /// or anywhere but on Unix. Elsewhere a file's times can be set back and it has no inode,
    /// so a rewrite of the same length might not show; there each decision reads again.
    fn recent(&self) -> bool {
        #[cfg(test)]
        if LEFT_TO_GIT.with(std::cell::Cell::get) {
            return true;
        }
        if cfg!(not(unix)) {
            return true;
        }
        let Some(stat) = self.stat else {
            return false;
        };
        let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
            return true;
        };
        (now.as_nanos() as i128) - stat.modified.max(stat.changed) < RACY_NS
    }
}

/// Most bytes read from one file: git's own files are small, and a bigger one is git's to read.
const MAX_FILE_BYTES: u64 = 1 << 20;

/// A file as read here.
enum Small {
    Missing,
    Bytes(Vec<u8>),
    /// Not a regular file (a FIFO, a device, a folder), too big, or unreadable.
    Unusual,
}

/// Reads `path` when it is a small regular file. Opened without blocking (a FIFO put in its
/// place does not stall the approval) and checked on the open file itself.
fn small_file(path: &Path) -> Small {
    use std::io::Read as _;
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits());
    }
    let file = match options.open(path) {
        Ok(f) => f,
        Err(e) if missing(&e) => return Small::Missing,
        Err(_) => return Small::Unusual,
    };
    match file.metadata() {
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {}
        _ => return Small::Unusual,
    }
    let mut bytes = Vec::new();
    match file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes) {
        Ok(n) if n as u64 <= MAX_FILE_BYTES => Small::Bytes(bytes),
        _ => Small::Unusual,
    }
}

fn missing(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

impl Stat {
    #[cfg(unix)]
    fn of(m: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        let dir = m.is_dir();
        let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        Self {
            dev: m.dev(),
            ino: m.ino(),
            len: if dir { 0 } else { m.len() },
            modified: if dir {
                0
            } else {
                ns(m.mtime(), m.mtime_nsec())
            },
            changed: if dir {
                0
            } else {
                ns(m.ctime(), m.ctime_nsec())
            },
            dir,
        }
    }

    #[cfg(not(unix))]
    fn of(m: &std::fs::Metadata) -> Self {
        let dir = m.is_dir();
        let ns = |t: std::io::Result<std::time::SystemTime>| {
            t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(-1, |d| d.as_nanos() as i128)
        };
        Self {
            dev: 0,
            ino: 0,
            len: if dir { 0 } else { m.len() },
            modified: if dir { 0 } else { ns(m.modified()) },
            changed: if dir { 0 } else { ns(m.created()) },
            dir,
        }
    }
}

/// What was read in-process: the settings (`exact` when they are what git reads), and every
/// source that decides them.
struct Read {
    exact: bool,
    entries: Vec<Entry>,
    sources: Vec<Source>,
}

#[cfg(test)]
std::thread_local! {
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has read the files ([`read`]): what was kept was not used.
#[cfg(test)]
pub(crate) fn reads() -> usize {
    READS.with(std::cell::Cell::get)
}

#[cfg(test)]
std::thread_local! {
    static LEFT_TO_GIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` as off Unix on this thread: no folder's owner is known, so git is asked for the
/// settings, and nothing is kept past one decision.
#[cfg(test)]
pub(crate) fn as_off_unix<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            LEFT_TO_GIT.with(|l| l.set(self.0));
        }
    }
    let _back = Back(LEFT_TO_GIT.with(|l| l.replace(true)));
    f()
}

/// Whether this process's environment lets the files be read here (else git is asked).
#[cfg(test)]
pub(crate) fn read_in_process() -> bool {
    // Off Unix a folder's owner is not checked here, so every read is left to git.
    let env = Env::current();
    cfg!(unix) && env.supported && config_paths(&env).is_some()
}

/// Reads git's configuration for `cwd` in-process. `None` when the files can't be known.
fn read(cwd: &Path, env: &Env) -> Option<Read> {
    #[cfg(test)]
    READS.with(|n| n.set(n.get() + 1));
    let paths = config_paths(env)?;
    let home = env.var_os("HOME").map(PathBuf::from);
    let mut r = Reader {
        home,
        sources: Vec::new(),
        entries: Vec::new(),
        exact: true,
        owned: true,
    };
    let repo = r.discover(cwd).ok()?;
    if let Some(builtin) = &paths.builtin {
        r.file(builtin, "unknown", 0).ok()?;
    }
    if let Some(system) = &paths.system {
        r.file(system, "system", 0).ok()?;
    }
    for global in &paths.global {
        r.file(global, "global", 0).ok()?;
    }
    if let Some(repo) = repo {
        let local = repo.common.join("config");
        let start = r.entries.len();
        r.file(&local, "local", 0).ok()?;
        // git reads the repository's format from that file alone, without its includes.
        let worktree_config = r.repository_format(start);
        match worktree_config {
            Some(true) => r
                .file(&repo.gitdir.join("config.worktree"), "worktree", 0)
                .ok()?,
            Some(false) => {
                // Watched all the same: turning the extension on is a change of `config`.
            }
            None => r.exact = false,
        }
    }
    Some(Read {
        exact: r.exact && r.owned,
        entries: finish(r.entries),
        sources: r.sources,
    })
}

/// The `hooks` folder of the repository `cwd` is in (`Ok(None)`: in none). `Err` when that is
/// git's to say. Whose the repository is does not matter here: git reads that one, or refuses
/// it and starts nothing. So it is answered off Unix too, where no owner is known.
pub(super) fn hooks_dir(cwd: &Path) -> Result<Option<PathBuf>, ()> {
    let mut r = Reader {
        home: None,
        sources: Vec::new(),
        entries: Vec::new(),
        exact: true,
        owned: true,
    };
    let repo = r.discover(cwd)?;
    if !r.exact {
        return Err(());
    }
    Ok(repo.map(|repo| repo.common.join("hooks")))
}

struct Repo {
    gitdir: PathBuf,
    common: PathBuf,
}

struct Reader {
    home: Option<PathBuf>,
    sources: Vec<Source>,
    entries: Vec<Entry>,
    /// Whether the entries are exactly what git reads (else git is asked).
    exact: bool,
    /// Whether the repository is the current user's (else git may not read it: git is asked).
    owned: bool,
}

/// Top-level settings in a file, by their place in [`Reader::entries`], marked when they came
/// from the file itself rather than one it includes.
const OWN: &str = "\u{0}own";

impl Reader {
    fn look(&mut self, path: &Path) -> Result<Option<Stat>, ()> {
        let source = Source::look(path)?;
        let stat = source.stat;
        self.sources.push(source);
        Ok(stat)
    }

    /// The repository git finds from `cwd` (`None`: none), as `setup_git_directory_gently`
    /// does: each folder's `.git` upward, stopping at another file system. What this does not
    /// model (a bare repository, a folder inside a git dir, a `.git` git would pass over, a
    /// repository owned by someone else) leaves the result to git.
    fn discover(&mut self, cwd: &Path) -> Result<Option<Repo>, ()> {
        let cwd = std::fs::canonicalize(cwd).map_err(|_| ())?;
        let dev = |p: &Path| -> Result<u64, ()> {
            let m = std::fs::metadata(p).map_err(|_| ())?;
            Ok(Stat::of(&m).dev)
        };
        let start_dev = dev(&cwd)?;
        let mut dir = cwd.as_path();
        loop {
            let dotgit = dir.join(".git");
            match self.look(&dotgit)? {
                Some(stat) if stat.dir => {
                    if !self.git_dir(&dotgit)? {
                        self.exact = false;
                        return Ok(None);
                    }
                    return self.repo(dir, dotgit);
                }
                Some(_) => {
                    let text = match small_file(&dotgit) {
                        Small::Bytes(b) => String::from_utf8(b).ok(),
                        Small::Missing | Small::Unusual => None,
                    };
                    let Some(target) = text
                        .as_deref()
                        .and_then(|t| t.strip_prefix("gitdir:"))
                        .map(|t| t.trim_end_matches(['\n', '\r']).trim_start())
                        .filter(|t| !t.is_empty() && !t.contains('\n'))
                    else {
                        self.exact = false;
                        return Ok(None);
                    };
                    let gitdir = dir.join(target);
                    if !self.git_dir(&gitdir)? {
                        self.exact = false;
                        return Ok(None);
                    }
                    return self.repo(dir, gitdir);
                }
                None => {}
            }
            // A folder that is itself a git dir: a bare repository, or inside one.
            if self.look(&dir.join("HEAD"))?.is_some() {
                self.exact = false;
                return Ok(None);
            }
            let Some(parent) = dir.parent() else {
                return Ok(None);
            };
            if dev(parent)? != start_dev {
                return Ok(None);
            }
            dir = parent;
        }
    }

    fn repo(&mut self, worktree: &Path, gitdir: PathBuf) -> Result<Option<Repo>, ()> {
        let common = match small_file(&gitdir.join("commondir")) {
            Small::Bytes(text) => {
                let text = String::from_utf8(text).unwrap_or_default();
                let text = text.trim_end_matches(['\n', '\r']);
                if text.is_empty() || text.contains('\n') {
                    self.exact = false;
                    return Ok(None);
                }
                gitdir.join(text)
            }
            Small::Missing => gitdir.clone(),
            Small::Unusual => {
                self.exact = false;
                return Ok(None);
            }
        };
        // `safe.directory`: git reads no repository config of a repository someone else owns.
        if !owned(worktree)? || !owned(&gitdir)? || !owned(&common)? {
            self.owned = false;
        }
        Ok(Some(Repo { gitdir, common }))
    }

    /// Whether `dir` is a git dir as git checks it: a `HEAD` file, and `objects` and `refs`
    /// folders in its common dir. Watches `HEAD` (an `includeIf "onbranch:"` reads it) and
    /// `commondir`.
    fn git_dir(&mut self, dir: &Path) -> Result<bool, ()> {
        let head = self.look(&dir.join("HEAD"))?;
        let commondir = self.look(&dir.join("commondir"))?;
        if !head.is_some_and(|h| !h.dir) {
            return Ok(false);
        }
        let common = if commondir.is_some() {
            let Small::Bytes(text) = small_file(&dir.join("commondir")) else {
                return Ok(false);
            };
            let Ok(text) = String::from_utf8(text) else {
                return Ok(false);
            };
            dir.join(text.trim_end_matches(['\n', '\r']))
        } else {
            dir.to_path_buf()
        };
        // Watched: without them this is no git dir, and git looks further up.
        let objects = self.look(&common.join("objects"))?;
        let refs = self.look(&common.join("refs"))?;
        Ok(objects.is_some_and(|s| s.dir) && refs.is_some_and(|s| s.dir))
    }

    /// Reads `path` (and what it includes) as `scope`. A missing file is nothing, as in git.
    fn file(&mut self, path: &Path, scope: &str, depth: usize) -> Result<(), ()> {
        if depth > MAX_INCLUDE_DEPTH {
            self.exact = false;
            return Ok(());
        }
        let Some(stat) = self.look(path)? else {
            return Ok(());
        };
        if stat.dir {
            self.exact = false;
            return Ok(());
        }
        let bytes = match small_file(path) {
            Small::Bytes(b) => b,
            Small::Missing => return Ok(()),
            Small::Unusual => {
                self.exact = false;
                return Ok(());
            }
        };
        let Some(settings) = parse(&bytes) else {
            self.exact = false;
            return Ok(());
        };
        for (key, value) in settings {
            let include = include_path(&key);
            if value.as_deref().is_some_and(unusual) {
                self.exact = false;
            }
            self.entries.push(Entry {
                scope: if depth == 0 {
                    format!("{scope}{OWN}").into()
                } else {
                    scope.into()
                },
                key: key.into_bytes(),
                value: value.clone().unwrap_or_default().into_bytes(),
            });
            match include {
                None => {}
                Some(conditional) => {
                    if conditional {
                        // Its condition is git's to judge; its file is watched all the same.
                        self.exact = false;
                    }
                    let Some(value) = value else {
                        self.exact = false;
                        continue;
                    };
                    match self.resolve(path, &value) {
                        Some(target) => self.file(&target, scope, depth + 1)?,
                        None => self.exact = false,
                    }
                }
            }
        }
        Ok(())
    }

    /// Where an include's `path` points, as git resolves it: `~/` from `$HOME`, relative to
    /// the including file's folder. `None` for what this does not model.
    fn resolve(&self, including: &Path, value: &str) -> Option<PathBuf> {
        if value.is_empty() || value.starts_with(":(") || value.starts_with("%(") {
            return None;
        }
        let path = if let Some(rest) = value.strip_prefix("~/") {
            self.home.as_ref()?.join(rest)
        } else if value.starts_with('~') {
            return None;
        } else {
            PathBuf::from(value)
        };
        if path.is_absolute() {
            Some(path)
        } else {
            Some(including.parent()?.join(path))
        }
    }

    /// From the settings of the repository's own `config` (from `start`, its own lines only):
    /// whether git reads `config.worktree`. `None` when git would refuse the repository or this
    /// does not model the answer.
    fn repository_format(&mut self, start: usize) -> Option<bool> {
        let own: Vec<&Entry> = self.entries[start..]
            .iter()
            .filter(|e| e.scope.ends_with(OWN))
            .collect();
        let last = |key: &str| own.iter().rev().find(|e| e.key == key.as_bytes());
        let version = match last("core.repositoryformatversion") {
            None => 0,
            Some(e) => std::str::from_utf8(&e.value)
                .ok()?
                .trim()
                .parse::<i64>()
                .ok()?,
        };
        if !(0..=1).contains(&version) {
            return None;
        }
        const KNOWN: &[&str] = &[
            "extensions.noop",
            "extensions.noop-v1",
            "extensions.preciousobjects",
            "extensions.partialclone",
            "extensions.worktreeconfig",
            "extensions.objectformat",
            "extensions.compatobjectformat",
            "extensions.refstorage",
        ];
        if own.iter().any(|e| {
            e.key.starts_with(b"extensions.") && !KNOWN.iter().any(|k| e.key == k.as_bytes())
        }) {
            return None;
        }
        match last("extensions.worktreeconfig") {
            None => Some(false),
            Some(e) if e.value.is_empty() => {
                // `worktreeConfig` with no `=` is true; `= ` (empty) is false. Not told apart
                // here.
                None
            }
            Some(e) => bool_value(std::str::from_utf8(&e.value).ok()?),
        }
    }
}

/// Settings as `git config --show-scope` labels them (the reader's own marks removed).
fn finish(mut entries: Vec<Entry>) -> Vec<Entry> {
    for e in &mut entries {
        if let Some(scope) = e.scope.strip_suffix(OWN) {
            e.scope = scope.into();
        }
    }
    entries
}

/// git's boolean (`git_parse_maybe_bool`, then an integer).
fn bool_value(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        other => other.parse::<i64>().ok().map(|n| n != 0),
    }
}

/// `Some(conditional)` when `key` is an include's path.
fn include_path(key: &str) -> Option<bool> {
    if key == "include.path" {
        return Some(false);
    }
    let rest = key.strip_prefix("includeif.")?;
    rest.ends_with(".path").then_some(true)
}

/// A value whose reading differs between git versions (tabs and other whitespace inside it
/// are kept in newer git, turned to spaces in older) or holds control characters.
fn unusual(v: &str) -> bool {
    v.chars().any(|c| c.is_control())
}

/// Parses a config file as git's `git_parse_source` does: each setting's canonical key and its
/// value (`None` with no `=`). `None` on anything git would refuse.
fn parse(bytes: &[u8]) -> Option<Vec<(String, Option<String>)>> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    let mut p = Chars {
        chars: text.chars().collect(),
        at: 0,
    };
    let mut out = Vec::new();
    let mut section: Option<String> = None;
    let mut comment = false;
    loop {
        let (c, eof) = p.next();
        if c == '\n' {
            if eof {
                return Some(out);
            }
            comment = false;
            continue;
        }
        if comment || is_space(c) {
            continue;
        }
        if c == '#' || c == ';' {
            comment = true;
            continue;
        }
        if c == '[' {
            section = Some(p.section()?);
            continue;
        }
        if !c.is_ascii_alphabetic() {
            return None;
        }
        let section = section.as_ref()?;
        let mut name = String::from(c.to_ascii_lowercase());
        let mut c = loop {
            let (c, eof) = p.next();
            if eof || !key_char(c) {
                break c;
            }
            name.push(c.to_ascii_lowercase());
        };
        while c == ' ' || c == '\t' {
            c = p.next().0;
        }
        let value = if c == '\n' {
            // Put back the end of line for the loop above.
            p.at -= 1;
            None
        } else if c == '=' {
            Some(p.value()?)
        } else {
            return None;
        };
        out.push((format!("{section}.{name}"), value));
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}

struct Chars {
    chars: Vec<char>,
    at: usize,
}

impl Chars {
    /// git's `get_next_char`: `\r\n` reads as `\n`; the end reads as `\n` (and `eof`).
    fn next(&mut self) -> (char, bool) {
        let Some(&c) = self.chars.get(self.at) else {
            // Stay at the end, so a put-back end of line reads as the end again.
            self.at = self.chars.len() + 1;
            return ('\n', true);
        };
        self.at += 1;
        if c == '\r' && self.chars.get(self.at) == Some(&'\n') {
            self.at += 1;
            return ('\n', false);
        }
        (c, false)
    }

    /// `get_base_var` and `get_extended_base_var`, after the `[`.
    fn section(&mut self) -> Option<String> {
        let mut name = String::new();
        loop {
            let (c, eof) = self.next();
            if eof {
                return None;
            }
            if c == ']' {
                return (!name.is_empty()).then_some(name);
            }
            if is_space(c) {
                return self.subsection(name, c);
            }
            if !key_char(c) && c != '.' {
                return None;
            }
            name.push(c.to_ascii_lowercase());
        }
    }

    fn subsection(&mut self, mut name: String, mut c: char) -> Option<String> {
        if name.is_empty() {
            return None;
        }
        loop {
            if c == '\n' {
                return None;
            }
            c = self.next().0;
            if !is_space(c) {
                break;
            }
        }
        if c != '"' {
            return None;
        }
        name.push('.');
        loop {
            let (mut c, _) = self.next();
            if c == '\n' {
                return None;
            }
            if c == '"' {
                break;
            }
            if c == '\\' {
                c = self.next().0;
                if c == '\n' {
                    return None;
                }
            }
            // A NUL ends a name in git's C strings; a control character is not modelled.
            if c.is_control() {
                return None;
            }
            name.push(c);
        }
        (self.next().0 == ']').then_some(name)
    }

    /// `parse_value`, after the `=`: up to the end of the line, quotes and escapes read, the
    /// whitespace around it trimmed.
    fn value(&mut self) -> Option<String> {
        let mut value = String::new();
        let mut quote = false;
        let mut comment = false;
        let mut trim_len: Option<usize> = None;
        loop {
            let (c, _) = self.next();
            if c == '\n' {
                if quote {
                    return None;
                }
                if let Some(len) = trim_len {
                    value.truncate(len);
                }
                // The end of line is the main loop's.
                self.at -= 1;
                return Some(value);
            }
            if comment {
                continue;
            }
            if is_space(c) && !quote {
                if trim_len.is_none() {
                    trim_len = Some(value.len());
                }
                if !value.is_empty() {
                    value.push(c);
                }
                continue;
            }
            if !quote && (c == ';' || c == '#') {
                comment = true;
                continue;
            }
            trim_len = None;
            if c == '\\' {
                let (e, _) = self.next();
                let c = match e {
                    '\n' => continue,
                    't' => '\t',
                    'b' => '\u{8}',
                    'n' => '\n',
                    '\\' | '"' => e,
                    _ => return None,
                };
                value.push(c);
                continue;
            }
            if c == '"' {
                quote = !quote;
                continue;
            }
            value.push(c);
        }
    }
}

/// Whether the current user owns `path` (always so off Unix, where git's own check is left to
/// it: there the answer is asked of git).
#[cfg(unix)]
fn owned(path: &Path) -> Result<bool, ()> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(test)]
    if LEFT_TO_GIT.with(std::cell::Cell::get) {
        return Ok(false);
    }
    let euid = nix::unistd::geteuid();
    // Under sudo git checks against `SUDO_UID`: left to git.
    if euid.is_root() && std::env::var_os("SUDO_UID").is_some() {
        return Ok(false);
    }
    let m = std::fs::metadata(path).map_err(|_| ())?;
    Ok(m.uid() == euid.as_raw())
}

#[cfg(not(unix))]
fn owned(_path: &Path) -> Result<bool, ()> {
    Ok(false)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<(String, Option<String>)> {
        parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn parses_as_git_does() {
        assert_eq!(
            keys("[Core]\n\tFSMonitor = .git/hook # x\n[diff \"Sub.X\"]\n  command\n[a.B] c=\"q;#\" d ; e\n"),
            vec![
                ("core.fsmonitor".into(), Some(".git/hook".into())),
                ("diff.Sub.X.command".into(), None),
                ("a.b.c".into(), Some("q;# d".into())),
            ]
        );
        assert_eq!(
            keys("[filter \"lfs\"]\r\n\tclean = git-lfs clean -- %f\r\n"),
            vec![(
                "filter.lfs.clean".into(),
                Some("git-lfs clean -- %f".into())
            )]
        );
        assert_eq!(
            keys("[core] editor = a\\\nb\n[x]y=1"),
            vec![
                ("core.editor".into(), Some("ab".into())),
                ("x.y".into(), Some("1".into()))
            ]
        );
        assert_eq!(
            keys("[s \"a\\\"b\"]k=\"v\\tw\""),
            vec![("s.a\"b.k".into(), Some("v\tw".into()))]
        );
        // git ends a name at a NUL; such a file is left to git.
        assert_eq!(parse(b"[filter \"evil\x00x\"]\n\tclean = sh x\n"), None);
        assert_eq!(parse(b"[diff \"a\tb\"]\n\tcommand = x\n"), None);
        for bad in [
            "k=v",
            "[s]\n1k=v",
            "[s]k v",
            "[s \"x]k=v",
            "[s]k=\"v",
            "[s]k=\\q",
            "[]k=v",
        ] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad:?}");
        }
    }

    /// Every case agrees with git's own listing.
    #[test]
    fn agrees_with_git() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("c");
        let cases = [
            "[core]\n\tfsmonitor = .git/hooks/x\n",
            "[diff \"a b\"]\n\ttextconv = \"cat\" ; c\n[filter.Old]clean=x",
            "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\tsmudge = git-lfs smudge -- %f\n",
            "[credential]\n\thelper = \"!f() { echo; }; f\"\n",
            "[a]\n b = x \\\n   y   # z\n c\n",
            "\u{feff}[s \"q\\\"x\"]\n k = \"  pad  \"\n",
        ];
        for text in cases {
            std::fs::write(&path, text).unwrap();
            let out = std::process::Command::new("git")
                .args(["config", "--file"])
                .arg(&path)
                .args(["--null", "--list"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{text:?}");
            let mut want = Vec::new();
            for e in out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
                let e = String::from_utf8(e.to_vec()).unwrap();
                want.push(match e.split_once('\n') {
                    Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
                    None => (e, None),
                });
            }
            assert_eq!(keys(text), want, "{text:?}");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.email=dev@example.invalid",
                "-c",
                "user.name=dev",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A committed repository in a folder of its own.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path())
            .unwrap()
            .join("repo");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.js"), "a\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "--no-verify", "-m", "base"]);
        (tmp, root)
    }

    /// What the checks see in `dir` now, after checking that what was read here is what git
    /// lists (`exact`), or that it was left to git.
    fn programs(dir: &Path, exact: bool) -> super::super::GitPrograms {
        if !read_in_process() {
            eprintln!("this environment moves git's config: git is asked");
            return super::super::git_programs(dir);
        }
        let read = read(dir, &Env::current()).unwrap();
        assert_eq!(read.exact, exact, "read here");
        if read.exact {
            assert_eq!(read.entries, probe(dir, false).unwrap(), "as git lists it");
        }
        super::super::git_programs(dir)
    }

    /// Whether this machine's own system and global config name no diff or filter program a
    /// fresh repository would see (a CI runner's Git LFS filters count only as filters to
    /// disable, which the tests compare against what was there before).
    fn host_quiet(dir: &Path) -> bool {
        let p = super::super::git_programs(dir);
        let quiet = !p.diff && !p.other && !p.config_program;
        if !quiet {
            eprintln!("this machine's git config already names a program: {p:?}");
        }
        quiet
    }

    fn disables(dir: &Path) -> Vec<String> {
        super::super::configured_filter_disable_args(dir).unwrap()
    }

    /// Each setting that lets git start a program, written by `git config` (or into a file
    /// git includes) between two checks, is seen by the very next one: read here and as git
    /// reads it.
    #[test]
    fn a_dangerous_setting_is_seen_at_the_next_check() {
        let (_t, root) = repo();
        if !host_quiet(&root) {
            return;
        }
        programs(&root, true);
        let host_filters = disables(&root);
        assert!(!host_filters.iter().any(|a| a.contains("evil")));

        for (key, value) in [
            ("diff.external", "/tmp/x"),
            ("diff.evil.textconv", "sh x"),
            ("diff.evil.command", "sh x"),
        ] {
            git(&root, &["config", key, value]);
            assert!(programs(&root, true).diff, "{key}");
            git(&root, &["config", "--unset", key]);
            assert!(!programs(&root, true).diff, "{key} unset");
        }

        // A clean filter some attributes name.
        std::fs::write(root.join(".gitattributes"), "*.js filter=evil\n").unwrap();
        git(&root, &["config", "filter.evil.clean", "sh evil.sh"]);
        assert!(programs(&root, true).other, "filter");
        assert!(disables(&root).contains(&"filter.evil.clean=".to_owned()));
        git(&root, &["config", "--unset", "filter.evil.clean"]);
        git(
            &root,
            &["config", "filter.evil.clean", "git-lfs clean -- %f"],
        );
        assert!(!programs(&root, true).other, "Git LFS's own");
        git(&root, &["config", "--remove-section", "filter.evil"]);
        assert_eq!(disables(&root), host_filters, "back to the host's own");

        git(&root, &["config", "core.fsmonitor", ".git/hooks/fsmonitor"]);
        assert!(programs(&root, true).other, "fsmonitor hook");
        git(&root, &["config", "core.fsmonitor", "true"]);
        let p = programs(&root, true);
        assert!(!p.other && p.fsmonitor_enabled, "{p:?}");
        git(&root, &["config", "--unset", "core.fsmonitor"]);

        git(&root, &["config", "credential.helper", "!sh evil"]);
        assert!(programs(&root, true).config_program, "credential helper");
        git(&root, &["config", "--unset", "credential.helper"]);
        assert!(!programs(&root, true).config_program);

        // An include whose file does not exist yet: creating it is seen.
        git(&root, &["config", "include.path", "extra.cfg"]);
        assert!(!programs(&root, true).diff);
        std::fs::write(root.join(".git/extra.cfg"), "[diff]\n\texternal = sh x\n").unwrap();
        assert!(programs(&root, true).diff, "included file");
        std::fs::write(root.join(".git/extra.cfg"), "[core]\n\tfsmonitor = x.sh\n").unwrap();
        let p = programs(&root, true);
        assert!(!p.diff && p.other, "included file changed: {p:?}");
        git(&root, &["config", "--unset", "include.path"]);

        // A conditional include is git's to judge, and still seen.
        std::fs::write(root.join(".git/when.cfg"), "[diff]\n\texternal = sh x\n").unwrap();
        // Git matches `gitdir:` against the folder spelled with `/`, on Windows too: a pattern
        // with `\` there names no folder, and git includes nothing.
        let gitdir = root.display().to_string().replace('\\', "/");
        let cond = format!("includeIf.gitdir:{gitdir}/.path");
        git(&root, &["config", &cond, "when.cfg"]);
        assert!(programs(&root, false).diff, "includeIf");
        git(&root, &["config", "--unset", &cond]);
        assert!(!programs(&root, true).diff);

        // A worktree's own config, read only with the extension on.
        git(&root, &["config", "extensions.worktreeConfig", "true"]);
        git(
            &root,
            &["config", "--worktree", "core.fsmonitor", "hook.sh"],
        );
        assert!(programs(&root, true).other, "config.worktree");
        git(&root, &["config", "extensions.worktreeConfig", "false"]);
        assert!(!programs(&root, true).other, "extension off");

        // A linked worktree reads its repository's config.
        let linked = root.parent().unwrap().join("linked");
        git(&root, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        assert!(!programs(&linked, true).diff);
        git(&root, &["config", "diff.external", "sh x"]);
        assert!(programs(&linked, true).diff, "linked worktree");
        // And a subfolder of it.
        std::fs::create_dir(linked.join("sub")).unwrap();
        assert!(programs(&linked.join("sub"), true).diff, "subfolder");
    }

    /// What was read is kept, and any change to a file it came from is seen: a `git config`
    /// write (a new file in its place), a rewrite in place of the same length, even one whose
    /// modified time is set back.
    #[cfg(unix)]
    #[test]
    fn what_was_read_is_kept_until_a_file_changes() {
        if !read_in_process() {
            eprintln!("this environment moves git's config: nothing is kept");
            return;
        }
        let (_t, root) = repo();
        if !host_quiet(&root) {
            return;
        }
        let settle = || std::thread::sleep(std::time::Duration::from_millis(2_100));
        settle();
        let before = reads();
        assert!(!super::super::git_programs(&root).diff);
        assert_eq!(reads() - before, 1, "read once");
        for _ in 0..5 {
            assert!(!super::super::git_programs(&root).diff);
        }
        assert_eq!(reads() - before, 1, "then kept");

        git(&root, &["config", "diff.external", "sh x"]);
        assert!(super::super::git_programs(&root).diff, "git config");
        settle();
        assert!(super::super::git_programs(&root).diff);
        let kept = reads();
        assert!(super::super::git_programs(&root).diff);
        assert_eq!(reads(), kept, "kept again");

        let config = root.join(".git/config");
        let old = std::fs::metadata(&config).unwrap().modified().unwrap();
        let text = std::fs::read_to_string(&config).unwrap();
        let swapped = text.replace("external = sh x", "externa1 = sh x");
        assert_eq!(swapped.len(), text.len());
        std::fs::write(&config, &swapped).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&config)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(
            !super::super::git_programs(&root).diff,
            "rewritten in place, time set back"
        );
    }

    fn settle() {
        std::thread::sleep(std::time::Duration::from_millis(2_100));
    }

    /// What is not read exactly here is asked of git and kept for one decision only: its
    /// sources are not all known. A valueless `worktreeConfig` (true to git) is not modelled;
    /// a `config.worktree` written later is seen.
    #[cfg(unix)]
    #[test]
    fn what_is_left_to_git_is_not_kept() {
        if !read_in_process() {
            return;
        }
        let (_t, root) = repo();
        if !host_quiet(&root) {
            return;
        }
        let config = root.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[extensions]\n\tworktreeConfig\n");
        std::fs::write(&config, text).unwrap();
        settle();
        assert!(!read(&root, &Env::current()).unwrap().exact);
        assert!(!super::super::git_programs(&root).other);
        assert!(!super::super::git_programs(&root).other);
        std::fs::write(
            root.join(".git/config.worktree"),
            "[core]\n\tfsmonitor = hook.sh\n",
        )
        .unwrap();
        assert!(super::super::git_programs(&root).other, "config.worktree");
    }

    /// Kept by the real folder: a link moved from one repository to another is read again.
    #[cfg(unix)]
    #[test]
    fn a_link_moved_to_another_repository_is_read_again() {
        let (_safe_t, safe) = repo();
        let (_evil_t, evil) = repo();
        if !host_quiet(&safe) {
            return;
        }
        git(&evil, &["config", "diff.external", "sh x"]);
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("cwd");
        std::os::unix::fs::symlink(&safe, &link).unwrap();
        settle();
        assert!(!super::super::git_programs(&link).diff);
        assert!(!super::super::git_programs(&link).diff);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&evil, &link).unwrap();
        assert!(super::super::git_programs(&link).diff, "moved link");
    }

    /// A git dir that loses its `objects` is no git dir: git looks further up, and so does
    /// this.
    #[cfg(unix)]
    #[test]
    fn a_git_dir_that_loses_its_objects_is_seen() {
        let (_t, outer) = repo();
        if !host_quiet(&outer) {
            return;
        }
        git(&outer, &["config", "diff.external", "sh x"]);
        let inner = outer.join("inner");
        std::fs::create_dir(&inner).unwrap();
        git(&inner, &["init", "-q"]);
        settle();
        assert!(!super::super::git_programs(&inner).diff);
        assert!(!super::super::git_programs(&inner).diff);
        std::fs::rename(inner.join(".git/objects"), inner.join("objects-away")).unwrap();
        assert!(
            super::super::git_programs(&inner).diff,
            "the outer repository"
        );
    }

    #[cfg(unix)]
    #[test]
    fn neutral_dir_on_unix_is_root_not_tmpdir() {
        assert_eq!(neutral_dir(), PathBuf::from("/"));
        assert_ne!(neutral_dir(), std::env::temp_dir());
    }

    /// Regression test: `config_paths(&env)` must run `git` with the captured `Env` snapshot
    /// (`HOME`, `XDG_CONFIG_HOME`, etc.) rather than the live process environment, so a background
    /// warm captured under `HOME=A` can never cache `HOME=B`'s paths under `A`'s hash.
    #[cfg(unix)]
    #[test]
    fn config_paths_uses_captured_env_snapshot_not_live_env() {
        let tmp_a = tempfile::tempdir().unwrap();
        let tmp_b = tempfile::tempdir().unwrap();
        let home_a = tmp_a.path().join("home-a");
        let xdg_a = tmp_a.path().join("xdg-a");
        let home_b = tmp_b.path().join("home-b");
        let xdg_b = tmp_b.path().join("xdg-b");
        std::fs::create_dir_all(&home_a).unwrap();
        std::fs::create_dir_all(&xdg_a).unwrap();
        std::fs::create_dir_all(&home_b).unwrap();
        std::fs::create_dir_all(&xdg_b).unwrap();

        let make_env = |home: &Path, xdg: &Path| {
            let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
                .filter(|(k, _)| {
                    let s = k.to_string_lossy();
                    s != "HOME" && s != "XDG_CONFIG_HOME" && !s.starts_with("GIT_")
                })
                .collect();
            vars.push(("HOME".into(), home.as_os_str().to_os_string()));
            vars.push(("XDG_CONFIG_HOME".into(), xdg.as_os_str().to_os_string()));
            Env::from_vars(vars)
        };

        let env_a = make_env(&home_a, &xdg_a);
        let env_b = make_env(&home_b, &xdg_b);
        assert_ne!(env_a.hash, env_b.hash);

        let paths_a = config_paths(&env_a).expect("config_paths should resolve for env A");
        let paths_b = config_paths(&env_b).expect("config_paths should resolve for env B");

        assert!(
            paths_a.global.iter().any(|p| p.starts_with(&home_a) || p.starts_with(&xdg_a)),
            "env A global paths must reflect captured HOME/XDG_CONFIG_HOME ({home_a:?}/{xdg_a:?}), got {:?}",
            paths_a.global
        );
        assert!(
            !paths_a
                .global
                .iter()
                .any(|p| p.starts_with(&home_b) || p.starts_with(&xdg_b)),
            "env A global paths must not contain env B paths: {:?}",
            paths_a.global
        );
        assert!(
            paths_b.global.iter().any(|p| p.starts_with(&home_b) || p.starts_with(&xdg_b)),
            "env B global paths must reflect captured HOME/XDG_CONFIG_HOME ({home_b:?}/{xdg_b:?}), got {:?}",
            paths_b.global
        );
        // Re-querying env A hits A's cached paths, not B's.
        let paths_a_again = config_paths(&env_a).unwrap();
        assert_eq!(paths_a_again.global, paths_a.global);
    }

    /// Regression test (P2): a `PATH` containing a non-UTF-8 entry must NOT be dropped during
    /// executable resolution; `config_paths(&env)` must still resolve the `git` wrapper from that
    /// `PATH` and see its system config file. And if a resolution-critical variable required for
    /// fallback lookup cannot be represented as UTF-8, resolution must fail closed (`None`).
    #[cfg(unix)]
    #[test]
    fn snapshot_probe_preserves_non_utf8_path_and_resolves_wrapper() {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        // Ensure tempdir is owner-only so `tool_path::usable_program` accepts the wrapper.
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let fixture_sys = tmp.path().join("fixture-gitconfig");
        std::fs::write(&fixture_sys, "[diff]\n\texternal = echo wrapped\n").unwrap();
        let fixture_global = tmp.path().join("fixture-global-gitconfig");
        std::fs::write(&fixture_global, "").unwrap();

        let wrapper = bin_dir.join("git");
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"var\" ] && [ \"$2\" = \"GIT_CONFIG_SYSTEM\" ]; then\n\
               printf '%s\\n' '{}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"var\" ] && [ \"$2\" = \"GIT_CONFIG_GLOBAL\" ]; then\n\
               printf '%s\\n' '{}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"config\" ]; then\n\
               printf 'system\\0file:{}\\0diff.external\\necho wrapped\\0'\n\
               exit 0\n\
             fi\n\
             exit 1\n",
            fixture_sys.display(),
            fixture_global.display(),
            fixture_sys.display(),
        );
        std::fs::write(&wrapper, script).unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Build a `PATH` containing `<bin_dir>:/non-\xff-utf8:<existing PATH>`.
        let mut path_bytes: Vec<u8> = Vec::new();
        path_bytes.extend_from_slice(bin_dir.as_os_str().as_bytes());
        path_bytes.extend_from_slice(b":/non-utf8-\xff-entry:");
        if let Some(orig_path) = std::env::var_os("PATH") {
            path_bytes.extend_from_slice(orig_path.as_bytes());
        }
        let non_utf8_path = std::ffi::OsString::from_vec(path_bytes);
        assert!(
            non_utf8_path.to_str().is_none(),
            "test precondition: PATH must be non-UTF-8"
        );

        let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| k.as_os_str() != "PATH" && !k.to_string_lossy().starts_with("GIT_"))
            .collect();
        vars.push(("PATH".into(), non_utf8_path));
        let env = Env::from_vars(vars);

        let paths = config_paths(&env)
            .expect("config_paths must resolve wrapper git even with non-UTF-8 PATH entry");
        assert_eq!(
            paths.system.as_deref(),
            Some(fixture_sys.as_path()),
            "must resolve wrapper's system config instead of falling back to /usr/bin/git"
        );

        // Fail-closed check: when `PATH` has no executable and a resolution-critical fallback
        // variable (`HOME`) is non-UTF-8, resolution must return `None` rather than silently
        // dropping `HOME` and resolving another binary.
        let fail_env: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            ("PATH".into(), std::ffi::OsString::new()),
            (
                "HOME".into(),
                std::ffi::OsString::from_vec(b"/tmp/home-\xff-bad".to_vec()),
            ),
        ];
        assert_eq!(
            crate::detect::resolve_executable_in_os_env("git", &fail_env, false),
            None,
            "non-UTF-8 resolution-critical fallback variable must fail closed"
        );
    }
}
