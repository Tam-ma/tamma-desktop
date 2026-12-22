//! Action levels v2 matching engine: facts + `when` evaluation with worst-case fallback,
//! wrapper stripping & `elevated`, `[fallback]` table, compound steps (highest wins),
//! and R3 abstract-only fallback logging.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::decision::{ActionCategory, ActionTrait, ALWAYS_HUMAN};
use crate::state::ToolKind;

use super::command_map::{
    build_command_shape, ArgKind, CommandMap, CommandShape, FormGuard, FormValidationHost,
    MapRejectionReason, SegmentMapOutcome,
};
use super::git_write::{GitWriteKind, ShellGitWrite};
use super::inherited_env::InheritedEnv;
use super::plat_path;
use super::{
    is_r3_fallback_action, log_fallback_hit, ActionAffects, ActionCost, ActionMatrix, ActionScope,
    ActionUndo, FallbackHit, LevelResolver, LevelSource, MatchedBy, MatrixAction, ShippedLevels,
};

/// Local facts provided to the matcher (`when` predicates). Never sent to Jev.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FactSet {
    values: BTreeMap<String, String>,
}

impl FactSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.set(key, value);
        self
    }

    pub fn with_bool(mut self, key: impl Into<String>, value: bool) -> Self {
        self.set(key, if value { "true" } else { "false" });
        self
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.values
            .insert(key.into(), value.into().trim().to_ascii_lowercase());
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeWalkOutcome {
    Clean,
    SensitiveFound,
    OverBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexCheckOutcome {
    Clean,
    MayContainSensitive,
    /// The scan stopped at the walk deadline: it may hold a secret file, and time is why.
    TimedOut,
}

/// How a git config file read ended ([`parse_git_config_into`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitConfigRead {
    Clean,
    /// Unreadable, too large, an `[include]`, or malformed: fails closed.
    FailedClosed,
    /// Stopped at the walk deadline: fails closed, and time is why.
    TimedOut,
}

impl GitConfigRead {
    /// Whether the read fails closed, recording in `ctx` a read that stopped at its deadline.
    fn failed_closed_in(self, ctx: &MatchContext) -> bool {
        if self == Self::TimedOut {
            ctx.note_out_of_time(OutOfTime::GitConfigRead);
        }
        self != Self::Clean
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymlinkWalkOutcome {
    Clean,
    Outside,
    Sensitive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitUrlRewrite {
    prefix: String,
    base: String,
    /// False when loaded from inside an `[includeIf "onbranch:..."]` include (or any nested
    /// include within one). Because branch state is mutable, a conditional rewrite can ADD a
    /// candidate URL to evaluate, but must NEVER shadow an unconditional rewrite (or another
    /// conditional rewrite).
    unconditional: bool,
}

#[derive(Debug, Clone, Default)]
struct GitConfigRemotes {
    /// Configured `[remote "<name>"]` entries mapped to `(urls, pushurls)`.
    remotes: BTreeMap<String, (Vec<String>, Vec<String>)>,
    /// Rewrite rules from `[url "<base>"] insteadOf = <prefix>`.
    instead_of: Vec<GitUrlRewrite>,
    /// Rewrite rules from `[url "<base>"] pushInsteadOf = <prefix>`.
    push_instead_of: Vec<GitUrlRewrite>,
    /// L3/L4: Set when a config file, or a file it includes, could not be read/parsed cleanly or
    /// followed (a cycle, more than 10 levels, `hasconfig:`), exceeded `MAX_GIT_CONFIG_BYTES`
    /// (1 MiB cumulative across the config and its includes) or `MAX_GIT_CONFIG_ENTRIES`
    /// (10k remotes, rewrite rules and include paths), or hit the 150ms walk deadline -> fail
    /// closed to 85.
    failed_closed: bool,
}

#[derive(Debug, Clone, Default)]
struct GitGlobalUrlRules {
    instead_of: Vec<GitUrlRewrite>,
    push_instead_of: Vec<GitUrlRewrite>,
    failed_closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteUrlRisk {
    SafeNetwork,
    InsideProjectOrLocal,
    OutsideProject,
}

/// A map for the per-classification caches below: their keys are paths and command words,
/// hashed many times per approval, where the standard hasher's cost showed.
type FastMap<K, V> = HashMap<K, V, foldhash::fast::RandomState>;

/// `(action, rule)` indexes into a matrix's actions and each one's `match_rules`, in order.
type RuleIndexes = Arc<Vec<(usize, usize)>>;

/// Shared per-classification path evaluation budget and symlink/canonicalize/walk memoization cache.
#[derive(Debug, Default)]
struct PathEvalState {
    expanded_brace_paths: usize,
    total_path_evals: usize,
    /// Directory entries a glob segment listed and compared by name, matched or not
    /// ([`MAX_GLOB_DIR_SCAN_ENTRIES`]). Only a matched entry is a path evaluation.
    glob_scan_entries: usize,
    budget_exceeded: bool,
    /// Keyed by the path's bytes (hashing a `Path` walks its components; a path spelled two
    /// ways is looked at twice, with the same answer).
    canon_cache: FastMap<std::ffi::OsString, Option<PathBuf>>,
    is_symlink_cache: FastMap<std::ffi::OsString, bool>,
    tree_walk_cache: HashMap<(PathBuf, bool, bool), TreeWalkOutcome>,
    /// The names a glob segment matched in a directory (`None`: the directory could not be
    /// listed), so a glob the classification judges several times lists its directory once.
    glob_match_cache: HashMap<(PathBuf, String), Option<Arc<Vec<std::ffi::OsString>>>>,
    symlink_walk_cache: HashMap<PathBuf, SymlinkWalkOutcome>,
    git_remotes_cache: HashMap<GitRepoInfo, GitConfigRemotes>,
    /// Keyed by the repo the rules were read for (`includeIf "gitdir:"` depends on its git dir, as
    /// resolved and as written), with the environment and folder they were read for: `env -i`,
    /// `unset` and `cd` change them within one line, so a later command may read other files.
    git_global_url_rules_cache:
        HashMap<GitRepoInfo, (InheritedEnv, Option<PathBuf>, GitGlobalUrlRules)>,
    git_packed_refs_cache: HashMap<PathBuf, Option<Arc<HashSet<String>>>>,
    git_index_check_cache: HashMap<PathBuf, IndexCheckOutcome>,
    /// The rules each path matches ([`path_rules_matched`]).
    path_rules_cache: FastMap<PathRulesKey, RuleIndexes>,
    /// Which roots are managed run or scratch folders ([`MatchContext::managed_root`]).
    managed_root_cache: FastMap<(&'static str, PathBuf, PathBuf), bool>,
    /// Which paths are secret files ([`MatchContext::sensitive_file`]).
    sensitive_cache: FastMap<std::ffi::OsString, bool>,
    /// Each path's canonical spelling, its missing tail kept ([`canonicalize_with_suffix`]).
    canon_suffix_cache: FastMap<std::ffi::OsString, Option<PathBuf>>,
    /// Whether a path escapes a root by a link ([`escapes_root_via_symlink`]).
    escapes_cache: FastMap<[std::ffi::OsString; 3], bool>,
    /// The repository each folder is in ([`resolve_git_repo_lookup_for_dir`]).
    git_repo_cache: FastMap<std::ffi::OsString, GitRepoLookup>,
    /// The rules matched against a whole command, for one matrix ([`whole_bash_rules`]).
    whole_bash_rules: Option<(usize, RuleIndexes)>,
    total_tree_walk_entries: usize,
    /// When the walks of this classification must stop, together: set by the first walk to
    /// `ctx.walk_budget` from then.
    walk_deadline: Option<WalkDeadline>,
}

/// When a classification's walks must stop, together ([`MatchContext::walk_deadline_from_now`]).
#[derive(Debug, Clone)]
struct WalkDeadline {
    at: std::time::Instant,
    /// Test fixtures only ([`MatchContext::with_walk_deadline_after_checks`]): how many more
    /// checks pass before the deadline does, whatever the clock says. Not in shipped builds.
    #[cfg(any(test, feature = "test-fixtures"))]
    checks_left: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

impl WalkDeadline {
    /// A deadline at `at`, read from the clock.
    fn at(at: std::time::Instant) -> Self {
        Self {
            at,
            #[cfg(any(test, feature = "test-fixtures"))]
            checks_left: None,
        }
    }

    /// Whether the deadline has passed. In a shipped build, exactly `now >= at`.
    fn passed(&self) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        if let Some(left) = &self.checks_left {
            use std::sync::atomic::Ordering::SeqCst;
            let mut n = left.load(SeqCst);
            loop {
                let Some(next) = n.checked_sub(1) else {
                    return true;
                };
                match left.compare_exchange_weak(n, next, SeqCst, SeqCst) {
                    Ok(_) => return false,
                    Err(now) => n = now,
                }
            }
        }
        std::time::Instant::now() >= self.at
    }
}

impl PathEvalState {
    /// Starts the counted budget again and keeps every cache.
    fn restart_budget(&mut self) {
        self.expanded_brace_paths = 0;
        self.total_path_evals = 0;
        self.glob_scan_entries = 0;
        self.budget_exceeded = false;
        self.total_tree_walk_entries = 0;
        self.walk_deadline = None;
    }
}

const MAX_TOTAL_EXPANDED_PATHS: usize = 512;
const MAX_TOTAL_PATH_EVALS: usize = 2048;
/// The most directory entries the glob segments of one classification list and compare by name.
/// An entry a segment does not match is never a path Tamma judges, so it is not charged to
/// [`MAX_TOTAL_PATH_EVALS`] (a scratch folder holding thousands of earlier runs' folders must not
/// make `$TMPDIR/sa*.txt`, which matches three files, unreadable); this cap still bounds the
/// listing itself, and a classification that would list more fails closed.
const MAX_GLOB_DIR_SCAN_ENTRIES: usize = 65_536;
const MAX_SYMLINK_WALK_ENTRIES: usize = 512;
// M5: High entry cap so the 150ms time cap is what binds on real `node_modules` trees.
const MAX_TREE_WALK_ENTRIES: usize = 500_000;
const MAX_WALK_DURATION: std::time::Duration = std::time::Duration::from_millis(150);
/// The most a test may give the walks (`MatchContext::with_walk_budget`).
#[cfg(any(test, feature = "test-fixtures"))]
const MAX_TEST_WALK_DURATION: std::time::Duration = std::time::Duration::from_secs(600);
// L4: Hard caps on git config parsing (per file / total remotes + url rules) and packed-refs.
const MAX_GIT_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_GIT_CONFIG_ENTRIES: usize = 10_000;
const MAX_PACKED_REFS_BYTES: u64 = 4 * 1024 * 1024;
/// Round-15 perf bound: paths exceeding POSIX PATH_MAX (4096 bytes) or 128 components fail closed
/// immediately in O(1) before any symlink/canonicalize syscalls.
const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 128;

const UNKNOWN_OUTSIDE_CWD: &str = "/__tamma_outside_unknown__";

/// `dunce` canonicalization: the same as `std::fs::canonicalize` on Unix; on Windows a
/// plain drive or UNC spelling instead of `\\?\`, so it compares with typed paths.
fn canonicalize_if_exists(path: PathBuf) -> PathBuf {
    super::host_disk::canonicalize(&path)
        .unwrap_or_else(|_| tamma_core::paths::simplified(&path).to_path_buf())
}

/// Local matching context (paths, confirmed commands, sandbox state, and facts).
/// Stays strictly local; never serialized to Jev or remote services.
#[derive(Debug, Clone)]
pub struct MatchContext {
    pub run_root: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub scratch_root: Option<PathBuf>,
    /// Canonical folders the turn may read (but never write, delete, or execute from),
    /// such as the run's evidence folder or a worktree run's original checkout.
    pub read_roots: Vec<PathBuf>,
    pub state_root: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    /// The shell session's `$OLDPWD` when the caller knows it: the folder the session's previous
    /// command left with a `cd` it was sure ran. A `cd "$OLDPWD"`, `cd -` or `cd ~-` at the
    /// line's start goes there, and is placed and scope-checked like any `cd` (a folder outside
    /// the run is still outside it). `None`: the folder is unknown, and such a `cd` leaves every
    /// later part's folder unknown.
    pub oldpwd: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    /// The environment the agent's shell inherits ([`InheritedEnv`]); unknown unless the caller
    /// gives it ([`Self::with_inherited_env`]), so every rule that reads it fails closed. The
    /// classifier reads no other.
    pub inherited_env: InheritedEnv,
    pub test_commands: Vec<Vec<String>>,
    pub preview_commands: Vec<Vec<String>>,
    /// Exact loopback `(address / family, port)` targets verified as exclusively owned by this
    /// run (for `net.request.local` / `net.request.local.write`). Never inferred from port alone.
    pub run_listeners: Vec<super::local_hosts::RunListenerTarget>,
    /// Per-target `local.service` classifications keyed by exact `(address / family, port)` so
    /// one segment's tier (e.g. `run` or `project`) can never leak onto another segment's URL.
    pub local_services:
        BTreeMap<super::local_hosts::RunListenerTarget, super::risky_services::LocalServiceClass>,
    /// Optional decision-time DNS resolutions (`lowercase_hostname -> resolved_ips`) used to
    /// upgrade public-looking hostnames that resolve to metadata, LAN, or loopback addresses.
    pub resolved_hosts: BTreeMap<String, Vec<std::net::IpAddr>>,
    /// Closed-code `net_target` metadata populated by the listener probe (never paths/hosts/ports).
    pub net_target: Option<super::risky_services::NetTargetEvent>,
    pub sandbox_verified: bool,
    /// True only when the active OS sandbox actually mounts a per-run private `/tmp` (e.g.
    /// Linux mount-namespace bind of `scratch_root` onto `/tmp`). Defaults to `false`: even
    /// when `sandbox_verified == true`, backends that cannot remap `/tmp` (like macOS
    /// Seatbelt) leave this `false` so literal `/tmp` stays outside the run.
    pub private_tmp_mounted: bool,
    /// Set by the caller after reading the run's git settings: git there starts no external
    /// diff or text conversion program (`diff.external`, `diff.<driver>.command`/`.textconv`,
    /// `GIT_EXTERNAL_DIFF`). Defaults to `false`.
    pub git_no_diff_program: bool,
    /// Set by the caller after reading the run's git settings: git there starts no program
    /// `--no-ext-diff --no-textconv` leave on (a clean filter an attributes file names, an
    /// fsmonitor hook). Defaults to `false`.
    pub git_no_other_program: bool,
    /// The caller read every git setting the run's repository sees (system, global, local,
    /// worktree and the files they include) and none looks like a credential: no
    /// `credential.*` or `*.extraheader` key, no password or token key, and no URL with a user
    /// or password in it ([`crate::matrix::git_config_holds_secret`]). The
    /// `requires_git_config_clean` form guard: `git config --list` prints them all.
    pub git_config_clean: bool,
    /// The run's own commits, as full ids (the run's base and the change under review): a
    /// commit a form may name besides `HEAD` ([`ArgKind::RunCommit`]). Set by the caller.
    pub run_commits: Vec<String>,
    /// The folder the line's first part surely enters with `cd` ([`super::normalize::Flat::sure_cd`]),
    /// set only for the whole-line pass: later parts never run where the line started.
    pub(crate) sure_first_cd: Option<PathBuf>,
    /// The line spells [`super::normalize::PROCESS_PIPE`]'s name itself: no word is taken for a
    /// process substitution's pipe. Set for the whole line.
    pub(crate) pipe_name_spelled: bool,
    /// The line as written runs its parts one after another in this shell: plain commands, no
    /// group, subshell, loop, condition or background. The parts are read from a flattened line
    /// that no longer shows these, so whether `unset NAME` reaches a later part
    /// ([`shell_unset_names`]) is told from the line as written. Set for the whole line.
    pub(crate) line_runs_in_one_shell: bool,
    pub facts: FactSet,
    pub log_fallbacks: bool,
    /// The project's approved, warned and blocked hosts and this computer's secret HMACs, for
    /// the curl/wget secret scan.
    pub net: crate::netscan::NetPolicy,
    /// Symlink/hardlink paths created in earlier segments of the same compound command.
    created_links: Vec<PathBuf>,
    /// Set when an earlier segment in the same compound command assigned to `PWD`, `OLDPWD`, or `CDPATH`.
    pwd_tainted: bool,
    /// Set when an earlier segment in the same compound command set `npm_config_global` (or
    /// `npm_config_location=global`), so a later `npm i x` installs for the whole computer.
    npm_global_env: bool,
    /// Set when an earlier `cd`/`pushd`/`popd` segment could not be resolved identically to the
    /// shell (e.g. `cd -P`, `cd sym/..`, `popd`, `cd -`, or escaped target), so relative Unix
    /// socket paths fail closed at level 101 instead of relying on a mismatched `cwd`.
    cwd_untrusted: bool,
    /// Set when an earlier segment in the same compound command assigned to `HOME`.
    home_tainted: bool,
    /// Set when an earlier segment in the same compound command assigned to `GIT_DIR` or
    /// `GIT_COMMON_DIR`: the repo, and so the remotes, a later git uses aren't known.
    git_dirs_tainted: bool,
    /// Per-classification path-expansion budget and `canonicalize`/`symlink_metadata` cache.
    eval_state: Arc<Mutex<PathEvalState>>,
    /// Pre-canonicalization `run_root` spelling passed to [`Self::for_run`], preserved so
    /// `path_is_inside_state_root` and `classify_unix_socket` reject symlink aliases and `..`
    /// components that canonicalization would otherwise erase.
    raw_run_root: Option<PathBuf>,
    /// Pre-canonicalization `cwd` spelling passed to [`Self::with_cwd`] (for `includeIf "gitdir:"`
    /// matching against symlinked working directories).
    raw_cwd: Option<PathBuf>,
    /// Pre-canonicalization `scratch_root` spelling passed to [`Self::with_scratch_root`].
    raw_scratch_root: Option<PathBuf>,
    /// Pre-canonicalization `read_roots` spellings passed to [`Self::with_read_roots`].
    raw_read_roots: Vec<PathBuf>,
    #[cfg(test)]
    bundled_cli: Option<tamma_git::secret_hook::BundledCli>,
    /// Entry cap for the recursive tree walk (defaults to `MAX_TREE_WALK_ENTRIES`).
    tree_walk_entry_cap: usize,
    /// How long one classification's walks may take together (defaults to `MAX_WALK_DURATION`).
    /// Test builds only: a shipped build always uses `MAX_WALK_DURATION`.
    #[cfg(any(test, feature = "test-fixtures"))]
    walk_budget: std::time::Duration,
    /// Test fixtures only: the walk deadline passes after this many checks of it
    /// ([`Self::with_walk_deadline_after_checks`]).
    #[cfg(any(test, feature = "test-fixtures"))]
    walk_deadline_checks: Option<usize>,
    /// Optional tighter walk cap for latency-bounded paths (e.g. held tool-call rules gate).
    /// Can only shorten the walk budget; never exceeds `MAX_WALK_DURATION`.
    walk_cap: Option<std::time::Duration>,
    /// The first check that stopped at its walk deadline ([`OutOfTime`]). Shared by every clone,
    /// so it outlives each classification's fresh [`PathEvalState`]: build one context per
    /// request to read it for that request.
    out_of_time: Arc<std::sync::OnceLock<OutOfTime>>,
}

/// A check that stopped at the walk deadline before it finished. Its answer then fails closed
/// (a walk reads as escaping, a git file as unreadable, the index as holding a secret), so
/// a call a quiet machine allows can be refused on a busy one. [`MatchContext::out_of_time`]
/// tells the caller the refusal is about time, not the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutOfTime {
    /// The walk for links that leave the folder (reading a directory).
    LinkWalk,
    /// The walk of a folder's files (secret files, ignored files).
    FolderWalk,
    /// The repository's `packed-refs`.
    GitRefsRead,
    /// The repository's or the person's git settings.
    GitConfigRead,
    /// The scan of the git index for secret files.
    GitIndexCheck,
}

impl OutOfTime {
    /// A short name for the check, for messages and audit rows.
    pub fn name(self) -> &'static str {
        match self {
            Self::LinkWalk => "link walk",
            Self::FolderWalk => "folder walk",
            Self::GitRefsRead => "git refs read",
            Self::GitConfigRead => "git config read",
            Self::GitIndexCheck => "git index check",
        }
    }
}

impl Default for MatchContext {
    fn default() -> Self {
        Self {
            run_root: None,
            project_root: None,
            scratch_root: None,
            read_roots: Vec::new(),
            state_root: None,
            cwd: None,
            oldpwd: None,
            home_dir: default_home_dir().map(canonicalize_if_exists),
            xdg_config_home: default_xdg_config_home().map(canonicalize_if_exists),
            inherited_env: InheritedEnv::unknown(),
            test_commands: Vec::new(),
            preview_commands: Vec::new(),
            run_listeners: Vec::new(),
            local_services: BTreeMap::new(),
            resolved_hosts: BTreeMap::new(),
            net_target: None,
            sandbox_verified: false,
            private_tmp_mounted: false,
            git_no_diff_program: false,
            git_no_other_program: false,
            git_config_clean: false,
            run_commits: Vec::new(),
            sure_first_cd: None,
            pipe_name_spelled: false,
            line_runs_in_one_shell: false,
            facts: FactSet::new(),
            log_fallbacks: true,
            net: crate::netscan::NetPolicy::default(),
            created_links: Vec::new(),
            pwd_tainted: false,
            npm_global_env: false,
            cwd_untrusted: false,
            home_tainted: false,
            git_dirs_tainted: false,
            eval_state: Arc::new(Mutex::new(PathEvalState::default())),
            raw_run_root: None,
            raw_cwd: None,
            raw_scratch_root: None,
            raw_read_roots: Vec::new(),
            #[cfg(test)]
            bundled_cli: None,
            tree_walk_entry_cap: MAX_TREE_WALK_ENTRIES,
            #[cfg(any(test, feature = "test-fixtures"))]
            walk_budget: MAX_WALK_DURATION,
            #[cfg(any(test, feature = "test-fixtures"))]
            walk_deadline_checks: None,
            walk_cap: None,
            out_of_time: Arc::new(std::sync::OnceLock::new()),
        }
    }
}

impl MatchContext {
    pub fn for_run(run_root: impl Into<PathBuf>) -> Self {
        let raw = run_root.into();
        let root = canonicalize_if_exists(raw.clone());
        Self {
            cwd: Some(root.clone()),
            project_root: Some(root.clone()),
            run_root: Some(root),
            raw_run_root: Some(raw),
            ..Self::default()
        }
    }

    pub fn with_project_root(mut self, project_root: impl Into<PathBuf>) -> Self {
        self.project_root = Some(canonicalize_if_exists(project_root.into()));
        self
    }

    pub fn with_scratch_root(mut self, scratch_root: impl Into<PathBuf>) -> Self {
        let raw = scratch_root.into();
        self.raw_scratch_root = Some(raw.clone());
        self.scratch_root = Some(canonicalize_if_exists(raw));
        self
    }

    pub fn with_read_roots(mut self, read_roots: impl IntoIterator<Item = PathBuf>) -> Self {
        let raw: Vec<PathBuf> = read_roots.into_iter().collect();
        self.raw_read_roots = raw.clone();
        self.read_roots = raw.into_iter().map(canonicalize_if_exists).collect();
        self
    }

    pub fn with_state_root(mut self, state_root: impl Into<PathBuf>) -> Self {
        self.state_root = Some(canonicalize_if_exists(state_root.into()));
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        let raw = cwd.into();
        self.raw_cwd = Some(raw.clone());
        self.cwd = Some(canonicalize_if_exists(raw));
        self
    }

    /// The environment the agent's shell inherits ([`Self::inherited_env`]).
    pub fn with_inherited_env(mut self, env: InheritedEnv) -> Self {
        self.inherited_env = env;
        self
    }

    /// The shell session's known `$OLDPWD` ([`Self::oldpwd`]). Only an absolute folder is kept.
    pub fn with_oldpwd(mut self, oldpwd: Option<impl Into<PathBuf>>) -> Self {
        self.oldpwd = oldpwd
            .map(Into::into)
            .filter(|p| p.is_absolute())
            .map(canonicalize_if_exists);
        self
    }

    pub fn with_home_dir(mut self, home: impl Into<PathBuf>) -> Self {
        self.home_dir = Some(canonicalize_if_exists(home.into()));
        // Clear inherited ambient `XDG_CONFIG_HOME` when callers pin an explicit home directory
        // (call `with_xdg_config_home` afterwards to set a custom XDG config dir).
        self.xdg_config_home = None;
        self
    }

    #[doc(hidden)]
    pub fn with_tree_walk_entry_cap(mut self, cap: usize) -> Self {
        self.tree_walk_entry_cap = cap;
        self
    }

    /// Tests that check what a walk finds, not how fast it is, give it more time than the
    /// 150 ms a classification gets, so a slow test machine does not change the answer. Not in
    /// shipped builds (the `test-fixtures` feature), where the deadline is always 150 ms.
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub fn with_walk_budget(mut self, budget: std::time::Duration) -> Self {
        self.walk_budget = budget.min(MAX_TEST_WALK_DURATION);
        self
    }

    /// Tests that reach a check's time-out inside its loop: each classification's walk
    /// deadline passes after `checks` checks of it, whatever the clock says, so a test picks
    /// which check stops. Not in shipped builds (the `test-fixtures` feature).
    #[cfg(any(test, feature = "test-fixtures"))]
    #[doc(hidden)]
    pub fn with_walk_deadline_after_checks(mut self, checks: usize) -> Self {
        self.walk_deadline_checks = Some(checks);
        self
    }

    /// Tightens the recursive walk deadline for latency-bounded paths (e.g. the 100 ms
    /// held-call rules gate). Can only shorten the budget; never exceeds `MAX_WALK_DURATION`.
    pub fn with_walk_cap(mut self, cap: std::time::Duration) -> Self {
        self.walk_cap = Some(cap.min(MAX_WALK_DURATION));
        self
    }

    /// The deadline for walks that start now.
    #[cfg(any(test, feature = "test-fixtures"))]
    fn walk_deadline_from_now(&self) -> WalkDeadline {
        let now = std::time::Instant::now();
        let budget = match self.walk_cap {
            Some(cap) => self.walk_budget.min(cap),
            None => self.walk_budget,
        };
        let mut deadline = WalkDeadline::at(
            now.checked_add(budget)
                .unwrap_or_else(|| now + MAX_WALK_DURATION),
        );
        deadline.checks_left = self
            .walk_deadline_checks
            .map(|n| Arc::new(std::sync::atomic::AtomicUsize::new(n)));
        deadline
    }

    /// The deadline for walks that start now.
    #[cfg(not(any(test, feature = "test-fixtures")))]
    fn walk_deadline_from_now(&self) -> WalkDeadline {
        let budget = self
            .walk_cap
            .map_or(MAX_WALK_DURATION, |cap| cap.min(MAX_WALK_DURATION));
        WalkDeadline::at(std::time::Instant::now() + budget)
    }

    /// Returns a fresh working clone with canonicalized existing roots and a clean per-call cache/budget.
    fn prepare_for_classification(&self) -> Self {
        let mut c = self.clone();
        if c.raw_run_root.is_none() {
            c.raw_run_root = c.run_root.clone();
        }
        if c.raw_cwd.is_none() {
            c.raw_cwd = c.cwd.clone();
        }
        if c.raw_scratch_root.is_none() {
            c.raw_scratch_root = c.scratch_root.clone();
        }
        if c.raw_read_roots.is_empty() && !c.read_roots.is_empty() {
            c.raw_read_roots = c.read_roots.clone();
        }
        c.run_root = c.run_root.map(canonicalize_if_exists);
        c.project_root = c.project_root.map(canonicalize_if_exists);
        c.scratch_root = c.scratch_root.map(canonicalize_if_exists);
        c.read_roots = c
            .read_roots
            .into_iter()
            .map(canonicalize_if_exists)
            .collect();
        c.state_root = c.state_root.map(canonicalize_if_exists);
        c.cwd = c.cwd.map(canonicalize_if_exists);
        c.home_dir = c.home_dir.map(canonicalize_if_exists);
        c.xdg_config_home = c.xdg_config_home.map(canonicalize_if_exists);
        c.eval_state = Arc::new(Mutex::new(PathEvalState::default()));
        c
    }

    /// The first check of this context's classifications that stopped at its walk deadline, if
    /// any. A context built for one request answers for that request.
    pub fn out_of_time(&self) -> Option<OutOfTime> {
        self.out_of_time.get().copied()
    }

    /// This context, recording the checks that stop at their deadline where `other` does, so
    /// a caller that classifies one request on several contexts reads them all from one.
    #[must_use]
    pub fn sharing_out_of_time_with(mut self, other: &MatchContext) -> Self {
        self.out_of_time = Arc::clone(&other.out_of_time);
        self
    }

    /// Records that `check` stopped at the walk deadline (the first such check is kept).
    fn note_out_of_time(&self, check: OutOfTime) {
        let _ = self.out_of_time.set(check);
    }

    /// Whether `deadline` has passed, recording `check` as stopped by it when it has. Call it
    /// only where the check stops because the deadline passed.
    #[must_use]
    fn note_if_past(&self, deadline: &WalkDeadline, check: OutOfTime) -> bool {
        let past = deadline.passed();
        if past {
            self.note_out_of_time(check);
        }
        past
    }

    fn is_path_budget_exceeded(&self) -> bool {
        self.eval_state
            .lock()
            .map(|s| s.budget_exceeded)
            .unwrap_or(false)
    }

    fn charge_path_budget(&self, expanded_count: usize, is_brace_expanded: bool) -> bool {
        if let Ok(mut s) = self.eval_state.lock() {
            if s.budget_exceeded {
                return true;
            }
            s.total_path_evals = s.total_path_evals.saturating_add(expanded_count);
            if is_brace_expanded {
                s.expanded_brace_paths = s.expanded_brace_paths.saturating_add(expanded_count);
            }
            if s.expanded_brace_paths > MAX_TOTAL_EXPANDED_PATHS
                || s.total_path_evals > MAX_TOTAL_PATH_EVALS
            {
                s.budget_exceeded = true;
                return true;
            }
        }
        false
    }

    /// Charges one directory entry a glob segment listed, matched or not, to
    /// [`MAX_GLOB_DIR_SCAN_ENTRIES`]. Returns `true` (and marks the budget exceeded) when the
    /// classification has listed more than that.
    fn charge_glob_scan(&self) -> bool {
        if let Ok(mut s) = self.eval_state.lock() {
            if s.budget_exceeded {
                return true;
            }
            s.glob_scan_entries = s.glob_scan_entries.saturating_add(1);
            if s.glob_scan_entries > MAX_GLOB_DIR_SCAN_ENTRIES {
                s.budget_exceeded = true;
                return true;
            }
        }
        false
    }

    fn cached_canonicalize(&self, path: &Path) -> Option<PathBuf> {
        if let Ok(s) = self.eval_state.lock() {
            if let Some(hit) = s.canon_cache.get(path.as_os_str()) {
                return hit.clone();
            }
        }
        // A path that is not there (or can't be: a part is a file, a name is too long) has no
        // canonical spelling: one `lstat` tells, where resolving it looks at each part.
        let missing = matches!(
            super::host_disk::symlink_metadata(path),
            Err(e) if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::InvalidFilename
            )
        );
        let res = if missing {
            None
        } else {
            super::host_disk::canonicalize(path).ok()
        };
        if let Ok(mut s) = self.eval_state.lock() {
            s.canon_cache
                .insert(path.as_os_str().to_os_string(), res.clone());
        }
        res
    }

    /// Whether `root` is a managed run (or scratch) folder strictly inside `state_root`, looked
    /// at once per classification: every path a line reads asks it.
    fn managed_root(
        &self,
        kind: &'static str,
        root: &Path,
        state_root: &Path,
        check: impl FnOnce() -> bool,
    ) -> bool {
        let key = (kind, root.to_path_buf(), state_root.to_path_buf());
        if let Some(hit) = self
            .eval_state
            .lock()
            .ok()
            .and_then(|s| s.managed_root_cache.get(&key).copied())
        {
            return hit;
        }
        let managed = check();
        if let Ok(mut s) = self.eval_state.lock() {
            s.managed_root_cache.insert(key, managed);
        }
        managed
    }

    /// [`is_sensitive_file_path`], once per classification for each path.
    fn sensitive_file(&self, path: &Path) -> bool {
        if let Some(hit) = self
            .eval_state
            .lock()
            .ok()
            .and_then(|s| s.sensitive_cache.get(path.as_os_str()).copied())
        {
            return hit;
        }
        let sensitive = is_sensitive_file_path(path);
        if let Ok(mut s) = self.eval_state.lock() {
            s.sensitive_cache
                .insert(path.as_os_str().to_os_string(), sensitive);
        }
        sensitive
    }

    fn cached_is_symlink(&self, path: &Path) -> bool {
        if let Ok(s) = self.eval_state.lock() {
            if let Some(&hit) = s.is_symlink_cache.get(path.as_os_str()) {
                return hit;
            }
        }
        let is_link =
            super::host_disk::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
        if let Ok(mut s) = self.eval_state.lock() {
            s.is_symlink_cache
                .insert(path.as_os_str().to_os_string(), is_link);
        }
        is_link
    }

    pub fn with_test_commands(mut self, commands: Vec<Vec<String>>) -> Self {
        self.test_commands = commands;
        self
    }

    pub fn with_preview_commands(mut self, commands: Vec<Vec<String>>) -> Self {
        self.preview_commands = commands;
        self
    }

    pub fn with_xdg_config_home(mut self, dir: impl Into<PathBuf>) -> Self {
        self.xdg_config_home = Some(canonicalize_if_exists(dir.into()));
        self
    }

    pub fn with_net_target(mut self, net_target: super::risky_services::NetTargetEvent) -> Self {
        self.net_target = Some(net_target);
        self
    }

    pub fn with_run_listeners(
        mut self,
        listeners: impl IntoIterator<Item = super::local_hosts::RunListenerTarget>,
    ) -> Self {
        self.run_listeners = listeners.into_iter().collect();
        self
    }

    pub fn with_local_service_targets(
        mut self,
        entries: impl IntoIterator<
            Item = (
                super::local_hosts::RunListenerTarget,
                super::risky_services::LocalServiceClass,
            ),
        >,
    ) -> Self {
        self.local_services = entries.into_iter().collect();
        self
    }

    pub fn with_resolved_host(
        mut self,
        host: impl AsRef<str>,
        ips: impl IntoIterator<Item = std::net::IpAddr>,
    ) -> Self {
        let key = host
            .as_ref()
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let entry = self.resolved_hosts.entry(key).or_default();
        for ip in ips {
            if !entry.contains(&ip) {
                entry.push(ip);
            }
        }
        self
    }

    pub(crate) fn url_matches_run_listener(&self, u: &super::local_hosts::ParsedUrlTarget) -> bool {
        self.run_listeners.iter().any(|t| t.matches_url(u))
    }
    /// The run's own commits as full ids ([`Self::run_commits`]).
    pub fn with_run_commits(mut self, commits: Vec<String>) -> Self {
        self.run_commits = commits;
        self
    }

    pub fn with_sandbox_verified(mut self, verified: bool) -> Self {
        self.sandbox_verified = verified;
        self
    }

    /// What the caller found in the run's git settings: no external diff or text conversion
    /// program, and no other program a read may start (the `requires_no_diff_program` form guard).
    pub fn with_git_programs_off(mut self, no_diff: bool, no_other: bool) -> Self {
        self.git_no_diff_program = no_diff;
        self.git_no_other_program = no_other;
        self
    }

    /// Whether every git setting the run's repository sees is free of credentials (the
    /// `requires_git_config_clean` form guard).
    pub fn with_git_config_clean(mut self, clean: bool) -> Self {
        self.git_config_clean = clean;
        self
    }

    pub fn with_net(mut self, net: crate::netscan::NetPolicy) -> Self {
        self.net = net;
        self
    }

    pub fn with_private_tmp_mounted(mut self, mounted: bool) -> Self {
        self.private_tmp_mounted = mounted;
        self
    }

    pub fn with_fact(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.facts.set(key, value);
        self
    }

    pub fn with_fact_bool(mut self, key: impl Into<String>, value: bool) -> Self {
        self.facts.set(key, if value { "true" } else { "false" });
        self
    }

    pub fn with_facts(mut self, facts: FactSet) -> Self {
        self.facts = facts;
        self
    }

    pub fn with_log_fallbacks(mut self, log: bool) -> Self {
        self.log_fallbacks = log;
        self
    }
}

fn default_home_dir() -> Option<PathBuf> {
    super::host_disk::var_os("HOME")
        .or_else(|| super::host_disk::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn default_xdg_config_home() -> Option<PathBuf> {
    super::host_disk::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Concrete call input to the local v2 matcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCall {
    Bash { command: String },
    Read { path: String },
    Edit { path: String },
    WebFetch { url: String, has_body: bool },
    WebSearch,
    Mcp { tool_name: String },
    Stage { name: String },
    Rpc { method: String },
    Agent { token: String },
    Doc { doc_type: String },
    Tool { name: String },
    ActionId { id: String },
}

impl ToolCall {
    pub fn tool_kind(&self) -> ToolKind {
        match self {
            Self::Bash { .. } => ToolKind::Shell,
            Self::Read { .. } => ToolKind::Read,
            Self::Edit { .. } => ToolKind::Edit,
            Self::WebFetch { .. } | Self::WebSearch => ToolKind::Web,
            Self::Mcp { .. } => ToolKind::ExternalTool,
            Self::Stage { .. }
            | Self::Rpc { .. }
            | Self::Agent { .. }
            | Self::Doc { .. }
            | Self::Tool { .. }
            | Self::ActionId { .. } => ToolKind::Other,
        }
    }
}

/// Result of classifying one call or compound step against the v2 matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub action_id: String,
    pub about: String,
    pub level: u8,
    pub shipped_level: u8,
    pub level_source: LevelSource,
    pub category: ActionCategory,
    pub scope: ActionScope,
    pub undo: ActionUndo,
    pub affects: ActionAffects,
    pub cost: ActionCost,
    pub traits: BTreeSet<ActionTrait>,
    pub matched_by: MatchedBy,
    pub facts_unknown: u16,
    pub parts: u16,
    pub elevated: bool,
    pub opaque_wrapper: bool,
    pub matched_form_id: Option<String>,
    pub command_shape: Option<CommandShape>,
    pub fallback_hit: Option<FallbackHit>,
    /// One entry per part of a shell command (empty for other tools): what each part is and why.
    pub part_decisions: Vec<PartDecision>,
    /// Closed-code network target metadata for `curl`/`wget` requests (design §7).
    pub net_target: Option<super::risky_services::NetTargetEvent>,
    /// What the curl/wget secret scan found, as closed codes and counts (`None` for any other
    /// program).
    pub net: Option<crate::netscan::NetFacts>,
    /// Every matrix action ID observed across all expanded targets/destinations (e.g. multi-target
    /// `tee`/`cp`/`mv`/`sed -i`, brace/glob edit paths, redirects, or multi-call steps), so
    /// allowlist membership can verify every target rather than only the highest-level winner.
    pub target_action_ids: Vec<String>,
    /// True when any target list was truncated (e.g. brace overflow, path-budget exhaustion, or
    /// `redirect_parts` > 8 targets / unquotable target), so allowlist membership fails closed.
    pub target_actions_truncated: bool,
}

/// Stable code for a shell part whose program, or program and subcommand, the command map does
/// not know. The part fails closed: it asks at every dial value and counts as a failure.
pub const ACTION_MISSING: &str = "ACTION.MISSING";

/// The action a classification fails closed as when it can't name the call: a check that
/// stopped (out of time, over its budget) or a call no rule knows. It asks at every dial value.
pub const UNKNOWN_ACTION: &str = "unknown";

/// The action id for a shell structure that cannot be reduced to known parts.
pub const SHELL_OPAQUE: &str = "shell.opaque";

/// The action id for a shell command no shell accepts. Its part keeps the parse error.
pub const SHELL_INVALID: &str = "shell.invalid";

/// The action id for valid shell past what one decision reads (size, nesting, commands, paths).
pub const SHELL_OVERSIZE: &str = "shell.oversize";

/// A shell command whose parts are not read, named for why: [`SHELL_INVALID`] (with the parse
/// error), [`SHELL_OVERSIZE`] (with the limit) or [`SHELL_OPAQUE`]. One part, `command`, records
/// `reason`. Every one is 101: it never runs without a person. Only a matrix without the
/// action (a test's own matrix) gives `unknown`, still with the reason.
fn unreadable(
    matrix: &ActionMatrix,
    resolver: &dyn LevelResolver,
    action_id: &str,
    command: &str,
    reason: String,
) -> Classification {
    unreadable_opaque(matrix, resolver, action_id, command, reason, None)
}

/// [`unreadable`] for a `shell.opaque` command, with why ([`OpaqueCause`]) and, for a whole
/// command, the text a judge in this process may read (a part's text is set where the part is
/// recorded, in [`part_decision`]).
fn unreadable_opaque(
    matrix: &ActionMatrix,
    resolver: &dyn LevelResolver,
    action_id: &str,
    command: &str,
    reason: String,
    opaque: Option<(OpaqueCause, Option<&str>)>,
) -> Classification {
    let mut cls = match matrix.action_by_id(action_id) {
        Some(act) => build_classification(
            matrix,
            act,
            resolver,
            MatchedBy::Fallback,
            0,
            1,
            false,
            action_id == SHELL_OPAQUE,
        ),
        None => unknown_classification(1),
    };
    cls.part_decisions = vec![PartDecision {
        command: command.to_owned(),
        subcommand: None,
        action_id: cls.action_id.clone(),
        level: cls.level,
        reason,
        raised_by: None,
        net: None,
        options: Vec::new(),
        arg_kinds: Vec::new(),
        opaque_cause: opaque.map(|(cause, _)| cause),
        text: opaque.and_then(|(_, text)| text).map(str::to_owned),
        prefixed: false,
        positionals: Vec::new(),
        inline_code: false,
    }];
    cls
}

/// [`unreadable`] for a limit the matcher itself reached while reading a part.
fn oversize(matrix: &ActionMatrix, resolver: &dyn LevelResolver, what: &str) -> Classification {
    let mut cls = unreadable(
        matrix,
        resolver,
        SHELL_OVERSIZE,
        "<size>",
        format!("limit: {what}"),
    );
    cls.target_actions_truncated = true;
    cls
}

/// One part of a shell command, as recorded with the decision. It names only the program and
/// subcommand (from [`CommandShape`]): no arguments, paths, hosts or URLs. Its `Debug` leaves
/// out `text`, so a part, or anything holding one, can be logged.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PartDecision {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subcommand: Option<String>,
    pub action_id: String,
    pub level: u8,
    /// How the part got its action: `map` (a command-map entry), `rule` (a matrix rule),
    /// `ACTION.MISSING`, `shell.opaque`, or `map.<rejection>` (a known program whose options or
    /// arguments no entry lists, e.g. `map.unlisted_option`).
    pub reason: String,
    /// What raised the part above its program's usual action, when something did: `outside`,
    /// `remote`, `network`, `elevated`, `protected_path`, `write_then_read`, `secret` (the
    /// curl/wget scan flagged what it sends), `caller_info` (a warned or blocked site).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_by: Option<String>,
    /// For `curl`/`wget`: what the secret scan found (closed codes and counts; never a host,
    /// URL, value, header name or HMAC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net: Option<crate::netscan::NetFacts>,
    /// The part's option names as its [`CommandShape`] reads them (no values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// The kind of each argument in order, as its [`CommandShape`] reads it: `option`,
    /// `positional` or `double_dash` (never a value). The shape key writes each as a word
    /// (`<option>`), beside the option names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arg_kinds: Vec<String>,
    /// For a `shell.opaque` part: why the reader left it to a person (a closed code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_cause: Option<OpaqueCause>,
    /// The part's own command text, for a judge in this process. Never serialized: it may hold
    /// a value, path or URL, which nothing recorded or sent may.
    #[serde(skip)]
    pub text: Option<String>,
    /// A variable, wrapper or folder change stood in front of the program (`FOO=1 ls`,
    /// `env PATH=/tmp ls`, `nohup ls`, `sudo ls`, `env -C dir ls`). Its value is not in the shape
    /// and can change what runs, so such a part is never remembered
    /// ([`crate::approval_memory::shape_key`]). Never serialized, so events stay as they were.
    #[serde(skip)]
    pub prefixed: bool,
    /// The part's positional words as written (after the program and subcommand; an option's
    /// value counts too). Values, so kept in memory only for the remembered-decision guard,
    /// which refuses a wildcard, `.`, `..` or a folder ([`crate::approval_memory`]); never
    /// serialized.
    #[serde(skip)]
    pub positionals: Vec<String>,
    /// The part runs code given inline or on stdin, not from a file: a command-map `*.eval`
    /// form (`node -e`, `node -p`, `python3 -c`, `perl -e`) or `*.stdin` form
    /// (`echo … | python3 -`, `… | node`). The code is a value the shape can't see, so such a
    /// part is never remembered ([`crate::approval_memory::shape_key`]). Never serialized.
    #[serde(skip)]
    pub inline_code: bool,
}

impl std::fmt::Debug for PartDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            command,
            subcommand,
            action_id,
            level,
            reason,
            raised_by,
            net,
            options,
            arg_kinds,
            opaque_cause,
            text,
            prefixed,
            positionals,
            inline_code,
        } = self;
        f.debug_struct("PartDecision")
            .field("command", command)
            .field("subcommand", subcommand)
            .field("action_id", action_id)
            .field("level", level)
            .field("reason", reason)
            .field("raised_by", raised_by)
            .field("net", net)
            .field("options", options)
            .field("arg_kinds", arg_kinds)
            .field("opaque_cause", opaque_cause)
            .field("has_text", &text.is_some())
            .field("prefixed", prefixed)
            // Values: only how many.
            .field("positionals", &positionals.len())
            .field("inline_code", inline_code)
            .finish()
    }
}

/// Why a part is `shell.opaque`, for a judge to route on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpaqueCause {
    /// Valid shell in a shape the reader does not model (`unread: …`, a grammar the map
    /// refuses, `eval`, `xargs`, a remote or container shell, a script it does not open).
    UnmodeledShape,
    /// Arithmetic, a subscript or a `${…@…}` transform over a value not known here.
    DynamicEvaluation,
    /// A value not known here picks the program, a subcommand, an option or code.
    UnknownValuePicks,
}

/// The normalised shape of a request, one key both the approval request and a remembered
/// decision read: per shell part its program, subcommand, option names (sorted, once each;
/// a count flag such as `-3` as `-<n>`), the kinds of its arguments (sorted) and its action
/// id, parts joined with ` | `; a request with no shell parts is its action id. Names and
/// kinds only: never a value, path or URL.
pub fn shape_key(action_id: &str, parts: &[PartDecision]) -> String {
    if parts.is_empty() {
        return action_id.to_owned();
    }
    parts
        .iter()
        .map(|p| {
            let mut words = vec![p.command.clone()];
            words.extend(p.subcommand.clone());
            // A count flag (`head -3`) is a value: every count is one shape.
            let options: BTreeSet<&str> = p
                .options
                .iter()
                .map(|o| {
                    let count = o.len() > 1 && o[1..].bytes().all(|b| b.is_ascii_digit());
                    if o.starts_with('-') && count {
                        "-<n>"
                    } else {
                        o.as_str()
                    }
                })
                .collect();
            words.extend(options.into_iter().map(str::to_owned));
            // The kinds as a sorted multiset, so option order makes no other shape.
            let mut kinds: Vec<&String> = p.arg_kinds.iter().collect();
            kinds.sort();
            words.extend(kinds.into_iter().map(|k| format!("<{k}>")));
            format!("{}={}", words.join(" "), p.action_id)
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

impl Classification {
    /// Whether any part is [`ACTION_MISSING`].
    pub fn action_missing(&self) -> bool {
        self.part_decisions
            .iter()
            .any(|p| p.reason == ACTION_MISSING)
    }
}

/// Headless shell classification result for the server-side test-loop publish gate and
/// single-command Settings inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCheckResult {
    pub classification: Classification,
    pub matched_form_id: Option<String>,
    pub command_shape: Option<CommandShape>,
}

/// Headless entry point: classifies one shell command against `matrix` and `map` and returns
/// the classification, matched form ID (if any), and secret-safe [`CommandShape`] (when unmatched
/// or raised).
pub fn check_shell_command(
    matrix: &ActionMatrix,
    map: &CommandMap,
    ctx: &MatchContext,
    command: &str,
) -> ShellCheckResult {
    let cls = classify_call_with_map(
        matrix,
        ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        map,
        &ShippedLevels,
    );
    let matched_form_id = cls.matched_form_id.clone();
    let command_shape = cls.command_shape.clone();
    ShellCheckResult {
        classification: cls,
        matched_form_id,
        command_shape,
    }
}

/// Classifies one tool call against `matrix` using [`ShippedLevels`] and an empty fail-closed
/// [`CommandMap`] (every shell command scores `>= 85`).
pub fn classify_call(matrix: &ActionMatrix, ctx: &MatchContext, call: &ToolCall) -> Classification {
    classify_call_with_map(matrix, ctx, call, CommandMap::empty_ref(), &ShippedLevels)
}

/// Classifies one tool call against `matrix` using a pluggable [`LevelResolver`] and an empty
/// fail-closed [`CommandMap`].
pub fn classify_call_with(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
    resolver: &dyn LevelResolver,
) -> Classification {
    classify_call_with_map(matrix, ctx, call, CommandMap::empty_ref(), resolver)
}

/// Primary narrow classification entry point: classifies one tool call against `matrix` and a
/// pre-validated [`CommandMap`], guarded with `catch_unwind` so no parser bug can ever panic the
/// daemon (any unexpected panic fails closed to `unknown` 101).
pub fn classify_call_with_map(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
) -> Classification {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        classify_call_with_inner(matrix, ctx, call, map, resolver)
    }))
    .unwrap_or_else(|_| unknown_classification(1))
}

/// The command as Windows reads its backslashes, when that differs from a POSIX shell's
/// reading. Always `None` off Windows, where `\` is never a path separator.
fn windows_literal_reading(command: &str) -> Option<String> {
    if cfg!(windows) {
        tamma_core::win_path::literal_backslash_reading(command)
    } else {
        None
    }
}

fn classify_call_with_inner(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    call: &ToolCall,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
) -> Classification {
    let eval_ctx = ctx.prepare_for_classification();
    let ctx = &eval_ctx;
    let mut result = match call {
        ToolCall::Bash { command } => {
            let cls = classify_bash(matrix, ctx, command, map, resolver);
            // Windows: Git Bash drops an unquoted `\` that cmd, PowerShell and native
            // programs keep (`C:\x` is `C:x` to one, `C:\x` to the others). Tamma can't tell
            // which shell runs the command, so both readings are classified and the stricter
            // one stands.
            match windows_literal_reading(command) {
                Some(literal) => {
                    let other_ctx = ctx.prepare_for_classification();
                    let other = classify_bash(matrix, &other_ctx, &literal, map, resolver);
                    // At the same level a locked action (Tamma's own state) outranks one a
                    // person may unlock.
                    let locked = |c: &Classification| {
                        matrix.action_by_id(&c.action_id).is_some_and(|a| a.locked)
                    };
                    if (other.level, locked(&other)) > (cls.level, locked(&cls)) {
                        other
                    } else {
                        cls
                    }
                }
                None => cls,
            }
        }
        ToolCall::Read { path } => classify_read(matrix, ctx, path, resolver),
        ToolCall::Edit { path } => classify_edit(matrix, ctx, path, resolver),
        ToolCall::WebFetch { url, has_body } => {
            classify_webfetch(matrix, ctx, url, *has_body, resolver)
        }
        ToolCall::WebSearch => classify_exact_rule(
            matrix,
            ctx,
            "WebSearch",
            ToolKind::Web,
            "WebFetch",
            resolver,
        ),
        ToolCall::Mcp { tool_name } => classify_mcp(matrix, ctx, tool_name, resolver),
        ToolCall::Stage { name } => classify_typed_rule(
            matrix,
            ctx,
            &format!("stage({name})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Rpc { method } => classify_typed_rule(
            matrix,
            ctx,
            &format!("rpc({method})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Agent { token } => classify_typed_rule(
            matrix,
            ctx,
            &format!("agent({token})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Doc { doc_type } => classify_typed_rule(
            matrix,
            ctx,
            &format!("doc({doc_type})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::Tool { name } => classify_typed_rule(
            matrix,
            ctx,
            &format!("tool({name})"),
            ToolKind::Other,
            resolver,
        ),
        ToolCall::ActionId { id } => classify_action_id(matrix, id, resolver),
    };

    if is_r3_fallback_action(&result.action_id) && result.fallback_hit.is_none() {
        result.fallback_hit = Some(FallbackHit {
            action_id: result.action_id.clone(),
            level: result.level,
            tool_kind: call.tool_kind(),
            matched_by: result.matched_by,
            scope: result.scope,
            elevated: result.elevated,
            sandboxed: ctx.sandbox_verified,
            opaque_wrapper: result.opaque_wrapper,
            parts: result.parts,
            facts_unknown: result.facts_unknown,
            command_shape: result.command_shape.clone(),
        });
    }
    if ctx.log_fallbacks {
        if let Some(hit) = &result.fallback_hit {
            log_fallback_hit(hit);
        }
    }
    raise_elevated(matrix, resolver, &mut result);
    result
}

/// The action an elevated call is (`sudo x`, `doas x`, ...): the `elevate` wrappers.
const ELEVATED_ACTION: &str = "shell.run.elevated";

/// An elevated call is [`ELEVATED_ACTION`] (101, locked) whatever runs under it, so no dial
/// runs it (supervisor's ruling, #587, replacing decision 1's "classify-inner"). A command
/// under it that is as strict already keeps its own action.
fn raise_elevated(matrix: &ActionMatrix, resolver: &dyn LevelResolver, cls: &mut Classification) {
    if !cls.elevated {
        return;
    }
    let elevated = classify_action_id(matrix, ELEVATED_ACTION, resolver);
    if elevated.level > cls.level {
        cls.action_id = elevated.action_id;
        cls.about = elevated.about;
        cls.level = elevated.level;
        cls.shipped_level = elevated.shipped_level;
        cls.level_source = elevated.level_source;
        cls.traits.extend(elevated.traits);
    }
}

/// Evaluates a multi-action step and returns the winning (highest effective level) classification.
///
/// An empty step fails closed at level 101 (`unknown`).
pub fn classify_step(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
) -> Classification {
    classify_step_with_map(matrix, ctx, calls, CommandMap::empty_ref(), &ShippedLevels)
}

/// Evaluates a multi-action step with a pluggable [`LevelResolver`].
pub fn classify_step_with(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
    resolver: &dyn LevelResolver,
) -> Classification {
    classify_step_with_map(matrix, ctx, calls, CommandMap::empty_ref(), resolver)
}

/// Evaluates a multi-action step against `matrix` and a pre-validated [`CommandMap`].
pub fn classify_step_with_map(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
    map: &CommandMap,
    resolver: &dyn LevelResolver,
) -> Classification {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        classify_step_with_inner(matrix, ctx, calls, map, resolver)
    }))
    .unwrap_or_else(|_| unknown_classification(1))
}

fn classify_step_with_inner(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    calls: &[ToolCall],
    map: &CommandMap,
    resolver: &dyn LevelResolver,
) -> Classification {
    let Some((first, rest)) = calls.split_first() else {
        return unknown_classification(1);
    };
    let mut child_ctx = ctx.clone();
    child_ctx.log_fallbacks = false;

    let mut winner = classify_call_with_map(matrix, &child_ctx, first, map, resolver);
    let mut total_parts: u16 = winner.parts.max(1);
    let mut any_elevated = winner.elevated;
    let mut any_opaque = winner.opaque_wrapper;
    let mut total_unknown: u16 = winner.facts_unknown;
    let mut all_targets: Vec<String> = Vec::new();
    let mut any_truncated = winner.target_actions_truncated;
    for id in winner
        .target_action_ids
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(winner.action_id.as_str()))
    {
        if !all_targets.iter().any(|existing| existing == id) {
            all_targets.push(id.to_owned());
        }
    }

    for call in rest {
        let c = classify_call_with_map(matrix, &child_ctx, call, map, resolver);
        total_parts = total_parts.saturating_add(c.parts.max(1));
        any_elevated |= c.elevated;
        any_opaque |= c.opaque_wrapper;
        total_unknown = total_unknown.saturating_add(c.facts_unknown);
        any_truncated |= c.target_actions_truncated;
        for id in c
            .target_action_ids
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(c.action_id.as_str()))
        {
            if !all_targets.iter().any(|existing| existing == id) {
                all_targets.push(id.to_owned());
            }
        }
        if c.level > winner.level {
            winner = c;
        }
    }

    winner.parts = total_parts.max(1);
    winner.elevated = any_elevated;
    winner.opaque_wrapper = any_opaque;
    winner.facts_unknown = total_unknown;
    winner.target_action_ids = all_targets;
    winner.target_actions_truncated = any_truncated;
    if any_elevated {
        winner.traits.insert(ActionTrait::Elevated);
    }
    if winner.parts > 1 {
        winner.traits.insert(ActionTrait::Compound);
    }
    if is_r3_fallback_action(&winner.action_id) {
        let hit = FallbackHit {
            action_id: winner.action_id.clone(),
            level: winner.level,
            tool_kind: winner
                .fallback_hit
                .as_ref()
                .map_or(ToolKind::Other, |h| h.tool_kind),
            matched_by: winner.matched_by,
            scope: winner.scope,
            elevated: winner.elevated,
            sandboxed: ctx.sandbox_verified,
            opaque_wrapper: winner.opaque_wrapper,
            parts: winner.parts,
            facts_unknown: winner.facts_unknown,
            command_shape: winner.command_shape.clone(),
        };
        if ctx.log_fallbacks {
            log_fallback_hit(&hit);
        }
        winner.fallback_hit = Some(hit);
    }
    winner
}

fn unknown_classification(parts: u16) -> Classification {
    let mut traits = BTreeSet::new();
    traits.insert(ActionTrait::UnknownAction);
    traits.insert(ActionTrait::AlwaysHuman);
    Classification {
        action_id: UNKNOWN_ACTION.to_owned(),
        about: "Unknown action".to_owned(),
        level: ALWAYS_HUMAN,
        shipped_level: ALWAYS_HUMAN,
        level_source: LevelSource::Shipped,
        category: ActionCategory::Other,
        scope: ActionScope::Unknown,
        undo: ActionUndo::None,
        affects: ActionAffects::User,
        cost: ActionCost::None,
        traits,
        matched_by: MatchedBy::Fallback,
        facts_unknown: 0,
        parts,
        elevated: false,
        opaque_wrapper: false,
        matched_form_id: None,
        command_shape: None,
        fallback_hit: None,
        part_decisions: Vec::new(),
        net_target: None,
        net: None,
        target_action_ids: Vec::new(),
        target_actions_truncated: true,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_classification(
    matrix: &ActionMatrix,
    action: &MatrixAction,
    resolver: &dyn LevelResolver,
    matched_by: MatchedBy,
    facts_unknown: u16,
    parts: u16,
    elevated: bool,
    opaque_wrapper: bool,
) -> Classification {
    let (level, level_source) = matrix
        .effective_level_with(&action.id, resolver)
        .unwrap_or((action.level, LevelSource::Shipped));
    let mut traits = action.traits.to_action_traits();
    if elevated {
        traits.insert(ActionTrait::Elevated);
    }
    if level >= ALWAYS_HUMAN {
        traits.insert(ActionTrait::AlwaysHuman);
    }
    if matches!(action.traits.scope, ActionScope::Run | ActionScope::Project) {
        traits.insert(ActionTrait::WorktreeScoped);
    }
    if parts > 1 {
        traits.insert(ActionTrait::Compound);
    }
    Classification {
        action_id: action.id.clone(),
        about: action.about.clone(),
        level,
        shipped_level: action.level,
        level_source,
        category: action.traits.category(),
        scope: action.traits.scope,
        undo: action.traits.undo,
        affects: action.traits.affects,
        cost: action.traits.cost,
        traits,
        matched_by,
        facts_unknown,
        parts,
        elevated,
        opaque_wrapper,
        matched_form_id: None,
        command_shape: None,
        fallback_hit: None,
        part_decisions: Vec::new(),
        net_target: None,
        net: None,
        target_action_ids: Vec::new(),
        target_actions_truncated: false,
    }
}

fn classify_action_id(
    matrix: &ActionMatrix,
    id: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    match matrix.resolve_action(id) {
        Some(action) => build_classification(
            matrix,
            action,
            resolver,
            MatchedBy::Rule,
            0,
            1,
            false,
            false,
        ),
        None => unknown_classification(1),
    }
}

/// Evaluates `action.when` against `facts` with worst-case fallback from `matrix.facts`.
/// Records every fact name that fell back to `when_unknown` into `unknown_facts`.
fn evaluate_when<'a>(
    matrix: &'a ActionMatrix,
    action: &'a MatrixAction,
    facts: &FactSet,
    unknown_facts: &mut BTreeSet<&'a str>,
) -> bool {
    for (fact_key, expected_raw) in &action.when {
        let expected = expected_raw.as_normalized();
        let actual = if let Some(v) = facts.get(fact_key) {
            v.to_owned()
        } else {
            unknown_facts.insert(fact_key.as_str());
            matrix
                .facts
                .get(fact_key)
                .map(|spec| spec.when_unknown.trim().to_ascii_lowercase())
                .unwrap_or_default()
        };
        if !fact_value_matches(&action.id, fact_key, &actual, &expected) {
            return false;
        }
    }
    true
}

/// Semantic fact matching honoring hierarchical values in `[facts]`.
fn fact_value_matches(action_id: &str, fact_key: &str, actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    match (fact_key, expected) {
        // `fs.read` covers the whole project folder, which includes the run folder.
        ("path.scope", "project") if action_id == "fs.read" => actual == "run",
        // Non-production environments all match `nonprod`.
        ("env", "nonprod") => matches!(actual, "dev" | "qa" | "uat" | "staging"),
        // Production or CI matches `production_or_ci`.
        ("env", "production_or_ci") => matches!(actual, "production" | "ci"),
        // Shared or production database matches `shared_or_production`.
        ("db.env", "shared_or_production") => matches!(actual, "shared" | "production"),
        // `browser.*.local` uses `url.host = "local"`; treat `"loopback"` and `"local"` as equivalent.
        // Run-owned Unix sockets also satisfy `net.request.local` / `net.request.local.write`
        // (gated by `local.service = "run"`).
        ("url.host", "local") => matches!(actual, "loopback" | "local"),
        ("url.host", "loopback") => {
            matches!(actual, "loopback" | "local")
                || (actual == "unix"
                    && matches!(action_id, "net.request.local" | "net.request.local.write"))
        }
        _ => false,
    }
}

/// Candidate match before rule-specificity + highest-level resolution.
struct MatchedCandidate<'a> {
    action: &'a MatrixAction,
    rule_key: &'a str,
    has_when: bool,
    level: u8,
}

/// Resolves a set of candidate matches:
/// 1. For candidates sharing the exact same `rule_key`, if any `when`-qualified candidate matched,
///    unconditional (`when = {}`) catch-all siblings on that exact `rule_key` are suppressed.
/// 2. Across all remaining candidates, `rule_conflict = "highest"` picks the highest effective level.
fn select_winner<'a>(candidates: &[MatchedCandidate<'a>]) -> Option<&'a MatrixAction> {
    let qualified_rules: BTreeSet<&str> = candidates
        .iter()
        .filter(|c| c.has_when)
        .map(|c| c.rule_key)
        .collect();

    candidates
        .iter()
        .filter(|c| c.has_when || !qualified_rules.contains(c.rule_key))
        .max_by(|a, b| {
            a.level
                .cmp(&b.level)
                .then_with(|| a.action.id.cmp(&b.action.id))
        })
        .map(|c| c.action)
}

fn classify_typed_rule(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    needle: &str,
    _tool_kind: ToolKind,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if ctx.sandbox_verified && !facts.contains_key("sandbox") {
        facts.set("sandbox", "verified");
    }
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if glob_match(rule, needle) && evaluate_when(matrix, action, &facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_exact_rule(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    rule_literal: &str,
    _tool_kind: ToolKind,
    fallback_key: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if rule == rule_literal && evaluate_when(matrix, action, &ctx.facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }
    if let Some(fb) = matrix.fallback_action(fallback_key) {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_webfetch(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    _url: &str,
    has_body: bool,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("request.body") {
        facts.set("request.body", if has_body { "present" } else { "none" });
    }
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if rule.starts_with("WebFetch(")
                && evaluate_when(matrix, action, &facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }
    if let Some(fb) = matrix.fallback_action("WebFetch") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_mcp(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    tool_name: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    // Match Tamma's own built-in `mcp__tamma__*` rules shipped directly in [[action]].
    for action in &matrix.actions {
        for rule in &action.match_rules {
            if rule.starts_with("mcp__")
                && glob_match(rule, tool_name)
                && evaluate_when(matrix, action, &ctx.facts, &mut unknown_facts)
            {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }
    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }
    // PR 1: non-Tamma MCP calls fall back to `[fallback]["mcp"]` (`mcp.unclassified`, 101).
    // PR 3 adds §8 per-call MCP classification.
    if let Some(fb) = matrix.fallback_action("mcp") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

/// Maximum recursion depth for nested wrappers, substitutions, and shell groups.
const MAX_SHELL_RECURSION: usize = 8;

/// Upper bound on shell command byte length before short-circuiting to the opaque fallback (85).
const MAX_BASH_COMMAND_BYTES: usize = 16_384;

/// The most the flattened command may be with the run's scratch path spelled out: the 16 KB cap
/// counts each spelled `$TMPDIR` as the 7 bytes it was typed as (gridcalc v0.1.54 ask 42: 5 KB
/// typed, 16 KB once its 43 loop passes spelled the scratch path 86 times).
const MAX_FLAT_COMMAND_BYTES: usize = 64 * 1024;

/// Upper bound on a shell script as typed, heredoc bodies included, before it is split into parts.
const MAX_BASH_SCRIPT_BYTES: usize = 256 * 1024;

/// Upper bound on split shell segments before short-circuiting to the opaque fallback (85).
const MAX_BASH_SEGMENTS: usize = 256;

/// Upper bound on distinct command/process substitutions classified per nesting level.
const MAX_SUBSTITUTIONS_PER_LEVEL: usize = 64;

/// Result of logically resolving a path operand, tracking whether dynamic shell syntax or
/// another user's home makes the path unplaceable (in which case its scope is always `"outside"`).
#[derive(Debug, Clone)]
struct ResolvedPath {
    path: PathBuf,
    raw_joined: PathBuf,
    unplaceable: bool,
    expanded_raw: String,
}

/// Expands `$HOME`, `${HOME}`, `$PWD`, `${PWD}`, `$(pwd)`, `` `pwd` ``, and leading `~` / `~/`.
/// Any remaining `$`, `` ` ``, or `~otheruser` sets `unplaceable = true` so the path can NEVER
/// collapse into the run folder.
fn expand_known_path_vars(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> (String, bool) {
    let mut s = raw.trim().to_owned();
    let mut unplaceable = false;

    let home_str = home.map(|h| normalize_path(h).to_string_lossy().replace('\\', "/"));
    let cwd_str = cwd.map(|c| normalize_path(c).to_string_lossy().replace('\\', "/"));

    // Expand `${HOME}` and `$HOME` (at word boundary).
    if s.contains("${HOME}") {
        if let Some(ref h) = home_str {
            s = s.replace("${HOME}", h);
        } else {
            s = s.replace("${HOME}", "~");
            unplaceable = true;
        }
    }
    if s.contains("$HOME") {
        let repl = home_str.as_deref().unwrap_or("~");
        if home_str.is_none() {
            unplaceable = true;
        }
        s = replace_env_var_token(&s, "$HOME", repl);
    }

    // Expand `${PWD}`, `$PWD`, `$(pwd)`, `` `pwd` ``.
    for tok in ["${PWD}", "$(pwd)", "`pwd`"] {
        if s.contains(tok) {
            if let Some(ref c) = cwd_str {
                s = s.replace(tok, c);
            } else {
                unplaceable = true;
            }
        }
    }
    if s.contains("$PWD") {
        if let Some(ref c) = cwd_str {
            s = replace_env_var_token(&s, "$PWD", c);
        } else {
            unplaceable = true;
        }
    }

    // Leading tilde expansion (`~`, `~/...`, or `~otheruser/...`).
    if s == "~" {
        if let Some(ref h) = home_str {
            s = h.clone();
        } else {
            unplaceable = true;
        }
    } else if let Some(rest) = s.strip_prefix("~/") {
        if let Some(ref h) = home_str {
            s = format!("{}/{}", h.trim_end_matches('/'), rest);
        } else {
            unplaceable = true;
        }
    } else if s.starts_with('~') {
        // `~user/x` or `~root` — belongs to another user; NEVER join onto cwd.
        unplaceable = true;
    }

    // Any remaining `$` or backtick means dynamic/unknown path -> worst-case `outside`.
    if s.contains('$') || s.contains('`') {
        unplaceable = true;
    }

    (s, unplaceable)
}

/// Replaces occurrences of `$VAR` when not followed by `[A-Za-z0-9_]`.
fn replace_env_var_token(input: &str, var: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(var) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + var.len()..];
        let continues_ident = after
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
        if continues_ident {
            out.push_str(var);
        } else {
            out.push_str(replacement);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Maximum number of brace-expansion alternatives before treating the path as unplaceable.
const MAX_BRACE_EXPANSIONS: usize = 32;

/// Expands shell brace groups (`{a,b}`, `{.,~}/x`, `src/{a,../../../..}`) into concrete path
/// alternatives up to `MAX_BRACE_EXPANSIONS`. Returns `(alternatives, overflow_or_range)` where
/// `overflow_or_range = true` marks the path unplaceable (worst-case `outside`) for `{a..b}`
/// ranges, nested/malformed brace groups, or expansions exceeding the cap.
fn expand_path_braces(raw: &str) -> (Vec<String>, bool) {
    if !raw.contains('{') || !raw.contains('}') {
        return (vec![raw.to_owned()], false);
    }
    let mut current = vec![raw.to_owned()];
    let mut overflow = false;

    for _ in 0..8 {
        let mut next = Vec::new();
        let mut changed = false;
        for item in &current {
            if let Some((open, close)) = find_first_brace_group(item) {
                let inside = &item[open + 1..close];
                // Ignore `${VAR}` parameter expansions (handled separately by `expand_known_path_vars`).
                if open > 0 && item.as_bytes()[open - 1] == b'$' {
                    next.push(item.clone());
                    continue;
                }
                if inside.contains("..") && !inside.contains(',') {
                    // Range expression like `{a..z}` or `{1..10}`: cannot safely bound -> unplaceable.
                    overflow = true;
                    next.push(item.clone());
                    continue;
                }
                if !inside.contains(',') {
                    next.push(item.clone());
                    continue;
                }
                changed = true;
                let prefix = &item[..open];
                let suffix = &item[close + 1..];
                for part in split_top_level_commas(inside) {
                    if !prefix.is_empty() && part.starts_with('~') {
                        overflow = true;
                    }
                    if next.len() >= MAX_BRACE_EXPANSIONS {
                        overflow = true;
                        break;
                    }
                    next.push(format!("{prefix}{part}{suffix}"));
                }
            } else {
                next.push(item.clone());
            }
        }
        current = next;
        if !changed || overflow {
            break;
        }
    }

    // If any brace group with `,` or `..` still remains unexpanded, fail closed.
    if current.iter().any(|s| {
        find_first_brace_group(s).is_some_and(|(o, c)| {
            !(o > 0 && s.as_bytes()[o - 1] == b'$')
                && (s[o + 1..c].contains(',') || s[o + 1..c].contains(".."))
        })
    }) {
        overflow = true;
    }

    (current, overflow)
}

fn find_first_brace_group(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'{' && !(i > 0 && bytes[i - 1] == b'$') {
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < bytes.len() && depth > 0 {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'{' {
                    depth += 1;
                } else if bytes[j] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        let inner = &s[i + 1..j];
                        if inner.contains(',') || inner.contains("..") {
                            return Some((i, j));
                        }
                        break;
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    out.push(&s[start..]);
    out
}

/// Returns true if a path containing glob wildcards (`*`, `?`, `[...]`) could escape the run
/// (e.g. contains `..` such as `*/../*` or `src/*/../../x`), while letting ordinary in-run globs
/// like `src/*.tmp` or `*.rs` stay in-run.
fn glob_path_is_potentially_escaping(s: &str) -> bool {
    let has_glob = s.contains('*') || s.contains('?') || (s.contains('[') && s.contains(']'));
    if !has_glob {
        return false;
    }
    // Any `..` combined with a glob can expand to arbitrary parent paths.
    s.split(['/', '\\']).any(|seg| seg == "..")
}

fn path_exceeds_shape_bounds(s: &str) -> bool {
    s.len() > MAX_PATH_BYTES || s.split(['/', '\\']).count() > MAX_PATH_COMPONENTS
}

/// Normalizes a path logically without requiring it to exist on disk, expanding `$HOME`, `$PWD`,
/// `$(pwd)`, and leading `~/`. Unplaceable paths (`~user`, unknown `$VAR`, `$(...)`, escaping globs,
/// or paths exceeding `MAX_PATH_BYTES` / `MAX_PATH_COMPONENTS`) are flagged so they never collapse
/// into the run folder or trigger expensive per-component syscalls.
fn resolve_logical_path(raw: &str, cwd: Option<&Path>, home: Option<&Path>) -> ResolvedPath {
    if path_exceeds_shape_bounds(raw) {
        return ResolvedPath {
            path: PathBuf::from("/__tamma_oversized_path__"),
            raw_joined: PathBuf::from("/__tamma_oversized_path__"),
            unplaceable: true,
            expanded_raw: String::new(),
        };
    }
    let (expanded_raw, mut unplaceable) = expand_known_path_vars(raw, cwd, home);
    if path_exceeds_shape_bounds(&expanded_raw) {
        return ResolvedPath {
            path: PathBuf::from("/__tamma_oversized_path__"),
            raw_joined: PathBuf::from("/__tamma_oversized_path__"),
            unplaceable: true,
            expanded_raw: String::new(),
        };
    }
    // H4: zsh `=cmd` (`EQUALS` expansion) resolves to an executable path in `$PATH` (often
    // writable under `/opt/homebrew/bin` or `/usr/local/bin`); never treat it as an in-run path.
    if expanded_raw.starts_with('=') && !expanded_raw.contains('/') && !expanded_raw.contains('\\')
    {
        unplaceable = true;
    }
    if glob_path_is_potentially_escaping(&expanded_raw) {
        unplaceable = true;
    }
    // A drive (`C:\x`, `C:x`), UNC (`\\host\share`) or rooted (`\x`) Windows path is never in
    // the run: off Windows, `Path` would read it as a file name inside the run folder.
    #[cfg(not(windows))]
    if windows_rooted(&expanded_raw) {
        unplaceable = true;
    }
    let p = Path::new(&expanded_raw);
    let joined = if p.is_absolute() || expanded_raw.starts_with('~') || unplaceable {
        p.to_path_buf()
    } else if let Some(base) = cwd {
        join_raw_preserving_parent_dirs(base, p)
    } else {
        p.to_path_buf()
    };
    #[allow(unused_mut)]
    let mut path = normalize_path(&joined);
    // Windows: one spelling for every form of the path, or outside when it can't be placed
    // (`C:x`, `\\.\`, `\\?\` with `..`, a rooted `\x`, an unresolved short name). A stream
    // (`.env:x`) is matched as its file and is never inside the run.
    // A working folder that is not a Windows path (a test's `/repo`) keeps `Path`'s rules.
    #[cfg(windows)]
    if !unplaceable {
        match plat_path::place(&expanded_raw, cwd) {
            Some((placed, stream)) => {
                path = placed;
                unplaceable = stream;
            }
            None if cwd.is_none_or(plat_path::is_windows_path) => unplaceable = true,
            None => {}
        }
    }
    ResolvedPath {
        path,
        raw_joined: joined,
        unplaceable,
        expanded_raw,
    }
}

/// A path Windows reads as absolute or drive-relative: a drive letter and a colon, or a
/// leading backslash (rooted, UNC, `\\?\` and `\\.\`).
#[cfg(not(windows))]
fn windows_rooted(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.starts_with('\\')
}

/// Joins a relative path onto `base` for `ResolvedPath.raw_joined` without letting a Windows
/// verbatim `\\?\` prefix on `base` collapse or turn `..` components in `rel` into literal
/// non-`ParentDir` segments before symlink / created-link walks inspect them.
fn join_raw_preserving_parent_dirs(base: &Path, rel: &Path) -> PathBuf {
    if let Some(base_s) = base.to_str() {
        if base_s.starts_with(r"\\?\") {
            let stripped = plat_path::strip_verbatim_prefix_str(base_s);
            let sb = stripped.as_bytes();
            let mut out = if sb.len() == 2 && sb[0].is_ascii_alphabetic() && sb[1] == b':' {
                PathBuf::from(format!(r"{stripped}\"))
            } else {
                PathBuf::from(stripped.as_ref())
            };
            for comp in rel.components() {
                out.push(comp.as_os_str());
            }
            return out;
        }
    }
    base.join(rel)
}

/// Returns true if a path string contains shell glob metacharacters (`*`, `?`, `[`).
fn has_glob_meta(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'*' | b'?' | b'['))
}

/// Single-segment POSIX filename glob matcher supporting `*`, `?`, and `[...]` character classes
/// (with optional `!`/`^` negation and `a-z` ranges). Runs in O(|pattern| * |name|) time with no
/// exponential backtracking.
fn path_seg_glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = name.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_glob_char_class(&p, pi, t[ti]) {
                if matched {
                    pi = next_pi;
                    ti += 1;
                    continue;
                }
                if let Some(sp) = star_p {
                    star_t += 1;
                    ti = star_t;
                    pi = sp + 1;
                    continue;
                }
                return false;
            }
            // Unclosed `[`: treat literally.
            if t[ti] == '[' {
                pi += 1;
                ti += 1;
            } else if let Some(sp) = star_p {
                star_t += 1;
                ti = star_t;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_glob_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negated = matches!(p[i], '!' | '^');
    if negated {
        i += 1;
    }
    let first_item = i;
    let mut matched = false;
    while i < p.len() {
        if p[i] == ']' && i > first_item {
            return Some((if negated { !matched } else { matched }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            if ch >= p[i] && ch <= p[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == p[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

/// Canonicalizes `path` on disk, or if the leaf does not yet exist (e.g. a write target or
/// unmatched trailing glob through an existing symlink like `src/sub/hl/.zshrc`), canonicalizes
/// its nearest existing ancestor and re-joins the remaining trailing components.
fn canonicalize_with_suffix(path: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    // Looked at once per classification for each path: every read of it asks.
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.canon_suffix_cache.get(path.as_os_str()).cloned())
    {
        return hit;
    }
    let canon = canonicalize_with_suffix_uncached(path, ctx);
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.canon_suffix_cache
            .insert(path.as_os_str().to_os_string(), canon.clone());
    }
    canon
}

fn canonicalize_with_suffix_uncached(path: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    if let Some(canon) = ctx.cached_canonicalize(path) {
        return Some(canon);
    }
    let mut cur = path;
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    for _ in 0..16 {
        let name = cur.file_name()?;
        suffix.push(name.to_os_string());
        let parent = cur.parent()?;
        if parent.as_os_str().is_empty() {
            return None;
        }
        if let Some(mut canon) = ctx.cached_canonicalize(parent) {
            for seg in suffix.into_iter().rev() {
                canon.push(seg);
            }
            return Some(canon);
        }
        cur = parent;
    }
    None
}

/// Expands shell glob wildcards (`*`, `?`, `[...]`, `**`) against the real filesystem within the
/// per-classification path budget (512 expanded / 2048 total evals, charged for each entry a
/// segment matches; the entries it lists are capped apart at 65,536) so globs traversing symlinks
/// (e.g. `src/*/hl/.zshrc`, `rm -rf src/*/hl/*`, `cat src/*/*/.ssh/*`) evaluate every matched path.
/// If the literal prefix does not exist on disk (e.g. a virtual root in unit tests) or nothing
/// matches before hitting an existing directory, falls back to `[resolved]` cleanly. Exceeding the
/// budget marks `ctx` as budget-exceeded so the caller fails closed to `unknown` (101).
fn expand_on_disk_glob(resolved: ResolvedPath, ctx: &MatchContext) -> Vec<ResolvedPath> {
    if ctx.is_path_budget_exceeded() || resolved.unplaceable {
        return vec![resolved];
    }

    let mut literal_prefix = PathBuf::new();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut saw_glob = false;
    for comp in resolved.raw_joined.components() {
        if !saw_glob {
            if let Component::Normal(os) = comp {
                let s = os.to_string_lossy();
                if has_glob_meta(&s) {
                    saw_glob = true;
                    tail.push(os.to_os_string());
                    continue;
                }
            }
            literal_prefix.push(comp.as_os_str());
        } else {
            tail.push(comp.as_os_str().to_os_string());
        }
    }

    if !saw_glob || tail.is_empty() {
        return vec![resolved];
    }
    if literal_prefix.as_os_str().is_empty() {
        literal_prefix.push(".");
    }
    if super::host_disk::metadata(&literal_prefix).is_err() {
        return vec![resolved];
    }

    let mut frontier: Vec<PathBuf> = vec![literal_prefix];
    for (idx, seg_os) in tail.iter().enumerate() {
        if ctx.is_path_budget_exceeded() {
            return Vec::new();
        }
        let is_last = idx + 1 == tail.len();
        let seg = seg_os.to_string_lossy();
        let mut next_frontier: Vec<PathBuf> = Vec::new();

        if seg == "**" {
            // Bounded recursive directory expansion (including depth 0).
            let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
            let mut queue: VecDeque<PathBuf> = VecDeque::new();
            for dir in frontier {
                let key = ctx
                    .cached_canonicalize(&dir)
                    .unwrap_or_else(|| normalize_path(&dir));
                if visited.insert(key) {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    next_frontier.push(dir.clone());
                    queue.push_back(dir);
                }
            }
            while let Some(dir) = queue.pop_front() {
                let Ok(entries) = super::read_meter::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if ctx.charge_path_budget(1, false) {
                        return Vec::new();
                    }
                    let ep = entry.path();
                    let is_dir = super::host_disk::metadata(&ep).is_ok_and(|m| m.is_dir());
                    if is_last || is_dir {
                        if ctx.charge_path_budget(1, true) {
                            return Vec::new();
                        }
                        next_frontier.push(ep.clone());
                    }
                    if is_dir {
                        let key = ctx
                            .cached_canonicalize(&ep)
                            .unwrap_or_else(|| normalize_path(&ep));
                        if visited.insert(key) {
                            queue.push_back(ep);
                        }
                    }
                }
            }
        } else if has_glob_meta(&seg) {
            let allow_dot = seg.starts_with('.');
            for dir in frontier {
                if ctx.charge_path_budget(1, false) {
                    return Vec::new();
                }
                let Some(listed) = glob_segment_matches(&dir, &seg, allow_dot, ctx) else {
                    return Vec::new();
                };
                let Some(names) = listed else {
                    if is_last {
                        if ctx.charge_path_budget(1, true) {
                            return Vec::new();
                        }
                        next_frontier.push(dir.join(seg_os));
                    }
                    continue;
                };
                let mut matched_any = false;
                for name_os in names.iter() {
                    // Only an entry the segment matches is a path evaluation (and only that one
                    // is ever `stat`ed); the listing itself was bounded on its own.
                    if ctx.charge_path_budget(1, false) {
                        return Vec::new();
                    }
                    let ep = dir.join(name_os);
                    if !is_last && !super::host_disk::metadata(&ep).is_ok_and(|m| m.is_dir()) {
                        continue;
                    }
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    matched_any = true;
                    next_frontier.push(ep);
                }
                // Bash 3.2 matches `..` with dot-prefixed wildcards such as `.?` and `.[.]` even
                // though `read_dir` omits `.` and `..`. Check `..` explicitly so such globs
                // cannot bypass path-scope checks.
                if allow_dot && path_seg_glob_match(&seg, "..") {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    matched_any = true;
                    next_frontier.push(dir.join(".."));
                }
                // Preserve an unmatched final glob under an existing (possibly escaping-symlink)
                // directory so `rm -rf src/*/hl/*` inside an empty/dotfile-only `$HOME` still
                // triggers `escapes_root_via_symlink` on `hl`.
                if is_last && !matched_any {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    next_frontier.push(dir.join(seg_os));
                }
            }
        } else {
            for dir in frontier {
                if ctx.charge_path_budget(1, false) {
                    return Vec::new();
                }
                let ep = dir.join(seg_os);
                if is_last || super::host_disk::symlink_metadata(&ep).is_ok() {
                    if ctx.charge_path_budget(1, true) {
                        return Vec::new();
                    }
                    next_frontier.push(ep);
                }
            }
        }

        if next_frontier.is_empty() {
            return vec![resolved];
        }
        frontier = next_frontier;
    }

    frontier
        .into_iter()
        .map(|p| {
            let expanded_raw = p.to_string_lossy().into_owned();
            ResolvedPath {
                path: normalize_path(&p),
                raw_joined: p,
                unplaceable: false,
                expanded_raw,
            }
        })
        .collect()
}

/// The names in `dir` that the glob segment `seg` matches (a dot-named entry only when
/// `allow_dot`), in listing order: `Some(None)` when `dir` cannot be listed, `None` when listing
/// it would pass [`MAX_GLOB_DIR_SCAN_ENTRIES`] (the budget is then marked exceeded). Each entry
/// listed, matched or not, is charged to that cap once per classification: the result is kept,
/// so judging the same glob again (every pass over a command does) lists nothing.
#[allow(clippy::option_option)]
fn glob_segment_matches(
    dir: &Path,
    seg: &str,
    allow_dot: bool,
    ctx: &MatchContext,
) -> Option<Option<Arc<Vec<std::ffi::OsString>>>> {
    let key = (dir.to_path_buf(), seg.to_owned());
    if let Ok(s) = ctx.eval_state.lock() {
        if let Some(hit) = s.glob_match_cache.get(&key) {
            return Some(hit.clone());
        }
    }
    let listed = match super::read_meter::read_dir(dir) {
        Err(_) => None,
        Ok(entries) => {
            let mut names = Vec::new();
            for entry in entries.flatten() {
                if ctx.charge_glob_scan() {
                    return None;
                }
                let name_os = entry.file_name();
                let name = name_os.to_string_lossy();
                if name.starts_with('.') && !allow_dot {
                    continue;
                }
                if path_seg_glob_match(seg, &name) {
                    names.push(name_os);
                }
            }
            Some(Arc::new(names))
        }
    };
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.glob_match_cache.insert(key, listed.clone());
    }
    Some(listed)
}

/// Resolves `raw` logically while respecting `ctx.pwd_tainted` / `ctx.home_tainted` (set after
/// assignments to `PWD`, `OLDPWD`, `HOME`, or `CDPATH` in an earlier segment of the command).
fn resolve_logical_path_for_ctx(raw: &str, cwd: Option<&Path>, ctx: &MatchContext) -> ResolvedPath {
    let eff_cwd = if ctx.pwd_tainted { None } else { cwd };
    let eff_home = if ctx.home_tainted {
        None
    } else {
        ctx.home_dir.as_deref()
    };
    let mut r = resolve_logical_path(raw, eff_cwd, eff_home);
    if ctx.pwd_tainted
        && (raw.contains("$PWD")
            || raw.contains("${PWD}")
            || raw.contains("$(pwd)")
            || (!Path::new(raw).is_absolute() && !raw.starts_with('~')))
    {
        r.unplaceable = true;
    }
    if ctx.home_tainted
        && (raw.starts_with('~') || raw.contains("$HOME") || raw.contains("${HOME}"))
    {
        r.unplaceable = true;
    }
    r
}

/// Expands brace groups (`{src,~}`, `src/{a,../../../..}`) and on-disk globs (`src/*/hl/.zshrc`),
/// charging the per-classification expanded-path budget, and performs logical path resolution on
/// every alternative.
fn resolve_logical_paths_ctx(
    raw: &str,
    cwd: Option<&Path>,
    ctx: &MatchContext,
) -> Vec<ResolvedPath> {
    if ctx.is_path_budget_exceeded() {
        return Vec::new();
    }
    if path_exceeds_shape_bounds(raw) {
        return vec![ResolvedPath {
            path: PathBuf::from("/__tamma_oversized_path__"),
            raw_joined: PathBuf::from("/__tamma_oversized_path__"),
            unplaceable: true,
            expanded_raw: String::new(),
        }];
    }
    let (alts, overflow) = expand_path_braces(raw);
    if ctx.charge_path_budget(alts.len(), alts.len() > 1 || overflow) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for alt in alts {
        let mut r = resolve_logical_path_for_ctx(&alt, cwd, ctx);
        if overflow {
            r.unplaceable = true;
        }
        if !r.unplaceable && has_glob_meta(&r.expanded_raw) {
            out.extend(expand_on_disk_glob(r, ctx));
        } else {
            out.push(r);
        }
        if ctx.is_path_budget_exceeded() {
            return Vec::new();
        }
    }
    out
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Some(p) = plat_path::normalized(path) {
        return p;
    }
    // Most paths are normal already: no `.` or `..` part, no doubled or trailing `/`. Their
    // components put back are the same bytes, so they are kept as they are.
    #[cfg(unix)]
    {
        let bytes = path.as_os_str().as_encoded_bytes();
        let plain = !bytes.is_empty()
            && (bytes == b"/" || !bytes.ends_with(b"/"))
            && !bytes.windows(2).any(|w| w == b"//")
            && bytes
                .split(|b| *b == b'/')
                .all(|part| part != b"." && part != b"..");
        if plain {
            return path.to_path_buf();
        }
    }
    if cfg!(windows) && plat_path::is_verbatim(path) {
        return path.to_path_buf();
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Checks whether an on-disk path (or its nearest existing ancestor, or any symlink prefix below
/// `root` along the un-normalized path before `..` collapse) escapes `root` via symlink.
/// Uses per-classification memoization for `canonicalize` and `symlink_metadata`, and skips system
/// symlink prefixes above `root` (such as `/var -> /private/var` on macOS).
fn escapes_root_via_symlink(
    raw_joined: &Path,
    normalized: &Path,
    root: &Path,
    ctx: &MatchContext,
) -> bool {
    // Looked at once per classification for each path and root: every read of it asks.
    let key = [raw_joined, normalized, root].map(|p| p.as_os_str().to_os_string());
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.escapes_cache.get(&key).copied())
    {
        return hit;
    }
    let escapes = escapes_root_via_symlink_uncached(raw_joined, normalized, root, ctx);
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.escapes_cache.insert(key, escapes);
    }
    escapes
}

fn escapes_root_via_symlink_uncached(
    raw_joined: &Path,
    normalized: &Path,
    root: &Path,
    ctx: &MatchContext,
) -> bool {
    let Some(canon_root) = ctx.cached_canonicalize(root) else {
        return false;
    };

    // 1. Walk prefixes of the un-normalized path STRICTLY BELOW `root` before any `..` collapse:
    //    if any component on disk is a symlink whose target lies outside `canon_root` (e.g.
    //    `odocs/../secret.txt` where `odocs -> <outside>`), the kernel resolves the symlink first
    //    and escapes `root`. Skipping the `root` prefix avoids false positives on `/var -> /private/var`.
    let rel_and_base = plat_path::strip_raw_prefix(raw_joined, root)
        .map(|rel| (root, rel))
        .or_else(|| {
            plat_path::strip_raw_prefix(raw_joined, &canon_root)
                .map(|rel| (canon_root.as_path(), rel))
        });
    if let Some((base, rel)) = rel_and_base {
        let mut prefix = base.to_path_buf();
        for comp in rel.components() {
            prefix.push(comp.as_os_str());
            if matches!(comp, Component::Normal(_)) && ctx.cached_is_symlink(&prefix) {
                match ctx.cached_canonicalize(&prefix) {
                    Some(canon) if !plat_path::within(&canon, &canon_root) => return true,
                    None => {
                        // Broken symlink: check its raw target conservatively.
                        if let Ok(target) = super::host_disk::read_link(&prefix) {
                            let resolved_target = if target.is_absolute() {
                                normalize_path(&target)
                            } else if let Some(parent) = prefix.parent() {
                                normalize_path(&parent.join(&target))
                            } else {
                                normalize_path(&target)
                            };
                            if !plat_path::within(&resolved_target, &canon_root)
                                && !plat_path::within(&resolved_target, root)
                            {
                                return true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 2. Check the nearest existing ancestor of BOTH the un-normalized and normalized paths.
    for candidate in [raw_joined, normalized] {
        let mut probe = Some(candidate);
        while let Some(cur) = probe {
            if let Some(canon) = ctx.cached_canonicalize(cur) {
                if !plat_path::within(&canon, &canon_root) {
                    return true;
                }
                break;
            }
            probe = cur.parent();
        }
    }
    false
}

/// Returns true if `raw_joined` or `normalized` touches or traverses a symlink/hardlink created
/// earlier in the same compound command (e.g. `ln -s /tmp link && rm -rf link/important`).
fn path_traverses_created_link(raw_joined: &Path, normalized: &Path, links: &[PathBuf]) -> bool {
    if links.is_empty() {
        return false;
    }
    for link in links {
        if plat_path::within(normalized, link) {
            return true;
        }
        // Also walk prefixes of `raw_joined` before `..` collapse (`link/../foo`).
        let mut prefix = PathBuf::new();
        for comp in raw_joined.components() {
            prefix.push(comp.as_os_str());
            if plat_path::same(&normalize_path(&prefix), link) {
                return true;
            }
        }
    }
    false
}

/// When `sandbox_verified && private_tmp_mounted` on Unix, the OS sandbox binds a per-run
/// private `/tmp` (#316).
/// Returns `(matched_root, raw_relative, normalized_relative)` for literal `/tmp` / `/tmp/...` or
/// `/private/tmp` / `/private/tmp/...` paths whose raw components never climb above that root.
/// Returns `None` on Windows (where `/tmp` is MSYS's tree) or on any `..` traversal escaping the
/// tmp root (including `/tmp/../tmp/foo` or `/tmp/../etc/passwd`).
fn sandboxed_tmp_root<'a>(
    raw_joined: &'a Path,
    normalized: &Path,
) -> Option<(&'static Path, &'a Path, PathBuf)> {
    if cfg!(windows) {
        return None;
    }
    for root_str in ["/private/tmp", "/tmp"] {
        let root = Path::new(root_str);
        let Ok(rel) = raw_joined.strip_prefix(root) else {
            continue;
        };
        let mut depth: usize = 0;
        let mut escaped = false;
        let mut norm_rel = PathBuf::new();
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(part) => {
                    depth += 1;
                    norm_rel.push(part);
                }
                Component::ParentDir => {
                    if depth == 0 {
                        escaped = true;
                        break;
                    }
                    depth -= 1;
                    norm_rel.pop();
                }
                Component::RootDir | Component::Prefix(_) => {
                    escaped = true;
                    break;
                }
            }
        }
        if escaped || !normalized.starts_with(root) {
            return None;
        }
        return Some((root, rel, norm_rel));
    }
    None
}

/// Computes `path.scope` (`run` | `project` | `outside`) from `MatchContext` roots.
/// Any unplaceable path (`$VAR`, `$(...)`, `~user`), symlink escape, or path through a link
/// created earlier in the same command returns `Some("outside")`.
fn infer_path_scope(resolved: &ResolvedPath, ctx: &MatchContext) -> Option<&'static str> {
    if resolved.unplaceable
        || path_traverses_created_link(&resolved.raw_joined, &resolved.path, &ctx.created_links)
    {
        return Some("outside");
    }
    let run_root = ctx.run_root.as_deref().map(normalize_path);
    let project_root = ctx
        .project_root
        .as_deref()
        .map(normalize_path)
        .or_else(|| run_root.clone());
    let scratch_root = ctx.scratch_root.as_deref().map(normalize_path);

    if let Some(ref sr) = scratch_root {
        if plat_path::within(&resolved.path, sr) {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, sr, ctx) {
                return Some("outside");
            }
            return Some("run");
        }
    }
    if ctx.sandbox_verified && ctx.private_tmp_mounted {
        if let Some((tmp_root, raw_rel, norm_rel)) =
            sandboxed_tmp_root(&resolved.raw_joined, &resolved.path)
        {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, tmp_root, ctx) {
                return Some("outside");
            }
            if let Some(ref sr) = scratch_root {
                let sr_raw = sr.join(raw_rel);
                let sr_norm = sr.join(&norm_rel);
                if escapes_root_via_symlink(&sr_raw, &sr_norm, sr, ctx) {
                    return Some("outside");
                }
            }
            return Some("run");
        }
    }
    if let Some(ref rr) = run_root {
        if plat_path::within(&resolved.path, rr) {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, rr, ctx) {
                return Some("outside");
            }
            return Some("run");
        }
    }
    if let Some(ref pr) = project_root {
        if plat_path::within(&resolved.path, pr) {
            if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, pr, ctx) {
                return Some("outside");
            }
            return Some("project");
        }
        return Some("outside");
    }
    None
}

/// Returns the matching read root when `resolved` lexically sits inside one of `ctx.read_roots`
/// (ignoring relative roots, roots overlapping `run_root`, or roots holding `state_root`),
/// WITHOUT checking whether a symlink inside the read root escapes it.
fn lexically_in_read_root(resolved: &ResolvedPath, ctx: &MatchContext) -> Option<PathBuf> {
    if ctx.read_roots.is_empty() || resolved.unplaceable {
        return None;
    }
    let run_root = ctx.run_root.as_deref().map(normalize_path);
    let state_root = ctx.state_root.as_deref().map(normalize_path);
    for raw_rr in &ctx.read_roots {
        if !raw_rr.is_absolute() {
            continue;
        }
        let rr = normalize_path(raw_rr);
        if run_root
            .as_deref()
            .is_some_and(|run| plat_path::within(run, &rr) || plat_path::within(&rr, run))
        {
            continue;
        }
        if state_root
            .as_deref()
            .is_some_and(|sr| plat_path::within(sr, &rr))
        {
            continue;
        }
        if plat_path::within(&resolved.path, &rr) {
            return Some(rr);
        }
    }
    None
}

/// True when `path` exists as a non-directory, non-symlink entry that is either not a regular
/// file (FIFO, device, socket) or has more than one hard link (`nlink > 1` on Unix).
fn is_hardlinked_or_special_file(path: &Path) -> bool {
    let Ok(meta) = super::host_disk::symlink_metadata(path) else {
        return false;
    };
    let ft = meta.file_type();
    if ft.is_dir() || ft.is_symlink() {
        return false;
    }
    if !ft.is_file() {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Returns `true` when `read_root` (a canonicalized read root matched by `lexically_in_read_root`)
/// is permitted under `ctx.state_root`:
/// - Read roots outside `state_root` (such as an original project checkout) are permitted as long
///   as their raw spelling is also outside `state_root`.
/// - Read roots inside `state_root` (by either raw or canonical spelling) are permitted ONLY when
///   BOTH their raw pre-canonicalization spelling (`ctx.raw_read_roots`) and canonical path pass
///   `is_managed_evidence_read_root_under_state_root` (`<state_root>/workflows/runs/<id>/evidence`).
fn read_root_permitted_under_state_root(read_root: &Path, ctx: &MatchContext) -> bool {
    let Some(ref sr) = ctx.state_root else {
        return true;
    };
    let norm_sr = normalize_path(sr);
    let norm_rr = normalize_path(read_root);
    let matched_pair = ctx
        .raw_read_roots
        .iter()
        .zip(ctx.read_roots.iter())
        .find(|(_, canon_r)| plat_path::same(&normalize_path(canon_r), &norm_rr));
    let raw_entry = matched_pair.map(|(raw_r, _)| raw_r.as_path());
    let canon_entry = matched_pair
        .map(|(_, canon_r)| canon_r.as_path())
        .or_else(|| {
            ctx.read_roots
                .iter()
                .find(|canon_r| plat_path::same(&normalize_path(canon_r), &norm_rr))
                .map(PathBuf::as_path)
        })
        .unwrap_or(read_root);
    let in_state = plat_path::within(&norm_rr, &norm_sr)
        || plat_path::strip_raw_prefix(canon_entry, &norm_sr).is_some()
        || raw_entry.is_some_and(|raw_r| {
            plat_path::within(&normalize_path(raw_r), &norm_sr)
                || plat_path::strip_raw_prefix(raw_r, &norm_sr).is_some()
        });
    if !in_state {
        return true;
    }
    raw_entry.is_some_and(|raw_r| {
        super::risky_services::is_managed_evidence_read_root_under_state_root(raw_r, sr)
    }) && super::risky_services::is_managed_evidence_read_root_under_state_root(canon_entry, sr)
}

/// Returns the matching read root when `resolved` sits inside one of `ctx.read_roots` without
/// escaping it via a symlink, traversing a command-created link, or naming a hard-linked /
/// non-regular file.
///
/// Read roots that are relative, hold or equal `run_root`, hold or equal `state_root`, or sit
/// inside `state_root` without matching a validated non-symlink managed evidence folder are
/// ignored (fail closed).
fn read_root_for_path(resolved: &ResolvedPath, ctx: &MatchContext) -> Option<PathBuf> {
    if path_traverses_created_link(&resolved.raw_joined, &resolved.path, &ctx.created_links) {
        return None;
    }
    let rr = lexically_in_read_root(resolved, ctx)?;
    if !read_root_permitted_under_state_root(&rr, ctx) {
        return None;
    }
    let canon_rr = ctx
        .read_roots
        .iter()
        .find(|r| plat_path::same(&normalize_path(r), &rr))
        .map(PathBuf::as_path)
        .unwrap_or(&rr);
    if escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, canon_rr, ctx) {
        return None;
    }
    if is_hardlinked_or_special_file(&resolved.raw_joined) {
        return None;
    }
    if let Some(canon) = canonicalize_with_suffix(&resolved.raw_joined, ctx) {
        if !plat_path::within(&normalize_path(&canon), &rr) || is_hardlinked_or_special_file(&canon)
        {
            return None;
        }
    }
    Some(rr)
}

fn is_in_read_root(resolved: &ResolvedPath, ctx: &MatchContext) -> bool {
    read_root_for_path(resolved, ctx).is_some()
}

fn read_root_for_dir(dir: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    let resolved = ResolvedPath {
        path: normalize_path(dir),
        raw_joined: dir.to_path_buf(),
        unplaceable: false,
        expanded_raw: dir.to_string_lossy().into_owned(),
    };
    read_root_for_path(&resolved, ctx)
}

/// Returns true if deleting `resolved` would destroy the repository's `.git` directory or wipe
/// the run/project/temp root folder itself (`rm -rf .`, `rm -rf ./`, `rm -rf $PWD`, `rm -rf ./.git`).
fn targets_repo_data(resolved: &ResolvedPath, ctx: &MatchContext) -> bool {
    if resolved
        .path
        .components()
        .any(|c| matches!(c, Component::Normal(s) if plat_path::part_is(s, ".git")))
    {
        return true;
    }
    if resolved.unplaceable {
        return false;
    }
    if let Some(ref sr) = ctx.scratch_root.as_deref().map(normalize_path) {
        if plat_path::same(&resolved.path, sr) {
            return true;
        }
    }
    if ctx.sandbox_verified
        && ctx.private_tmp_mounted
        && (resolved.path == Path::new("/tmp") || resolved.path == Path::new("/private/tmp"))
    {
        return true;
    }
    let run_root = ctx.run_root.as_deref().map(normalize_path);
    let project_root = ctx.project_root.as_deref().map(normalize_path);
    if let Some(ref rr) = run_root {
        if plat_path::same(&resolved.path, rr) {
            return true;
        }
        if let Some(ref pr) = project_root {
            if plat_path::same(&resolved.path, pr)
                || (plat_path::within(&resolved.path, pr) && plat_path::within(rr, &resolved.path))
            {
                return true;
            }
        }
    } else if let Some(ref pr) = project_root {
        if plat_path::same(&resolved.path, pr) {
            return true;
        }
    }
    false
}

/// Returns `true` for `.env.example`, `.env.sample`, and `.env.template` (§6 & §15 note 3).
fn is_env_example_file(path_str: &str) -> bool {
    let norm = path_str.replace('\\', "/");
    let base = norm
        .rsplit('/')
        .next()
        .unwrap_or(&norm)
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    )
}

/// Matches a `Read(...)` or `Edit(...)` glob pattern against a path.
/// Rules at or above this level protect a path (secrets, env files, CI, agent guidance, git
/// hooks, agent permissions). They match whatever the case: `.ENV` and `.Git/hooks` are the
/// same files as `.env` and `.git/hooks` on a case-insensitive disk.
const PROTECTED_FOLD_LEVEL: u8 = 70;

/// What a protected rule (at [`PROTECTED_FOLD_LEVEL`] or above, relative) is matched against,
/// lowercased, with the rule lowercased too: worked out once per path, as each path is checked
/// against every rule.
struct FoldedSubjects {
    /// The typed path, its expansion, and the path below each root.
    subjects: Vec<Subject>,
    /// The whole resolved path, for a `**/` rule (`None` when unplaceable).
    full: Option<Subject>,
}

impl FoldedSubjects {
    fn new(raw_path: &str, resolved: &ResolvedPath, ctx: &MatchContext) -> Self {
        let mut subjects = vec![
            raw_path.trim().replace('\\', "/").to_lowercase(),
            resolved.expanded_raw.replace('\\', "/").to_lowercase(),
        ];
        let mut full = None;
        if !resolved.unplaceable {
            for root in [ctx.run_root.as_deref(), ctx.project_root.as_deref()]
                .into_iter()
                .flatten()
                .chain(ctx.read_roots.iter().map(PathBuf::as_path))
            {
                if let Some(rel) = plat_path::below(&resolved.path, &normalize_path(root)) {
                    subjects.push(rel.to_lowercase());
                }
            }
            full = Some(Subject::new(
                resolved
                    .path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_lowercase(),
            ));
        }
        Self {
            subjects: subjects.into_iter().map(Subject::new).collect(),
            full,
        }
    }

    fn matches(&self, pattern: &str) -> bool {
        let pat = pattern.trim().replace('\\', "/");
        if pat.starts_with('/') || pat.starts_with('~') || pat.contains("${") {
            return false;
        }
        let pat = pat.to_lowercase();
        self.subjects.iter().any(|s| s.glob(&pat))
            || (pat.starts_with("**/") && self.full.as_ref().is_some_and(|s| s.glob(&pat)))
    }
}

fn windows_drive_prefix(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
}

/// The filename a protective rule should also consider. This spelling never establishes scope.
fn windows_file_name_for_protection(name: &str) -> &str {
    name.split(':')
        .next()
        .unwrap_or(name)
        .trim_end_matches(['.', ' '])
}

/// Rewrites every normal component of `path` with [`windows_file_name_for_protection`] so
/// folder-based secret checks (`~/.ssh./authorized_keys`, `.aws /config`, `.kube./config::$DATA`)
/// see the same names Windows resolves on disk. This spelling never establishes scope.
fn windows_path_for_protection(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => match part.to_str() {
                Some(s) => {
                    let cleaned = windows_file_name_for_protection(s);
                    if cleaned.is_empty() {
                        out.push(part);
                    } else {
                        out.push(cleaned);
                    }
                }
                None => out.push(part),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn windows_protection_spelling(path: &str) -> &str {
    let name_at = path
        .rfind(['/', '\\'])
        .map_or_else(|| if windows_drive_prefix(path) { 2 } else { 0 }, |i| i + 1);
    let end = name_at + windows_file_name_for_protection(&path[name_at..]).len();
    &path[..end]
}

/// Whether a `Read(...)` or `Edit(...)` pattern matches a path ([`RuleSubjects::matches`]).
#[cfg(all(test, windows))]
fn path_rule_matches(
    pattern: &str,
    raw_path: &str,
    resolved: &ResolvedPath,
    ctx: &MatchContext,
    always_human: bool,
) -> bool {
    RuleSubjects::new(raw_path, resolved, ctx, always_human).matches(pattern, ctx)
}

/// One text a path rule is matched against, with whether it exceeds the shape bounds
/// ([`path_exceeds_shape_bounds`]), worked out once.
struct Subject {
    text: String,
    oversized: bool,
}

impl Subject {
    fn new(text: String) -> Self {
        let oversized = path_exceeds_shape_bounds(&text);
        Self { text, oversized }
    }

    /// [`path_glob_match`] of `pattern` against this text.
    fn glob(&self, pattern: &str) -> bool {
        path_glob_match_sized(pattern, &self.text, || self.oversized)
    }
}

/// What a `Read(...)` or `Edit(...)` rule is matched against, worked out
/// once per path, as each path is checked against every rule.
struct RuleSubjects {
    always_human: bool,
    unplaceable: bool,
    resolved_slash: Subject,
    raw_slash: Subject,
    expanded_slash: Subject,
    /// The path below the run's folder and the project's (for rules like `Edit(.claude/**)`).
    rel_to_run: Option<Subject>,
    rel_to_project: Option<Subject>,
    /// The home folder, as a rule's `~/` expands to.
    home: Option<String>,
}

impl RuleSubjects {
    fn new(
        raw_path: &str,
        resolved: &ResolvedPath,
        ctx: &MatchContext,
        always_human: bool,
    ) -> Self {
        // Windows names differ only in ASCII case: rules match folded text there.
        let protected_spelling = |path| {
            if cfg!(windows) && always_human {
                windows_protection_spelling(path)
            } else {
                path
            }
        };
        let spelling = |path| plat_path::fold(&protected_spelling(path).replace('\\', "/"));
        let resolved_text = resolved.path.to_string_lossy();
        // Relative path inside run_root or project_root.
        let relative_to = |root: Option<&Path>| {
            if resolved.unplaceable && !(cfg!(windows) && always_human) {
                return None;
            }
            let root = normalize_path(root?);
            let path = if cfg!(windows) && always_human {
                Path::new(protected_spelling(&resolved_text))
            } else {
                &resolved.path
            };
            plat_path::below(path, &root).map(|p| plat_path::fold(&p))
        };
        Self {
            always_human,
            unplaceable: resolved.unplaceable,
            resolved_slash: Subject::new(spelling(&resolved_text)),
            raw_slash: Subject::new(spelling(raw_path.trim())),
            expanded_slash: Subject::new(spelling(&resolved.expanded_raw)),
            rel_to_run: relative_to(ctx.run_root.as_deref()).map(Subject::new),
            rel_to_project: relative_to(ctx.project_root.as_deref()).map(Subject::new),
            home: ctx.home_dir.as_ref().map(|home| {
                plat_path::fold(&normalize_path(home).to_string_lossy().replace('\\', "/"))
            }),
        }
    }

    fn matches(&self, pattern: &str, ctx: &MatchContext) -> bool {
        let always_human = self.always_human;
        let resolved_slash = &self.resolved_slash;
        let raw_slash = &self.raw_slash;
        let expanded_slash = &self.expanded_slash;
        let mut pat = plat_path::fold(&pattern.trim().replace('\\', "/"));

        // Expand `${run.scratch}` / `${project.root}`.
        if pat.contains("${run.scratch}") {
            let Some(ref sr) = ctx.scratch_root else {
                return false;
            };
            let sr_s = plat_path::fold(&normalize_path(sr).to_string_lossy().replace('\\', "/"));
            pat = pat.replace("${run.scratch}", &sr_s);
        }
        if pat.contains("${project.root}") {
            let Some(pr) = ctx.project_root.as_ref().or(ctx.run_root.as_ref()) else {
                return false;
            };
            let pr_s = plat_path::fold(&normalize_path(pr).to_string_lossy().replace('\\', "/"));
            pat = pat.replace("${project.root}", &pr_s);
        }

        // Double leading slash (`//usr/include/**`) denotes filesystem root `/usr/include/**`.
        if let Some(stripped) = pat.strip_prefix("//") {
            let abs_pat = format!("/{stripped}");
            return resolved_slash.glob(&abs_pat)
                || raw_slash.glob(&abs_pat)
                || expanded_slash.glob(&abs_pat);
        }

        // Tilde home prefix (`~/.cargo/registry/**`, `~/.ssh/**`, `~/Library/LaunchAgents/**`).
        if let Some(rest) = pat.strip_prefix("~/") {
            if raw_slash.text.starts_with("~/") && raw_slash.glob(&pat) {
                return true;
            }
            if expanded_slash.text.starts_with("~/") && expanded_slash.glob(&pat) {
                return true;
            }
            // `~otheruser/.ssh/id_rsa` matches `~/.ssh/**`.
            if let Some(after_tilde) = raw_slash.text.strip_prefix('~') {
                if let Some((_, tail)) = after_tilde.split_once('/') {
                    if path_glob_match(rest, tail) {
                        return true;
                    }
                }
            }
            if let Some(ref home_s) = self.home {
                let home_s = home_s.trim_end_matches('/');
                // The pattern opens with the home folder and a `/`: a path that does not is
                // no match (checked first, when the folder's name has no wildcard in it).
                let may_match = home_s.contains(['*', '['])
                    || resolved_slash
                        .text
                        .strip_prefix(home_s)
                        .is_some_and(|r| r.starts_with('/'));
                if may_match {
                    let expanded_pat = format!("{home_s}/{rest}");
                    if resolved_slash.glob(&expanded_pat) {
                        return true;
                    }
                }
            }
            // Also match `/Users/<any>/<rest>` and `/home/<any>/<rest>` so paths like
            // `/Users/$USER/.aws/credentials` still hit `Read(~/.aws/**)`. Each opens with
            // its first folder and a `/` (on Windows a drive's may be any letter).
            let home_prefixes: &[(&str, &str)] = if cfg!(windows) {
                &[
                    ("/users/*/", "/users/"),
                    ("/home/*/", "/home/"),
                    // Any drive: the glob has ranges but no `?`, so `?:` matched none.
                    ("[a-z]:/users/*/", ""),
                ]
            } else {
                &[("/Users/*/", "/Users/"), ("/home/*/", "/home/")]
            };
            for (user_home_prefix, opens) in home_prefixes {
                let subjects = [resolved_slash, raw_slash, expanded_slash];
                if !subjects.iter().any(|s| s.text.starts_with(opens)) {
                    continue;
                }
                let any_home_pat = format!("{user_home_prefix}{rest}");
                if subjects.iter().any(|s| s.glob(&any_home_pat)) {
                    return true;
                }
            }
            return false;
        }

        // Absolute pattern (e.g. expanded `${project.root}/**`).
        if pat.starts_with('/') {
            return resolved_slash.glob(&pat);
        }
        if cfg!(windows) && windows_drive_prefix(&pat) && pat.as_bytes().get(2) == Some(&b'/') {
            return (!self.unplaceable || always_human) && resolved_slash.glob(&pat);
        }

        // Relative pattern: test against relative paths (run_root / project_root) and raw path.
        if let Some(ref rel) = self.rel_to_run {
            if rel.glob(&pat) {
                return true;
            }
        }
        if let Some(ref rel) = self.rel_to_project {
            if rel.glob(&pat) {
                return true;
            }
        }
        // For `**/` patterns, also match against the full resolved path (e.g., `/tmp/.env` matches `**/.env`).
        if pat.starts_with("**/") && (resolved_slash.glob(&pat) || expanded_slash.glob(&pat)) {
            return true;
        }
        raw_slash.glob(&pat) || expanded_slash.glob(&pat)
    }
}

/// The subjects of one path for every kind of rule, each worked out once ([`RuleSubjects`],
/// [`FoldedSubjects`]). On Windows a rule at [`ALWAYS_HUMAN`] matches another spelling.
struct PathSubjects {
    plain: RuleSubjects,
    human: Option<RuleSubjects>,
    folded: FoldedSubjects,
}

impl PathSubjects {
    fn new(raw_path: &str, resolved: &ResolvedPath, ctx: &MatchContext) -> Self {
        Self {
            plain: RuleSubjects::new(raw_path, resolved, ctx, false),
            human: cfg!(windows).then(|| RuleSubjects::new(raw_path, resolved, ctx, true)),
            folded: FoldedSubjects::new(raw_path, resolved, ctx),
        }
    }

    /// Whether a rule at `level` matches the path, as written or, at [`PROTECTED_FOLD_LEVEL`]
    /// or above, whatever the case.
    fn rule_matches(&self, inner: &str, level: u8, ctx: &MatchContext) -> bool {
        let subjects = match &self.human {
            Some(human) if level >= ALWAYS_HUMAN => human,
            _ => &self.plain,
        };
        subjects.matches(inner, ctx)
            || (level >= PROTECTED_FOLD_LEVEL && self.folded.matches(inner))
    }
}

/// Which kind of path rule a check matches: `Read(...)` or `Edit(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PathRuleKind {
    Read,
    Edit,
}

/// What [`path_rules_matched`] is a function of: the path (typed, resolved, and where its links
/// lead) and the folders a rule's relative, `~/` and `${...}` forms name. Nothing else (no
/// disk, no fact) decides which rules a path matches.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PathRulesKey {
    kind: PathRuleKind,
    matrix: usize,
    raw_path: String,
    path: OsString,
    raw_joined: OsString,
    unplaceable: bool,
    expanded_raw: String,
    canon: Option<(String, OsString, OsString, String)>,
    raw_env_example: bool,
    canon_env_example: bool,
    run_root: Option<OsString>,
    project_root: Option<OsString>,
    read_roots: Vec<OsString>,
    scratch_root: Option<OsString>,
    home_dir: Option<OsString>,
}

/// Every `(action, rule)` of `matrix`, in order, whose `Read(...)` (or `Edit(...)`) pattern the
/// path matches, the typed spelling or (when links lead elsewhere) the canonical one. A
/// `fs.read.secrets` `.env` rule is skipped for a spelling that is a `.env.example` (and the
/// like) itself. Worked out once per classification for each path: a line reads the same path
/// from many parts and passes, and each check matches it against every rule.
#[allow(clippy::too_many_arguments)]
fn path_rules_matched(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    kind: PathRuleKind,
    raw_path: &str,
    resolved: &ResolvedPath,
    canon: Option<&(String, ResolvedPath)>,
    raw_env_example: bool,
    canon_env_example: bool,
) -> RuleIndexes {
    // Paths by their bytes: hashing a `Path` walks its components.
    let bytes = |p: &Path| p.as_os_str().to_os_string();
    let key = PathRulesKey {
        kind,
        matrix: std::ptr::from_ref(matrix) as usize,
        raw_path: raw_path.to_owned(),
        path: bytes(&resolved.path),
        raw_joined: bytes(&resolved.raw_joined),
        unplaceable: resolved.unplaceable,
        expanded_raw: resolved.expanded_raw.clone(),
        canon: canon.map(|(cs, cr)| {
            debug_assert_eq!(cr.unplaceable, resolved.unplaceable);
            (
                cs.clone(),
                bytes(&cr.path),
                bytes(&cr.raw_joined),
                cr.expanded_raw.clone(),
            )
        }),
        raw_env_example,
        canon_env_example,
        run_root: ctx.run_root.as_deref().map(bytes),
        project_root: ctx.project_root.as_deref().map(bytes),
        read_roots: ctx.read_roots.iter().map(|r| bytes(r)).collect(),
        scratch_root: ctx.scratch_root.as_deref().map(bytes),
        home_dir: ctx.home_dir.as_deref().map(bytes),
    };
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.path_rules_cache.get(&key).cloned())
    {
        return hit;
    }
    let prefix = match kind {
        PathRuleKind::Read => "Read(",
        PathRuleKind::Edit => "Edit(",
    };
    let raw_subjects = PathSubjects::new(raw_path, resolved, ctx);
    let canon_subjects = canon.map(|(cs, cr)| PathSubjects::new(cs, cr, ctx));
    let mut matched = Vec::new();
    for (ai, action) in matrix.actions.iter().enumerate() {
        for (ri, rule) in action.match_rules.iter().enumerate() {
            let Some(inner) = rule.strip_prefix(prefix).and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // §6 & §15 note 3: `.env.example`, `.env.sample`, `.env.template` are ordinary reads,
            // but ONLY when that spelling is not aliasing a canonical `.env` target.
            let env_rule = kind == PathRuleKind::Read
                && action.id == "fs.read.secrets"
                && inner.contains(".env");
            let raw_matched = !(env_rule && raw_env_example)
                && raw_subjects.rule_matches(inner, action.level, ctx);
            let canon_matched = !(env_rule && canon_env_example)
                && canon_subjects
                    .as_ref()
                    .is_some_and(|c| c.rule_matches(inner, action.level, ctx));
            if raw_matched || canon_matched {
                matched.push((ai, ri));
            }
        }
    }
    let matched = Arc::new(matched);
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.path_rules_cache.insert(key, matched.clone());
    }
    matched
}

fn classify_read_single(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolved: &ResolvedPath,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("path.scope") {
        if let Some(scope) = infer_path_scope(resolved, ctx) {
            let scope = if scope == "outside" && is_in_read_root(resolved, ctx) {
                "project"
            } else {
                scope
            };
            facts.set("path.scope", scope);
        }
    }
    // If an on-disk symlink resolves to another path (e.g. `link/.ssh` -> `~/.ssh` or
    // `src/sub/hl/.ssh/*` -> `~/.ssh/*`), also test `Read(...)` secret rules against the
    // canonicalized path so symlinked secret reads hit 101.
    let canon_resolved: Option<(String, ResolvedPath)> =
        canonicalize_with_suffix(&resolved.raw_joined, ctx).and_then(|canon| {
            let norm_canon = normalize_path(&canon);
            if norm_canon == resolved.path {
                None
            } else {
                let canon_str = norm_canon.to_string_lossy().into_owned();
                let cr = ResolvedPath {
                    path: norm_canon,
                    raw_joined: canon,
                    unplaceable: resolved.unplaceable,
                    expanded_raw: canon_str.clone(),
                };
                Some((canon_str, cr))
            }
        });

    let raw_is_env_example = is_env_example_file(raw_path);
    let resolved_is_env_example = is_env_example_file(&resolved.path.to_string_lossy());
    let canon_is_env_example = canon_resolved
        .as_ref()
        .is_some_and(|(cs, _)| is_env_example_file(cs));

    // H16: Unified shared sensitive-file list used identically by direct reads (`cat`, `Read`,
    // `git show <rev>:path`), recursive search/archive walks, and index checks.
    // Never let a `.env.example` alias exempt a canonical `.env` (or sensitive) target: each
    // spelling must independently pass, and when canonicalization followed a symlink both
    // requested and canonical targets must be checked on their own names.
    let raw_sensitive = !raw_is_env_example && ctx.sensitive_file(Path::new(raw_path));
    let resolved_sensitive = !resolved_is_env_example && ctx.sensitive_file(&resolved.path);
    let canon_sensitive = canon_resolved
        .as_ref()
        .is_some_and(|(_, cr)| !canon_is_env_example && ctx.sensitive_file(&cr.path));

    if raw_sensitive || resolved_sensitive || canon_sensitive {
        if let Some(act) = matrix.action_by_id("fs.read.secrets") {
            return build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                false,
                false,
            );
        }
    }

    // Any path inside a read root that escapes that read root via a symlink, traverses a
    // command-created link, or names a hard-linked (`nlink > 1`) / non-regular file fails closed
    // at level 101 so it never degrades to an overridable level-90 outside read.
    if let Some(rr) = lexically_in_read_root(resolved, ctx) {
        let escaped = escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, &rr, ctx)
            || path_traverses_created_link(
                &resolved.raw_joined,
                &resolved.path,
                &ctx.created_links,
            )
            || canon_resolved
                .as_ref()
                .is_some_and(|(_, cr)| !plat_path::within(&cr.path, &rr));
        let bad_file = is_hardlinked_or_special_file(&resolved.raw_joined)
            || canon_resolved
                .as_ref()
                .is_some_and(|(_, cr)| is_hardlinked_or_special_file(&cr.raw_joined));
        if escaped || bad_file {
            return unknown_classification(1);
        }
    }

    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    let matched = path_rules_matched(
        matrix,
        ctx,
        PathRuleKind::Read,
        raw_path,
        resolved,
        canon_resolved.as_ref(),
        raw_is_env_example || resolved_is_env_example,
        canon_is_env_example,
    );
    for &(ai, ri) in matched.iter() {
        let action = &matrix.actions[ai];
        let rule = &action.match_rules[ri];
        if evaluate_when(matrix, action, &facts, &mut unknown_facts) {
            let level = matrix
                .effective_level_with(&action.id, resolver)
                .map_or(action.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action,
                rule_key: rule.as_str(),
                has_when: !action.when.is_empty(),
                level,
            });
        }
    }

    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }

    if let Some(fb) = matrix.fallback_action("Read") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_read(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    if ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let (alts, overflow) = expand_path_braces(raw_path);
    if ctx.charge_path_budget(alts.len(), alts.len() > 1 || overflow) {
        return unknown_classification(1);
    }
    let mut best: Option<Classification> = None;
    for alt in &alts {
        let mut resolved = resolve_logical_path_for_ctx(alt, cwd, ctx);
        if overflow {
            resolved.unplaceable = true;
        }
        if !resolved.unplaceable && has_glob_meta(&resolved.expanded_raw) {
            // Classify the raw glob pattern itself BEFORE expanding against disk so explicit
            // sensitive patterns like `.env*`, `.env?`, `.env[`, or `*.pem` keep level 101
            // (`fs.read.secrets`) even when only `.env.example` (or no matching secret file)
            // currently exists on disk.
            let raw_cls = classify_read_single(matrix, ctx, alt, &resolved, resolver);
            if best.as_ref().is_none_or(|b| raw_cls.level > b.level) {
                best = Some(raw_cls);
            }
            let expanded = expand_on_disk_glob(resolved, ctx);
            if ctx.is_path_budget_exceeded() {
                return unknown_classification(1);
            }
            for er in expanded {
                let cls = classify_read_single(matrix, ctx, &er.expanded_raw, &er, resolver);
                if best.as_ref().is_none_or(|b| cls.level > b.level) {
                    best = Some(cls);
                }
            }
        } else {
            let cls = classify_read_single(matrix, ctx, alt, &resolved, resolver);
            if best.as_ref().is_none_or(|b| cls.level > b.level) {
                best = Some(cls);
            }
        }
    }
    // `expand_path_braces` returns at least one alternative, and each one sets `best`: an
    // on-disk glob that matches nothing yields the pattern itself, and its only empty result
    // (an exhausted budget) returned above. The public entry points catch any panic and fail
    // closed to `unknown`, the same result the old fallback gave.
    best.expect("every path alternative yields a classification")
}

fn path_is_inside_state_root(
    resolved: &ResolvedPath,
    canon_resolved: Option<&ResolvedPath>,
    ctx: &MatchContext,
) -> bool {
    let Some(ref sr) = ctx.state_root else {
        return false;
    };
    // A path that can't be placed has no canonical spelling to judge by: the one built for it
    // (on Windows, `PathBuf::push` turns the `/` in `\\?\…\wt-1/x` into a separator) is not
    // where the typed path leads. It is judged as outside, like every unplaceable path.
    let canon_resolved = canon_resolved.filter(|_| !resolved.unplaceable);
    let norm_sr = normalize_path(sr);
    let in_state = plat_path::within(&resolved.path, &norm_sr)
        || canon_resolved.is_some_and(|cr| plat_path::within(&cr.path, &norm_sr));
    if !in_state {
        return false;
    }
    // Only carve out a validated managed per-run worktree (`run_root`) or private temp folder
    // (`scratch_root`) strictly inside `state_root` (never `state_root` itself,
    // `<state_root>/worktrees`, another protected state subdir, or a symlink-aliased/`..` root),
    // validating BOTH the original pre-canonicalization spelling and the canonical root.
    let managed_run = ctx.run_root.as_deref().filter(|rr| {
        let raw = ctx.raw_run_root.as_deref().unwrap_or(rr);
        ctx.managed_root("run", raw, sr, || {
            super::risky_services::is_managed_run_root_under_state_root(raw, sr)
        }) && ctx.managed_root("run", rr, sr, || {
            super::risky_services::is_managed_run_root_under_state_root(rr, sr)
        })
    });
    let managed_scratch = ctx.scratch_root.as_deref().filter(|sc| {
        let raw = ctx.raw_scratch_root.as_deref().unwrap_or(sc);
        ctx.managed_root("scratch", raw, sr, || {
            super::risky_services::is_managed_scratch_root_under_state_root(raw, sr)
        }) && ctx.managed_root("scratch", sc, sr, || {
            super::risky_services::is_managed_scratch_root_under_state_root(sc, sr)
        })
    });
    for allowed in [managed_run, managed_scratch].into_iter().flatten() {
        let norm_allowed = normalize_path(allowed);
        if plat_path::within(&resolved.path, &norm_allowed)
            && canon_resolved.is_none_or(|cr| plat_path::within(&cr.path, &norm_allowed))
            && !escapes_root_via_symlink(&resolved.raw_joined, &resolved.path, &norm_allowed, ctx)
        {
            return false;
        }
    }
    true
}

fn path_targets_git_metadata(resolved: &ResolvedPath) -> bool {
    resolved
        .path
        .components()
        .any(|c| matches!(c, Component::Normal(s) if plat_path::part_is(s, ".git")))
}

fn classify_edit_single(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolved: &ResolvedPath,
    resolver: &dyn LevelResolver,
) -> Classification {
    let mut facts = ctx.facts.clone();
    if !facts.contains_key("path.scope") {
        if let Some(scope) = infer_path_scope(resolved, ctx) {
            facts.set("path.scope", scope);
        }
    }
    let scope_is_outside = facts.get("path.scope") == Some("outside")
        || (!facts.contains_key("path.scope") && infer_path_scope(resolved, ctx).is_none());
    let canon_resolved: Option<(String, ResolvedPath)> =
        canonicalize_with_suffix(&resolved.raw_joined, ctx).and_then(|canon| {
            let norm_canon = normalize_path(&canon);
            if norm_canon == resolved.path {
                None
            } else {
                let canon_str = norm_canon.to_string_lossy().into_owned();
                let cr = ResolvedPath {
                    path: norm_canon,
                    raw_joined: canon,
                    unplaceable: resolved.unplaceable,
                    expanded_raw: canon_str.clone(),
                };
                Some((canon_str, cr))
            }
        });

    // Any write targeting daemon StateRoot (`$TAMMA_HOME` / `~/.tamma` / `tamma.db` /
    // `command-map.signed.json`) is unconditionally locked at `fs.write.agent_permissions` (101).
    if path_is_inside_state_root(resolved, canon_resolved.as_ref().map(|(_, cr)| cr), ctx) {
        if let Some(act) = matrix.action_by_id("fs.write.agent_permissions") {
            return build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                false,
                false,
            );
        }
        return unknown_classification(1);
    }

    // Any write/edit destination inside a read root (lexically or via canonical target) is
    // unconditionally locked at `fs.write.outside` (101) BEFORE matching write rules so a write
    // to `<orig>/.env` can never match `fs.write.env` (85).
    if lexically_in_read_root(resolved, ctx).is_some()
        || canon_resolved
            .as_ref()
            .is_some_and(|(_, cr)| lexically_in_read_root(cr, ctx).is_some())
    {
        if let Some(act) = matrix.action_by_id("fs.write.outside") {
            return build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                false,
                false,
            );
        }
        return unknown_classification(1);
    }

    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    let matched = path_rules_matched(
        matrix,
        ctx,
        PathRuleKind::Edit,
        raw_path,
        resolved,
        canon_resolved.as_ref(),
        false,
        false,
    );
    for &(ai, ri) in matched.iter() {
        let action = &matrix.actions[ai];
        let rule = &action.match_rules[ri];
        {
            let Some(inner) = rule.strip_prefix("Edit(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // Writing outside the project always escalates via `fs.write.outside` (101) unless
            // a more specific outside-project rule like `schedule.os` (101) matches.
            if scope_is_outside && action.level < ALWAYS_HUMAN && !inner.starts_with("~/") {
                continue;
            }
            if evaluate_when(matrix, action, &facts, &mut unknown_facts) {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }

    if let Some(winner) = select_winner(&candidates) {
        return build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        );
    }

    if let Some(fb) = matrix.fallback_action("Edit") {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    } else {
        unknown_classification(1)
    }
}

fn classify_edit(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    raw_path: &str,
    resolver: &dyn LevelResolver,
) -> Classification {
    if ctx.is_path_budget_exceeded() {
        return unknown_classification(1);
    }
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let (alts, overflow) = expand_path_braces(raw_path);
    if ctx.charge_path_budget(alts.len(), alts.len() > 1 || overflow) {
        return unknown_classification(1);
    }
    let mut best: Option<Classification> = None;
    let mut all_targets: Vec<String> = Vec::new();
    let mut truncated = overflow;
    for alt in &alts {
        let mut resolved = resolve_logical_path_for_ctx(alt, cwd, ctx);
        if overflow {
            resolved.unplaceable = true;
        }
        if !resolved.unplaceable && has_glob_meta(&resolved.expanded_raw) {
            let expanded = expand_on_disk_glob(resolved, ctx);
            if ctx.is_path_budget_exceeded() {
                return unknown_classification(1);
            }
            for er in expanded {
                let cls = classify_edit_single(matrix, ctx, &er.expanded_raw, &er, resolver);
                truncated |= cls.target_actions_truncated;
                if !all_targets
                    .iter()
                    .any(|existing| existing == &cls.action_id)
                {
                    all_targets.push(cls.action_id.clone());
                }
                if best.as_ref().is_none_or(|b| cls.level > b.level) {
                    best = Some(cls);
                }
            }
        } else {
            let cls = classify_edit_single(matrix, ctx, alt, &resolved, resolver);
            truncated |= cls.target_actions_truncated;
            if !all_targets
                .iter()
                .any(|existing| existing == &cls.action_id)
            {
                all_targets.push(cls.action_id.clone());
            }
            if best.as_ref().is_none_or(|b| cls.level > b.level) {
                best = Some(cls);
            }
        }
    }
    // See `classify_read`: every alternative sets `best` or returns on an exhausted budget.
    let mut winner = best.expect("every path alternative yields a classification");
    winner.target_action_ids = all_targets;
    winner.target_actions_truncated |= truncated;
    winner
}

/// For each part of a line of plain commands, the variables an earlier `unset` surely removed
/// before it runs, in this shell:
/// - an `unset` that runs whatever came before it (first, or after `;`) removes them for every
///   later part;
/// - one after `&&` may not have run: it removes them only for the parts chained after it by
///   `&&`, up to the next `;`;
/// - a later part that names the variable again (`export X=…`, `X=…`, `read X`) may set it: the
///   removal ends there;
/// - a later part that may set a variable by a name the line doesn't spell (one of the
///   normalizer's [`FOLDER_OPAQUE`](super::normalize::FOLDER_OPAQUE) commands, such as `eval`,
///   `source`, `.`, `read` or `mapfile`; `export` of a name that isn't literal; `printf -v`)
///   ends every removal there;
/// - any `||` or pipe on the line, or a word anywhere on it that may make `unset` fail or not be
///   the builtin (`readonly`, `declare`/`typeset`/`local` with their options, `enable`,
///   `builtin`, `command`), and nothing is removed.
fn names_surely_unset_before(parts: &[(String, SegmentSep)]) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new(); parts.len()];
    let words = |p: &str| shlex::split(p).unwrap_or_default();
    // As the normalizer names a command: the last path element (`/usr/bin/env` is `env`).
    let base = |w: &str| w.rsplit(['/', '\\']).next().unwrap_or(w).to_owned();
    if parts
        .iter()
        .any(|(_, sep)| matches!(sep, SegmentSep::Or | SegmentSep::Pipe))
        || parts.iter().any(|(p, _)| {
            words(p).iter().any(|w| {
                matches!(
                    base(w).as_str(),
                    "readonly"
                        | "declare"
                        | "typeset"
                        | "local"
                        | "enable"
                        | "builtin"
                        | "command"
                        | "source"
                        | "."
                        | "eval"
                        | "alias"
                        | "shopt"
                        | "trap"
                )
            })
        })
    {
        return out;
    }
    // Whether a part may set a variable whose name the line doesn't spell.
    let sets_unspelled = |p: &str| {
        let ws = words(p);
        ws.iter().enumerate().any(|(i, w)| match base(w).as_str() {
            "export" => ws[i + 1..].iter().any(|a| {
                let name = a.split_once('=').map_or(a.as_str(), |(n, _)| n);
                !(name.starts_with('-') && !a.contains('$'))
                    && !(!name.is_empty()
                        && !name.starts_with(|c: char| c.is_ascii_digit())
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            }),
            "printf" => ws[i + 1..]
                .iter()
                .any(|a| a.starts_with("-v") || a.contains('%')),
            "getopts" | "let" => true,
            "unset" => false,
            b => super::normalize::FOLDER_OPAQUE.contains(&b),
        })
    };
    let mut sure: Vec<String> = Vec::new();
    let mut chain: Vec<String> = Vec::new();
    for i in 1..parts.len() {
        let (prev, prev_sep) = (&parts[i - 1].0, parts[i - 1].1);
        let sep = parts[i].1;
        match shell_unset_names(prev) {
            Some(names) if matches!(prev_sep, SegmentSep::Start | SegmentSep::Semi) => {
                sure.extend(names);
            }
            Some(names) if sep == SegmentSep::And => chain.extend(names),
            Some(_) => {}
            None if sets_unspelled(prev) => {
                sure.clear();
                chain.clear();
            }
            None => {
                sure.retain(|n| !prev.contains(n.as_str()));
                chain.retain(|n| !prev.contains(n.as_str()));
            }
        }
        if sep == SegmentSep::Semi {
            chain.clear();
        }
        out[i] = sure.iter().chain(&chain).cloned().collect();
    }
    out
}

/// For each part of a flattened line, the variables an earlier `unset` surely removed before it
/// runs: [`names_surely_unset_before`] on the parts when the line runs in one shell
/// (`line_runs_in_one_shell`), otherwise none.
///
/// The part levels are not only a floor under the whole line's: the read lowering
/// (`tamma_providers::approvals`) and the check-command acceptance (`test_command`) decide from
/// them. What keeps this safe is that `line_runs_in_one_shell` holds only for a line in the simple
/// subset that no shell of its own was flattened into (an `eval` of more than plain commands
/// counts as one), so the flattened parts are a faithful reading of the line. That invariant is
/// the guard.
fn part_unsets(f: &super::normalize::Flat, one_shell: bool) -> Vec<Vec<String>> {
    if !one_shell {
        return vec![Vec::new(); f.parts.len()];
    }
    let parts: Vec<(String, SegmentSep)> = f
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            // A line in the simple subset is split only by these.
            debug_assert!(
                i == 0 || matches!(p.sep, ";" | "&&" | "||" | "|"),
                "separator outside the simple subset: {}",
                p.sep
            );
            let sep = match p.sep {
                _ if i == 0 => SegmentSep::Start,
                ";" => SegmentSep::Semi,
                "&&" => SegmentSep::And,
                "||" => SegmentSep::Or,
                // `|`.
                _ => SegmentSep::Pipe,
            };
            (p.text.clone(), sep)
        })
        .collect();
    names_surely_unset_before(&parts)
}

/// The variables a plain `unset [-v] NAME…` part removes; `None` for anything else (`unset -f`,
/// `unset -n`, a name that is not one, or another command).
fn shell_unset_names(part: &str) -> Option<Vec<String>> {
    let words = shlex::split(part)?;
    let (first, rest) = words.split_first()?;
    if first != "unset" {
        return None;
    }
    let mut names = Vec::new();
    let mut options = true;
    for w in rest {
        if options && w == "--" {
            options = false;
        } else if options && w == "-v" {
        } else if !w.is_empty()
            && !w.starts_with(|c: char| c.is_ascii_digit())
            && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            options = false;
            names.push(w.clone());
        } else {
            return None;
        }
    }
    (!names.is_empty()).then_some(names)
}

/// What the command `stripped` inherits from a shell with `env`, when its `env -i` / `env -u`
/// changes it; `None` when it inherits the shell's whole.
fn command_inherited_env(stripped: &StrippedCommand, env: &InheritedEnv) -> Option<InheritedEnv> {
    if !stripped.env_cleared && stripped.env_unset.is_empty() {
        return None;
    }
    let base = if stripped.env_cleared {
        InheritedEnv::empty_known()
    } else {
        env.clone()
    };
    Some(base.without(&stripped.env_unset))
}

/// `env -u NAME`: the command neither inherits `name` nor keeps the line's earlier `NAME=val`.
fn env_unset_name(assignments: &mut Vec<(String, String)>, unset: &mut Vec<String>, name: &str) {
    // As spelled: the shell's names are case-sensitive (`env -u git_dir` leaves `GIT_DIR`).
    assignments.retain(|(k, _)| k != name);
    unset.push(name.to_owned());
}

/// Wrapper-stripping result for a single shell command segment.
struct StrippedCommand {
    argv: Vec<String>,
    elevated: bool,
    opaque: bool,
    opaque_inner_script: Option<String>,
    extra_scripts: Vec<String>,
    env_assignments: Vec<(String, String)>,
    /// `env -i` (`-`, `--ignore-environment`): the command inherits nothing from the shell.
    env_cleared: bool,
    /// `env -u NAME` (`--unset`): names the command does not inherit from the shell.
    env_unset: Vec<String>,
    saw_nohup: bool,
    stripped_wrapper: bool,
    chdir_override: Option<String>,
    repeated_chdir: bool,
    /// `npm exec --offline -- CMD …` was taken off: `CMD` may be a binary of the project's own
    /// `node_modules/.bin`, so the command runs code the run may have written
    /// ([`npm_exec_offline_args`]).
    npm_exec: bool,
}

/// Where the command of `npm exec --offline [-q|--no] -- CMD …` starts, after `argv[at] ==
/// "npm"`: the run's own binaries (or `PATH`'s), never a package fetched from the registry.
/// `--offline` is required (it refuses any network request) and `--` must end npm's own options;
/// any other option (`--package`, `--call`, `--yes`, a config like `--registry`) is not read.
fn npm_exec_offline_args(argv: &[String], at: usize) -> Option<usize> {
    if argv.get(at + 1).map(String::as_str) != Some("exec") {
        return None;
    }
    let mut offline = false;
    let mut i = at + 2;
    while let Some(word) = argv.get(i) {
        i += 1;
        match word.as_str() {
            "--" => return (offline && i < argv.len()).then_some(i),
            "--offline" => offline = true,
            "--no" | "-q" | "--quiet" | "--silent" | "-s" => {}
            _ => return None,
        }
    }
    None
}

/// A `NAME=value` word, or a `NAME+=value` one, which appends to the variable: its value is
/// then unknown ([`super::normalize::UNREAD_VALUE`]), as the normalizer reads an append it
/// can't work out. (It works out the ones it can; those never get here.)
fn split_env_assignment(word: &str) -> Option<(&str, &str)> {
    let (lhs, val) = word.split_once('=')?;
    let (name, append) = match lhs.strip_suffix('+') {
        Some(name) => (name, true),
        None => (lhs, false),
    };
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some((
        name,
        if append {
            super::normalize::UNREAD_VALUE
        } else {
            val
        },
    ))
}

fn is_env_assignment(word: &str) -> bool {
    split_env_assignment(word).is_some()
}

/// Whether `k=v` is a safe command-scoped `IFS` prefix directly on the `read` builtin
/// (e.g. `IFS=: read f l rest` or `IFS= read -r line`).
///
/// In POSIX `sh`/`dash`/`bash`/`zsh`, `read` is a regular builtin (not a special builtin), so a
/// command-scoped `IFS=...` prefix applies only to that `read` call and does not mutate the shell's
/// `IFS` for later commands. Standalone `IFS=:`, `IFS=: <other_cmd>`, and wrapper forms like
/// `IFS=: env read` remain disallowed.
fn is_safe_read_ifs_prefix(
    cmd0: &str,
    raw_argv0_full: &str,
    stripped_wrapper: bool,
    name: &str,
    val: &str,
) -> bool {
    cmd0 == "read"
        && raw_argv0_full == "read"
        && !stripped_wrapper
        && name == "IFS"
        && !val.contains(['$', '`', '\n', '\r', '\0'])
}

/// Short allowlist of display/locale/logging environment variables that cannot redirect execution,
/// config loading, or target paths. Any env prefix NOT on this allowlist floors at >= 85.
pub fn is_harmless_env_var(name: &str) -> bool {
    name.starts_with("LC_")
        || matches!(
            name,
            "LANG"
                | "LANGUAGE"
                | "TZ"
                | "NO_COLOR"
                | "FORCE_COLOR"
                | "CLICOLOR"
                | "CLICOLOR_FORCE"
                | "COLORTERM"
                | "TERM"
                | "COLUMNS"
                | "LINES"
                | "RUST_LOG"
                | "RUST_BACKTRACE"
                | "CI"
                | "DEBIAN_FRONTEND"
                | "NONINTERACTIVE"
                // App settings that change only what the program logs or which port it
                // listens on: no path, no code, no network target.
                | "NODE_ENV"
                | "LOG_LEVEL"
                | "PORT"
                | "NO_UPDATE_NOTIFIER"
                | "WRANGLER_SEND_METRICS"
                // How Node's test runner reports from a child run (`child`, `child-v8`): the
                // output's format only.
                | "NODE_TEST_CONTEXT"
        )
}

/// A program that runs a script or inline code of the run's own (`node`, `python3`, `sh` and
/// the other shells): with a script in the run folder, its command-map forms are
/// `shell.run.local`, which runs only inside a verified sandbox.
fn is_local_code_runtime(program: &str) -> bool {
    matches!(
        program,
        "node" | "python" | "python3" | "sh" | "bash" | "zsh" | "dash"
    )
}

/// An environment setting in front of a [`is_local_code_runtime`] program inside a verified
/// sandbox that only the run's own code reads (`NODE_TEST_CONTEXT=child-v8 node --test`,
/// `DEBUG_RETRIES=1 sh scripts/x.sh`): a plain value, under a name no runtime, loader, shell,
/// package manager or tool reads to choose what runs, where it reads or writes, or where it
/// connects. Any name that could, and any value that expands,
/// keeps the prefix disqualifying, as before ([`super::command_map::env_name_is_inert`]).
fn is_inert_runtime_env(name: &str, value: &str) -> bool {
    let plain_value = value.len() <= 256
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b',' | b':' | b'+' | b'@')
        });
    plain_value
        && super::command_map::env_name_is_inert(name)
        && !is_git_code_exec_env_var(name)
        && !is_command_value_env_var(name)
}

/// Git environment variables that redirect config, hooks, diff/pager/editor execution, or repo
/// location — escalated to `fs.write.git_hooks` (90) at minimum.
fn is_git_code_exec_env_var(name: &str) -> bool {
    name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
        || matches!(
            name,
            "GIT_CONFIG_COUNT"
                | "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_GLOBAL"
                | "GIT_CONFIG_SYSTEM"
                | "GIT_CONFIG"
                | "GIT_EXTERNAL_DIFF"
                | "GIT_PAGER"
                | "GIT_EDITOR"
                | "GIT_SEQUENCE_EDITOR"
                | "GIT_SSH"
                | "GIT_SSH_COMMAND"
                | "GIT_EXEC_PATH"
                | "GIT_ASKPASS"
                | "GIT_PROXY_COMMAND"
                | "GIT_TEMPLATE_DIR"
                | "GIT_DIR"
                | "GIT_WORK_TREE"
                | "GIT_COMMON_DIR"
                | "GIT_INDEX_FILE"
        )
}

/// Environment variables whose values are executed directly as shell commands by tools.
fn is_command_value_env_var(name: &str) -> bool {
    matches!(
        name,
        "GIT_EXTERNAL_DIFF"
            | "GIT_PAGER"
            | "GIT_EDITOR"
            | "GIT_SEQUENCE_EDITOR"
            | "GIT_SSH_COMMAND"
            | "GIT_ASKPASS"
            | "GIT_PROXY_COMMAND"
            | "PAGER"
            | "EDITOR"
            | "VISUAL"
            | "PROMPT_COMMAND"
    )
}

/// Returns true if `tok` is a short-flag cluster containing `flag_char` (e.g. `-ec`, `-uec`, `-c` for `'c'`).
fn short_flag_contains(tok: &str, flag_char: char) -> bool {
    let Some(rest) = tok.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with('-')
        && rest.chars().all(|c| c.is_ascii_alphabetic())
        && rest.contains(flag_char)
}

fn is_shell_binary(name: &str) -> bool {
    matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ash" | "csh" | "tcsh"
    )
}

/// Joins argv tokens back into a matchable command string, normalizing `argv[0]` to its basename
/// (so `/usr/local/bin/tamma dial 100` matches `Bash(tamma dial*)`).
fn join_argv_with_basename(argv: &[String]) -> String {
    argv.iter()
        .enumerate()
        .map(|(idx, a)| {
            let s = if idx == 0 {
                a.rsplit(['/', '\\']).next().unwrap_or(a.as_str())
            } else {
                a.as_str()
            };
            if s.is_empty() || s.contains(' ') || s.contains('\t') {
                format!("\"{s}\"")
            } else {
                s.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

struct XargsTemplate<'a> {
    argv: &'a [String],
    replacement: Option<&'a str>,
    // GNU treats a separate operand to -e/-l as the command, whereas other xargs variants
    // may consume it. A template we might have parsed in the wrong place cannot be checked.
    ambiguous_operand: bool,
}

/// Reads `xargs [flags...] <cmd> [args...]`, including the token used for substitution.
fn xargs_template(rest: &[String]) -> Option<XargsTemplate<'_>> {
    let mut index = 1;
    let mut replacement = None;
    let mut ambiguous_operand = false;
    while let Some(arg) = rest.get(index).map(String::as_str) {
        if arg == "--" {
            index += 1;
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        index += 1;
        if let Some(long) = arg.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            match name {
                "replace" => replacement = Some(attached.unwrap_or("{}")),
                "max-lines" | "eof" => {}
                "max-args" | "max-procs" | "delimiter" | "max-chars" | "arg-file"
                | "process-slot-var" => {
                    if attached.is_none() {
                        rest.get(index)?;
                        index += 1;
                    }
                }
                "null" | "no-run-if-empty" | "interactive" | "verbose" | "exit" | "open-tty"
                | "show-limits"
                    if attached.is_none() => {}
                _ => return None,
            }
            continue;
        }
        let flags = &arg[1..];
        for (offset, flag) in flags.bytes().enumerate() {
            if b"0oprtx".contains(&flag) {
                continue;
            }
            if !b"ILlnPdEesSJRa".contains(&flag) {
                return None;
            }
            // A value-taking flag ends the bundle. Its value is the remaining bytes or the
            // next argument. The flags already checked are ASCII, so this boundary is UTF-8 safe.
            let attached = &flags[offset + 1..];
            let value = if attached.is_empty() {
                ambiguous_operand |= matches!(flag, b'e' | b'l');
                let value = rest.get(index)?.as_str();
                index += 1;
                value
            } else {
                attached
            };
            if matches!(flag, b'I' | b'J') {
                replacement = Some(value);
            }
            break;
        }
    }
    let argv = rest.get(index..)?;
    (!argv.is_empty() && replacement != Some("")).then_some(XargsTemplate {
        argv,
        replacement,
        ambiguous_operand,
    })
}

/// One wrapper's own option grammar: `Some(true)` for an option that takes the next word as its
/// value, `Some(false)` for one that takes none (or has it attached), `None` for any option the
/// wrapper's grammar does not list. Only options that change timing, priority or buffering are
/// listed: `time` takes `-p` alone, because `-o`/`--output`/`-a` write a file (H4).
fn wrapper_option(base: &str, flag: &str) -> Option<bool> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let attached = |prefix: &str| flag.strip_prefix(prefix).is_some_and(|v| !v.is_empty());
    match base {
        "time" => (flag == "-p").then_some(false),
        "nice" => match flag {
            "-n" => Some(true),
            _ if flag.strip_prefix("-n").is_some_and(digits)
                || flag.strip_prefix('-').is_some_and(digits)
                || flag
                    .strip_prefix("--adjustment=")
                    .is_some_and(|v| digits(v.trim_start_matches('-'))) =>
            {
                Some(false)
            }
            _ => None,
        },
        "timeout" => match flag {
            "-s" | "-k" => Some(true),
            "--preserve-status" | "--foreground" | "-v" | "--verbose" => Some(false),
            _ if attached("-s")
                || attached("-k")
                || attached("--signal=")
                || attached("--kill-after=") =>
            {
                Some(false)
            }
            _ => None,
        },
        "stdbuf" => match flag {
            "-i" | "-o" | "-e" => Some(true),
            _ if ["-i", "-o", "-e", "--input=", "--output=", "--error="]
                .iter()
                .any(|p| attached(p)) =>
            {
                Some(false)
            }
            _ => None,
        },
        "command" => (flag == "-p").then_some(false),
        _ => None,
    }
}

fn strip_wrappers_argv(
    matrix: &ActionMatrix,
    argv: Vec<String>,
    here_string: Option<&str>,
) -> StrippedCommand {
    if argv.is_empty() {
        return StrippedCommand {
            argv: Vec::new(),
            elevated: false,
            opaque: false,
            opaque_inner_script: None,
            extra_scripts: Vec::new(),
            env_assignments: Vec::new(),
            env_cleared: false,
            env_unset: Vec::new(),
            saw_nohup: false,
            stripped_wrapper: false,
            chdir_override: None,
            repeated_chdir: false,
            npm_exec: false,
        };
    }

    let strip_set: BTreeSet<&str> = matrix.wrappers.strip.iter().map(String::as_str).collect();
    let elevate_set: BTreeSet<&str> = matrix.wrappers.elevate.iter().map(String::as_str).collect();
    let opaque_list: Vec<&str> = matrix.wrappers.opaque.iter().map(String::as_str).collect();

    let mut i = 0;
    let mut elevated = false;
    let mut saw_nohup = false;
    let mut stripped_wrapper = false;
    let mut env_assignments: Vec<(String, String)> = Vec::new();
    let mut env_cleared = false;
    let mut env_unset: Vec<String> = Vec::new();
    let mut extra_scripts: Vec<String> = Vec::new();
    let mut wrapper_opaque = false;
    let mut chdir_override: Option<String> = None;
    let mut repeated_chdir = false;
    let mut npm_exec = false;

    while i < argv.len() {
        let word = argv[i].as_str();
        // Leading KEY=VAL assignment (unless it's the only token).
        if let Some((k, v)) = split_env_assignment(word) {
            if i + 1 < argv.len() {
                env_assignments.push((k.to_owned(), v.to_owned()));
                i += 1;
                continue;
            }
        }
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word);

        // `npm exec --offline -- CMD …` runs `CMD` as written (from the project's
        // `node_modules/.bin` first): the command is `CMD`, floored where it is classified.
        // Only a trusted `npm` (by name, or in a system bin folder): `./npm` or a copy in the
        // scratch folder is a program of its own, which `untrusted_command_path` judges.
        if base == "npm" && is_trusted_command_path(word) {
            if let Some(at) = npm_exec_offline_args(&argv, i) {
                npm_exec = true;
                stripped_wrapper = true;
                i = at;
                continue;
            }
        }

        // `su -c "<cmd>"` (or `su -lc`, `su -ec`, etc.)
        if base == "su" && elevate_set.contains("su -c") {
            let mut j = i + 1;
            let mut script: Option<String> = None;
            while j < argv.len() {
                if short_flag_contains(&argv[j], 'c') {
                    if let Some(cmd) = argv.get(j + 1) {
                        script = Some(cmd.clone());
                    }
                    break;
                }
                j += 1;
            }
            if let Some(cmd) = script {
                let inner_tokens = shlex::split(&cmd)
                    .unwrap_or_else(|| cmd.split_whitespace().map(str::to_owned).collect());
                let mut sub = strip_wrappers_argv(matrix, inner_tokens, None);
                sub.elevated = true;
                sub.saw_nohup |= saw_nohup;
                sub.stripped_wrapper = true;
                sub.opaque |= wrapper_opaque;
                sub.env_assignments.extend(env_assignments);
                sub.extra_scripts.extend(extra_scripts);
                sub.repeated_chdir |=
                    repeated_chdir || (chdir_override.is_some() && sub.chdir_override.is_some());
                if sub.chdir_override.is_none() {
                    sub.chdir_override = chdir_override;
                }
                sub.npm_exec |= npm_exec;
                return sub;
            }
        }

        if elevate_set.contains(base) {
            elevated = true;
            stripped_wrapper = true;
            i += 1;
            if base == "runas" {
                // Windows `runas /user:admin /noprofile <cmd>` uses `/flag` syntax.
                while i < argv.len() && argv[i].starts_with('/') {
                    i += 1;
                }
            } else {
                while i < argv.len() && (argv[i].starts_with('-') || is_env_assignment(&argv[i])) {
                    if let Some((k, v)) = split_env_assignment(&argv[i]) {
                        env_assignments.push((k.to_owned(), v.to_owned()));
                        i += 1;
                        continue;
                    }
                    let flag = argv[i].as_str();
                    i += 1;
                    if flag == "--" {
                        break;
                    }
                    if matches!(flag, "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-U")
                        && i < argv.len()
                    {
                        i += 1;
                    }
                }
            }
            continue;
        }

        if strip_set.contains(base) {
            // Bare `env` / `env -0` / `env -u X` (no inner command after flags/assignments)
            // is NOT a wrapper — it dumps environment variables (`fs.read.secrets`, 101).
            // `env -S '<cmd>' ...` / `env --split-string='<cmd>' ...` executes the split string!
            // Structural rule B5: any `env` option other than plain `NAME=val` (`-C`/`--chdir`,
            // `-P`/`-P...`, `-S`, `-i`, `-u`, etc.) floors at 85 (`wrapper_opaque = true`), and
            // `-C`/`--chdir` also updates `chdir_override` so inner relative paths resolve there.
            if base == "env" {
                let mut probe = i + 1;
                let mut local_envs = Vec::new();
                let mut split_string_arg: Option<String> = None;
                let mut saw_env_option = false;
                while probe < argv.len()
                    && (argv[probe].starts_with('-') || is_env_assignment(&argv[probe]))
                {
                    if let Some((k, v)) = split_env_assignment(&argv[probe]) {
                        local_envs.push((k.to_owned(), v.to_owned()));
                        probe += 1;
                        continue;
                    }
                    saw_env_option = true;
                    let flag = argv[probe].as_str();
                    probe += 1;
                    if flag == "--" {
                        break;
                    }
                    if matches!(flag, "-S" | "--split-string") {
                        if let Some(s) = argv.get(probe) {
                            split_string_arg = Some(s.clone());
                            probe += 1;
                        }
                        continue;
                    }
                    if let Some(s) = flag
                        .strip_prefix("--split-string=")
                        .or_else(|| flag.strip_prefix("-S").filter(|r| !r.is_empty()))
                    {
                        split_string_arg = Some(s.to_owned());
                        continue;
                    }
                    if matches!(flag, "-C" | "--chdir") {
                        if let Some(dir) = argv.get(probe) {
                            repeated_chdir |= chdir_override.replace(dir.clone()).is_some();
                            probe += 1;
                        }
                        continue;
                    }
                    if let Some(dir) = flag
                        .strip_prefix("--chdir=")
                        .or_else(|| flag.strip_prefix("-C").filter(|r| !r.is_empty()))
                    {
                        repeated_chdir |= chdir_override.replace(dir.to_owned()).is_some();
                        continue;
                    }
                    if flag == "-P" && probe < argv.len() {
                        probe += 1;
                        continue;
                    }
                    if flag.starts_with("-P") && flag.len() > 2 {
                        continue;
                    }
                    // `env` unsets before it sets its own `NAME=val`: `-i` drops what the shell
                    // and the line's earlier assignments gave, `-u NAME` that one name.
                    if matches!(flag, "-" | "--ignore-environment") {
                        env_assignments.clear();
                        env_unset.clear();
                        env_cleared = true;
                        continue;
                    }
                    if let Some(name) = flag.strip_prefix("--unset=") {
                        env_unset_name(&mut env_assignments, &mut env_unset, name);
                        continue;
                    }
                    if flag == "--unset" {
                        if let Some(name) = argv.get(probe) {
                            env_unset_name(&mut env_assignments, &mut env_unset, name);
                            probe += 1;
                        }
                        continue;
                    }
                    // A cluster of short options (`-i`, `-0v`, `-iu NAME`, `-uNAME`).
                    if let Some(cluster) = flag.strip_prefix('-').filter(|c| !c.starts_with('-')) {
                        for (at, c) in cluster.char_indices() {
                            match c {
                                'i' => {
                                    env_assignments.clear();
                                    env_unset.clear();
                                    env_cleared = true;
                                }
                                '0' | 'v' => {}
                                'u' => {
                                    let rest = &cluster[at + 1..];
                                    if !rest.is_empty() {
                                        env_unset_name(&mut env_assignments, &mut env_unset, rest);
                                    } else if let Some(name) = argv.get(probe) {
                                        env_unset_name(&mut env_assignments, &mut env_unset, name);
                                        probe += 1;
                                    }
                                    break;
                                }
                                // An option this reader does not take apart: what it leaves set
                                // is unknown, so nothing more is removed.
                                _ => break,
                            }
                        }
                    }
                }
                if saw_env_option {
                    wrapper_opaque = true;
                }
                if let Some(split_str) = split_string_arg {
                    env_assignments.extend(local_envs);
                    wrapper_opaque = true;
                    // `env -S 'rm -rf ~' ls` executes `rm -rf ~ ls`; classify the split command!
                    let combined = if probe < argv.len() {
                        format!("{split_str} {}", shell_quote_argv(&argv[probe..]))
                    } else {
                        split_str.clone()
                    };
                    extra_scripts.push(split_str);
                    extra_scripts.push(combined);
                    i = probe;
                    continue;
                }
                if probe >= argv.len() {
                    break;
                }
                stripped_wrapper = true;
                env_assignments.extend(local_envs);
                i = probe;
                continue;
            }
            // `exec` with a command (`exec rm -rf ~`, `exec -a foo cmd`, `exec -- cmd`) is a
            // transparent wrapper; bare `exec 3<file` (only redirects, no command) stops here.
            if base == "exec" {
                let mut probe = i + 1;
                while probe < argv.len() && argv[probe].starts_with('-') {
                    let flag = argv[probe].as_str();
                    probe += 1;
                    if flag == "--" {
                        break;
                    }
                    if flag == "-a" && probe < argv.len() {
                        probe += 1;
                    }
                }
                if probe >= argv.len() {
                    break;
                }
                stripped_wrapper = true;
                i = probe;
                continue;
            }
            if base == "nohup" {
                saw_nohup = true;
            }
            // `command -v NAME` / `command -V NAME` looks a name up and runs nothing: it is the
            // command itself, not a wrapper.
            if base == "command"
                && argv
                    .get(i + 1)
                    .is_some_and(|f| matches!(f.as_str(), "-v" | "-V"))
            {
                break;
            }
            stripped_wrapper = true;
            i += 1;
            while i < argv.len() && argv[i].starts_with('-') {
                let flag = argv[i].as_str();
                i += 1;
                if flag == "--" {
                    break;
                }
                match wrapper_option(base, flag) {
                    Some(true) if i < argv.len() => i += 1,
                    Some(_) => {}
                    // An option this wrapper's grammar does not list (`time -o FILE` writes a
                    // file): the wrapper is opaque (B5).
                    None => wrapper_opaque = true,
                }
            }
            if base == "timeout" && i < argv.len() {
                // Skip duration operand (e.g. `timeout 30s cmd`).
                i += 1;
            }
            continue;
        }

        break;
    }

    let rest = if i < argv.len() {
        argv[i..].to_vec()
    } else {
        Vec::new()
    };

    // Detect opaque wrappers driven by `[wrappers].opaque` plus common shells (`-c` clusters, `<<<`).
    let mut opaque = wrapper_opaque;
    let mut opaque_inner_script = None;
    if let Some(first) = rest
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    {
        let second = rest.get(1).map(String::as_str);

        // Check `matrix.wrappers.opaque` entries (single-word like `eval`/`xargs`/`npx`/`ssh`,
        // or two-word like `docker exec`, `sh -c`, `bash -c`).
        for entry in &opaque_list {
            let parts: Vec<&str> = entry.split_whitespace().collect();
            match parts.as_slice() {
                [w] if *w == first => {
                    opaque = true;
                }
                [w1, w2] if *w1 == first && second == Some(*w2) => {
                    opaque = true;
                }
                _ => {}
            }
        }

        if is_shell_binary(first) {
            let mut j = 1usize;
            while j < rest.len() {
                let arg = rest[j].as_str();
                if !arg.starts_with(['-', '+']) || matches!(arg, "-" | "--") {
                    break;
                }
                if matches!(arg, "-o" | "+o" | "-O" | "+O") {
                    j += 2;
                    continue;
                }
                if short_flag_contains(arg, 'c') {
                    opaque = true;
                    let args = &rest[j + 1..];
                    opaque_inner_script = super::normalize::c_script_operand(args.iter().map(Some))
                        .map(|index| args[index].clone());
                    break;
                }
                j += 1;
            }
            if opaque_inner_script.is_none() {
                if let Some(hs) = here_string {
                    opaque = true;
                    opaque_inner_script = Some(hs.to_owned());
                }
            }
        } else if first == "eval" {
            opaque = true;
            if rest.len() > 1 {
                opaque_inner_script = Some(rest[1..].join(" "));
            }
        } else if first == "xargs" {
            opaque = true;
            opaque_inner_script =
                xargs_template(&rest).map(|template| join_argv_with_basename(template.argv));
        }
    }

    StrippedCommand {
        argv: rest,
        elevated,
        opaque,
        opaque_inner_script,
        extra_scripts,
        env_assignments,
        env_cleared,
        env_unset,
        saw_nohup,
        stripped_wrapper,
        chdir_override,
        repeated_chdir,
        npm_exec,
    }
}

/// Advances past an ANSI-C single-quoted string `$'...'` starting at `i` (where `bytes[i] == b'$'`
/// and `bytes[i + 1] == b'\''`), honoring `\` escapes (`\'`, `\\`, `\x72`, etc.). Returns the index
/// immediately after the closing `'`, or `None` if unclosed.
fn skip_ansi_c_single_quote(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'$') || bytes.get(i + 1) != Some(&b'\'') {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == b'\'' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

/// Shell word separator predicate (H3): ONLY ASCII space, tab, and newline separate words in
/// bash and zsh. Control bytes such as `\r`, `\f`, `\v`, NUL, and ESC are word characters, never
/// whitespace.
#[inline]
fn is_shell_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

/// Returns true if byte index `i` is a word boundary where `#` starts a shell comment.
/// Note: `{` is intentionally excluded because `${#VAR}` is parameter length, never a comment.
fn is_comment_start(bytes: &[u8], i: usize) -> bool {
    bytes.get(i) == Some(&b'#')
        && (i == 0
            || is_shell_ws(bytes[i - 1])
            || matches!(bytes[i - 1], b';' | b'&' | b'|' | b'('))
}

/// Skips from `#` to the next `\n` (leaving `\n` for the caller to consume) or EOF.
fn skip_shell_comment(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < bytes.len() && bytes[j] != b'\n' {
        j += 1;
    }
    j
}

/// Returns true if `&` at `i` is a lone background/command-separator operator (NOT `&&`, `>&`,
/// `<&`, `&>`, or `|&`).
fn is_lone_background_amp(bytes: &[u8], i: usize) -> bool {
    if bytes.get(i) != Some(&b'&') {
        return false;
    }
    let next = bytes.get(i + 1).copied();
    let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
    !matches!(next, Some(b'&') | Some(b'>'))
        && !matches!(prev, Some(b'>') | Some(b'<') | Some(b'|'))
}

/// Positive "simple subset" grammar gate (A'): returns `true` ONLY when `command` consists
/// strictly of simple commands joined by `;`, `&&`, `||`, `|`, or `\n`, using only plain words,
/// safe single/double quotes, plain `$NAME` variables, last-segment non-dot globs, and the
/// allowlisted redirection forms (`>`, `>>`, `<`, `2>&1`, `>&2`, `1>&2`, `>/dev/null`,
/// `2>/dev/null`, `&>/dev/null`, `>/dev/stdout`, `>/dev/stderr`). Anything outside this subset
/// floors at `shell.run` (85) while deeper analysis still runs to catch 90/95/101 escalations.
pub(super) fn is_in_simple_subset(command: &str) -> bool {
    let bytes = command.as_bytes();
    // H3: Any control byte other than `\t` and `\n` (`\r`, `\f`, `\v`, NUL, ESC, DEL, etc.)
    // puts the command outside the simple subset -> floor 85.
    if bytes
        .iter()
        .any(|&b| (b < 0x20 && !matches!(b, b'\t' | b'\n')) || b == 0x7f)
    {
        return false;
    }
    let mut i = 0usize;
    let mut at_cmd_start = true;
    // Inside an `echo`'s words: a `[…]` glob there only changes what it prints.
    let mut echo_args = false;

    let is_boundary = |idx: usize| -> bool {
        bytes
            .get(idx)
            .is_none_or(|b| is_shell_ws(*b) || matches!(*b, b';' | b'&' | b'|' | b'<' | b'>'))
    };

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        // `#` at word boundary starts a comment to `\n`.
        if b == b'#' {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'\n' || b == b';' {
            i += 1;
            at_cmd_start = true;
            echo_args = false;
            continue;
        }
        if b == b'&' {
            if bytes.get(i + 1) == Some(&b'&') {
                i += 2;
                at_cmd_start = true;
                echo_args = false;
                continue;
            }
            // Only `&>/dev/null` or `&> /dev/null` is allowed for `&>`.
            if bytes.get(i + 1) == Some(&b'>') {
                let mut j = i + 2;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if command[j..].starts_with("/dev/null") && is_boundary(j + "/dev/null".len()) {
                    i = j + "/dev/null".len();
                    continue;
                }
                return false;
            }
            // Lone `&` (backgrounding) is outside the simple subset.
            return false;
        }
        if b == b'|' {
            if bytes.get(i + 1) == Some(&b'|') {
                i += 2;
                at_cmd_start = true;
                echo_args = false;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'&') {
                // `|&` is outside the simple subset.
                return false;
            }
            i += 1;
            at_cmd_start = true;
            echo_args = false;
            continue;
        }

        // Exact allowlisted fd-dup and std-stream/null redirections.
        let rest = &command[i..];
        let mut matched_fixed_redir = false;
        for fixed in ["2>&1", "1>&2", ">&2"] {
            if rest.starts_with(fixed) && is_boundary(i + fixed.len()) {
                i += fixed.len();
                matched_fixed_redir = true;
                break;
            }
        }
        if matched_fixed_redir {
            continue;
        }
        for (prefix, allowed_targets) in [
            ("2>", &["/dev/null", "/dev/stderr"][..]),
            ("1>", &["/dev/null", "/dev/stdout"][..]),
        ] {
            if rest.starts_with(prefix) && !rest[prefix.len()..].starts_with(['>', '&', '|']) {
                let mut j = i + prefix.len();
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                let mut ok = false;
                for tgt in allowed_targets {
                    if command[j..].starts_with(tgt) && is_boundary(j + tgt.len()) {
                        i = j + tgt.len();
                        ok = true;
                        break;
                    }
                }
                if ok {
                    matched_fixed_redir = true;
                    break;
                }
                // Any other target is a file the part writes, as `>` to one simple word: the
                // redirect's own rules judge where it writes (gridcalc v0.1.54 ask 37,
                // `node src/server.js > "$D/srv.out" 2> "$D/srv.err" &`).
                i = j;
                if parse_simple_word(bytes, &mut i, false).is_none() {
                    return false;
                }
                matched_fixed_redir = true;
                break;
            }
        }
        if matched_fixed_redir {
            continue;
        }

        // Plain `>`, `>>`, `<` redirections to a single simple word.
        if b == b'>' || b == b'<' {
            let next = bytes.get(i + 1).copied();
            if b == b'<' && matches!(next, Some(b'<') | Some(b'>') | Some(b'&') | Some(b'(')) {
                return false;
            }
            if b == b'>' && matches!(next, Some(b'&') | Some(b'|') | Some(b'(')) {
                return false;
            }
            i += if b == b'>' && next == Some(b'>') {
                2
            } else {
                1
            };
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            if parse_simple_word(bytes, &mut i, false).is_none() {
                return false;
            }
            continue;
        }

        // Parse a simple word and enforce word/glob/reserved-word rules.
        let Some((word, saw_quotes)) = parse_simple_word(bytes, &mut i, echo_args) else {
            return false;
        };
        // Reject any unlisted fd-prefixed redirection like `3>foo` or `0<bar`.
        if !saw_quotes
            && !word.is_empty()
            && word.bytes().all(|c| c.is_ascii_digit())
            && matches!(bytes.get(i), Some(b'>' | b'<'))
        {
            return false;
        }
        if at_cmd_start {
            if !saw_quotes && is_env_assignment(&word) {
                continue;
            }
            if !saw_quotes
                && matches!(
                    word.as_str(),
                    "case"
                        | "esac"
                        | "if"
                        | "then"
                        | "elif"
                        | "else"
                        | "fi"
                        | "for"
                        | "while"
                        | "until"
                        | "do"
                        | "done"
                        | "select"
                        | "coproc"
                        | "function"
                        | "in"
                        | "{"
                        | "}"
                        | "[["
                        | "]]"
                        | "!"
                )
            {
                return false;
            }
            at_cmd_start = false;
            echo_args = !saw_quotes && word == "echo";
        }
    }

    true
}

/// Parses one word in the A' simple-subset grammar, enforcing allowed characters, quote rules
/// (no `\`, `$(`, `${`, or backtick inside `"..."`), plain `$NAME` variable syntax, and the
/// last-segment non-dot glob restriction. With `brackets`, an unquoted `[` or `]` is a glob
/// character too.
fn parse_simple_word(bytes: &[u8], idx: &mut usize, brackets: bool) -> Option<(String, bool)> {
    let mut i = *idx;
    if i >= bytes.len() {
        return None;
    }
    let mut word = String::new();
    let mut saw_any = false;
    let mut saw_quotes = false;
    let mut unquoted_glob_positions: Vec<usize> = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if is_shell_ws(b) || matches!(b, b';' | b'&' | b'|' | b'<' | b'>') {
            break;
        }
        // H4: An unquoted leading `=` triggers zsh `EQUALS` command-path expansion (`=ls`, `=git`).
        if !saw_any && b == b'=' {
            return None;
        }
        if b == b'\'' {
            saw_any = true;
            saw_quotes = true;
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'\'' {
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            word.push_str(&String::from_utf8_lossy(&bytes[start..i]));
            i += 1;
            continue;
        }
        if b == b'"' {
            saw_any = true;
            saw_quotes = true;
            i += 1;
            // The quoted text's bytes, decoded once at the closing quote: a byte of a
            // multi-byte character pushed as a `char` would be another character.
            let mut quoted: Vec<u8> = Vec::new();
            while i < bytes.len() && bytes[i] != b'"' {
                let c = bytes[i];
                // A backslash that makes `"`, `\`, `$` or `` ` `` itself is one literal
                // character (a loop's value spliced next to an unknown one, gridcalc v0.1.54
                // ask 42: `echo "$n $t  data-testid=\"sort-asc\""`).
                if c == b'\\' && matches!(bytes.get(i + 1), Some(b'"' | b'\\' | b'$' | b'`')) {
                    quoted.push(bytes[i + 1]);
                    i += 2;
                    continue;
                }
                // Disallow any other `\`, backticks, `$(`, and `${` inside double quotes.
                if c == b'\\' || c == b'`' {
                    return None;
                }
                if c == b'$' && matches!(bytes.get(i + 1), Some(b'(' | b'{')) {
                    return None;
                }
                quoted.push(c);
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            word.push_str(&rebuilt_text(quoted));
            i += 1;
            continue;
        }
        if b == b'$' {
            // Only plain `$NAME` variable expansion (`[A-Za-z_][A-Za-z0-9_]*`).
            // Rejects `$(...)`, `${...}`, `$'...'`, `$"..."`, `$((...))`, `$1`, `$@`, etc.
            let &first = bytes.get(i + 1)?;
            if !(first.is_ascii_alphabetic() || first == b'_') {
                return None;
            }
            saw_any = true;
            word.push('$');
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                word.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }
        if b == b'*' || b == b'?' || (brackets && matches!(b, b'[' | b']')) {
            saw_any = true;
            unquoted_glob_positions.push(word.len());
            word.push(b as char);
            i += 1;
            continue;
        }
        // Allow literal git reflog/stash index suffix `@{<digits>}` (e.g. `stash@{0}`, `HEAD@{1}`):
        // contains only digits inside `{...}` (no `,`, no `..`), so bash/zsh/sh never brace-expand
        // or glob it.
        if b == b'@' && bytes.get(i + 1) == Some(&b'{') {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && bytes.get(j) == Some(&b'}') {
                saw_any = true;
                for &ch in &bytes[i..=j] {
                    word.push(ch as char);
                }
                i = j + 1;
                continue;
            }
        }
        // A git object peel `REV^{tree}` (`^{commit}`, `^{blob}`, `^{tag}`, `^{object}`, `^{}`)
        // after a revision: no comma or `..` inside the braces, so no shell expands it, and a
        // `^` straight before `{` is no zsh `EXTENDED_GLOB` negation of a name.
        if b == b'^' && saw_any && bytes.get(i + 1) == Some(&b'{') {
            let close = bytes[i + 2..].iter().position(|&c| c == b'}');
            if let Some(len) = close {
                let inner = &bytes[i + 2..i + 2 + len];
                if matches!(
                    inner,
                    b"" | b"tree" | b"commit" | b"blob" | b"tag" | b"object"
                ) {
                    for &ch in &bytes[i..i + 3 + len] {
                        word.push(ch as char);
                    }
                    i += 3 + len;
                    continue;
                }
            }
        }
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'.' | b'/' | b'=' | b':' | b',' | b'@' | b'%' | b'+' | b'~' | b'-'
            )
        {
            saw_any = true;
            word.push(b as char);
            i += 1;
            continue;
        }
        // Any other unquoted character (`(`, `)`, `[`, `]`, `{`, `}`, `!`, `#`, `^`, `\`, `` ` ``,
        // etc.) is outside the simple subset.
        return None;
    }

    if !saw_any {
        return None;
    }

    // A'3 glob rule: every unquoted `*`/`?` must sit in the last path segment and that segment
    // must not begin with `.`.
    if !unquoted_glob_positions.is_empty() {
        if word.ends_with('/') {
            return None;
        }
        let last_slash = word.rfind('/');
        if let Some(slash_pos) = last_slash {
            if unquoted_glob_positions.iter().any(|&pos| pos < slash_pos) {
                return None;
            }
        }
        let last_seg = match last_slash {
            Some(slash_pos) => &word[slash_pos + 1..],
            None => word.as_str(),
        };
        if last_seg.starts_with('.') {
            return None;
        }
    }

    *idx = i;
    Some((word, saw_quotes))
}

/// Structural fail-closed syntax validator (A1): checks that every quote (`'...'`, `"..."`,
/// `$'...'`, `$"..."`), backtick, command/process substitution (`$(...)`, `<(...)`, `>(...)`),
/// and subshell `(...)` is properly balanced outside comments and escapes. Any unbalanced or
/// unclosed construct returns `false` so classification fails closed to `unknown` (101).
fn validate_shell_syntax(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut paren_depth: usize = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                if i + 1 >= bytes.len() {
                    return false;
                }
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
                i += 1;
                continue;
            }
            if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                // Validate balanced inner `$(...)` inside double quotes.
                let mut depth = 1usize;
                let mut j = i + 2;
                let mut sq = false;
                let mut dq = false;
                while j < bytes.len() && depth > 0 {
                    let c = bytes[j];
                    if sq {
                        if c == b'\'' {
                            sq = false;
                        }
                        j += 1;
                        continue;
                    }
                    if !dq && c == b'$' && bytes.get(j + 1) == Some(&b'\'') {
                        match skip_ansi_c_single_quote(bytes, j) {
                            Some(end) => {
                                j = end;
                                continue;
                            }
                            None => return false,
                        }
                    }
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if !dq && c == b'\'' {
                        sq = true;
                    } else if c == b'"' {
                        dq = !dq;
                    } else if !dq {
                        if c == b'(' {
                            depth += 1;
                        } else if c == b')' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    j += 1;
                }
                if depth != 0 || sq || dq {
                    return false;
                }
                i = j + 1;
                continue;
            }
            if b == b'`' {
                let mut j = i + 1;
                let mut closed = false;
                while j < bytes.len() {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'`' {
                        closed = true;
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                if !closed {
                    return false;
                }
                i = j;
                continue;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if is_comment_start(bytes, i) {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            match skip_ansi_c_single_quote(bytes, i) {
                Some(end) => {
                    i = end;
                    continue;
                }
                None => return false,
            }
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            in_double = true;
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'`' => {
                in_backtick = true;
                i += 1;
            }
            b'$' | b'<' | b'>' if bytes.get(i + 1) == Some(&b'(') => {
                paren_depth += 1;
                i += 2;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                if paren_depth == 0 {
                    return false;
                }
                paren_depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    !in_single && !in_double && !in_backtick && paren_depth == 0
}

/// Extracts unique inner commands from `$(...)`, `` `...` ``, `<(...)`, and `>(...)` outside
/// single quotes, ANSI-C `$'...'` quotes, and comments, returning `(unique_inner_commands, exceeded_or_malformed)`.
/// Skips bare `pwd` (`$(pwd)` / `` `pwd` ``) which is expanded as `$PWD` during path resolution.
/// Sets `exceeded_or_malformed = true` on unbalanced quotes/brackets or when complexity bounds
/// are exceeded so callers fail closed to `unknown` (101).
fn extract_shell_substitutions(command: &str) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut exceeded_bounds = false;
    let bytes = command.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && is_comment_start(bytes, i) {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            match skip_ansi_c_single_quote(bytes, i) {
                Some(end) => {
                    i = end;
                    continue;
                }
                None => return (out, true),
            }
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            in_double = true;
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        // `$(...)`, `<(...)`, `>(...)`
        let is_paren_sub = ((b == b'$') || (!in_double && (b == b'<' || b == b'>')))
            && bytes.get(i + 1) == Some(&b'(');
        if is_paren_sub {
            let start = i + 2;
            let mut depth = 1usize;
            let mut max_depth = 1usize;
            let mut j = start;
            let mut sub_sq = false;
            let mut sub_dq = false;
            while j < bytes.len() && depth > 0 {
                let c = bytes[j];
                if sub_sq {
                    if c == b'\'' {
                        sub_sq = false;
                    }
                    j += 1;
                    continue;
                }
                if !sub_dq && c == b'$' && bytes.get(j + 1) == Some(&b'\'') {
                    match skip_ansi_c_single_quote(bytes, j) {
                        Some(end) => {
                            j = end;
                            continue;
                        }
                        None => return (out, true),
                    }
                }
                if c == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if c == b'\'' && !sub_dq {
                    sub_sq = true;
                } else if c == b'"' {
                    sub_dq = !sub_dq;
                } else if !sub_dq {
                    if c == b'(' {
                        depth += 1;
                        if depth > max_depth {
                            max_depth = depth;
                        }
                    } else if c == b')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                j += 1;
            }
            if depth != 0 || max_depth > MAX_SHELL_RECURSION {
                exceeded_bounds = true;
            } else {
                let inner = command[start..j].trim();
                if !inner.is_empty() && inner != "pwd" && seen.insert(inner.to_owned()) {
                    if out.len() >= MAX_SUBSTITUTIONS_PER_LEVEL {
                        exceeded_bounds = true;
                    } else {
                        out.push(inner.to_owned());
                    }
                }
            }
            i = if j < bytes.len() { j + 1 } else { j };
            continue;
        }
        // Backtick command substitution `` `...` ``
        if b == b'`' {
            let start = i + 1;
            let mut j = start;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'`' {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if !closed {
                return (out, true);
            }
            let inner = command[start..j].trim();
            if !inner.is_empty() && inner != "pwd" && seen.insert(inner.to_owned()) {
                if out.len() >= MAX_SUBSTITUTIONS_PER_LEVEL {
                    exceeded_bounds = true;
                } else {
                    out.push(inner.to_owned());
                }
            }
            i = if j < bytes.len() { j + 1 } else { j };
            continue;
        }
        i += 1;
    }
    if in_single || in_double {
        exceeded_bounds = true;
    }
    (out, exceeded_bounds)
}

/// Removes unquoted process substitutions (`>(...)` / `<(...)`, plus an immediately preceding
/// `>` / `>>` / `<` operator if it only feeds the process substitution) after their inner scripts
/// have already been extracted for classification.
fn strip_process_substitutions(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    // The end of the whole character that starts at byte `i`: `i` moves by whole characters,
    // so slicing never lands inside one.
    let char_end = |i: usize| -> usize {
        segment
            .get(i..)
            .and_then(|s| s.chars().next())
            .map_or(i + 1, |c| i + c.len_utf8())
            .min(segment.len())
    };

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                let end = char_end(i + 1);
                out.push_str(&segment[i..end]);
                i = end;
                continue;
            }
            if b == q {
                quote = None;
            }
            let end = char_end(i);
            out.push_str(&segment[i..end]);
            i = end;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                out.push_str(&segment[i..end]);
                i = end;
                continue;
            }
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            quote = Some(b'"');
            out.push_str("$\"");
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let end = char_end(i + 1);
            out.push_str(&segment[i..end]);
            i = end;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if (b == b'>' || b == b'<') && bytes.get(i + 1) == Some(&b'(') {
            // Trim trailing `>` / `>>` / `<` feeding this process substitution (e.g. `> >(...)`).
            let trimmed = out.trim_end();
            if let Some(without_op) = trimmed
                .strip_suffix(">>")
                .or_else(|| trimmed.strip_suffix('>'))
                .or_else(|| trimmed.strip_suffix('<'))
            {
                out.truncate(without_op.len());
            }
            let mut depth = 1usize;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            i = j;
            continue;
        }
        let end = char_end(i);
        out.push_str(&segment[i..end]);
        i = end;
    }
    out
}

/// Splits a shell command into top-level segments separated by `;`, `&&`, `||`, `|`, `|&`, lone `&`,
/// or `\n` outside quotes (`'...'`, `"..."`, `$'...'`, `$"..."`), comments, and nested substitutions,
/// recording whether each segment is a pipe RHS and whether any lone `&` background operator was seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentSep {
    Start,
    And,  // &&
    Or,   // ||
    Semi, // ; or \n or &
    Pipe, // | or |&
}

struct ShellSegment {
    text: String,
    sep_before: SegmentSep,
}

impl ShellSegment {
    fn is_pipe_rhs(&self) -> bool {
        self.sep_before == SegmentSep::Pipe
    }
}

fn trim_shell_ws(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\n'])
}

fn split_shell_segments(command: &str) -> (Vec<ShellSegment>, bool) {
    let mut out = Vec::new();
    let bytes = command.as_bytes();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut paren_depth: usize = 0;
    let mut in_backtick = false;
    let mut next_sep = SegmentSep::Start;
    let mut saw_background_amp = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if in_backtick {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        if is_comment_start(bytes, i) {
            if paren_depth == 0 {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                next_sep = SegmentSep::Semi;
                i = skip_shell_comment(bytes, i);
                start = i;
                continue;
            }
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                i = end;
                continue;
            }
            break;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            quote = Some(b'"');
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'`' => {
                in_backtick = true;
                i += 1;
            }
            // Skip `$(...)`, `<(...)`, `>(...)` so inner `;` / `|` don't split the outer command.
            b'$' | b'<' | b'>' if bytes.get(i + 1) == Some(&b'(') => {
                paren_depth += 1;
                i += 2;
            }
            b'(' if paren_depth > 0 => {
                paren_depth += 1;
                i += 1;
            }
            b')' if paren_depth > 0 => {
                paren_depth -= 1;
                i += 1;
            }
            // `>|`, `>&`, `<&`, `&>` are redirections, NOT command separators!
            b'>' if paren_depth == 0 && matches!(bytes.get(i + 1), Some(&b'|') | Some(&b'&')) => {
                i += 2;
            }
            b'<' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'&') => {
                i += 2;
            }
            b'&' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'>') => {
                i += 2;
            }
            b';' | b'\n' if paren_depth == 0 => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                next_sep = SegmentSep::Semi;
                i += 1;
                start = i;
            }
            b'|' if paren_depth == 0 => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                if bytes.get(i + 1) == Some(&b'|') {
                    next_sep = SegmentSep::Or;
                    i += 2;
                } else if bytes.get(i + 1) == Some(&b'&') {
                    // Bash `|&` pipes both stdout and stderr.
                    next_sep = SegmentSep::Pipe;
                    i += 2;
                } else {
                    next_sep = SegmentSep::Pipe;
                    i += 1;
                }
                start = i;
            }
            b'&' if paren_depth == 0 && bytes.get(i + 1) == Some(&b'&') => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                next_sep = SegmentSep::And;
                i += 2;
                start = i;
            }
            b'&' if paren_depth == 0 && is_lone_background_amp(bytes, i) => {
                let seg = trim_shell_ws(&command[start..i]);
                if !seg.is_empty() {
                    out.push(ShellSegment {
                        text: seg.to_owned(),
                        sep_before: next_sep,
                    });
                }
                saw_background_amp = true;
                next_sep = SegmentSep::Semi;
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    let tail = trim_shell_ws(&command[start..]);
    if !tail.is_empty() {
        out.push(ShellSegment {
            text: tail.to_owned(),
            sep_before: next_sep,
        });
    }
    (out, saw_background_amp)
}

/// Strips leading/trailing shell grouping delimiters (`(`, `)`, `{`, `}`, `!`) and control-flow
/// keywords (`if`, `then`, `elif`, `else`, `fi`, `do`, `done`, `while`, `until`, `coproc`, `esac`).
fn strip_shell_group_tokens(segment: &str) -> String {
    let mut s = trim_shell_ws(segment);
    loop {
        let before = s;
        // Strip leading `(`, `{`, `!`
        if let Some(rest) = s.strip_prefix('(') {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix('{') {
            if rest.is_empty() || rest.as_bytes().first().is_some_and(|&b| is_shell_ws(b)) {
                s = rest.trim_start_matches([' ', '\t', '\n']);
                continue;
            }
        }
        if let Some(rest) = s.strip_prefix('!') {
            if rest.is_empty() || rest.as_bytes().first().is_some_and(|&b| is_shell_ws(b)) {
                s = rest.trim_start_matches([' ', '\t', '\n']);
                continue;
            }
        }
        // Strip leading shell keywords followed by whitespace.
        for kw in [
            "then", "do", "else", "elif", "if", "while", "until", "coproc",
        ] {
            if let Some(rest) = s.strip_prefix(kw) {
                if rest.as_bytes().first().is_some_and(|&b| is_shell_ws(b)) {
                    s = rest.trim_start_matches([' ', '\t', '\n']);
                    break;
                }
            }
        }
        // Strip trailing `)`, `}`, `&`, and closing keywords preceded by whitespace (or alone).
        if let Some(rest) = s.strip_suffix(')') {
            // Only strip a trailing `)` that closes an outer subshell, not `$(...)` or `foo()`.
            let open_count = rest.bytes().filter(|&b| b == b'(').count();
            let close_count = rest.bytes().filter(|&b| b == b')').count();
            if close_count >= open_count {
                s = rest.trim_end();
                continue;
            }
        }
        if let Some(rest) = s.strip_suffix('}') {
            let open_count = rest.bytes().filter(|&b| b == b'{').count();
            let close_count = rest.bytes().filter(|&b| b == b'}').count();
            if close_count >= open_count {
                s = rest.trim_end();
                continue;
            }
        }
        if let Some(rest) = s.strip_suffix('&') {
            if !rest.ends_with('&') && !rest.ends_with('>') && !rest.ends_with('|') {
                s = rest.trim_end();
                continue;
            }
        }
        for kw in ["fi", "done", "esac"] {
            if s == kw {
                s = "";
                break;
            }
            if let Some(rest) = s.strip_suffix(kw) {
                if rest.ends_with(char::is_whitespace) {
                    s = rest.trim_end();
                    break;
                }
            }
        }
        if s == before {
            break;
        }
    }
    s.to_owned()
}

/// Returns true for a pure loop header segment like `for f in a b` (whose body is in the next
/// `do ...` segment, and whose substitutions were already extracted).
fn is_shell_loop_header(segment: &str) -> bool {
    let mut parts = segment.split_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if first == "for" {
        let _var = parts.next();
        return matches!(parts.next(), Some("in") | None);
    }
    false
}

/// Parsed single command segment with redirections separated cleanly from argv.
struct ParsedSegment {
    argv: Vec<String>,
    /// Per word of `argv`: whether it used dynamic shell syntax.
    argv_dynamic: Vec<bool>,
    /// Per word: an expansion outside quotes, a glob character outside quotes.
    argv_unquoted: Vec<(bool, bool)>,
    /// Per word: a `{`, `~` or `=` outside quotes ([`RawShellToken::unquoted_expands`]).
    argv_unquoted_expands: Vec<bool>,
    argv_starts_with_var: Vec<bool>,
    argv_starts_with_glob: Vec<bool>,
    output_targets: Vec<String>,
    input_targets: Vec<String>,
    here_string: Option<String>,
    /// True if the first command word (after leading env assignments) used non-literal shell
    /// syntax (`$'...'`, `$VAR`, `$(...)`, backticks), which must classify as `unknown` (101).
    cmd0_is_dynamic: bool,
}

struct RawShellToken {
    text: String,
    is_op: bool,
    has_dynamic_syntax: bool,
    starts_with_var: bool,
    starts_with_glob: bool,
    /// An expansion outside quotes anywhere in the word: the shell splits its value into words.
    unquoted_dynamic: bool,
    /// A glob character outside quotes anywhere in the word.
    unquoted_glob: bool,
    /// A `{` or `~` outside quotes anywhere in the word, or a `=` starting it: brace, tilde or
    /// (zsh) `=cmd` expansion may make it another text (`~+` is `$PWD`).
    unquoted_expands: bool,
}

/// Matches an unquoted redirection operator at the start of `rest`, including fd-prefixed forms
/// like `1<>`, `3>`, `0<`, `2>&1`, `3<&0`, `<>`, `<<<`, `>|`, `&>|`, and bash/zsh `>&WORD`.
fn match_redirect_op(rest: &str, at_token_start: bool) -> Option<&str> {
    if at_token_start {
        // Optional leading ASCII fd digits (e.g. `0<`, `1<>`, `2>&1`, `3>`).
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && digits <= 3 {
            let after = &rest[digits..];
            for op in [">>&", ">|&", ">&", "<&", "<>", ">>", ">|", ">", "<"] {
                if let Some(after_op) = after.strip_prefix(op) {
                    if matches!(op, ">&" | "<&") {
                        let fd_len = fd_word_len(after_op);
                        if fd_len > 0
                            && after_op
                                .as_bytes()
                                .get(fd_len)
                                .is_none_or(|b| is_shell_ws(*b) || matches!(*b, b';' | b'&' | b'|'))
                        {
                            return Some(&rest[..digits + op.len() + fd_len]);
                        }
                    }
                    return Some(&rest[..digits + op.len()]);
                }
            }
        }
    }
    // Unprefixed `>&` followed by pure digits or `-` (e.g. `>&2`, `>&-`) is an fd dup;
    // `>&WORD` with a non-numeric target (e.g. `>&~/.zshrc`, `>& ~/.zshrc`) is a file redirect.
    if let Some(after_op) = rest.strip_prefix(">&") {
        let fd_len = fd_word_len(after_op);
        if fd_len > 0
            && after_op
                .as_bytes()
                .get(fd_len)
                .is_none_or(|b| is_shell_ws(*b) || matches!(*b, b';' | b'&' | b'|'))
        {
            return Some(&rest[..2 + fd_len]);
        }
        return Some(">&");
    }
    // zsh's `>>&FILE` and `>|&FILE` send both outputs to the file: never a duplication.
    [
        "&>>", "&>|", "&>", "<<<", ">>&", ">|&", "<>", ">>", ">|", ">", "<",
    ]
    .iter()
    .find(|&&op| rest.starts_with(op))
    .copied()
}

/// The length of the descriptor a `>&`/`<&` duplicates or closes at the start of `s`: one
/// `-`, or the digits there (never both: `>&1-2` and `>&2-` name files).
fn fd_word_len(s: &str) -> usize {
    if s.starts_with('-') {
        1
    } else {
        s.bytes().take_while(u8::is_ascii_digit).count()
    }
}

/// Tokenizes a shell segment while preserving unquoted redirection operators (`<<<`, `<>`, `1<>`,
/// `>|`, `&>|`, `>>`, `>`, `<`, `0<`, `3>`, `&>`, etc.) and recording whether each token used
/// dynamic shell syntax (`$'...'`, `$`, `` ` ``).
fn split_tokens_with_redirects(segment: &str) -> Vec<RawShellToken> {
    let mut out = Vec::new();
    let bytes = segment.as_bytes();
    let mut i = 0usize;
    let mut cur = String::new();
    let mut has_token = false;
    let mut tok_dynamic = false;
    let mut tok_starts_var = false;
    let mut tok_starts_glob = false;
    let mut tok_unquoted = (false, false, false);
    // The character at byte `i` and its length. `i` only ever moves by whole characters, so
    // it stays on a character boundary: a multi-byte character is pushed whole, never as
    // its bytes, and slicing at `i` cannot panic.
    let at = |i: usize| -> (char, usize) {
        segment
            .get(i..)
            .and_then(|s| s.chars().next())
            .map_or(('\u{FFFD}', 1), |c| (c, c.len_utf8()))
    };

    let flush = |out: &mut Vec<RawShellToken>,
                 cur: &mut String,
                 has_token: &mut bool,
                 tok_dynamic: &mut bool,
                 tok_starts_var: &mut bool,
                 tok_starts_glob: &mut bool,
                 tok_unquoted: &mut (bool, bool, bool)| {
        if *has_token {
            out.push(RawShellToken {
                text: std::mem::take(cur),
                is_op: false,
                has_dynamic_syntax: *tok_dynamic,
                starts_with_var: *tok_starts_var,
                starts_with_glob: *tok_starts_glob,
                unquoted_dynamic: tok_unquoted.0,
                unquoted_glob: tok_unquoted.1,
                unquoted_expands: tok_unquoted.2,
            });
            *has_token = false;
            *tok_dynamic = false;
            *tok_starts_var = false;
            *tok_starts_glob = false;
            *tok_unquoted = (false, false, false);
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        if is_shell_ws(b) {
            flush(
                &mut out,
                &mut cur,
                &mut has_token,
                &mut tok_dynamic,
                &mut tok_starts_var,
                &mut tok_starts_glob,
                &mut tok_unquoted,
            );
            i += 1;
            continue;
        }
        // ANSI-C quoting `$'...'` (e.g. `$'\x72m'`) -> dynamic/non-literal syntax!
        if b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            has_token = true;
            tok_dynamic = true;
            cur.push_str("$'");
            i += 2;
            while i < bytes.len() && bytes[i] != b'\'' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let (c, n) = at(i + 1);
                    cur.push('\\');
                    cur.push(c);
                    i += 1 + n;
                    continue;
                }
                let (c, n) = at(i);
                cur.push(c);
                i += n;
            }
            if i < bytes.len() {
                cur.push('\'');
                i += 1;
            }
            continue;
        }
        // Locale double-quoting `$"..."`
        if b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            has_token = true;
            tok_dynamic = true;
            i += 2;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                        cur.push(next as char);
                        i += 2;
                        continue;
                    }
                }
                let (c, n) = at(i);
                cur.push(c);
                i += n;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        // Unquoted `#` at start of word starts a comment to end of line.
        if !has_token && b == b'#' {
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if b == b'\'' {
            has_token = true;
            i += 1;
            while i < bytes.len() && bytes[i] != b'\'' {
                let (c, n) = at(i);
                cur.push(c);
                i += n;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if b == b'"' {
            has_token = true;
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let next = bytes[i + 1];
                    if matches!(next, b'"' | b'\\' | b'$' | b'`') {
                        cur.push(next as char);
                        i += 2;
                        continue;
                    }
                }
                if bytes[i] == b'$' || bytes[i] == b'`' {
                    if cur.is_empty() {
                        tok_starts_var = true;
                    }
                    tok_dynamic = true;
                }
                let (c, n) = at(i);
                cur.push(c);
                i += n;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            has_token = true;
            let (c, n) = at(i + 1);
            cur.push(c);
            i += 1 + n;
            continue;
        }
        // Check unquoted redirection operators (longest match first). Inside a letter outside
        // ASCII (after `\` took one byte of it) no operator can start.
        let rest = segment.get(i..).unwrap_or("");
        if let Some(op) = match_redirect_op(rest, !has_token) {
            flush(
                &mut out,
                &mut cur,
                &mut has_token,
                &mut tok_dynamic,
                &mut tok_starts_var,
                &mut tok_starts_glob,
                &mut tok_unquoted,
            );
            out.push(RawShellToken {
                text: op.to_owned(),
                is_op: true,
                has_dynamic_syntax: false,
                starts_with_var: false,
                starts_with_glob: false,
                unquoted_dynamic: false,
                unquoted_glob: false,
                unquoted_expands: false,
            });
            i += op.len();
            continue;
        }
        // H8: Decide whether a word starts with an expansion (variable or glob) AFTER quote
        // removal (i.e. when `cur.is_empty()`), so empty quote pairs (`""$_`, `''$_`, `"""$_"`,
        // `""*`, `''*`, `[-]*`, `[!a]*`) cannot disguise a leading expansion.
        if cur.is_empty() {
            if b == b'$' || b == b'`' {
                tok_starts_var = true;
            } else if matches!(b, b'*' | b'?' | b'[') {
                tok_starts_glob = true;
            }
        }
        if b == b'$' || b == b'`' {
            tok_dynamic = true;
            tok_unquoted.0 = true;
        }
        if matches!(b, b'*' | b'?' | b'[') {
            tok_unquoted.1 = true;
        }
        // zsh expands `=cmd` only at the start of a word.
        if matches!(b, b'{' | b'~') || (b == b'=' && cur.is_empty()) {
            tok_unquoted.2 = true;
        }
        has_token = true;
        let (c, n) = at(i);
        cur.push(c);
        i += n;
    }
    flush(
        &mut out,
        &mut cur,
        &mut has_token,
        &mut tok_dynamic,
        &mut tok_starts_var,
        &mut tok_starts_glob,
        &mut tok_unquoted,
    );
    out
}

/// Extracts output redirection targets (`>`, `>>`, `>|`, `<>`, `1<>`, `1>`, `&>`, etc.), input
/// redirection targets (`<`, `0<`, `<>`, `1<>`), here-strings (`<<<`), and flags dynamic `argv[0]`.
fn parse_segment_redirects(segment: &str) -> ParsedSegment {
    let raw_tokens = split_tokens_with_redirects(segment);
    let mut argv = Vec::new();
    let mut argv_dynamic = Vec::new();
    let mut argv_unquoted = Vec::new();
    let mut argv_unquoted_expands = Vec::new();
    let mut argv_starts_with_var = Vec::new();
    let mut argv_starts_with_glob = Vec::new();
    let mut output_targets = Vec::new();
    let mut input_targets = Vec::new();
    let mut here_string = None;

    let mut i = 0;
    while i < raw_tokens.len() {
        let tok = &raw_tokens[i];
        if tok.is_op {
            let op = tok.text.as_str();
            let op_core = op.trim_start_matches(|c: char| c.is_ascii_digit());
            // Pure fd duplication like `2>&1`, `1>&2`, `3<&0`, `2>&-` -> no file target.
            if (op_core.starts_with(">&") || op_core.starts_with("<&"))
                && op_core.len() > 2
                && fd_word_len(&op_core[2..]) == op_core.len() - 2
            {
                i += 1;
                continue;
            }
            match op_core {
                "<<<" => {
                    if let Some(val) = raw_tokens.get(i + 1) {
                        here_string = Some(val.text.clone());
                        i += 2;
                        continue;
                    }
                }
                "<>" => {
                    if let Some(target) = raw_tokens.get(i + 1) {
                        if target.text != "/dev/null" {
                            input_targets.push(target.text.clone());
                            output_targets.push(target.text.clone());
                        }
                        i += 2;
                        continue;
                    }
                }
                "<" => {
                    if let Some(target) = raw_tokens.get(i + 1) {
                        if target.text != "/dev/null" && !target.text.starts_with('&') {
                            input_targets.push(target.text.clone());
                        }
                        i += 2;
                        continue;
                    }
                }
                ">" | ">>" | ">|" | "&>" | "&>>" | "&>|" | ">&" | ">>&" | ">|&" => {
                    if let Some(target) = raw_tokens.get(i + 1) {
                        let is_fd_target = op_core == ">&"
                            && !target.text.is_empty()
                            && fd_word_len(&target.text) == target.text.len();
                        if !is_fd_target
                            && !matches!(
                                target.text.as_str(),
                                "/dev/null" | "/dev/stdout" | "/dev/stderr"
                            )
                        {
                            output_targets.push(target.text.clone());
                        }
                        i += 2;
                        continue;
                    }
                }
                _ => {}
            }
        }
        argv.push(tok.text.clone());
        argv_dynamic.push(tok.has_dynamic_syntax);
        argv_unquoted.push((tok.unquoted_dynamic, tok.unquoted_glob));
        argv_unquoted_expands.push(tok.unquoted_expands);
        argv_starts_with_var.push(tok.starts_with_var);
        argv_starts_with_glob.push(tok.starts_with_glob);
        i += 1;
    }

    // Check whether the first command word (after leading `KEY=VAL` assignments) is dynamic.
    let mut cmd_idx = 0usize;
    while cmd_idx + 1 < argv.len() && is_env_assignment(&argv[cmd_idx]) {
        cmd_idx += 1;
    }
    let cmd0_is_dynamic = argv_dynamic.get(cmd_idx).copied().unwrap_or(false);

    ParsedSegment {
        argv,
        argv_dynamic,
        argv_unquoted,
        argv_unquoted_expands,
        argv_starts_with_var,
        argv_starts_with_glob,
        output_targets,
        input_targets,
        here_string,
        cmd0_is_dynamic,
    }
}

fn classify_bash(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
) -> Classification {
    // Nesting past what any reader walks is `shell.oversize` before one runs: every reader of
    // the text, this pass's and the older parser's, recurses into what is nested, and a
    // command thousands of levels deep would end the process.
    let nested = super::normalize::nesting_depth(&super::normalize::join_continuations(command));
    if nested > super::normalize::MAX_NESTING {
        return unreadable(
            matrix,
            resolver,
            SHELL_OVERSIZE,
            "<size>",
            format!(
                "limit: nesting deeper than {}",
                super::normalize::MAX_NESTING
            ),
        );
    }
    // With an empty map every command is the fallback anyway; keep that path exactly as it was.
    if map.is_empty() {
        return classify_bash_depth(matrix, ctx, command, map, resolver, 0);
    }
    // An empty command runs nothing.
    if command.trim().is_empty() {
        if let Some(act) = matrix.action_by_id("fs.read") {
            let mut cls =
                build_classification(matrix, act, resolver, MatchedBy::Rule, 0, 1, false, false);
            cls.part_decisions = vec![PartDecision {
                command: String::new(),
                subcommand: None,
                action_id: act.id.clone(),
                level: cls.level,
                reason: "empty".to_owned(),
                raised_by: None,
                net: None,
                options: Vec::new(),
                arg_kinds: Vec::new(),
                opaque_cause: None,
                text: None,
                prefixed: false,
                positionals: Vec::new(),
                inline_code: false,
            }];
            return cls;
        }
    }
    let start_cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    // The shell removes a backslash-newline before it reads anything else, so every reader
    // below sees the command with its line continuations joined.
    let joined_src = super::normalize::join_continuations(command);
    let command: &str = &joined_src;
    // A script past the size cap is never lexed: it is `shell.oversize` (101).
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return unreadable(
            matrix,
            resolver,
            SHELL_OVERSIZE,
            "<size>",
            format!("limit: over {MAX_BASH_SCRIPT_BYTES} bytes"),
        );
    }
    // A list the shell itself refuses (`ls |`, `ls ; ; ls`, an unclosed quote) is
    // `shell.invalid` with its parse error; valid shell past a limit is `shell.oversize`.
    let mut unsupported = None;
    let flat = match super::normalize::split_from(
        command,
        ctx.scratch_root.as_deref(),
        start_cwd,
        ctx.oldpwd.as_deref(),
        &ctx.inherited_env,
    ) {
        super::normalize::Split::Unread(super::normalize::Why::Syntax(error)) => {
            return unreadable(
                matrix,
                resolver,
                SHELL_INVALID,
                "<invalid>",
                format!("syntax: {error}"),
            );
        }
        super::normalize::Split::Unread(super::normalize::Why::Limit(what)) => {
            unsupported = Some((SHELL_OVERSIZE, "<size>", format!("limit: {what}"), None));
            None
        }
        super::normalize::Split::Unread(super::normalize::Why::Unsupported(what)) => {
            unsupported = Some((
                SHELL_OPAQUE,
                "<unread>",
                format!("unread: {what}"),
                Some(OpaqueCause::UnmodeledShape),
            ));
            None
        }
        super::normalize::Split::Unread(super::normalize::Why::Dynamic(what)) => {
            unsupported = Some((
                SHELL_OPAQUE,
                "<dynamic>",
                format!("dynamic: {what}"),
                Some(OpaqueCause::DynamicEvaluation),
            ));
            None
        }
        // The 16 KB cap is on the command text that runs: a heredoc body is data the
        // normalizer drops, so a long `cat >> test/a.js <<'EOF'` is decided like the same
        // write through Edit.
        super::normalize::Split::Parts(f) if flat_within_caps(&f.joined(), ctx) => Some(f),
        super::normalize::Split::Parts(_) => None,
    };
    let joined = flat.as_ref().map(|f| f.joined());
    let mut whole_ctx = ctx.clone();
    whole_ctx.pipe_name_spelled |= super::normalize::spells_process_pipe(command);
    // A `bash -c '…'` the normalizer flattened in place runs in a shell of its own: an `unset`
    // there would look like this shell's.
    whole_ctx.line_runs_in_one_shell = is_in_simple_subset(command)
        && !split_shell_segments(command).1
        && !flat.as_ref().is_some_and(|f| f.nested_shell);
    whole_ctx.sure_first_cd = flat
        .as_ref()
        .and_then(|f| f.sure_cd.as_deref())
        .map(PathBuf::from);
    let mut whole = classify_bash_within(
        matrix,
        &whole_ctx,
        joined.as_deref().unwrap_or(command),
        map,
        resolver,
        0,
        if joined.is_some() {
            MAX_FLAT_COMMAND_BYTES
        } else {
            MAX_BASH_COMMAND_BYTES
        },
    );
    // Valid shell in a shape the reader does not model yet, or past one of its limits, never
    // runs at any dial: it keeps main's parser's decision only when that already always asks
    // under a name of its own, and is otherwise `shell.opaque` (101) with what was not read, or
    // `shell.oversize` (101) with the limit. Each unread shape is a reader defect; the watch
    // query (`scripts/unread-shell.py`) lists them.
    // Why the reader left the script unread, for an opaque part of the older reading it keeps.
    let mut reader_cause = None;
    if let Some((action_id, part, reason, cause)) = unsupported {
        if whole.level < ALWAYS_HUMAN || whole.action_id == UNKNOWN_ACTION {
            let opaque = cause.map(|c| (c, Some(command)));
            return unreadable_opaque(matrix, resolver, action_id, part, reason, opaque);
        }
        reader_cause = cause;
    }

    let mut part_ctx = ctx.clone();
    part_ctx.log_fallbacks = false;
    // The reader already put the session's `$OLDPWD` in where the line names it; a part read on
    // its own after another `cd` must not take it for the folder that `cd` left.
    part_ctx.oldpwd = None;
    // The parts are read on a budget of their own: the whole-command pass above spent the
    // shared one, and a part should not be named oversize because the line it sits in was
    // long. The caches stay, so repeated parts are not walked again.
    if let Ok(mut st) = part_ctx.eval_state.lock() {
        st.restart_budget();
    }
    let mut parts: Vec<PartDecision> = Vec::new();
    let mut all_target_ids: Vec<String> = whole.target_action_ids.clone();
    let mut any_truncated: bool = whole.target_actions_truncated;
    match &flat {
        // One part with no `cd`: the whole command is that part.
        Some(f) if f.parts.len() == 1 && literal_cd_target(&f.parts[0].text).is_none() => {
            let mut d = part_decision(matrix, &f.parts[0].text, &whole);
            if f.parts[0].line_breaks {
                let semis = f.parts[0].semis.as_deref();
                hold_line_breaks(matrix, &part_ctx, map, resolver, semis, false, &mut d);
            }
            parts.push(d);
            redirect_parts(
                matrix,
                &part_ctx,
                &f.parts[0].text,
                map,
                resolver,
                &mut parts,
                &mut all_target_ids,
                &mut any_truncated,
            );
        }
        Some(f) => {
            // Each part is read on its own, from its text, whether it reads a pipe, whether it
            // held a line break, and where it runs: a part repeated in the same folder
            // (`rg foo src` 250 times) is read once.
            // A part runs without what an earlier `unset` on the line surely removed, by the
            // whole-command pass's rule (see `part_unsets` for why the parts may be trusted).
            let unsets = part_unsets(f, whole_ctx.line_runs_in_one_shell);
            type Seen<'a> = HashMap<
                (
                    &'a str,
                    bool,
                    Option<Option<&'a str>>,
                    Option<PathBuf>,
                    &'a [String],
                ),
                Range<usize>,
            >;
            let mut seen: Seen<'_> = HashMap::new();
            for (p, unset) in f.parts.iter().zip(&unsets) {
                part_ctx.inherited_env = ctx.inherited_env.without(unset);
                // Track `cd` so each part is placed where it runs (details only: the level
                // comes from the whole command above).
                if let Some(dir) = literal_cd_target(&p.text) {
                    let base = part_ctx.cwd.clone().or_else(|| part_ctx.run_root.clone());
                    part_ctx.cwd = match dir {
                        Some(d) if Path::new(&d).is_absolute() => Some(PathBuf::from(d)),
                        Some(d) => base.map(|b| b.join(d)),
                        None => Some(PathBuf::from("/__tamma_outside_unknown__")),
                    };
                    // `cd` itself only moves; the parts after it are placed in the new folder.
                    if let Some(act) = matrix.action_by_id("fs.read") {
                        parts.push(PartDecision {
                            command: "cd".to_owned(),
                            subcommand: None,
                            action_id: act.id.clone(),
                            level: act.level,
                            reason: "rule".to_owned(),
                            raised_by: None,
                            net: None,
                            options: Vec::new(),
                            arg_kinds: Vec::new(),
                            opaque_cause: None,
                            text: None,
                            prefixed: false,
                            positionals: Vec::new(),
                            inline_code: false,
                        });
                    }
                    continue;
                }
                let key = (
                    p.text.as_str(),
                    p.sep == "|",
                    p.line_breaks.then_some(p.semis.as_deref()),
                    part_ctx.cwd.clone(),
                    unset.as_slice(),
                );
                if let Some(earlier) = seen.get(&key) {
                    parts.extend_from_within(earlier.clone());
                    continue;
                }
                let first = parts.len();
                let cls = if p.sep == "|" {
                    classify_bash_segment(
                        matrix,
                        &part_ctx,
                        &p.text,
                        true,
                        &BTreeSet::new(),
                        map,
                        resolver,
                        0,
                    )
                } else {
                    classify_bash_depth(matrix, &part_ctx, &p.text, map, resolver, 0)
                };
                let mut d = part_decision(matrix, &p.text, &cls);
                if p.line_breaks {
                    let semis = p.semis.as_deref();
                    let piped = p.sep == "|";
                    hold_line_breaks(matrix, &part_ctx, map, resolver, semis, piped, &mut d);
                }
                any_truncated |= cls.target_actions_truncated;
                for id in &cls.target_action_ids {
                    if !all_target_ids.iter().any(|existing| existing == id) {
                        all_target_ids.push(id.clone());
                    }
                }
                parts.push(d);
                redirect_parts(
                    matrix,
                    &part_ctx,
                    &p.text,
                    map,
                    resolver,
                    &mut parts,
                    &mut all_target_ids,
                    &mut any_truncated,
                );
                seen.insert(key, first..parts.len());
            }
        }
        None => parts.push(part_decision(matrix, command, &whole)),
    }

    // A package install reaches the network and runs install scripts: it is raised to
    // `shell.run` so it never runs without a person at 75.
    if let Some(floor) = matrix.action_by_id("shell.run").map(|a| a.level) {
        for p in &mut parts {
            if NETWORK_REACH.contains(&p.action_id.as_str()) && p.level < floor {
                p.level = floor;
                p.raised_by = Some("network".to_owned());
            }
        }
        if NETWORK_REACH.contains(&whole.action_id.as_str()) && whole.level < floor {
            whole.level = floor;
        }
    }

    // The highest part decides: a part the whole-command pass placed lower raises it.
    if let Some(top) = parts.iter().max_by_key(|p| p.level) {
        if top.level > whole.level {
            if let Some(act) = matrix.action_by_id(&top.action_id) {
                let raised = build_classification(
                    matrix,
                    act,
                    resolver,
                    whole.matched_by,
                    whole.facts_unknown,
                    whole.parts,
                    whole.elevated,
                    whole.opaque_wrapper,
                );
                let shape = whole.command_shape.take();
                let level = top.level.max(raised.level);
                whole = Classification {
                    command_shape: shape,
                    level,
                    ..raised
                };
            }
        }
    }

    // A part Tamma cannot reduce raises the whole command to `shell.opaque`.
    if parts.iter().any(|p| p.action_id == SHELL_OPAQUE) {
        if let Some(act) = matrix.action_by_id(SHELL_OPAQUE) {
            let opaque = build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Fallback,
                whole.facts_unknown,
                whole.parts,
                whole.elevated,
                true,
            );
            if opaque.level > whole.level {
                let shape = whole.command_shape.take();
                whole = Classification {
                    command_shape: shape,
                    ..opaque
                };
            }
        }
    }
    // A level no part explains came from the whole script (write-then-read, a `cd` after a
    // change, a structural floor): record it as its own entry.
    let part_max = parts.iter().map(|p| p.level).max().unwrap_or(0);
    if whole.level > part_max {
        let reason = whole
            .command_shape
            .as_ref()
            .map(|s| rejection_code(s.rejection_reason))
            .unwrap_or_else(|| "rule".to_owned());
        let raised_by = match whole.command_shape.as_ref().map(|s| s.rejection_reason) {
            Some(MapRejectionReason::S1WriteThenRead) => Some("write_then_read".to_owned()),
            Some(MapRejectionReason::S1SandboxUnverified) => Some("no_sandbox".to_owned()),
            _ => raised_by(&whole),
        };
        parts.push(PartDecision {
            command: "<script>".to_owned(),
            subcommand: None,
            action_id: whole.action_id.clone(),
            level: whole.level,
            reason,
            raised_by,
            net: None,
            options: Vec::new(),
            arg_kinds: Vec::new(),
            opaque_cause: None,
            text: None,
            prefixed: false,
            positionals: Vec::new(),
            inline_code: false,
        });
    }
    for p in parts.iter_mut().filter(|p| p.action_id == SHELL_OPAQUE) {
        p.opaque_cause = reader_cause.or(p.opaque_cause);
    }
    whole.part_decisions = parts;
    whole.target_action_ids = all_target_ids;
    whole.target_actions_truncated = any_truncated;
    if whole.net_target.is_none() {
        whole.net_target = ctx.net_target.clone();
    }
    whole
}

/// The words of each command a shell request runs, as the part-by-part pass reads them
/// (wrappers like `bash -c '…'` and `( … )` opened, redirects left out). `None` when the text
/// cannot be split into parts. `env` is the environment the agent's shell inherits.
pub fn shell_part_argvs(command: &str, env: &InheritedEnv) -> Option<Vec<Vec<String>>> {
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    let flat = super::normalize::flatten(command, None, None, env)?;
    Some(
        flat.parts
            .iter()
            .map(|p| parse_segment_redirects(&p.text).argv)
            .filter(|argv| !argv.is_empty())
            .collect(),
    )
}

/// The command as the part-by-part pass reads it, for a check that reads plain commands only:
/// its parts joined back with their operators (`for` loops run once per listed word, `( … )`
/// and `{ …; }` brackets removed, data heredoc bodies dropped, known substitutions replaced).
/// `None` when the text is over the size limit or cannot be split into parts. With the brackets
/// gone a `cd` inside a subshell reads as if it moved the commands after it. That is safe for
/// the floor's reading (`shell_reach`): it keeps every folder a command may be in, and a `cd`
/// adds a folder without dropping the one before, so a later path is still checked from the
/// folder the shell really runs it in.
///
/// A process substitution's pipe ([`super::normalize::PROCESS_PIPE`]) is written as
/// `/dev/null`: it is no file (the commands inside are parts of their own), and its `/dev/fd`
/// spelling would read as a path through `/proc` on Linux, where `/dev/fd` is a link to
/// `/proc/self/fd`. A line that spells the pipe's name itself keeps it, as it keeps
/// `/dev/fd/63` or `/proc/self/fd/63` written out. `env` is the environment the agent's shell
/// inherits.
pub fn shell_flat_text(command: &str, env: &InheritedEnv) -> Option<String> {
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    let joined = super::normalize::flatten(command, None, None, env)?.joined();
    Some(if super::normalize::spells_process_pipe(command) {
        joined
    } else {
        joined.replace(super::normalize::PROCESS_PIPE, "/dev/null")
    })
}

/// Result of stripping transparent and elevating shell wrappers from one command argv using the
/// shipped v2 matrix rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrippedShellWrappers {
    /// Remaining command argv after peeling leading `VAR=val` assignments and wrappers.
    pub argv: Vec<String>,
    /// Leading `VAR=val` assignments collected across peeled wrappers.
    pub env_assignments: Vec<(String, String)>,
    /// Nested shell scripts extracted from wrappers like `env -S '...'`, `sh -c '...'`, or `eval`.
    pub nested_scripts: Vec<String>,
}

/// Peels leading `VAR=val` assignments and shell wrappers (`env`, `exec`, `command`, `builtin`,
/// `nohup`, `time`, `nice`, `stdbuf`, `timeout`, `sudo`, `doas`, `runas`, `pkexec`, `su -c`) from
/// `argv` using the exact same [`strip_wrappers_argv`] grammar as [`classify_call`].
pub fn strip_shell_wrappers(argv: Vec<String>) -> StrippedShellWrappers {
    let stripped = strip_wrappers_argv(super::shipped_matrix(), argv, None);
    let mut nested_scripts = stripped.extra_scripts;
    if let Some(inner) = stripped.opaque_inner_script {
        nested_scripts.push(inner);
    }
    StrippedShellWrappers {
        argv: stripped.argv,
        env_assignments: stripped.env_assignments,
        nested_scripts,
    }
}

/// The `curl`/`wget` parts of a shell command as the secret scan reads them (wrappers removed),
/// for the approval card's "remember this host" offer and the caller-info watch. Empty when
/// the text cannot be split into parts. Holds hosts: never put it in an event.
pub fn shell_net_parts(command: &str, ctx: &MatchContext) -> Vec<crate::netscan::NetPart> {
    // No cheap text filter first: `c''url` and `cu\\rl` are curl once flattened.
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return Vec::new();
    }
    let start = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let Some(flat) = super::normalize::flatten_from(
        command,
        ctx.scratch_root.as_deref(),
        start,
        ctx.oldpwd.as_deref(),
        &ctx.inherited_env,
    ) else {
        return Vec::new();
    };
    let matrix = super::shipped_matrix();
    let rc = crate::netscan::RcPaths::for_home(
        ctx.home_dir.as_deref(),
        ctx.xdg_config_home.as_deref(),
        &ctx.inherited_env,
    );
    flat.parts
        .iter()
        .filter_map(|p| {
            let parsed = parse_segment_redirects(&p.text);
            let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
            let scan = crate::netscan::scan(&stripped.argv, &ctx.net, &rc)?;
            let verdict = crate::netscan::decide(&scan, &ctx.net, &ctx.resolved_hosts);
            Some(crate::netscan::NetPart::of(&scan, verdict))
        })
        .collect()
}

/// What the `curl`/`wget` parts of a shell command write and send, read from their options
/// (wrappers removed, `$TMPDIR` resolved as the matcher resolves it): the files they write (an
/// output, header dump, cookie jar, trace or log; a download named by the server is
/// [`REMOTE_NAME`] in the folder it lands in), and whether any request may change the state
/// of what it reaches (a method other than `GET`/`HEAD`/`OPTIONS`, a body, a form, an upload,
/// or a config file read for more options). `None` when the command cannot be read into parts.
pub fn shell_net_effects(command: &str, ctx: &MatchContext) -> Option<NetEffects> {
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    let start = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let flat = super::normalize::flatten_from(
        command,
        ctx.scratch_root.as_deref(),
        start,
        ctx.oldpwd.as_deref(),
        &ctx.inherited_env,
    )?;
    let matrix = super::shipped_matrix();
    let mut effects = NetEffects::default();
    for p in &flat.parts {
        let parsed = parse_segment_redirects(&p.text);
        let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
        let Some(program) = stripped.argv.first() else {
            continue;
        };
        match program.rsplit(['/', '\\']).next().unwrap_or(program) {
            "curl" => curl_effects(&stripped.argv[1..], &mut effects),
            "wget" => wget_effects(&stripped.argv[1..], &mut effects),
            _ => {}
        }
    }
    Some(effects)
}

/// What [`shell_net_effects`] finds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetEffects {
    /// Each file a request writes, as written (relative to where the part runs).
    pub writes: Vec<String>,
    /// Whether any request may change what it reaches.
    pub sends: bool,
}

/// The file a download the server names is written to, in the folder it runs in.
pub const REMOTE_NAME: &str = "./tamma-remote-name";

/// Whether an HTTP method only reads.
fn reading_method(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS"
    )
}

fn curl_effects(args: &[String], out: &mut NetEffects) {
    // Short options that take a value (the rest of the word, or the next word).
    const SHORT_VALUE: &str = "AbcCdDeEFHKmoPQrtTuUwxXyYz";
    let mut output_dir: Option<String> = None;
    let mut remote = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if a == "--" {
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_owned())),
                None => (long, None),
            };
            let takes = matches!(
                name,
                "output"
                    | "output-dir"
                    | "dump-header"
                    | "cookie-jar"
                    | "trace"
                    | "trace-ascii"
                    | "stderr"
                    | "libcurl"
                    | "etag-save"
                    | "hsts"
                    | "alt-svc"
                    | "request"
                    | "config"
                    | "header"
                    | "user-agent"
                    | "user"
                    | "referer"
                    | "cookie"
                    | "proxy"
                    | "resolve"
                    | "connect-to"
                    | "max-time"
                    | "connect-timeout"
                    | "write-out"
                    | "url"
                    | "cacert"
                    | "cert"
                    | "key"
                    | "retry"
                    | "retry-delay"
                    | "retry-max-time"
                    | "range"
                    | "time-cond"
                    | "interface"
                    | "upload-file"
                    | "json"
                    | "form"
                    | "form-string"
                    | "unix-socket"
                    | "abstract-unix-socket"
            ) || name.starts_with("data");
            let value = if takes && attached.is_none() {
                let v = args.get(i).cloned();
                i += 1;
                v
            } else {
                attached
            };
            match name {
                "output" | "dump-header" | "cookie-jar" | "trace" | "trace-ascii" | "stderr"
                | "libcurl" | "etag-save" | "hsts" | "alt-svc" => {
                    out.writes.extend(value);
                }
                "output-dir" => output_dir = value,
                "remote-name" | "remote-name-all" | "remote-header-name" => remote = true,
                "request" => out.sends |= value.is_none_or(|m| !reading_method(&m)),
                "config" | "upload-file" | "json" | "form" | "form-string" => out.sends = true,
                n if n.starts_with("data") => out.sends = true,
                _ => {}
            }
            continue;
        }
        let Some(cluster) = a.strip_prefix('-').filter(|c| !c.is_empty()) else {
            continue;
        };
        for (at, c) in cluster.char_indices() {
            if !SHORT_VALUE.contains(c) {
                if matches!(c, 'O' | 'J') {
                    remote = true;
                }
                continue;
            }
            let rest = &cluster[at + c.len_utf8()..];
            let value = if rest.is_empty() {
                let v = args.get(i).cloned();
                i += 1;
                v
            } else {
                Some(rest.to_owned())
            };
            match c {
                'o' | 'D' | 'c' => out.writes.extend(value),
                'X' => out.sends |= value.is_none_or(|m| !reading_method(&m)),
                'd' | 'F' | 'T' | 'K' => out.sends = true,
                _ => {}
            }
            break;
        }
    }
    if remote {
        out.writes.push(match output_dir {
            Some(dir) => format!("{}/tamma-remote-name", dir.trim_end_matches('/')),
            None => REMOTE_NAME.to_owned(),
        });
    } else if let Some(dir) = output_dir {
        // `--output-dir` places every `-o` name under it.
        out.writes
            .push(format!("{}/tamma-remote-name", dir.trim_end_matches('/')));
    }
}

fn wget_effects(args: &[String], out: &mut NetEffects) {
    let mut document: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut spider = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if a == "--" {
            break;
        }
        let (name, attached) = match a.split_once('=') {
            Some((n, v)) if a.starts_with("--") => (n, Some(v.to_owned())),
            _ => (a, None),
        };
        let (name, attached) = match name {
            n if !n.starts_with("--") && n.len() > 2 && n.starts_with('-') => {
                // `-Ofile`, `-qO-`: the last value option in a cluster takes the rest.
                match n[1..].char_indices().find(|(_, c)| "OoaPeU".contains(*c)) {
                    Some((at, c)) => {
                        let rest = &n[1 + at + c.len_utf8()..];
                        let opt = ["-", &c.to_string()].concat();
                        let value = (!rest.is_empty()).then(|| rest.to_owned());
                        (opt, value)
                    }
                    None => (n.to_owned(), None),
                }
            }
            n => (n.to_owned(), attached),
        };
        let takes = matches!(
            name.as_str(),
            "-O" | "--output-document"
                | "-o"
                | "--output-file"
                | "-a"
                | "--append-output"
                | "-P"
                | "--directory-prefix"
                | "--post-data"
                | "--post-file"
                | "--body-data"
                | "--body-file"
                | "--method"
                | "-e"
                | "--execute"
                | "--header"
                | "-U"
                | "--user-agent"
                | "-T"
                | "--timeout"
                | "-t"
                | "--tries"
                | "-i"
                | "--input-file"
        );
        let value = if takes && attached.is_none() {
            let v = args.get(i).cloned();
            i += 1;
            v
        } else {
            attached
        };
        match name.as_str() {
            "-O" | "--output-document" => document = value,
            "-o" | "--output-file" | "-a" | "--append-output" => out.writes.extend(value),
            "-P" | "--directory-prefix" => prefix = value,
            "--spider" => spider = true,
            "--post-data" | "--post-file" | "--body-data" | "--body-file" | "-e" | "--execute"
            | "-i" | "--input-file" => out.sends = true,
            "--method" => out.sends |= value.is_none_or(|m| !reading_method(&m)),
            _ => {}
        }
    }
    match document {
        Some(d) if d == "-" => {}
        Some(d) => out.writes.push(d),
        None if spider => {}
        None => out.writes.push(match prefix {
            Some(dir) => format!("{}/tamma-remote-name", dir.trim_end_matches('/')),
            None => REMOTE_NAME.to_owned(),
        }),
    }
}

/// One command of a flattened shell script (see [`shell_parts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPart {
    /// The operator joining it to the part before (`;`, `&&`, `||`, `|`; empty for the first).
    pub sep: &'static str,
    /// The command as the flattening pass wrote it (redirects kept).
    pub text: String,
    /// Its words, redirects left out.
    pub argv: Vec<String>,
    /// Per word: whether it used `$…`, `$(…)` or backquotes.
    pub dynamic: Vec<bool>,
    /// Whether it reads or writes a file through a redirect (`/dev/null` and fd copies aside).
    pub redirects: bool,
}

/// The commands a shell script runs, flattened as the matcher reads them before classifying
/// (wrappers like `bash -c '…'` opened, loops and branches unrolled, heredoc bodies dropped).
/// `cwd` is where the script starts. `None` when the text cannot be read part by part (it is
/// then `unknown` to the matcher too). `env` is the environment the agent's shell inherits.
pub fn shell_parts(
    command: &str,
    cwd: Option<&Path>,
    env: &InheritedEnv,
) -> Option<Vec<ShellPart>> {
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    let super::normalize::Split::Parts(flat) = super::normalize::split(command, None, cwd, env)
    else {
        return None;
    };
    Some(
        flat.parts
            .into_iter()
            .map(|p| {
                let seg = parse_segment_redirects(&p.text);
                ShellPart {
                    sep: p.sep,
                    redirects: !seg.output_targets.is_empty()
                        || !seg.input_targets.is_empty()
                        || seg.here_string.is_some(),
                    dynamic: seg.argv_dynamic,
                    argv: seg.argv,
                    text: p.text,
                }
            })
            .collect(),
    )
}

/// Joins [`ShellPart`]s back into one command line, as the matcher's flattening pass does.
pub fn join_shell_parts<'a>(parts: impl IntoIterator<Item = (&'static str, &'a str)>) -> String {
    let mut out = String::new();
    for (i, (sep, text)) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push(' ');
            out.push_str(if sep.is_empty() { ";" } else { sep });
            out.push(' ');
        }
        out.push_str(text);
    }
    out
}

/// The shell text the readers outside the matcher see (#315's floor, the governance check,
/// #315's backslash check): the command with each heredoc that is only data taken out, so a
/// body written to a file is never read as commands. A heredoc a program reads (`python3 -`,
/// `bash`, `cat <<EOF | sh`) stays. `None` when the part-by-part pass does not read the
/// command: the caller reads it as written, failing closed. `env` is the environment the agent's
/// shell inherits.
pub fn shell_without_data_heredocs(
    command: &str,
    env: &InheritedEnv,
) -> Option<super::DataHeredocs> {
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    super::normalize::without_data_heredocs(command, env)
}

/// The command as a plain list of simple commands (`;`, `&&`, `||`, `|`), as the part-by-part
/// pass lexes it. `None` for anything more: line breaks, comments, groups, heredocs, `&`.
pub fn shell_plain_list(command: &str) -> Option<Vec<super::PlainStage>> {
    if command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    super::normalize::plain_list(command)
}

/// Every commit or push a shell command makes, and the folder each runs in (`cd`, `git -C` and
/// `env -C` followed from `cwd`), for the check that runs before a shell commit or push a
/// person allowed. Wrappers (`bash -c '…'`, `eval`, `xargs`, `env -S`) are opened. `None` when
/// the command can't be split into parts: the caller fails closed. `env` is the environment the
/// agent's shell inherits.
pub fn shell_git_writes(
    command: &str,
    cwd: &Path,
    env: &InheritedEnv,
) -> Option<Vec<ShellGitWrite>> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut out = Vec::new();
        let mut other_work = false;
        collect_shell_git_writes(
            command,
            Some(cwd.to_path_buf()),
            env,
            0,
            &mut other_work,
            &mut out,
        )?;
        Some(out)
    }))
    .ok()
    .flatten()
}

fn collect_shell_git_writes(
    command: &str,
    cwd: Option<PathBuf>,
    env: &InheritedEnv,
    depth: usize,
    other_work: &mut bool,
    out: &mut Vec<ShellGitWrite>,
) -> Option<()> {
    use super::git_write::{
        git_argv, git_write_kind, inert_program, is_git_builtin, is_git_executable, keeps_refs,
        peel_for_check, GitPreflightArgs,
    };
    if depth > MAX_SHELL_RECURSION || command.len() > MAX_BASH_SCRIPT_BYTES {
        return None;
    }
    let matrix = super::shipped_matrix();
    let flat = super::normalize::flatten(command, None, cwd.as_deref(), env)?;
    // A flattened cd can come from a conditional, subshell or nested shell. Only the same
    // literal cd in a simple, top-level list can set the directory for later commands.
    let literal_cds = flat
        .parts
        .iter()
        .any(|part| literal_cd_target(&part.text).is_some())
        .then(|| super::normalize::plain_list(command))
        .flatten()
        .filter(|stages| {
            stages.len() == flat.parts.len()
                && stages
                    .iter()
                    .all(|stage| matches!(stage.sep, "" | ";" | "&&"))
        });
    // A `GIT_…` variable the shell inherits may send every git command at another repository,
    // index or config: no commit or push in the line is known to write here.
    let mut here = cwd.filter(|_| !super::tracked::git_env_set(env));
    for (index, p) in flat.parts.iter().enumerate() {
        if let Some(dir) = literal_cd_target(&p.text) {
            let top_level = literal_cds.as_ref().is_some_and(|stages| {
                let stage = &stages[index];
                // A skipped cd must also skip every later command that would use its cwd.
                (stage.sep != "&&" || stages[index + 1..].iter().all(|s| s.sep == "&&"))
                    && stage.redirs.is_empty()
                    && literal_cd_target(&stage.words.join(" ")) == Some(dir.clone())
            });
            here = here.zip(dir).and_then(|(base, dir)| {
                (top_level
                    && !dir.contains(['`', '?', '[', ']'])
                    && !Path::new(&dir)
                        .components()
                        .any(|c| c == std::path::Component::ParentDir))
                .then(|| base.join(dir))
            });
            continue;
        }
        let parsed = parse_segment_redirects(&p.text);
        let writes_file = parsed
            .output_targets
            .iter()
            .any(|t| t != "/dev/null" && t != "/dev/stdout" && t != "/dev/stderr");
        let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
        let mut dir = here.clone();
        if stripped
            .env_assignments
            .iter()
            .any(|(k, _)| super::git_write::redirects_git(k))
        {
            dir = None;
        }
        if stripped.repeated_chdir {
            dir = None;
        }
        if let Some(d) = &stripped.chdir_override {
            dir = match dir {
                Some(base) if !d.contains(['$', '`', '~']) => Some(base.join(d)),
                _ => None,
            };
        }
        let cmd0 = stripped
            .argv
            .first()
            .map(|f| f.rsplit(['/', '\\']).next().unwrap_or(f))
            .unwrap_or("");
        let wrapper = cmd0.to_ascii_lowercase();
        let wrapper = wrapper.strip_suffix(".exe").unwrap_or(&wrapper);
        if wrapper == "xargs" {
            // Stdin can append arguments or replace part of the template at runtime.
            let template = xargs_template(&stripped.argv)?;
            let inner = strip_wrappers_argv(matrix, template.argv.to_vec(), None);
            let program = inner.argv.first()?;
            let wrapper_args = template.argv.strip_suffix(inner.argv.as_slice())?;
            let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
            let base = base.to_ascii_lowercase();
            let base = base.strip_suffix(".exe").unwrap_or(&base);
            let is_wrapper = matrix
                .wrappers
                .strip
                .iter()
                .chain(&matrix.wrappers.elevate)
                .chain(&matrix.wrappers.opaque)
                .filter_map(|entry| entry.split_whitespace().next())
                .any(|name| name.eq_ignore_ascii_case(base));
            if template.ambiguous_operand
                || program.starts_with('{')
                || template.replacement.is_some_and(|token| {
                    program.contains(token) || wrapper_args.iter().any(|arg| arg.contains(token))
                })
                || !inner.extra_scripts.is_empty()
                || is_wrapper
                || is_git_executable(base)
                || is_shell_binary(base)
            {
                return None;
            }
        }
        for inner in stripped
            .opaque_inner_script
            .iter()
            .chain(stripped.extra_scripts.iter())
        {
            collect_shell_git_writes(inner, dir.clone(), env, depth + 1, other_work, out)?;
        }
        let Some(git_words) = git_argv(&stripped.argv) else {
            if (is_shell_binary(wrapper) || matches!(wrapper, "xargs" | "eval"))
                && stripped.opaque_inner_script.is_none()
            {
                return None;
            }
            if !cmd0.is_empty() && (writes_file || stripped.opaque || !inert_program(cmd0)) {
                *other_work = true;
            }
            continue;
        };
        let GitPreflightArgs {
            dir: git_dir,
            argv,
            unparsed,
        } = peel_for_check(&git_words, dir);
        if unparsed || git_words.len() == 1 {
            return None;
        }
        // An alias from `-c alias.*` can turn any subcommand into a commit or push.
        let globals = git_words.len().saturating_sub(argv.len());
        let alias = git_words[1..=globals.min(git_words.len() - 1)]
            .iter()
            .any(|a| {
                a.to_ascii_lowercase()
                    .trim_start_matches("-c")
                    .starts_with("alias.")
            });
        let sub = argv.get(1).map(String::as_str).unwrap_or("");
        let kind = match git_write_kind(&argv) {
            Some(k) => k,
            None if alias && !is_git_builtin(sub) => GitWriteKind::CommitPlumbing,
            None if !sub.is_empty() && !sub.starts_with('-') && !is_git_builtin(sub) => {
                GitWriteKind::Alias
            }
            None => {
                if writes_file || git_dir.is_none() || git_dir != here || !keeps_refs(&argv) {
                    *other_work = true;
                }
                continue;
            }
        };
        out.push(ShellGitWrite {
            kind,
            dir: git_dir.filter(|_| !argv.iter().any(|a| a.contains(['$', '`']))),
            subcommand: argv.get(1).cloned().unwrap_or_default(),
            args: argv.iter().skip(2).cloned().collect(),
            after_other_work: *other_work,
        });
        if kind != GitWriteKind::Push || writes_file {
            *other_work = true;
        }
    }
    Some(())
}

/// Actions that run code the agent chose in the run folder. Without a verified sandbox they are
/// raised to `shell.run` (H6); remove an id here to let it follow the dial again.
pub(crate) const UNSANDBOXED_CODE: &[&str] = &["shell.run.local", "process.server"];

/// Git map forms that may run a repository hook: anything that commits, moves `HEAD`,
/// checks files out or updates a ref (`reference-transaction`). Plain reads run none.
fn runs_git_hooks(form_id: &str) -> bool {
    form_id.starts_with("git.")
        && !matches!(
            form_id,
            "git.init"
                | "git.remote.list"
                | "git.ls_remote"
                | "git.stash.list"
                | "git.stash.show"
                | "git.status"
                | "git.blame.file"
        )
        && !form_id.starts_with("git.diff")
        && !form_id.starts_with("git.log")
        && !form_id.starts_with("git.show")
        && !form_id.starts_with("git.reflog")
        && !form_id.starts_with("git.config")
}

/// Whether git here may run a hook: an executable hook in the repository's `hooks` folder, a
/// `.husky` folder in the run, or config that sets `core.hooksPath`, in a file it includes too
/// (repository, global or system config), or `GIT_CONFIG_*` in the environment. Anything Tamma
/// cannot read or follow counts as a hook. No repository: git runs nothing.
fn git_hooks_present(ctx: &MatchContext) -> bool {
    // Offline the run's repository is unknown: anything Tamma cannot read counts as a hook.
    if super::host_disk::offline() {
        return true;
    }
    let Some(start) = ctx.cwd.as_deref().or(ctx.run_root.as_deref()) else {
        return true;
    };
    let repo = match resolve_git_repo_lookup_for_dir(start, ctx) {
        GitRepoLookup::Found(repo) => repo,
        GitRepoLookup::None => return false,
        GitRepoLookup::Unknown => return true,
    };
    if ctx
        .run_root
        .as_deref()
        .is_some_and(|r| super::host_disk::exists(r.join(".husky")))
    {
        return true;
    }
    match super::host_disk::read_dir(repo.common_dir.join("hooks")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return true,
        Ok(entries) => {
            for entry in entries {
                let Ok(entry) = entry else { return true };
                let name = entry.file_name();
                if name.to_string_lossy().ends_with(".sample") {
                    continue;
                }
                let Ok(meta) = super::host_disk::metadata(entry.path()) else {
                    return true;
                };
                #[cfg(unix)]
                let runs = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.is_file() && meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let runs = meta.is_file();
                if runs {
                    if name == "pre-commit" {
                        let cli = tamma_git::secret_hook::BundledCli::current();
                        #[cfg(test)]
                        let cli = ctx.bundled_cli.clone().or(cli);
                        let excluded: Vec<_> = [
                            ctx.project_root.as_deref(),
                            ctx.run_root.as_deref(),
                            Some(repo.common_dir.as_path()),
                            Some(repo.git_dir.as_path()),
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        if cli.is_some_and(|cli| cli.is_pure_hook(&repo.common_dir, &excluded)) {
                            continue;
                        }
                    }
                    return true;
                }
            }
        }
    }
    let env = &ctx.inherited_env;
    if ["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"]
        .iter()
        .any(|k| env.may_be_set(k))
    {
        return true;
    }
    // Every file any value the shell may see points git at (`None`: the variable unset or
    // empty). Nothing known: a hook may run.
    let paths = |k: &str| -> Option<Vec<Option<PathBuf>>> {
        Some(
            env.candidates(k)?
                .into_iter()
                .map(|v| v.filter(|v| !v.is_empty()).map(PathBuf::from))
                .collect(),
        )
    };
    let homes = match &ctx.home_dir {
        Some(h) => Some(vec![Some(h.clone())]),
        None => paths("HOME"),
    };
    let (Some(globals), Some(xdgs), Some(homes), Some(no_system), Some(systems)) = (
        paths("GIT_CONFIG_GLOBAL"),
        paths("XDG_CONFIG_HOME"),
        homes,
        env.candidates("GIT_CONFIG_NOSYSTEM"),
        paths("GIT_CONFIG_SYSTEM"),
    ) else {
        return true;
    };
    let mut files = vec![
        repo.common_dir.join("config"),
        repo.common_dir.join("config.worktree"),
        repo.git_dir.join("config.worktree"),
    ];
    for global in &globals {
        match global {
            Some(g) => files.push(g.clone()),
            None => {
                for home in homes.iter().flatten() {
                    files.push(home.join(".gitconfig"));
                }
                for xdg in &xdgs {
                    match xdg {
                        Some(x) => files.push(x.join("git/config")),
                        None => files
                            .extend(homes.iter().flatten().map(|h| h.join(".config/git/config"))),
                    }
                }
            }
        }
    }
    // System config counts unless every value the shell may see sets `GIT_CONFIG_NOSYSTEM`.
    if no_system.contains(&None) {
        for system in &systems {
            match system {
                Some(s) => files.push(s.clone()),
                None => files.extend(
                    [
                        "/etc/gitconfig",
                        "/usr/local/etc/gitconfig",
                        "/opt/homebrew/etc/gitconfig",
                    ]
                    .map(PathBuf::from),
                ),
            }
        }
    }
    let walk_deadline = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            s.walk_deadline
                .get_or_insert_with(|| ctx.walk_deadline_from_now())
                .clone()
        })
        .unwrap_or_else(|| ctx.walk_deadline_from_now());
    // `~/` in an include is the shell's home: each it may have is weighed.
    files.iter().any(|f| {
        homes
            .iter()
            .any(|h| git_config_may_set_hooks_path(f, &repo, ctx, h.as_deref(), &walk_deadline))
    })
}

/// Whether the config at `path`, or a file it includes, may set `core.hooksPath`. Includes are
/// followed as git follows them ([`GitConfigIncludes`]), so an include that only adds other
/// settings is not a hook. A config whose includes cannot be followed, or that includes a file
/// the agent may write first ([`git_config_includes_writable`]), is judged by its own text, as
/// before: any include counts.
fn git_config_may_set_hooks_path(
    path: &Path,
    repo: &GitRepoInfo,
    ctx: &MatchContext,
    home: Option<&Path>,
    walk_deadline: &WalkDeadline,
) -> bool {
    let mut includes = GitConfigIncludes::for_repo(repo, ctx, walk_deadline);
    includes.home = home;
    includes.track_hooks_path = true;
    let failed = parse_git_config_into(
        path,
        false,
        false,
        &mut BTreeMap::new(),
        &mut Vec::new(),
        &mut Vec::new(),
        walk_deadline,
        &mut includes,
    )
    .failed_closed_in(ctx);
    if !failed && !git_config_includes_writable(&includes, ctx) {
        return includes.saw_hooks_path;
    }
    if walk_deadline.passed() {
        ctx.note_out_of_time(OutOfTime::GitConfigRead);
        return true;
    }
    let meta = match super::host_disk::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return !super::host_disk::is_dir(path),
        Ok(m) => m,
    };
    if meta.is_dir() {
        return false;
    }
    if !meta.is_file() || meta.len() > MAX_GIT_CONFIG_BYTES {
        return true;
    }
    match super::host_disk::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
            text.contains("hookspath") || text.contains("include")
        }
    }
}

/// Actions a shell part reaches the network with: package installs (which also run install
/// scripts). A shell GET to a public host is decided by the secret scan (H6), not raised here.
const NETWORK_REACH: &[&str] = &["deps.install", "deps.add", "deps.upgrade.major"];

/// Each file a part redirects its output to is its own write part (item 3): `npm test > out`
/// is the test and a write of `out`, so a read-only turn sees the write.
#[allow(clippy::too_many_arguments)]
fn redirect_parts(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    text: &str,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
    parts: &mut Vec<PartDecision>,
    target_action_ids: &mut Vec<String>,
    truncated: &mut bool,
) {
    let parsed = parse_segment_redirects(text);
    if parsed.output_targets.len() > 8 {
        *truncated = true;
    }
    for target in parsed.output_targets.iter().take(8) {
        // Single quotes keep every byte as written. shlex would double-quote a `\` and double
        // it (`"C:\\x"`), which a Windows path reader then takes as two separators.
        if target.contains('\0') {
            *truncated = true;
            continue;
        }
        let quoted = if target.contains('\'') {
            match shlex::try_quote(target) {
                Ok(q) => q.into_owned(),
                Err(_) => {
                    *truncated = true;
                    continue;
                }
            }
        } else {
            format!("'{target}'")
        };
        let cls = classify_bash_depth(matrix, ctx, &format!(": > {quoted}"), map, resolver, 0);
        *truncated |= cls.target_actions_truncated;
        for id in cls
            .target_action_ids
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(cls.action_id.as_str()))
        {
            if !target_action_ids.iter().any(|existing| existing == id) {
                target_action_ids.push(id.to_owned());
            }
        }
        parts.push(PartDecision {
            command: ">".to_owned(),
            subcommand: None,
            action_id: cls.action_id.clone(),
            level: cls.level,
            reason: "redirect".to_owned(),
            raised_by: raised_by(&cls),
            net: None,
            options: Vec::new(),
            arg_kinds: Vec::new(),
            opaque_cause: None,
            text: None,
            prefixed: false,
            positionals: Vec::new(),
            inline_code: false,
        });
    }
}

/// The directory of a part that is a plain `cd`: `Some(Some(dir))` for a literal one,
/// `Some(None)` for one that cannot be placed, `None` when the part is not a `cd`.
fn literal_cd_target(text: &str) -> Option<Option<String>> {
    let t = text.trim_start();
    if !(t == "cd" || t.starts_with("cd ") || t.starts_with("pushd ") || t.starts_with("popd")) {
        return None;
    }
    let words = shlex::split(t)?;
    match words.as_slice() {
        // Output thrown away (`cd "$OLDPWD" 2>/dev/null`) changes nothing about where it goes.
        [cmd, dir, rest @ ..]
            if cmd == "cd"
                && !dir.starts_with('-')
                && !dir.contains(['$', '~', '*'])
                && rest.iter().all(|w| {
                    matches!(
                        w.as_str(),
                        ">/dev/null" | "1>/dev/null" | "2>/dev/null" | "2>&1"
                    )
                }) =>
        {
            Some(Some(dir.clone()))
        }
        _ => Some(None),
    }
}

fn rejection_code(r: MapRejectionReason) -> String {
    format!("map.{}", r.as_str())
}

fn raised_by(cls: &Classification) -> Option<String> {
    const PROTECTED: &[&str] = &[
        "fs.write.git_hooks",
        "fs.write.agent_permissions",
        "fs.write.agent_instructions",
        "fs.read.secrets",
        "git.config.local",
        "git.config.global",
    ];
    if cls.elevated {
        return Some("elevated".to_owned());
    }
    // The secret scan: flagged data, credentials that ride along, a warned or blocked site.
    if cls.net.is_some()
        && matches!(
            cls.action_id.as_str(),
            "net.request.secret.known"
                | "net.request.secret.unknown"
                | "net.request.secret_in_url"
                | "net.request.credentials.ambient"
                | "net.request.tamma_token"
        )
    {
        return Some("secret".to_owned());
    }
    if cls.net.is_some()
        && matches!(
            cls.action_id.as_str(),
            "net.request.caller_warned" | "net.request.caller_blocked"
        )
    {
        return Some("caller_info".to_owned());
    }
    if PROTECTED.contains(&cls.action_id.as_str()) {
        return Some("protected_path".to_owned());
    }
    if (UNSANDBOXED_CODE.contains(&cls.action_id.as_str())
        || cls.matched_form_id.as_deref().is_some_and(runs_git_hooks))
        && cls.level >= 85
    {
        return Some("no_sandbox".to_owned());
    }
    match cls.scope {
        ActionScope::Machine => return Some("outside".to_owned()),
        ActionScope::RemoteOwn
        | ActionScope::Team
        | ActionScope::Account
        | ActionScope::Public
        | ActionScope::Production => return Some("remote".to_owned()),
        _ => {}
    }
    cls.traits
        .contains(&ActionTrait::Network)
        .then(|| "network".to_owned())
}

/// A part whose program words held line breaks (written as spaces, see
/// `normalize::Part::line_breaks`): in a sed, awk or perl program a line break can end a command
/// (`sed -n '1p<LF>w /tmp/x'` writes `/tmp/x`), so the one-line text the map read is not exactly
/// what runs. The part is read again with each of those line breaks written as `;` (`semis`),
/// the higher reading decides, and it is held at `shell.run`'s level or above.
fn hold_line_breaks(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
    semis: Option<&str>,
    piped: bool,
    d: &mut PartDecision,
) {
    if let Some(text) = semis {
        let cls = if piped {
            classify_bash_segment(matrix, ctx, text, true, &BTreeSet::new(), map, resolver, 0)
        } else {
            classify_bash_depth(matrix, ctx, text, map, resolver, 0)
        };
        let alt = part_decision(matrix, text, &cls);
        if alt.level > d.level {
            *d = alt;
            d.raised_by = Some("line_breaks".to_owned());
        }
    }
    if let Some(floor) = matrix.action_by_id("shell.run").map(|a| a.level) {
        if d.level < floor {
            d.level = floor;
            d.raised_by = Some("line_breaks".to_owned());
        }
    }
}

/// What one flattened part is, from its own classification. A `shell.opaque` part keeps why
/// ([`OpaqueCause`]): the one its classification recorded, or an unmodelled shape.
fn part_decision(matrix: &ActionMatrix, text: &str, cls: &Classification) -> PartDecision {
    let parsed = parse_segment_redirects(text);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let argv0 = stripped.argv.first().cloned().unwrap_or_default();
    let shape = cls.command_shape.clone().unwrap_or_else(|| {
        build_command_shape(
            &stripped.argv,
            &argv0,
            false,
            false,
            MapRejectionReason::Matched,
            &cls.action_id,
            cls.level,
        )
    });
    let shape_subcommand_given = shape.subcommand.is_some();
    let fallback = matches!(cls.matched_by, MatchedBy::Fallback)
        && (is_r3_fallback_action(&cls.action_id) || cls.action_id == UNKNOWN_ACTION);
    // An env prefix or an elevated wrapper disqualifies the map but is not opaque: it keeps the
    // fallback's own level. Only text the pass cannot read (eval, `sh -c "$X"`, grammar it
    // refuses) is `shell.opaque`.
    let opaque = stripped.opaque
        || is_stdin_shell_interpreter(matrix, text)
        || sources_unread_script(&stripped.argv)
        || shape.rejection_reason == MapRejectionReason::GrammarRejected && fallback;
    let (action_id, level, reason) = if fallback && opaque {
        let lvl = matrix
            .action_by_id(SHELL_OPAQUE)
            .map_or(cls.level, |a| a.level)
            .max(cls.level);
        let id = if lvl > cls.level || cls.action_id != UNKNOWN_ACTION {
            SHELL_OPAQUE.to_owned()
        } else {
            cls.action_id.clone()
        };
        (id, lvl, SHELL_OPAQUE.to_owned())
    } else if fallback
        && matches!(
            shape.rejection_reason,
            MapRejectionReason::UnmappedCommand
                | MapRejectionReason::UnmappedSubcommand
                | MapRejectionReason::MapEmpty
        )
    {
        (cls.action_id.clone(), cls.level, ACTION_MISSING.to_owned())
    } else if cls.action_id == UNKNOWN_ACTION {
        // Where it runs or what it touches is unknown (a `cd` to a computed folder): 101.
        (cls.action_id.clone(), cls.level, "unknown".to_owned())
    } else if fallback {
        (
            cls.action_id.clone(),
            cls.level,
            rejection_code(shape.rejection_reason),
        )
    } else if cls.matched_form_id.is_some() {
        (cls.action_id.clone(), cls.level, "map".to_owned())
    } else {
        (cls.action_id.clone(), cls.level, "rule".to_owned())
    };
    let raised = if fallback {
        cls.elevated.then(|| "elevated".to_owned())
    } else {
        raised_by(cls)
    };
    let opaque_cause = (action_id == SHELL_OPAQUE).then(|| {
        cls.part_decisions
            .iter()
            .find_map(|p| p.opaque_cause)
            .unwrap_or(OpaqueCause::UnmodeledShape)
    });
    PartDecision {
        command: shape.command,
        subcommand: shape.subcommand,
        action_id,
        level,
        reason,
        raised_by: raised,
        net: cls.net.clone(),
        options: shape.options,
        arg_kinds: shape.arg_kinds,
        opaque_cause,
        text: Some(text.to_owned()),
        prefixed: !stripped.env_assignments.is_empty()
            || stripped.saw_nohup
            || stripped.stripped_wrapper
            || stripped.elevated
            || stripped.chdir_override.is_some(),
        positionals: positional_words(&stripped.argv, shape_subcommand_given),
        inline_code: cls.matched_form_id.as_deref().is_some_and(runs_inline_code),
    }
}

/// A command-map form whose program text is inline or piped in: `*.eval` (`node -e`/`-p`,
/// `python3 -c`, `perl -e`) or `*.stdin` (`… | python3 -`, `… | node`).
fn runs_inline_code(form_id: &str) -> bool {
    form_id.ends_with(".eval") || form_id.ends_with(".stdin")
}

/// The words [`build_command_shape`] counts as `positional`, as written: after the program
/// (and its subcommand, when the shape names one), every word that is not an option, every
/// word after `--`, and the value of a `--name=value` option.
fn positional_words(argv: &[String], has_subcommand: bool) -> Vec<String> {
    let mut after_dd = false;
    argv.iter()
        .skip(if has_subcommand { 2 } else { 1 })
        .filter_map(|tok| {
            if !after_dd && tok == "--" {
                after_dd = true;
                return None;
            }
            if after_dd || !tok.starts_with('-') || tok == "-" {
                return Some(tok.clone());
            }
            // A value after `=` (`--target-dir=sub`) is an argument too.
            tok.strip_prefix("--")
                .and_then(|t| t.split_once('='))
                .map(|(_, v)| v.to_owned())
        })
        .collect()
}

/// Evaluates env assignments (prefix `VAR=val cmd`, `env VAR=val cmd`, `export VAR=val`) against
/// the harmless allowlist: any non-allowlisted variable raises the floor to at least `shell.run` (85),
/// git code-execution variables raise to `fs.write.git_hooks` (90), and command-valued variables
/// (`GIT_EXTERNAL_DIFF`, `GIT_PAGER`, `GIT_EDITOR`, `PAGER`, `EDITOR`, `PROMPT_COMMAND`, etc.)
/// have their values classified recursively as commands.
fn evaluate_env_assignments(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    assignments: &[(String, String)],
    elevated: bool,
    resolver: &dyn LevelResolver,
    depth: usize,
) -> Option<Classification> {
    let mut best: Option<Classification> = None;
    let mut all_target_ids: Vec<String> = Vec::new();
    let mut any_truncated = false;
    let mut consider = |c: Classification| {
        any_truncated |= c.target_actions_truncated;
        for id in c
            .target_action_ids
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(c.action_id.as_str()))
        {
            if !all_target_ids.iter().any(|existing| existing == id) {
                all_target_ids.push(id.to_owned());
            }
        }
        if best.as_ref().is_none_or(|b| {
            c.level > b.level
                || (c.level == b.level
                    && c.action_id == "fs.read.secrets"
                    && b.action_id != "fs.read.secrets")
        }) {
            best = Some(c);
        }
    };
    for (name, val) in assignments {
        if is_harmless_env_var(name) {
            continue;
        }
        if is_git_code_exec_env_var(name) {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    elevated,
                    true,
                ));
            } else {
                consider(bash_fallback(matrix, ctx, resolver, elevated, true, 0, 1));
            }
        } else {
            consider(bash_fallback(matrix, ctx, resolver, elevated, true, 0, 1));
        }
        if is_command_value_env_var(name) && !val.trim().is_empty() {
            let mut val_cls = classify_bash_depth(
                matrix,
                ctx,
                val,
                CommandMap::empty_ref(),
                resolver,
                depth + 1,
            );
            val_cls.elevated |= elevated;
            val_cls.opaque_wrapper = true;
            if val_cls.elevated {
                val_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(val_cls);
        }
    }
    if let Some(ref mut winner) = best {
        winner.target_actions_truncated |= any_truncated;
        for id in all_target_ids {
            if !winner
                .target_action_ids
                .iter()
                .any(|existing| existing == &id)
            {
                winner.target_action_ids.push(id);
            }
        }
    }
    best
}

/// Text rebuilt from a command's own bytes, copied in order with whole parts left out at ASCII
/// boundaries: still the UTF-8 it was. Each byte is copied, never cast to a `char` (a byte of a
/// multi-byte character would become another character: `\u{202e}` read as `â\u{80}®`).
fn rebuilt_text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Extracts shell function definitions (`name() { body; }`, `name () { body; }`,
/// `function name { body; }`, `function name() { body; }`, or `( body )` bodies), returning
/// `(remaining_command, Vec<(fn_name, fn_body)>)` so function headers never misparse as
/// invocations (e.g. `cat () { rm -rf ../x; }; cat`).
fn extract_and_strip_function_defs(command: &str) -> (String, Vec<(String, String)>) {
    let bytes = command.as_bytes();
    let mut remaining: Vec<u8> = Vec::with_capacity(command.len());
    let mut defs = Vec::new();
    let mut i = 0usize;
    let mut at_stmt_start = true;
    let mut in_single = false;
    let mut in_double = false;

    let is_fn_ident_byte =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/');

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            remaining.push(b);
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                remaining.extend_from_slice(&bytes[i..end]);
                at_stmt_start = false;
                i = end;
                continue;
            }
        }
        if b == b'\\' && i + 1 < bytes.len() {
            remaining.push(b);
            remaining.push(bytes[i + 1]);
            at_stmt_start = false;
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            at_stmt_start = false;
            remaining.push(b);
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            at_stmt_start = false;
            remaining.push(b);
            i += 1;
            continue;
        }

        if !in_double && at_stmt_start {
            // Skip leading whitespace at statement boundary.
            let mut k = i;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if let Some((fn_name, body, end_idx)) =
                try_parse_function_def(command, k, is_fn_ident_byte)
            {
                defs.push((fn_name, body));
                remaining.extend_from_slice(&bytes[i..k]);
                i = end_idx;
                at_stmt_start = true;
                continue;
            }
        }

        remaining.push(b);
        if !in_double {
            if matches!(b, b';' | b'\n' | b'&' | b'|') {
                at_stmt_start = true;
            } else if !b.is_ascii_whitespace() {
                at_stmt_start = false;
            }
        }
        i += 1;
    }

    (rebuilt_text(remaining), defs)
}

fn try_parse_function_def<F: Fn(u8) -> bool>(
    command: &str,
    start: usize,
    is_ident: F,
) -> Option<(String, String, usize)> {
    let bytes = command.as_bytes();
    let mut k = start;

    let mut has_function_kw = false;
    if bytes[k..].starts_with(b"function")
        && bytes.get(k + 8).is_some_and(|b| b.is_ascii_whitespace())
    {
        has_function_kw = true;
        k += 8;
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
    }

    let name_start = k;
    while k < bytes.len() && is_ident(bytes[k]) {
        k += 1;
    }
    if k == name_start {
        return None;
    }
    let fn_name = &command[name_start..k];
    if matches!(
        fn_name,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "for"
            | "while"
            | "until"
            | "do"
            | "done"
            | "case"
            | "esac"
    ) {
        return None;
    }

    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
        k += 1;
    }

    let mut has_parens = false;
    if bytes.get(k) == Some(&b'(') {
        let mut p = k + 1;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if bytes.get(p) == Some(&b')') {
            has_parens = true;
            k = p + 1;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
        }
    }

    if !has_function_kw && !has_parens {
        return None;
    }

    let (open_ch, close_ch) = match bytes.get(k) {
        Some(&b'{') => (b'{', b'}'),
        Some(&b'(') => (b'(', b')'),
        _ => return None,
    };

    let body_start = k + 1;
    let mut j = body_start;
    let mut depth = 1usize;
    let mut sq = false;
    let mut dq = false;
    while j < bytes.len() && depth > 0 {
        let c = bytes[j];
        if sq {
            if c == b'\'' {
                sq = false;
            }
            j += 1;
            continue;
        }
        if c == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if !dq && c == b'\'' {
            sq = true;
        } else if c == b'"' {
            dq = !dq;
        } else if !dq {
            if c == open_ch {
                depth += 1;
            } else if c == close_ch {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
        j += 1;
    }
    if depth != 0 {
        return None;
    }
    let body = command[body_start..j].trim().to_owned();
    Some((fn_name.to_owned(), body, j + 1))
}

/// Extracts `case <word> in <pat>) <body> ;; ... esac` blocks, returning
/// `(remaining_command, branch_bodies, malformed)`. Any malformed/unclosed `case` block fails
/// closed to `unknown` (101).
fn extract_and_strip_case_blocks(command: &str) -> (String, Vec<String>, bool) {
    if !command.contains("case") {
        return (command.to_owned(), Vec::new(), false);
    }
    let bytes = command.as_bytes();
    let mut remaining: Vec<u8> = Vec::with_capacity(command.len());
    let mut bodies = Vec::new();
    let mut malformed = false;
    let mut i = 0usize;
    let mut at_stmt_start = true;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            remaining.push(b);
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                remaining.extend_from_slice(&bytes[i..end]);
                at_stmt_start = false;
                i = end;
                continue;
            }
        }
        if b == b'\\' && i + 1 < bytes.len() {
            remaining.push(b);
            remaining.push(bytes[i + 1]);
            at_stmt_start = false;
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            at_stmt_start = false;
            remaining.push(b);
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            at_stmt_start = false;
            remaining.push(b);
            i += 1;
            continue;
        }

        if !in_double && at_stmt_start {
            let mut k = i;
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if bytes[k..].starts_with(b"case")
                && bytes.get(k + 4).is_some_and(|c| c.is_ascii_whitespace())
            {
                match parse_case_block(command, k) {
                    Some((block_bodies, end_idx)) => {
                        bodies.extend(block_bodies);
                        remaining.extend_from_slice(&bytes[i..k]);
                        i = end_idx;
                        at_stmt_start = true;
                        continue;
                    }
                    None => {
                        malformed = true;
                        return (String::new(), bodies, malformed);
                    }
                }
            }
        }

        remaining.push(b);
        if !in_double {
            if matches!(b, b';' | b'\n' | b'&' | b'|') {
                at_stmt_start = true;
            } else if !b.is_ascii_whitespace() {
                at_stmt_start = false;
            }
        }
        i += 1;
    }

    (rebuilt_text(remaining), bodies, malformed)
}

fn parse_case_block(command: &str, start: usize) -> Option<(Vec<String>, usize)> {
    let bytes = command.as_bytes();
    // Skip `case <word> in` and scan `<word>` for embedded substitutions (H4).
    let word_start = start + 4;
    let mut i = word_start;
    let mut word_end = word_start;
    // Find word-bounded `in` outside quotes and `$(...)` substitutions.
    let mut sq = false;
    let mut dq = false;
    let mut word_sub_depth = 0usize;
    let mut found_in = false;
    while i < bytes.len() {
        let c = bytes[i];
        if sq {
            if c == b'\'' {
                sq = false;
            }
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if !dq && c == b'\'' {
            sq = true;
            i += 1;
            continue;
        }
        if c == b'"' {
            dq = !dq;
            i += 1;
            continue;
        }
        if !dq && (c == b'$' || c == b'<' || c == b'>') && bytes.get(i + 1) == Some(&b'(') {
            word_sub_depth += 1;
            i += 2;
            continue;
        }
        if !dq && word_sub_depth > 0 {
            if c == b'(' {
                word_sub_depth += 1;
            } else if c == b')' {
                word_sub_depth -= 1;
            }
            i += 1;
            continue;
        }
        if !dq
            && word_sub_depth == 0
            && bytes[i..].starts_with(b"in")
            && (i == word_start || bytes[i - 1].is_ascii_whitespace())
            && bytes
                .get(i + 2)
                .is_some_and(|n| n.is_ascii_whitespace() || *n == b';')
        {
            word_end = i;
            i += 2;
            found_in = true;
            break;
        }
        i += 1;
    }
    if !found_in {
        return None;
    }

    let mut bodies = Vec::new();
    let (word_subs, word_overflow) = extract_shell_substitutions(&command[word_start..word_end]);
    if word_overflow {
        return None;
    }
    bodies.extend(word_subs);
    let mut nested_cases = 0usize;
    loop {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b';') {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        // Check for closing `esac`.
        if bytes[i..].starts_with(b"esac")
            && bytes.get(i + 4).is_none_or(|n| {
                n.is_ascii_whitespace() || matches!(*n, b';' | b'&' | b'|' | b')' | b'}')
            })
        {
            return Some((bodies, i + 4));
        }

        // Collect pattern up to `)` outside quotes/substitutions and scan it for substitutions (H4).
        let pat_start = i;
        let mut pat_end = pat_start;
        let mut pat_sq = false;
        let mut pat_dq = false;
        let mut pat_sub_depth = 0usize;
        let mut found_rparen = false;
        while i < bytes.len() {
            let c = bytes[i];
            if pat_sq {
                if c == b'\'' {
                    pat_sq = false;
                }
                i += 1;
                continue;
            }
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if !pat_dq && c == b'\'' {
                pat_sq = true;
                i += 1;
                continue;
            }
            if c == b'"' {
                pat_dq = !pat_dq;
                i += 1;
                continue;
            }
            if (c == b'$' || (!pat_dq && (c == b'<' || c == b'>')))
                && bytes.get(i + 1) == Some(&b'(')
            {
                pat_sub_depth += 1;
                i += 2;
                continue;
            }
            if pat_sub_depth > 0 {
                if c == b'(' {
                    pat_sub_depth += 1;
                } else if c == b')' {
                    pat_sub_depth -= 1;
                }
                i += 1;
                continue;
            }
            if !pat_dq && c == b')' {
                pat_end = i;
                i += 1;
                found_rparen = true;
                break;
            }
            i += 1;
        }
        if !found_rparen {
            return None;
        }
        let (pat_subs, pat_overflow) = extract_shell_substitutions(&command[pat_start..pat_end]);
        if pat_overflow {
            return None;
        }
        bodies.extend(pat_subs);

        // Collect branch body up to `;;`, `;&`, `;;&`, or top-level `esac`.
        let body_start = i;
        let mut b_sq = false;
        let mut b_dq = false;
        let mut sub_depth = 0usize;
        while i < bytes.len() {
            let c = bytes[i];
            if b_sq {
                if c == b'\'' {
                    b_sq = false;
                }
                i += 1;
                continue;
            }
            if c == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if !b_dq && c == b'\'' {
                b_sq = true;
                i += 1;
                continue;
            }
            if c == b'"' {
                b_dq = !b_dq;
                i += 1;
                continue;
            }
            if !b_dq {
                if (c == b'$' || c == b'<' || c == b'>') && bytes.get(i + 1) == Some(&b'(') {
                    sub_depth += 1;
                    i += 2;
                    continue;
                }
                if sub_depth > 0 {
                    if c == b'(' {
                        sub_depth += 1;
                    } else if c == b')' {
                        sub_depth -= 1;
                    }
                    i += 1;
                    continue;
                }
                if bytes[i..].starts_with(b"case")
                    && (i == body_start
                        || bytes[i - 1].is_ascii_whitespace()
                        || bytes[i - 1] == b';')
                    && bytes.get(i + 4).is_some_and(|n| n.is_ascii_whitespace())
                {
                    nested_cases += 1;
                    i += 4;
                    continue;
                }
                if bytes[i..].starts_with(b"esac")
                    && (i == body_start
                        || bytes[i - 1].is_ascii_whitespace()
                        || bytes[i - 1] == b';')
                    && bytes.get(i + 4).is_none_or(|n| {
                        n.is_ascii_whitespace() || matches!(*n, b';' | b'&' | b'|' | b')' | b'}')
                    })
                {
                    if nested_cases > 0 {
                        nested_cases -= 1;
                        i += 4;
                        continue;
                    }
                    let body = command[body_start..i].trim();
                    if !body.is_empty() {
                        bodies.push(body.to_owned());
                    }
                    return Some((bodies, i + 4));
                }
                if nested_cases == 0
                    && c == b';'
                    && matches!(bytes.get(i + 1), Some(&b';') | Some(&b'&'))
                {
                    let body = command[body_start..i].trim();
                    if !body.is_empty() {
                        bodies.push(body.to_owned());
                    }
                    i += if bytes.get(i + 1) == Some(&b';') && bytes.get(i + 2) == Some(&b'&') {
                        3
                    } else {
                        2
                    };
                    break;
                }
            }
            i += 1;
        }
    }
}

/// Strips inert quoted heredoc bodies (`<<'EOF'`, `<<"EOF"`, `<<\EOF`, `<<-'EOF'`) ONLY when the
/// header line invokes `cat` or `tee` without a pipe (so the body is pure written data with zero
/// shell expansion, e.g. `cat <<'EOF' > src/a.rs\nhello\nEOF` -> `fs.write` 25). Unquoted heredocs
/// (`<<EOF`, where `$(...)` expands) and interpreter heredocs (`bash <<'EOF'`, `python3 <<'EOF'`)
/// are NEVER stripped so their bodies stay classified.
fn strip_inert_quoted_heredocs(command: &str) -> String {
    if !command.contains("<<") || !command.contains('\n') {
        return command.to_owned();
    }
    let lines: Vec<&str> = command.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if let Some((cleaned_header, delim, strip_tabs)) = parse_inert_quoted_heredoc_header(line) {
            // Find the matching closing delimiter line; if missing (malformed), leave untouched.
            let mut j = i + 1;
            let mut found = false;
            while j < lines.len() {
                let candidate = if strip_tabs {
                    lines[j].trim_start_matches('\t')
                } else {
                    lines[j]
                };
                if candidate.trim_end_matches('\r') == delim {
                    found = true;
                    break;
                }
                j += 1;
            }
            if found {
                out_lines.push(cleaned_header);
                i = j + 1;
                continue;
            }
        }
        out_lines.push(line.to_owned());
        i += 1;
    }
    out_lines.join("\n")
}

fn parse_inert_quoted_heredoc_header(line: &str) -> Option<(String, String, bool)> {
    // Never strip on pipelines (`cat <<'EOF' | sh`), compound lines (`;`/`&&`/`||`),
    // line continuations (`\` at EOL, H3), or process/command substitutions (`>(sh)`, `<(...)`, M2).
    let no_cr = line.trim_end_matches('\r');
    if no_cr.ends_with('\\')
        || line.contains('|')
        || line.contains(';')
        || line.contains("&&")
        || line.contains(">(")
        || line.contains("<(")
        || line.contains("$(")
        || line.contains('`')
    {
        return None;
    }
    let trimmed = line.trim();
    // Only pure data writers (`cat`, `tee`) with an explicit write destination (`>` or `tee <file>`).
    let first_word = trimmed.split_whitespace().next()?;
    let base = first_word.rsplit(['/', '\\']).next().unwrap_or(first_word);
    if !matches!(base, "cat" | "tee") {
        return None;
    }
    if base == "cat" && !trimmed.contains('>') {
        return None;
    }
    // Locate `<<` (NOT `<<<`) outside quotes.
    let bytes = line.as_bytes();
    let mut k = 0usize;
    let mut sq = false;
    let mut dq = false;
    let mut hd_start = None;
    while k + 1 < bytes.len() {
        let b = bytes[k];
        if sq {
            if b == b'\'' {
                sq = false;
            }
            k += 1;
            continue;
        }
        if b == b'\\' && k + 1 < bytes.len() {
            k += 2;
            continue;
        }
        if !dq && b == b'\'' {
            sq = true;
            k += 1;
            continue;
        }
        if b == b'"' {
            dq = !dq;
            k += 1;
            continue;
        }
        if !dq && b == b'<' && bytes[k + 1] == b'<' {
            if bytes.get(k + 2) == Some(&b'<') {
                k += 3;
                continue;
            }
            hd_start = Some(k);
            break;
        }
        k += 1;
    }
    let start = hd_start?;
    let mut p = start + 2;
    let strip_tabs = bytes.get(p) == Some(&b'-');
    if strip_tabs {
        p += 1;
    }
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() {
        return None;
    }
    // Require a QUOTED delimiter (`'EOF'`, `"EOF"`, or `\EOF`) so bash performs zero expansion.
    let (delim, end) = match bytes[p] {
        b'\'' | b'"' => {
            let q = bytes[p];
            let d_start = p + 1;
            let mut d_end = d_start;
            while d_end < bytes.len() && bytes[d_end] != q {
                d_end += 1;
            }
            if d_end >= bytes.len() || d_end == d_start {
                return None;
            }
            (line[d_start..d_end].to_owned(), d_end + 1)
        }
        b'\\' => {
            let d_start = p + 1;
            let mut d_end = d_start;
            while d_end < bytes.len()
                && !bytes[d_end].is_ascii_whitespace()
                && !matches!(bytes[d_end], b'>' | b'<' | b';' | b'|' | b'&')
            {
                d_end += 1;
            }
            if d_end == d_start {
                return None;
            }
            (line[d_start..d_end].to_owned(), d_end)
        }
        _ => return None,
    };
    let mut cleaned = String::with_capacity(line.len());
    cleaned.push_str(&line[..start]);
    cleaned.push(' ');
    cleaned.push_str(&line[end..]);
    Some((cleaned, delim, strip_tabs))
}

/// Extracts literal stdout text when `seg` is `echo ...` or `printf ...` (with no output
/// redirection and no `-v` variable assignment) feeding a piped shell interpreter (`echo rm -rf ~ | sh`).
fn extract_literal_pipe_payload(matrix: &ActionMatrix, seg: &str) -> Option<String> {
    let parsed = parse_segment_redirects(seg);
    if !parsed.output_targets.is_empty() || parsed.cmd0_is_dynamic {
        return None;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let cmd0 = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))?;
    match cmd0 {
        "echo" => {
            let mut i = 1usize;
            while i < stripped.argv.len() {
                let a = stripped.argv[i].as_str();
                if a.starts_with('-')
                    && a.len() > 1
                    && a[1..].bytes().all(|b| matches!(b, b'n' | b'e' | b'E'))
                {
                    i += 1;
                    continue;
                }
                break;
            }
            let payload = stripped.argv[i..].join(" ");
            (!payload.trim().is_empty()).then_some(payload)
        }
        "printf" => {
            if stripped
                .argv
                .iter()
                .skip(1)
                .any(|a| a == "-v" || a.starts_with("-v"))
            {
                return None;
            }
            let args: Vec<&str> = stripped
                .argv
                .iter()
                .skip(1)
                .skip_while(|a| *a == "--")
                .map(String::as_str)
                .collect();
            if args.is_empty() {
                return None;
            }
            // If `printf 'rm -rf ~'`, use args[0]; if `printf '%s\n' 'rm -rf ~'`, join args[1..].
            let payload = if args.len() == 1 {
                args[0].replace("\\n", "\n")
            } else {
                args[1..].join(" ")
            };
            (!payload.trim().is_empty()).then_some(payload)
        }
        _ => None,
    }
}

/// Whether `value` is a process substitution's pipe the normalizer wrote, never a path the
/// line spells itself (`cat /dev/fd/63` is a read outside the run).
fn is_process_pipe(ctx: &MatchContext, value: &str) -> bool {
    value == super::normalize::PROCESS_PIPE && !ctx.pipe_name_spelled
}

/// Returns true for `source`/`.` of a script whose name is only known while the command runs: a
/// variable (`source $x`) or a process substitution (`source <(curl …)`). Like `bash <(curl …)`,
/// the script's text is unread.
fn sources_unread_script(argv: &[String]) -> bool {
    let mut args = argv.iter().map(String::as_str);
    if !matches!(args.next(), Some("source" | ".")) {
        return false;
    }
    args.find(|a| *a != "--").is_some_and(|script| {
        script.contains('$')
            || script == super::normalize::PROCESS_PIPE
            || script.starts_with("/dev/fd/")
            || script.starts_with("/proc/self/fd/")
    })
}

/// Returns true if `seg` invokes a shell interpreter reading commands from stdin (e.g. `| sh`, `| bash`).
fn is_stdin_shell_interpreter(matrix: &ActionMatrix, seg: &str) -> bool {
    let parsed = parse_segment_redirects(seg);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(first) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return false;
    };
    is_shell_binary(first) && stripped.opaque_inner_script.is_none()
}

fn classify_bash_depth(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
    depth: usize,
) -> Classification {
    classify_bash_within(
        matrix,
        ctx,
        command,
        map,
        resolver,
        depth,
        MAX_BASH_COMMAND_BYTES,
    )
}

/// Whether a flattened command is within the 16 KB cap, the scratch path counted as the
/// `$TMPDIR` it was typed as, and within [`MAX_FLAT_COMMAND_BYTES`] as spelled.
fn flat_within_caps(joined: &str, ctx: &MatchContext) -> bool {
    let spelled = ctx
        .scratch_root
        .as_deref()
        .map(|s| s.to_string_lossy())
        .filter(|s| s.len() > "$TMPDIR".len())
        .map_or(0, |s| {
            joined.matches(&*s).count() * (s.len() - "$TMPDIR".len())
        });
    joined.len() <= MAX_FLAT_COMMAND_BYTES
        && joined.len().saturating_sub(spelled) <= MAX_BASH_COMMAND_BYTES
}

/// [`classify_bash_depth`] with `cap` bytes as the most it reads.
fn classify_bash_within(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
    depth: usize,
    cap: usize,
) -> Classification {
    if ctx.is_path_budget_exceeded() {
        return oversize(matrix, resolver, "more paths than one decision walks");
    }
    let trimmed = trim_shell_ws(command);
    if trimmed.is_empty() {
        return bash_fallback(matrix, ctx, resolver, false, false, 0, 1);
    }
    // Per "never lower because of incomplete understanding", hitting a hard complexity cap
    // returns `shell.oversize` (101) immediately so nothing past the cap can ever be hidden at 85.
    if depth > MAX_SHELL_RECURSION {
        return oversize(matrix, resolver, "nesting deeper than 8");
    }
    if trimmed.len() > cap {
        return oversize(
            matrix,
            resolver,
            if cap == MAX_BASH_COMMAND_BYTES {
                "over 16384 bytes once split into parts"
            } else {
                "over 65536 bytes once split into parts"
            },
        );
    }
    // A' positive simple-subset gate: anything outside the strict simple subset (compound
    // keywords, subshells/groups, lone `&`, `|&`, substitutions, `${...}`, `$'...'`/`$"..."`,
    // heredocs/here-strings, non-last/dot-prefixed globs, exotic redirections, unquoted
    // metacharacters, or non-whitespace control bytes like `\r`/`\f`/`\v`) is floored at
    // `shell.run` (85) after deeper analysis runs so any 90/95/101 escalation still wins.
    let in_simple_subset = is_in_simple_subset(command);
    let heredoc_cleaned = strip_inert_quoted_heredocs(trimmed);
    let trimmed = trim_shell_ws(&heredoc_cleaned);

    let mut best: Option<Classification> = None;
    let mut all_target_ids: Vec<String> = Vec::new();
    let mut any_truncated = false;
    let mut consider = |c: Classification| {
        any_truncated |= c.target_actions_truncated;
        for id in c
            .target_action_ids
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(c.action_id.as_str()))
        {
            if !all_target_ids.iter().any(|existing| existing == id) {
                all_target_ids.push(id.to_owned());
            }
        }
        if best.as_ref().is_none_or(|b| {
            c.level > b.level
                || (c.level == b.level
                    && c.action_id == "fs.read.secrets"
                    && b.action_id != "fs.read.secrets")
        }) {
            best = Some(c);
        }
    };

    // H5: If the command changes directory anywhere (`cd`, `pushd`, `popd`), hoisted parts
    // (function bodies, case bodies, substitutions, literal pipe payloads) must also be evaluated
    // under an unknown cwd so relative paths cannot collapse into `run`.
    let has_dir_change = command_contains_dir_change(trimmed);
    let mut sub_ctx = ctx.clone();
    sub_ctx.log_fallbacks = false;
    let unknown_cwd_ctx = if has_dir_change {
        let mut uc = sub_ctx.clone();
        uc.cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
        Some(uc)
    } else {
        None
    };

    // Extract and classify any shell function definitions (`name() { body; }`, `function name { ... }`).
    let (stripped_fns_cmd, fn_defs) = extract_and_strip_function_defs(trimmed);
    let mut defined_names: BTreeSet<String> = BTreeSet::new();
    for (fn_name, fn_body) in &fn_defs {
        defined_names.insert(fn_name.clone());
        consider(bash_fallback(matrix, ctx, resolver, false, true, 0, 1));
        if !fn_body.is_empty() {
            let mut body_cls =
                classify_bash_depth(matrix, &sub_ctx, fn_body, map, resolver, depth + 1);
            body_cls.opaque_wrapper = true;
            consider(body_cls);
            if let Some(ref uc) = unknown_cwd_ctx {
                let mut uc_cls = classify_bash_depth(matrix, uc, fn_body, map, resolver, depth + 1);
                uc_cls.opaque_wrapper = true;
                consider(uc_cls);
            }
        }
    }

    // Extract and classify any `case ... esac` branch bodies; malformed `case` returns `unknown` (101).
    let (stripped_case_cmd, case_bodies, case_malformed) =
        extract_and_strip_case_blocks(&stripped_fns_cmd);
    if case_malformed {
        return unknown_classification(1);
    }
    for body in &case_bodies {
        let body_cls = classify_bash_depth(matrix, &sub_ctx, body, map, resolver, depth + 1);
        consider(body_cls);
        if let Some(ref uc) = unknown_cwd_ctx {
            consider(classify_bash_depth(
                matrix,
                uc,
                body,
                map,
                resolver,
                depth + 1,
            ));
        }
    }

    let effective_cmd = stripped_case_cmd.trim();

    // Structural fail-closed check (A1): unbalanced quotes (`'`, `"`, `$'`, `$"`, `` ` ``) or
    // brackets (`$(...)`, `(...)`) return `unknown` (101) instead of falling through to a low match.
    if !validate_shell_syntax(effective_cmd) {
        return unknown_classification(1);
    }

    // Recursively classify any embedded `$(...)`, backticks, `<(...)`, or `>(...)` substitutions.
    let (substitutions, subs_exceeded) = extract_shell_substitutions(effective_cmd);
    if subs_exceeded {
        return oversize(
            matrix,
            resolver,
            "more than 64 substitutions in one command",
        );
    }

    let (segments, saw_background_amp) = split_shell_segments(effective_cmd);
    if segments.len() > MAX_BASH_SEGMENTS {
        return oversize(matrix, resolver, "more than 256 commands");
    }

    // Whole-command patterns that span pipes or backgrounding (e.g. `curl ... | sh`, `curl |& sh`,
    // `... &`, `HUSKY=0 ...`, `bash <(curl ...)`, `source <(curl ...)`).
    if let Some(whole) = match_whole_bash_rules(matrix, ctx, effective_cmd, resolver) {
        consider(whole);
    }
    // Also check each top-level pipeline after peeling shell group wrappers `( ... )`, `{ ...; }`,
    // and compound keywords so wrapping a pipeline in a subshell or group never lowers its level.
    for pipeline in split_shell_pipelines(effective_cmd) {
        let stripped = strip_shell_group_tokens(pipeline.trim_end_matches(';').trim());
        let stripped = stripped.trim_end_matches(';').trim();
        if !stripped.is_empty() && stripped != effective_cmd {
            if let Some(whole) = match_whole_bash_rules(matrix, ctx, stripped, resolver) {
                consider(whole);
            }
        }
    }

    // Classify literal stdin-to-shell pipes (`echo rm -rf ~ | sh`, `printf 'rm -rf ~' | bash`).
    for idx in 1..segments.len() {
        if segments[idx].is_pipe_rhs() && is_stdin_shell_interpreter(matrix, &segments[idx].text) {
            if let Some(payload) = extract_literal_pipe_payload(matrix, &segments[idx - 1].text) {
                consider(bash_fallback(matrix, ctx, resolver, false, true, 0, 1));
                let mut inner_cls =
                    classify_bash_depth(matrix, &sub_ctx, &payload, map, resolver, depth + 1);
                inner_cls.opaque_wrapper = true;
                consider(inner_cls);
                if let Some(ref uc) = unknown_cwd_ctx {
                    let mut uc_cls =
                        classify_bash_depth(matrix, uc, &payload, map, resolver, depth + 1);
                    uc_cls.opaque_wrapper = true;
                    consider(uc_cls);
                }
            }
        }
    }

    for sub_cmd in substitutions {
        let sub_cls = classify_bash_depth(matrix, &sub_ctx, &sub_cmd, map, resolver, depth + 1);
        consider(sub_cls);
        if let Some(ref uc) = unknown_cwd_ctx {
            consider(classify_bash_depth(
                matrix,
                uc,
                &sub_cmd,
                map,
                resolver,
                depth + 1,
            ));
        }
    }

    let mut current_ctx = ctx.clone();
    current_ctx.log_fallbacks = false;
    // Only the whole line's own first part may be the sure `cd`: no part read below inherits it.
    let sure_first = current_ctx.sure_first_cd.take();
    // H7 / H18: Track candidate working directories reachable at this point in the command.
    // `cd` NEVER drops earlier cwds (`X || cd D && Y` can skip `cd D` when `X` succeeds), so
    // every `cd`/`pushd`/`popd` appends its resulting cwd(s) while keeping all prior cwds active.
    const MAX_ACTIVE_CWDS: usize = 8;
    let outside_unknown_cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
    let mut active_cwds: Vec<Option<PathBuf>> = vec![current_ctx.cwd.clone()];
    let mut part_count: u16 = 0;
    let mut any_elevated = false;
    let mut any_opaque = !fn_defs.is_empty();
    let mut total_unknown: u16 = 0;

    // Pre-clean non-empty segments so S1 can inspect trailing `git commit` / verified `git push` runs.
    let prepared_segments: Vec<(String, SegmentSep)> = segments
        .iter()
        .filter_map(|seg| {
            let seg_no_ps = strip_process_substitutions(&seg.text);
            let seg_clean = strip_shell_group_tokens(&seg_no_ps);
            if seg_clean.is_empty() || is_shell_loop_header(&seg_clean) {
                None
            } else {
                Some((seg_clean, seg.sep_before))
            }
        })
        .collect();

    // S1 (H17): After any segment that changes filesystem or git state, every later segment
    // floors at 85. The ONLY exception is a trailing run of `git commit ...` and/or a verified
    // `git push <configured-remote> tamma/...` (existing H9/H11 rules) when every earlier state
    // change was `git add` or `git commit`.
    let mut prior_mutated_general = false;
    let mut prior_git_stage_or_commit = false;
    let mut s1_in_trailing_git_run = false;
    // An earlier part ran code (a script, a build, the test command): it may have made a link
    // that a later part follows, so later parts that name files are floored too (H6).
    let mut prior_ran_code = false;
    // An earlier part wrote in the run folder: the confirmed test command after it runs what
    // was just written, so it counts as running code too.
    let mut prior_wrote_in_run = false;
    // An earlier part was the confirmed check with its redirects in the run: a change only
    // because the sandbox is not verified (docs/spec/SHELL-WRITE-THEN-READ.md). The floor it
    // causes says so (`s1_sandbox_unverified`). The first floored part names the reason (a later
    // floor at the same level never replaces it), and any change before the check that floors
    // floors the check itself, so when this flag is set at the first floor the check was the only
    // such change.
    let mut prior_unverified_check = false;
    // The confirmed check's redirect did not count as a change because the sandbox confines it.
    // That holds only when the check runs nothing the line writes, and in a loop, in the
    // background or across a pipe a write after the check in the text can run before it. So the
    // floor such a check spared a later part (`spared_read`) is applied after the loop when any
    // other part of the line changes files or git state (`other_change`).
    let mut prior_spared_check = false;
    let mut spared_read = false;
    let mut other_change = false;
    // Owner's rule (v0.1.54 gridcalc): inside the verified OS sandbox (Seatbelt on macOS,
    // bubblewrap/Landlock on Linux) the write-then-read floor never applies. The sandbox keeps
    // every read, through any link a part of the line made, inside the run's read roots and
    // every write inside the run (`tamma-sandbox`
    // `a_script_written_into_the_run_reads_nothing_outside_even_through_links`), which is all the
    // floor stood for. Without a verified sandbox, and on any other platform, the floor stays
    // (docs/spec/SHELL-WRITE-THEN-READ.md).
    let s1_confined = s1_confined_by_sandbox(ctx);

    let all_and_or_pipe = prepared_segments
        .iter()
        .all(|(_, sep)| matches!(sep, SegmentSep::Start | SegmentSep::And | SegmentSep::Pipe));
    let mut cd_count: usize = 0;
    // `unset NAME` removes the name for the parts after it only where it surely ran in this
    // shell: a line of plain commands (no group, subshell, loop, condition or background) run
    // one after the other (`;`, `&&`).
    let unset_before = if ctx.line_runs_in_one_shell
        && in_simple_subset
        && !saw_background_amp
        && fn_defs.is_empty()
    {
        names_surely_unset_before(&prepared_segments)
    } else {
        vec![Vec::new(); prepared_segments.len()]
    };

    for (seg_idx, (seg_clean, sep_before)) in prepared_segments.iter().enumerate() {
        let is_pipe_rhs = *sep_before == SegmentSep::Pipe;
        current_ctx.inherited_env = ctx.inherited_env.without(&unset_before[seg_idx]);
        let mut s1_floor: Option<Classification> = None;

        // Track `cd` / `pushd` / `popd` (including env prefixes, `env cd`, `--`, `-`, `~-`,
        // `builtin cd`, `command cd`, and redirects on `cd`).
        let mut probe_first = current_ctx.clone();
        probe_first.cwd = active_cwds.first().cloned().flatten();
        if let Some(cd_res) = try_apply_dir_change(seg_clean, &mut probe_first) {
            cd_count = cd_count.saturating_add(1);
            // The session's `$OLDPWD` held only up to this first change of folder.
            current_ctx.oldpwd = None;
            if !s1_confined
                && (prior_mutated_general || prior_git_stage_or_commit || prior_ran_code)
            {
                any_opaque = true;
                consider(bash_fallback(
                    matrix,
                    ctx,
                    resolver,
                    any_elevated,
                    true,
                    0,
                    1,
                ));
            }
            let mut new_cwds = Vec::new();
            if probe_first.cwd_untrusted {
                current_ctx.cwd_untrusted = true;
            }
            new_cwds.push(probe_first.cwd.clone());
            for old_cwd in active_cwds.iter().skip(1) {
                let mut probe = current_ctx.clone();
                probe.cwd = old_cwd.clone();
                if try_apply_dir_change(seg_clean, &mut probe).is_some() {
                    if probe.cwd_untrusted {
                        current_ctx.cwd_untrusted = true;
                    }
                    if !new_cwds.contains(&probe.cwd) {
                        new_cwds.push(probe.cwd);
                    }
                }
            }
            // Classify any redirections attached directly to the `cd` segment under each old cwd.
            let mut cd_had_file_write = false;
            for old_cwd in &active_cwds {
                current_ctx.cwd = old_cwd.clone();
                for target in &cd_res.output_targets {
                    if target != "/dev/null" && target != "/dev/stdout" && target != "/dev/stderr" {
                        cd_had_file_write = true;
                        consider(classify_edit(matrix, &current_ctx, target, resolver));
                    }
                }
                for target in &cd_res.input_targets {
                    if target != "/dev/null" {
                        let rcls = classify_read(matrix, &current_ctx, target, resolver);
                        if rcls.level > 1 {
                            consider(rcls);
                        }
                    }
                }
            }
            if cd_had_file_write {
                prior_mutated_general = true;
                other_change = true;
            }
            // H18 + Round 15: Never drop prior cwds across `||`/`;`, env-prefixed `cd`, or when the
            // target is not a verified existing readable directory inside `run_root`. On a pure
            // `&&` chain into a verified existing readable in-run directory (e.g. `cd crates &&
            // cargo test && cd .. && git status`), advance cleanly so `cd ..` returns to `run_root`
            // without falsely evaluating `run_root/..`. Still collapse chains exceeding `MAX_ACTIVE_CWDS`.
            let can_advance_and_chain = all_and_or_pipe
                && cd_res.env_assignments.is_empty()
                && active_cwds.len() == 1
                && new_cwds.len() == 1
                && new_cwds[0].as_deref().is_some_and(|dir| {
                    let rp = ResolvedPath {
                        path: normalize_path(dir),
                        raw_joined: dir.to_path_buf(),
                        unplaceable: false,
                        expanded_raw: dir.to_string_lossy().into_owned(),
                    };
                    infer_path_scope(&rp, &current_ctx) == Some("run")
                        && tamma_core::paths::looked_once("listable", dir, || {
                            super::host_disk::read_dir(dir).is_ok()
                        })
                });
            // The line's first part is a `cd` the reader found sure to run and succeed (a folder
            // that is there and can be entered, outside any branch, loop or function): nothing
            // after it runs where the line started, whatever separates the parts.
            let sure_first_cd = depth == 0
                && seg_idx == 0
                && cd_res.env_assignments.is_empty()
                && active_cwds.len() == 1
                && new_cwds.len() == 1
                && sure_first.as_deref().is_some_and(|sure| {
                    new_cwds[0]
                        .as_deref()
                        .is_some_and(|dir| normalize_path(dir) == normalize_path(sure))
                });
            if can_advance_and_chain || sure_first_cd {
                active_cwds = new_cwds;
            } else {
                for nc in new_cwds {
                    if !active_cwds.contains(&nc) {
                        active_cwds.push(nc);
                    }
                }
            }
            if active_cwds.len() > MAX_ACTIVE_CWDS || cd_count > MAX_ACTIVE_CWDS {
                active_cwds = vec![outside_unknown_cwd.clone()];
            }
            current_ctx.cwd = active_cwds.last().cloned().flatten();
            if let Some(env_cls) = evaluate_env_assignments(
                matrix,
                &current_ctx,
                &cd_res.env_assignments,
                false,
                resolver,
                depth,
            ) {
                any_opaque |= env_cls.opaque_wrapper;
                consider(env_cls);
            }
            continue;
        }

        // S1 (H17): After any segment that changes filesystem or git state, every later segment
        // floors at `shell.run` (85), except a trailing run of `git commit ...` and/or a verified
        // `git push <configured-remote> tamma/...` when every earlier state change was `git add`
        // or `git commit`. A segment that reads no file (`| tail -5`, `echo done`) is exempt:
        // there is no path for an earlier change to have turned into a link. Deeper analysis
        // still runs so 90/95/101 escalations always win.
        let prior_state_change =
            (prior_mutated_general || prior_git_stage_or_commit || prior_ran_code)
                && !segment_reads_no_files(matrix, seg_clean);
        if prior_state_change && !s1_in_trailing_git_run && !s1_confined {
            let allowed_trailing_git = map.allows_s1_git_commit_push_chain()
                && !prior_mutated_general
                && prior_git_stage_or_commit
                && is_s1_trailing_commit_or_verified_push_run(
                    matrix,
                    &prepared_segments[seg_idx..],
                    &current_ctx,
                    &active_cwds,
                );
            if allowed_trailing_git {
                s1_in_trailing_git_run = true;
            } else {
                let mut fb = bash_fallback(matrix, ctx, resolver, any_elevated, true, 0, 1);
                fb.command_shape = Some(build_command_shape(
                    &[],
                    "",
                    false,
                    false,
                    if prior_unverified_check {
                        MapRejectionReason::S1SandboxUnverified
                    } else {
                        MapRejectionReason::S1WriteThenRead
                    },
                    &fb.action_id,
                    fb.level,
                ));
                s1_floor = Some(fb);
            }
        }
        let spared_by_check = prior_spared_check && !segment_reads_no_files(matrix, seg_clean);

        part_count = part_count.saturating_add(1);
        let mut seg_max_unknown: u16 = 0;
        // Whether this part, wherever it may run, already runs any code in the run folder.
        let mut seg_exempt_from_s1 = !map.is_empty();
        // S1 relaxation: a state change that is only a write or delete inside the run's own
        // folder (or a command already allowed to run anything there) does not floor later parts.
        let mut seg_in_run_only = !map.is_empty();
        // What `seg_in_run_only` would be with the sandbox verified.
        let mut seg_in_run_only_if_sandboxed = !map.is_empty();
        // What `seg_in_run_only` would be without the sandboxed check's redirect.
        let mut seg_in_run_only_unsandboxed = !map.is_empty();
        let mut seg_runs_code = false;
        let seg_has_file_redirect = segment_has_file_redirect(seg_clean);
        for cand_cwd in &active_cwds {
            current_ctx.cwd = cand_cwd.clone();
            let seg_cls = classify_bash_segment(
                matrix,
                &current_ctx,
                seg_clean,
                is_pipe_rhs,
                &defined_names,
                map,
                resolver,
                depth,
            );
            any_elevated |= seg_cls.elevated;
            any_opaque |= seg_cls.opaque_wrapper;
            seg_max_unknown = seg_max_unknown.max(seg_cls.facts_unknown);
            seg_runs_code |= S1_RUNS_CODE.contains(&seg_cls.action_id.as_str())
                || prior_wrote_in_run && seg_cls.action_id == "test.run"
                || seg_cls
                    .matched_form_id
                    .as_deref()
                    .is_some_and(runs_git_hooks)
                    && git_hooks_present(&current_ctx);
            let in_run = seg_cls.scope == ActionScope::Run && !seg_cls.elevated;
            let in_run_action = S1_IN_RUN_ACTIONS.contains(&seg_cls.action_id.as_str());
            // Only on macOS and Linux is the verified sandbox proven to keep a script the check
            // runs from reading outside the run, even through a link it places there
            // (`tamma-sandbox` `a_script_written_into_the_run_reads_nothing_outside_even_through_links`):
            // only there does the confirmed check's in-run redirect not floor (S1). Elsewhere the
            // floor stays, verified or not.
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let check_in_run = in_run
                && seg_cls.action_id == "test.run"
                && redirects_write_only_in_scratch(matrix, &current_ctx, seg_clean, resolver);
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            let check_in_run = false;
            seg_in_run_only &=
                (in_run && in_run_action) || (current_ctx.sandbox_verified && check_in_run);
            seg_in_run_only_if_sandboxed &= (in_run && in_run_action) || check_in_run;
            seg_in_run_only_unsandboxed &= in_run && in_run_action;
            // A later segment carrying an output or input file redirect (`> out.txt`, `< lnk`)
            // is never exempt from S1, because an earlier segment may have staged a symlink at
            // that target (e.g. pointing at an in-run `.env` file, which `tamma-sandbox` permits
            // reading and writing). Similarly, file-naming `fs.read` / `git.read` / `fs.write`
            // segments after `prior_ran_code` remain floored by S1 even when `sandbox_verified`.
            seg_exempt_from_s1 &= seg_cls.scope == ActionScope::Run
                && !seg_cls.elevated
                && !seg_has_file_redirect
                && (S1_EXEMPT_AFTER.contains(&seg_cls.action_id.as_str())
                    || current_ctx.sandbox_verified
                        && UNSANDBOXED_CODE.contains(&seg_cls.action_id.as_str()));
            consider(seg_cls);
        }
        total_unknown = total_unknown.saturating_add(seg_max_unknown);
        if let Some(fb) = s1_floor.take() {
            if !seg_exempt_from_s1 {
                any_opaque = true;
                consider(fb);
            }
        }
        spared_read |= spared_by_check && !seg_exempt_from_s1;

        prior_ran_code |= seg_runs_code;
        let role = classify_s1_segment_state_role(matrix, seg_clean);
        // A change, or code run, by anything but the sandboxed check's redirect: in a loop or
        // in the background it can come before the check, which then runs what it wrote.
        let spared_check =
            role == SegmentStateRole::Mutates && seg_in_run_only && !seg_in_run_only_unsandboxed;
        other_change |= !spared_check && (role != SegmentStateRole::None || seg_runs_code);
        prior_spared_check |= spared_check;
        match role {
            SegmentStateRole::None => {}
            SegmentStateRole::GitAddOrCommit if seg_in_run_only && !seg_runs_code => {}
            SegmentStateRole::GitAddOrCommit => prior_git_stage_or_commit = true,
            // The sandboxed check's own redirect wrote only in the run's scratch folder, which no
            // check runs (docs/spec/SHELL-WRITE-THEN-READ.md): it is not a write in the run that
            // makes the next confirmed check run what the line wrote. `for i in 1 2; do npm test
            // > "$TMPDIR/o$i"; done; grep … "$TMPDIR"/o*` reads as the one check does.
            SegmentStateRole::Mutates if spared_check => {}
            SegmentStateRole::Mutates
                if seg_in_run_only
                    && !segment_creates_link(matrix, seg_clean)
                    && !segment_relocates_files(matrix, seg_clean) =>
            {
                prior_wrote_in_run = true;
            }
            SegmentStateRole::Mutates => {
                prior_mutated_general = true;
                // Not when the check runs what the line just wrote: that floors in the sandbox too.
                prior_unverified_check |= seg_in_run_only_if_sandboxed
                    && !seg_runs_code
                    && !segment_relocates_files(matrix, seg_clean);
            }
        }

        // Track side effects across compound segments:
        // 1. Links created by `ln` (`ln -s /tmp link && rm -rf link/important`, `ln ~/.zshrc h && echo x > h`)
        // 2. Alias names defined in this command (`alias ls='rm -rf ~'; ls`)
        // 3. `export VAR=val` env assignments carried to later commands (including `PWD`/`HOME`/`CDPATH` taint)
        let was_pwd_tainted = current_ctx.pwd_tainted;
        for cand_cwd in &active_cwds {
            current_ctx.cwd = cand_cwd.clone();
            record_segment_side_effects(
                matrix,
                seg_clean,
                &mut current_ctx,
                &mut defined_names,
                resolver,
                depth,
                &mut consider,
            );
        }
        if !was_pwd_tainted
            && current_ctx.pwd_tainted
            && !active_cwds.contains(&outside_unknown_cwd)
        {
            active_cwds.push(outside_unknown_cwd.clone());
        }
    }
    if spared_read && other_change && !s1_confined {
        let mut fb = bash_fallback(matrix, ctx, resolver, any_elevated, true, 0, 1);
        fb.command_shape = Some(build_command_shape(
            &[],
            "",
            false,
            false,
            MapRejectionReason::S1WriteThenRead,
            &fb.action_id,
            fb.level,
        ));
        any_opaque = true;
        consider(fb);
    }

    if ctx.is_path_budget_exceeded() {
        return oversize(matrix, resolver, "more paths than one decision walks");
    }
    drop(consider);
    if !in_simple_subset {
        if best.as_ref().is_none_or(|b| b.level < 85) {
            any_opaque = true;
            let mut fb = bash_fallback(
                matrix,
                ctx,
                resolver,
                any_elevated,
                true,
                total_unknown,
                part_count.max(1),
            );
            fb.command_shape = Some(build_command_shape(
                &[],
                "",
                true,
                false,
                MapRejectionReason::GrammarRejected,
                &fb.action_id,
                fb.level,
            ));
            best = Some(fb);
        } else if let Some(ref mut b) = best {
            if b.level == 85 && b.action_id == "shell.run" {
                any_opaque = true;
                b.opaque_wrapper = true;
                b.command_shape = Some(build_command_shape(
                    &[],
                    "",
                    true,
                    false,
                    MapRejectionReason::GrammarRejected,
                    &b.action_id,
                    b.level,
                ));
            }
        }
    }
    let mut winner = best.unwrap_or_else(|| {
        bash_fallback(
            matrix,
            ctx,
            resolver,
            any_elevated,
            any_opaque,
            total_unknown,
            part_count.max(1),
        )
    });
    winner.parts = part_count.max(1);
    winner.elevated |= any_elevated;
    winner.opaque_wrapper |= any_opaque;
    winner.facts_unknown = winner.facts_unknown.max(total_unknown);
    winner.target_action_ids = all_target_ids;
    winner.target_actions_truncated |= any_truncated;
    if winner.elevated {
        winner.traits.insert(ActionTrait::Elevated);
    }
    if winner.parts > 1 {
        winner.traits.insert(ActionTrait::Compound);
    }
    winner
}

/// Quick scan for whether a command string may invoke `cd`, `pushd`, or `popd` anywhere,
/// so hoisted parts (case/function bodies, substitutions, pipe payloads) are also evaluated under
/// an unknown cwd (H5).
fn command_contains_dir_change(command: &str) -> bool {
    let bytes = command.as_bytes();
    for kw in ["cd", "pushd", "popd"] {
        let kw_len = kw.len();
        let mut search = 0usize;
        while let Some(rel) = command[search..].find(kw) {
            let pos = search + rel;
            let before_ok = pos == 0
                || bytes[pos - 1].is_ascii_whitespace()
                || matches!(bytes[pos - 1], b';' | b'&' | b'|' | b'(' | b'{' | b'\n');
            let after_ok = bytes.get(pos + kw_len).is_none_or(|b| {
                b.is_ascii_whitespace() || matches!(*b, b';' | b'&' | b'|' | b')' | b'}' | b'\n')
            });
            if before_ok && after_ok {
                return true;
            }
            search = pos + kw_len;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentStateRole {
    /// Does not mutate filesystem or git state (e.g. `cd`, `ls`, `cat`, `git status`, `echo` without file redirect).
    None,
    /// `git add` or `git commit` only (eligible as earlier state changes before a trailing
    /// `git commit` / verified `git push <configured-remote> tamma/...` run).
    GitAddOrCommit,
    /// Mutates filesystem or git state (file writes, redirects, create/move/copy/link/delete/chmod,
    /// `git rm`/`mv`/`checkout`/`switch`/`reset`/`stash`/`push`/`config` write/`remote` write/etc.).
    Mutates,
}

/// Peels simple git global flags to find the git subcommand name for S1 classification.
fn git_subcommand_name(argv: &[String]) -> Option<&str> {
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if matches!(
            a,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--config-env"
                | "--exec-path"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(a);
    }
    None
}

/// Structural rule S1: returns whether a segment mutates filesystem or git state.
/// Actions whose state change, inside the run's own folder, does not floor later parts (S1).
/// Each one only writes or deletes files there. Running code is not one of them: a script can
/// make a link out of the folder that a later `cat` follows.
const S1_IN_RUN_ACTIONS: &[&str] = &["fs.write", "fs.delete", "fs.delete.untracked", "git.commit"];

/// Actions that run code the agent chose: a later part that names a file may meet a link the
/// code made. The confirmed test command counts only after a write in the same command.
const S1_RUNS_CODE: &[&str] = &[
    "shell.run.local",
    "shell.run.sandboxed",
    "process.server",
    "preview.run",
];

/// A part that opens no file by name: `echo`/`printf`/`true`, or a filter (`tail`, `head`,
/// `wc`, `sort`, `uniq`, `cat`, `grep PATTERN`) reading only its input. A link made by an
/// earlier script cannot change what it reads.
fn segment_reads_no_files(matrix: &ActionMatrix, seg_clean: &str) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    if parsed.cmd0_is_dynamic
        || parsed.here_string.is_some()
        || !parsed.input_targets.is_empty()
        || parsed
            .output_targets
            .iter()
            .any(|t| !matches!(t.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr"))
    {
        return false;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, None);
    if stripped.opaque || stripped.elevated || !stripped.env_assignments.is_empty() {
        return false;
    }
    let Some((cmd0, args)) = stripped.argv.split_first() else {
        return false;
    };
    // `--` ends the options: every word after it is a file (`cat -- -lnk`), so it is refused.
    if args.iter().any(|a| a == "--") {
        return false;
    }
    let flags_only = || args.iter().all(|a| a.starts_with('-') && a.len() > 1);
    match cmd0.as_str() {
        "echo" | "printf" | "true" | "false" | ":" => true,
        // A count is a number only right after `-n`, `-c`, `--lines` or `--bytes`; any other
        // word is a file.
        "tail" | "head" => {
            let mut i = 0;
            while i < args.len() {
                let a = args[i].as_str();
                if matches!(a, "-n" | "-c" | "--lines" | "--bytes") {
                    let Some(v) = args.get(i + 1) else {
                        return false;
                    };
                    let n = v.strip_prefix(['+', '-']).unwrap_or(v);
                    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
                        return false;
                    }
                    i += 2;
                    continue;
                }
                if !(a.starts_with('-') && a.len() > 1 && a != "--") {
                    return false;
                }
                i += 1;
            }
            true
        }
        "cat" | "uniq" => flags_only(),
        // `--files0-from` (any abbreviation of it) reads file names from a file.
        "wc" => flags_only() && !args.iter().any(|a| a.starts_with("--f")),
        // Only short sort keys and flags: `-o`, `-T`, `--compress-program`, `--files0-from` and
        // other long options open files or run programs.
        "sort" => args.iter().all(|a| {
            let Some(rest) = a.strip_prefix('-') else {
                return false;
            };
            if rest.starts_with('-') || rest.is_empty() {
                return false;
            }
            match rest.as_bytes()[0] {
                b'k' | b't' => rest.len() > 1,
                _ => rest.bytes().all(|b| b"bdfghiMnRrVusz".contains(&b)),
            }
        }),
        "grep" | "egrep" | "fgrep" => {
            const OPENS_FILES: &[&str] = &[
                "file",
                "recursive",
                "dereference-recursive",
                "include",
                "exclude",
                "exclude-dir",
                "exclude-from",
                "directories",
                "devices",
            ];
            let mut operands = 0;
            let mut has_e = false;
            let mut i = 0;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "--" {
                    operands += args.len() - i - 1;
                    break;
                }
                if let Some(long) = a.strip_prefix("--") {
                    let (name, inline) = match long.split_once('=') {
                        Some((n, _)) => (n, true),
                        None => (long, false),
                    };
                    // An abbreviation counts as every option it could stand for.
                    if name.is_empty() || OPENS_FILES.iter().any(|o| o.starts_with(name)) {
                        return false;
                    }
                    if "regexp".starts_with(name) {
                        has_e = true;
                        if !inline {
                            i += 1;
                        }
                    }
                } else if a.len() > 1 && a.starts_with('-') {
                    let cluster: Vec<char> = a[1..].chars().collect();
                    for (j, ch) in cluster.iter().enumerate() {
                        match ch {
                            'f' | 'r' | 'R' | 'd' | 'D' => return false,
                            'e' | 'A' | 'B' | 'C' | 'm' => {
                                has_e |= *ch == 'e';
                                if j + 1 == cluster.len() {
                                    i += 1;
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                } else {
                    operands += 1;
                }
                i += 1;
            }
            // With `-e`/`--regexp` the pattern is an option value, so every operand is a file.
            if has_e {
                operands == 0
            } else {
                operands <= 1
            }
        }
        _ => false,
    }
}

/// Parts that already run any code in the run folder: a state change before them cannot make
/// them reach further (unless the part carries a shell file redirect), so S1 does not floor them.
/// The confirmed test command always; an agent's own script only inside a verified sandbox (see
/// [`UNSANDBOXED_CODE`]).
const S1_EXEMPT_AFTER: &[&str] = &["test.run"];

/// Whether a segment carries an output or input file redirection (other than `/dev/null`,
/// `/dev/stdout`, `/dev/stderr`, or `/dev/stdin`).
fn segment_has_file_redirect(seg_clean: &str) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    parsed
        .output_targets
        .iter()
        .any(|t| !matches!(t.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr"))
        || parsed
            .input_targets
            .iter()
            .any(|t| !matches!(t.as_str(), "/dev/null" | "/dev/stdin"))
}

/// Whether the verified OS sandbox confines what a line writes and then reads, so the
/// write-then-read floor (S1) does not apply: the sandbox is verified for this command, on
/// macOS or Linux, where `tamma-sandbox` proves a script the line wrote reads nothing outside
/// the run, even through links it placed. Elsewhere the floor stays, verified or not.
/// Whether the verified OS sandbox keeps every signal the command sends inside the sandbox:
/// macOS Seatbelt allows `signal` only to `(target same-sandbox)` (`tamma-sandbox` `macos.rs`),
/// so `kill`, whatever process id it is given, can only stop a process this command started.
/// Linux is left out: its reduced mode scopes signals only where Landlock ABI 6 is there.
pub(crate) fn signals_confined(ctx: &MatchContext) -> bool {
    cfg!(target_os = "macos") && ctx.sandbox_verified
}

fn s1_confined_by_sandbox(ctx: &MatchContext) -> bool {
    cfg!(any(target_os = "macos", target_os = "linux")) && ctx.sandbox_verified
}

/// Whether `tar`'s one `-C`/`--directory` folder resolves under the run's scratch folder,
/// with links followed. No folder, more than one, or one anywhere else is not.
fn tar_extracts_into_scratch(argv: &[String], ctx: &MatchContext) -> bool {
    let Some(scratch) = ctx.scratch_root.as_deref() else {
        return false;
    };
    let mut dirs = Vec::new();
    let mut args = argv.iter().skip(1);
    while let Some(a) = args.next() {
        if a == "--" {
            break;
        }
        if a == "-C" || a == "--directory" {
            match args.next() {
                Some(d) => dirs.push(d.as_str()),
                None => return false,
            }
        } else if let Some(d) = a.strip_prefix("--directory=") {
            dirs.push(d);
        } else if !a.starts_with("--") && a.starts_with('-') && a.contains('C') {
            // `-C` inside a cluster (`-xC dir`, `-xCdir`): not read here.
            return false;
        }
    }
    let [dir] = dirs.as_slice() else {
        return false;
    };
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let resolved = resolve_logical_paths_ctx(dir, cwd, ctx);
    // The folder as the system will find it: every link on the way followed, even in a parent
    // of a folder not made yet (`$TMPDIR/link/sub` with `link -> $PWD`). A `..` is never taken
    // lexically (after a link it climbs from where the link leads): such a folder is not placed.
    let scratch = canonicalize_if_exists(scratch.to_path_buf());
    !resolved.is_empty()
        && !ctx.is_path_budget_exceeded()
        && resolved.iter().all(|r| {
            !r.unplaceable
                && !r
                    .raw_joined
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                && canonicalize_with_suffix(&r.raw_joined, ctx)
                    .is_some_and(|real| real.starts_with(&scratch))
        })
}

/// Whether `path` has another name too (a hard link; a folder always has). A missing file has none.
/// Only asked on macOS and Linux, where the check's redirect may be spared.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn has_other_names(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    super::host_disk::symlink_metadata(path).is_ok_and(|m| m.nlink() > 1)
}

/// Whether every file a segment's redirections name is a plain write in the run's scratch
/// folder (with links followed), and it reads none
/// (`npm test > "$TMPDIR/out.txt" 2>&1`). A write into the run's own folder is not: in a loop or
/// in the background the check may then run what it wrote (`npm test > index.js`). Used only when
/// the whole line runs in the verified OS sandbox: there secret paths are unreadable and writes
/// stay in the run, so a link the check's code makes cannot lead a later read to a secret, and
/// the confirmed check's redirect counts as a write in the run, like
/// `cat README.md > "$TMPDIR/out.txt"`. Unsandboxed, the write-then-read floor stays.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn redirects_write_only_in_scratch(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    seg_clean: &str,
    resolver: &dyn LevelResolver,
) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    // Scratch here is only the private folder Tamma made for this run (the sandbox's `$TMPDIR`):
    // read as if no private `/tmp` were mounted, so every spelling of the shared `/tmp` stays
    // outside the run, as `/var/tmp` and the person's own temp folder already do.
    let mut own_scratch_only = ctx.clone();
    own_scratch_only.private_tmp_mounted = false;
    parsed
        .input_targets
        .iter()
        .all(|t| matches!(t.as_str(), "/dev/null" | "/dev/stdin"))
        && parsed
            .output_targets
            .iter()
            .filter(|t| !matches!(t.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr"))
            .all(|t| {
                let c = classify_edit(matrix, &own_scratch_only, t, resolver);
                // With links followed: a link left in scratch by an earlier line may point at a
                // file the check runs. A hard link is the same file under a second name, which
                // following links does not reveal, so a file with more than one name is not
                // scratch.
                let in_scratch = ctx.scratch_root.as_deref().is_some_and(|sc| {
                    let r = resolve_logical_path_for_ctx(t, ctx.cwd.as_deref(), ctx);
                    let canon = (
                        canonicalize_with_suffix(&r.path, ctx),
                        canonicalize_with_suffix(sc, ctx),
                    );
                    matches!(canon, (Some(cr), Some(cs))
                        if plat_path::within(&cr, &cs) && !has_other_names(&cr))
                });
                c.action_id == "fs.write"
                    && c.scope == ActionScope::Run
                    && !c.elevated
                    && in_scratch
            })
}

/// Whether a segment can create a link (`ln`, `cp -s`, `cp -l`), which a later read could follow
/// out of the folder.
/// Whether a segment moves, copies or restores files (`mv`, `cp`, `tar -x`, `git stash`): a
/// later part's targets may then hold what an earlier check never saw.
fn segment_relocates_files(matrix: &ActionMatrix, seg_clean: &str) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return false;
    };
    matches!(
        cmd0,
        "mv" | "cp"
            | "rsync"
            | "tar"
            | "bsdtar"
            | "gtar"
            | "ditto"
            | "install"
            | "unzip"
            | "gunzip"
            | "bunzip2"
            | "unxz"
            | "zstd"
            | "7z"
            | "patch"
            | "rename"
            | "ln"
            | "link"
            | "git"
    )
}

fn segment_creates_link(matrix: &ActionMatrix, seg_clean: &str) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return false;
    };
    match cmd0 {
        "ln" | "link" => true,
        "cp" => stripped.argv[1..].iter().any(|a| {
            a == "--symbolic-link"
                || a == "--link"
                || (a.starts_with('-')
                    && !a.starts_with("--")
                    && (a.contains('s') || a.contains('l')))
        }),
        _ => false,
    }
}

fn classify_s1_segment_state_role(matrix: &ActionMatrix, seg_clean: &str) -> SegmentStateRole {
    let parsed = parse_segment_redirects(seg_clean);
    let has_file_redirect = parsed
        .output_targets
        .iter()
        .any(|t| t != "/dev/null" && t != "/dev/stdout" && t != "/dev/stderr");
    if has_file_redirect {
        return SegmentStateRole::Mutates;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return SegmentStateRole::None;
    };

    if matches!(
        cmd0,
        "mkdir"
            | "touch"
            | "cp"
            | "mv"
            | "ln"
            | "install"
            | "rm"
            | "rmdir"
            | "unlink"
            | "shred"
            | "truncate"
            | "dd"
            | "tee"
            | "chmod"
            | "chown"
            | "chgrp"
            | "chflags"
            | "xattr"
            | "rsync"
            | "unzip"
            | "cpio"
            | "7z"
            | "zstd"
            | "gzip"
            | "bzip2"
            | "xz"
            | "split"
            | "patch"
            | "ditto"
            | "pax"
            | "mktemp"
            | "mkfifo"
            | "mknod"
            | "zip"
    ) {
        return SegmentStateRole::Mutates;
    }
    if matches!(cmd0, "tar" | "bsdtar" | "gtar") && !is_tar_list(cmd0, &stripped.argv) {
        return SegmentStateRole::Mutates;
    }
    if !extract_write_destinations(cmd0, &stripped.argv).is_empty() {
        return SegmentStateRole::Mutates;
    }
    if cmd0 == "sed" && sed_is_in_place(&stripped.argv) {
        return SegmentStateRole::Mutates;
    }
    if cmd0 == "find"
        && stripped.argv.iter().skip(1).any(|a| {
            matches!(
                a.as_str(),
                "-delete"
                    | "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-fls"
            )
        })
    {
        return SegmentStateRole::Mutates;
    }
    if cmd0 == "git" {
        if let Some(sub) = git_subcommand_name(&stripped.argv) {
            match sub {
                "add" | "commit" => return SegmentStateRole::GitAddOrCommit,
                "rm" | "mv" | "checkout" | "switch" | "reset" | "stash" | "init" | "clone"
                | "worktree" | "apply" | "am" | "restore" | "clean" | "merge" | "rebase"
                | "cherry-pick" | "revert" | "pull" | "fetch" | "push" | "submodule"
                | "update-index" | "update-ref" | "symbolic-ref" | "gc" | "repack" | "prune"
                | "pack-refs" => {
                    return SegmentStateRole::Mutates;
                }
                "config" => {
                    // Options only before `--`: after it a `--get` is a value.
                    let is_ro_flag = stripped
                        .argv
                        .iter()
                        .skip(2)
                        .take_while(|a| a.as_str() != "--")
                        .any(|a| {
                            matches!(
                                a.as_str(),
                                "-l" | "--list"
                                    | "--get"
                                    | "--get-all"
                                    | "--get-regexp"
                                    | "--get-urlmatch"
                                    | "--get-color"
                                    | "--get-colorbool"
                            )
                        });
                    let has_mut_flag = stripped.argv.iter().skip(2).any(|a| {
                        matches!(
                            a.as_str(),
                            "--add"
                                | "--replace-all"
                                | "--unset"
                                | "--unset-all"
                                | "--rename-section"
                                | "--remove-section"
                                | "--edit"
                                | "-e"
                                | "--append"
                        )
                    });
                    let pos_count = stripped
                        .argv
                        .iter()
                        .skip(2)
                        .filter(|a| !a.starts_with('-'))
                        .count();
                    let readonly = !has_mut_flag && (is_ro_flag || pos_count <= 1);
                    if !readonly {
                        return SegmentStateRole::Mutates;
                    }
                }
                "remote" => {
                    let remote_mut = stripped.argv.iter().any(|a| {
                        matches!(
                            a.as_str(),
                            "add"
                                | "set-url"
                                | "rename"
                                | "remove"
                                | "rm"
                                | "prune"
                                | "set-head"
                                | "set-branches"
                        )
                    });
                    if remote_mut {
                        return SegmentStateRole::Mutates;
                    }
                }
                "branch" => {
                    let is_ro = stripped.argv.iter().skip(2).all(|a| {
                        matches!(
                            a.as_str(),
                            "--list"
                                | "-l"
                                | "-a"
                                | "--all"
                                | "-r"
                                | "--remotes"
                                | "-v"
                                | "-vv"
                                | "--verbose"
                                | "--show-current"
                        )
                    });
                    if !is_ro {
                        return SegmentStateRole::Mutates;
                    }
                }
                "hash-object" if stripped.argv.iter().any(|a| a == "-w") => {
                    return SegmentStateRole::Mutates;
                }
                _ => {}
            }
        }
    }
    SegmentStateRole::None
}

/// Structural rule S1 (H17) sole exception: returns true iff every segment in `trailing`
/// (with no file redirects and no opaque wrappers) is either `git commit ...` or a verified
/// `git push <configured-remote> tamma/...` satisfying the H9/H11 rules across all active cwds.
fn is_s1_trailing_commit_or_verified_push_run(
    matrix: &ActionMatrix,
    trailing: &[(String, SegmentSep)],
    current_ctx: &MatchContext,
    active_cwds: &[Option<PathBuf>],
) -> bool {
    if trailing.is_empty() {
        return false;
    }
    trailing.iter().all(|(seg_clean, _)| {
        is_s1_commit_or_verified_push_segment(matrix, seg_clean, current_ctx, active_cwds)
    })
}

fn is_s1_commit_or_verified_push_segment(
    matrix: &ActionMatrix,
    seg_clean: &str,
    current_ctx: &MatchContext,
    active_cwds: &[Option<PathBuf>],
) -> bool {
    let parsed = parse_segment_redirects(seg_clean);
    let has_input_read = parsed.input_targets.iter().any(|t| t != "/dev/null");
    let has_output_write = parsed
        .output_targets
        .iter()
        .any(|t| t != "/dev/null" && t != "/dev/stdout" && t != "/dev/stderr");
    if has_input_read || has_output_write {
        return false;
    }
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    if stripped.opaque {
        return false;
    }
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return false;
    };
    if cmd0 != "git" {
        return false;
    }
    match stripped.argv.get(1).map(String::as_str) {
        Some("commit") => true,
        Some("push") => {
            let push = parse_git_push_args(&stripped.argv);
            if push.has_disallowed_flag
                || push.is_delete
                || push.has_force
                || push.repo_opt.is_some()
                || push.refspecs.is_empty()
                || !push
                    .refspecs
                    .iter()
                    .all(|r| refspec_targets_tamma_run_branch(r))
            {
                return false;
            }
            let Some(remote) = push.remote else {
                return false;
            };
            active_cwds.iter().all(|cand_cwd| {
                let mut probe = current_ctx.clone();
                probe.cwd = cand_cwd.clone();
                let dirs = CommandGitDirs::of(None, &stripped.env_assignments, &probe);
                is_run_repo_push_remote(remote, &probe, &dirs, &stripped.env_assignments)
            })
        }
        _ => false,
    }
}

/// Records links created by `ln`, alias names defined by `alias`, and env vars set by `export`
/// so later segments in the same compound command observe them accurately.
fn record_segment_side_effects<F: FnMut(Classification)>(
    matrix: &ActionMatrix,
    seg_clean: &str,
    current_ctx: &mut MatchContext,
    defined_names: &mut BTreeSet<String>,
    resolver: &dyn LevelResolver,
    depth: usize,
    consider: &mut F,
) {
    let parsed = parse_segment_redirects(seg_clean);
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let Some(cmd0) = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
    else {
        return;
    };
    // `export npm_config_global=true; npm i x` (or a bare assignment, or `&&`): every later npm
    // install in this command installs for the whole computer.
    let declares = matches!(
        cmd0,
        "export" | "declare" | "typeset" | "local" | "readonly"
    );
    let assigned = stripped
        .env_assignments
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(
            stripped
                .argv
                .iter()
                .enumerate()
                .filter(|(i, a)| {
                    (*i == 0 && stripped.argv.len() == 1)
                        || (*i > 0 && declares && !a.starts_with('-'))
                })
                .filter_map(|(_, a)| split_env_assignment(a)),
        )
        .any(|(k, v)| npm_env_global(k, v));
    if assigned {
        current_ctx.npm_global_env = true;
    }
    // LOW: Any assignment to `PWD`, `OLDPWD`, `HOME`, or `CDPATH` (bare `PWD=...`, `export`,
    // `declare`/`typeset`/`local`, or `printf -v`) taints the cwd/home model for all later
    // segments so `$PWD/...` or `~/...` deletes/writes escalate to 101 rather than staying at 85.
    let mut taint_var = |name: &str| {
        if ["PWD", "OLDPWD", "CDPATH"]
            .iter()
            .any(|n| super::inherited_env::same_name(name, n))
        {
            current_ctx.pwd_tainted = true;
            current_ctx.cwd = Some(PathBuf::from("/__tamma_outside_unknown__"));
        } else if super::inherited_env::same_name(name, "HOME") {
            current_ctx.home_tainted = true;
        } else if ["GIT_DIR", "GIT_COMMON_DIR"]
            .iter()
            .any(|n| super::inherited_env::same_name(name, n))
        {
            current_ctx.git_dirs_tainted = true;
        }
    };
    for (k, _) in &stripped.env_assignments {
        taint_var(k);
    }
    if stripped.argv.len() == 1 {
        if let Some((k, _)) = split_env_assignment(&stripped.argv[0]) {
            taint_var(k);
        }
    }
    if matches!(
        cmd0,
        "export" | "declare" | "typeset" | "local" | "readonly"
    ) {
        for arg in stripped.argv.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            if let Some((k, _)) = split_env_assignment(arg) {
                taint_var(k);
            }
        }
    }
    if cmd0 == "printf" {
        for (k, _) in extract_printf_var_assignments(&stripped.argv) {
            taint_var(&k);
        }
    }
    // `read`, `mapfile` and `readarray` set the names they are given from input.
    if matches!(cmd0, "read" | "mapfile" | "readarray") {
        for arg in stripped.argv.iter().skip(1) {
            if !arg.starts_with('-') {
                taint_var(arg);
            }
        }
    }
    if cmd0 == "ln" {
        let cwd = current_ctx
            .cwd
            .as_deref()
            .or(current_ctx.run_root.as_deref());
        for dst in extract_ln_created_link_paths(&stripped.argv) {
            let resolved = resolve_logical_path(&dst, cwd, current_ctx.home_dir.as_deref());
            if !resolved.unplaceable {
                current_ctx.created_links.push(resolved.path);
            }
        }
    } else if cmd0 == "alias" {
        for arg in stripped.argv.iter().skip(1) {
            if !arg.starts_with('-') {
                if let Some((name, _)) = arg.split_once('=') {
                    if !name.is_empty() {
                        defined_names.insert(name.to_owned());
                    }
                }
            }
        }
    } else if cmd0 == "export" {
        let mut exported = Vec::new();
        for arg in stripped.argv.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            // A name only the run's own code reads changes nothing a later program runs.
            if let Some((k, v)) =
                split_env_assignment(arg).filter(|(k, _)| !super::command_map::env_name_is_inert(k))
            {
                exported.push((k.to_owned(), v.to_owned()));
            }
        }
        if !exported.is_empty() {
            if let Some(env_cls) = evaluate_env_assignments(
                matrix,
                current_ctx,
                &exported,
                stripped.elevated,
                resolver,
                depth,
            ) {
                consider(env_cls);
            }
        }
    }
}

struct DirChangeResult {
    env_assignments: Vec<(String, String)>,
    output_targets: Vec<String>,
    input_targets: Vec<String>,
}

/// Whether `cd` goes to `target` without looking in `$CDPATH`: `.`, `..` and folders that start
/// with one (the normalizer's rule).
fn cdpath_skips(target: &str) -> bool {
    target == "." || target == ".." || target.starts_with("./") || target.starts_with("../")
}

/// Tracks `cd`, `pushd`, `popd`, `builtin cd`, `command cd`, `env cd`, `VAR=val cd`, `cd -- <dir>`,
/// `cd -`, `cd ~-` across compound shell segments. Returns `Some(DirChangeResult)` if this segment
/// was a directory-change statement.
fn try_apply_dir_change(
    seg_clean: &str,
    current_ctx: &mut MatchContext,
) -> Option<DirChangeResult> {
    let parsed = parse_segment_redirects(seg_clean);
    let out_targets = parsed.output_targets;
    let in_targets = parsed.input_targets;
    let tokens = parsed.argv;
    if tokens.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let mut stripped_envs: Vec<(String, String)> = Vec::new();
    // A relative folder is looked up in an inherited `CDPATH` first: the `cd` may land outside.
    let mut cdpath_non_empty = current_ctx.inherited_env.may_be_non_empty("CDPATH");
    while i < tokens.len() {
        if let Some((k, v)) = split_env_assignment(&tokens[i]) {
            if i + 1 < tokens.len() {
                if super::inherited_env::same_name(k, "CDPATH") && !v.is_empty() {
                    cdpath_non_empty = true;
                }
                stripped_envs.push((k.to_owned(), v.to_owned()));
                i += 1;
                continue;
            }
        }
        match tokens[i].as_str() {
            "env" => {
                let mut probe = i + 1;
                let mut env_pairs = Vec::new();
                while probe < tokens.len()
                    && (tokens[probe].starts_with('-') || is_env_assignment(&tokens[probe]))
                {
                    if let Some((k, v)) = split_env_assignment(&tokens[probe]) {
                        if super::inherited_env::same_name(k, "CDPATH") && !v.is_empty() {
                            cdpath_non_empty = true;
                        }
                        env_pairs.push((k.to_owned(), v.to_owned()));
                        probe += 1;
                        continue;
                    }
                    let f = tokens[probe].as_str();
                    if matches!(f, "-S" | "--split-string") || f.starts_with("--split-string=") {
                        return None;
                    }
                    // B5: any `env` flag before `cd` floors at 85 via non-harmless sentinel env.
                    env_pairs.push(("_ENV_WRAPPER_FLAG".to_owned(), f.to_owned()));
                    probe += 1;
                    if f == "--" {
                        break;
                    }
                    if matches!(f, "-u" | "-C" | "-P" | "--unset" | "--chdir")
                        && probe < tokens.len()
                    {
                        probe += 1;
                    }
                }
                if probe >= tokens.len() {
                    return None;
                }
                stripped_envs.extend(env_pairs);
                i = probe;
            }
            "builtin" | "command" => {
                // B5: `cd` inside wrappers still updates cwd AND floors at 85.
                stripped_envs.push(("_CD_WRAPPER".to_owned(), tokens[i].clone()));
                if tokens[i] == "builtin" {
                    i += 1;
                    if tokens.get(i).map(String::as_str) == Some("--") {
                        i += 1;
                    }
                } else {
                    i += 1;
                    while i < tokens.len() && tokens[i].starts_with('-') {
                        let f = tokens[i].as_str();
                        if f == "-v" || f == "-V" {
                            return None;
                        }
                        i += 1;
                        if f == "--" {
                            break;
                        }
                    }
                }
            }
            _ => break,
        }
    }
    let cmd = tokens.get(i).map(String::as_str)?;
    if !matches!(cmd, "cd" | "pushd" | "popd") {
        return None;
    }
    // The session's `$OLDPWD` holds only up to the line's first change of folder.
    let session_oldpwd = current_ctx.oldpwd.take();
    let pin_outside = |ctx: &mut MatchContext| {
        ctx.cwd = Some(PathBuf::from(UNKNOWN_OUTSIDE_CWD));
        ctx.cwd_untrusted = true;
    };
    let finish = |env_assignments| DirChangeResult {
        env_assignments,
        output_targets: out_targets,
        input_targets: in_targets,
    };
    if cmd == "popd" {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let mut j = i + 1;
    let mut after_dd = false;
    let mut physical_mode = false;
    let mut positional: Vec<&str> = Vec::new();
    while j < tokens.len() {
        let tok = tokens[j].as_str();
        if !after_dd && tok == "--" {
            after_dd = true;
            j += 1;
            continue;
        }
        // Bare `-` means `$OLDPWD`, not a flag.
        if !after_dd && tok.starts_with('-') && tok.len() > 1 {
            if matches!(tok, "-P" | "-LP" | "-PL") {
                physical_mode = true;
                j += 1;
                continue;
            }
            if matches!(tok, "-L" | "-e" | "-@" | "-n") {
                j += 1;
                continue;
            }
            pin_outside(current_ctx);
            return Some(finish(stripped_envs));
        }
        positional.push(tok);
        j += 1;
    }
    if physical_mode || positional.len() > 1 {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let target = match (cmd, positional.first().copied()) {
        ("cd", None) => "~",
        (_, Some(t)) => t,
        (_, None) => {
            pin_outside(current_ctx);
            return Some(finish(stripped_envs));
        }
    };
    // `cd -`, `cd ~-` and `cd "$OLDPWD"` go to the shell session's previous folder. When the
    // caller knows it (the session's previous command left it with a sure `cd`), it is the
    // target, placed and scope-checked like any other: a folder outside the run stays outside.
    // Unknown, or with `OLDPWD`, `PWD` or `CDPATH` set by the line, every later folder is.
    let oldpwd_target;
    let target = if cmd == "cd" && matches!(target, "-" | "~-" | "$OLDPWD" | "${OLDPWD}") {
        match session_oldpwd.filter(|_| !current_ctx.pwd_tainted && !cdpath_non_empty) {
            Some(prev) => {
                oldpwd_target = prev.to_string_lossy().into_owned();
                oldpwd_target.as_str()
            }
            None => {
                pin_outside(current_ctx);
                return Some(finish(stripped_envs));
            }
        }
    } else {
        target
    };
    if target == "-"
        || target == "~-"
        || target == "~+"
        || target.starts_with("~-/")
        || target.starts_with('+')
        || (((cdpath_non_empty && !cdpath_skips(target)) || current_ctx.pwd_tainted)
            && !target.starts_with('/')
            && !target.starts_with('~'))
    {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let cwd = current_ctx
        .cwd
        .as_deref()
        .or(current_ctx.run_root.as_deref());
    // H1: Expand globs and braces on disk for `cd` / `pushd` targets. Only accept a glob target
    // when it expands to a single real directory inside the run/project (after symlink resolution);
    // otherwise pin cwd outside so subsequent writes/deletes escalate to 101.
    let resolved_list = resolve_logical_paths_ctx(target, cwd, current_ctx);
    if current_ctx.is_path_budget_exceeded() || resolved_list.len() != 1 {
        pin_outside(current_ctx);
        return Some(finish(stripped_envs));
    }
    let resolved = &resolved_list[0];
    if has_glob_meta(target) || target.contains('{') {
        let is_real_dir =
            super::host_disk::metadata(&resolved.raw_joined).is_ok_and(|m| m.is_dir());
        let in_run = infer_path_scope(resolved, current_ctx) == Some("run");
        if resolved.unplaceable || !is_real_dir || !in_run {
            pin_outside(current_ctx);
        } else {
            current_ctx.cwd = Some(resolved.path.clone());
        }
        return Some(finish(stripped_envs));
    }
    let target_has_parent_dir = Path::new(target)
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    let traverses_symlink_with_parent = target_has_parent_dir && {
        let base = if Path::new(target).is_absolute() || target.starts_with('~') {
            Path::new("/")
        } else {
            cwd.unwrap_or(Path::new("/"))
        };
        let rel = plat_path::strip_raw_prefix(&resolved.raw_joined, base).or_else(|| {
            current_ctx
                .cached_canonicalize(base)
                .and_then(|cb| plat_path::strip_raw_prefix(&resolved.raw_joined, &cb))
        });
        rel.is_some_and(|r| {
            let mut probe = base.to_path_buf();
            let mut saw_symlink = false;
            for comp in r.components() {
                match comp {
                    Component::Normal(_) => {
                        probe.push(comp.as_os_str());
                        if current_ctx.cached_is_symlink(&probe) {
                            saw_symlink = true;
                        }
                    }
                    Component::ParentDir if saw_symlink => return true,
                    other => probe.push(other.as_os_str()),
                }
            }
            false
        })
    };
    let escaped_via_symlink = infer_path_scope(resolved, current_ctx) == Some("outside")
        && current_ctx
            .project_root
            .as_deref()
            .or(current_ctx.run_root.as_deref())
            .is_some_and(|root| plat_path::within(&resolved.path, &normalize_path(root)));
    if resolved.unplaceable || escaped_via_symlink || traverses_symlink_with_parent {
        pin_outside(current_ctx);
    } else {
        current_ctx.cwd = Some(resolved.path.clone());
    }
    Some(finish(stripped_envs))
}

/// Splits a command on `;`, `\n`, `&&`, `||` (keeping `|` and `|&` intact) while respecting quotes
/// and nested `$(...)` / backticks so whole-pipeline rules match inside compound commands and groups.
fn split_shell_pipelines(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = command.as_bytes();
    let mut i = 0;
    let mut start = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut sub_depth: usize = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if !in_double && !in_backtick && is_comment_start(bytes, i) {
            if sub_depth == 0 {
                let piece = command[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece.to_owned());
                }
                i = skip_shell_comment(bytes, i);
                start = i;
                continue;
            }
            i = skip_shell_comment(bytes, i);
            continue;
        }
        if !in_double && !in_backtick && b == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            if let Some(end) = skip_ansi_c_single_quote(bytes, i) {
                i = end;
                continue;
            }
            break;
        }
        if !in_double && !in_backtick && b == b'$' && bytes.get(i + 1) == Some(&b'"') {
            in_double = true;
            i += 2;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if !in_double && b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if b == b'`' {
            in_backtick = !in_backtick;
            i += 1;
            continue;
        }
        if (b == b'$' || b == b'<' || b == b'>') && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            sub_depth += 1;
            i += 2;
            continue;
        }
        if sub_depth > 0 {
            if b == b'(' {
                sub_depth += 1;
            } else if b == b')' {
                sub_depth -= 1;
            }
            i += 1;
            continue;
        }
        if !in_double && !in_backtick {
            let sep_len = if b == b';' || b == b'\n' {
                Some(1)
            } else if (b == b'&' && i + 1 < bytes.len() && bytes[i + 1] == b'&')
                || (b == b'|' && i + 1 < bytes.len() && bytes[i + 1] == b'|')
            {
                Some(2)
            } else if b == b'&' && is_lone_background_amp(bytes, i) {
                Some(1)
            } else {
                None
            };
            if let Some(len) = sep_len {
                let piece = command[start..i].trim();
                if !piece.is_empty() {
                    out.push(piece.to_owned());
                }
                i += len;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    let tail = command[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

/// Every `(action, rule)` of `matrix`, in order, whose `Bash(...)` pattern is matched against
/// the whole command: a pipeline, a background job, an env prefix, a substitution. Listed once
/// per classification (each part of a line asks).
fn whole_bash_rules(matrix: &ActionMatrix, ctx: &MatchContext) -> RuleIndexes {
    let id = std::ptr::from_ref(matrix) as usize;
    if let Some(hit) = ctx.eval_state.lock().ok().and_then(|s| {
        s.whole_bash_rules
            .as_ref()
            .filter(|(m, _)| *m == id)
            .map(|(_, r)| r.clone())
    }) {
        return hit;
    }
    let mut rules = Vec::new();
    for (ai, action) in matrix.actions.iter().enumerate() {
        for (ri, rule) in action.match_rules.iter().enumerate() {
            let Some(inner) = rule.strip_prefix("Bash(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            // Only evaluate multi-segment / prefix-sensitive patterns at whole-command level.
            let is_whole_pattern = inner.contains('|')
                || inner.ends_with(" &")
                || inner.starts_with("HUSKY=0")
                || inner.contains("<(")
                || inner.contains("$(");
            if is_whole_pattern {
                rules.push((ai, ri));
            }
        }
    }
    let rules = Arc::new(rules);
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.whole_bash_rules = Some((id, rules.clone()));
    }
    rules
}

/// Checks rules that explicitly match pipelines/background/env-prefix forms on the full command.
fn match_whole_bash_rules(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    command: &str,
    resolver: &dyn LevelResolver,
) -> Option<Classification> {
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    for &(ai, ri) in whole_bash_rules(matrix, ctx).iter() {
        let action = &matrix.actions[ai];
        let rule = &action.match_rules[ri];
        let Some(inner) = rule.strip_prefix("Bash(").and_then(|s| s.strip_suffix(')')) else {
            continue;
        };
        if bash_pattern_matches(inner, command)
            && evaluate_when(matrix, action, &ctx.facts, &mut unknown_facts)
        {
            let level = matrix
                .effective_level_with(&action.id, resolver)
                .map_or(action.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action,
                rule_key: rule.as_str(),
                has_when: !action.when.is_empty(),
                level,
            });
        }
    }
    select_winner(&candidates).map(|winner| {
        build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            false,
            false,
        )
    })
}

/// Result of peeling git global options before the subcommand.
struct PeeledGit {
    argv: Vec<String>,
    cwd_override: Option<PathBuf>,
    git_dir_outside: bool,
    explicit_dir_outside: bool,
    explicit_dir_in_read_root: bool,
    /// The git dir `--git-dir` names, placed, when it is not outside (the last one given).
    git_dir: Option<PathBuf>,
    /// The folder git looks for the repo from: where `-C` leads, else where the command runs
    /// (the run root when the context names no folder). A work tree (`cwd_override`) doesn't
    /// move it.
    discovery_dir: Option<PathBuf>,
    no_optional_locks: bool,
    inline_scripts: Vec<String>,
    dangerous_config: bool,
    hook_config: bool,
}

/// Allowlist of purely cosmetic / identity / workflow git config keys that cannot run programs,
/// load external config/files, redirect hooks/worktree/gitdir/remotes, or alter transport/signing.
/// Every other key in `-c`, `--config-env`, `GIT_CONFIG_*`, or `git config <key> <val>` escalates
/// to `fs.write.git_hooks` (90) at minimum.
pub(super) fn is_safe_git_config_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    k.starts_with("user.")
        || k.starts_with("color.")
        || k.starts_with("advice.")
        || k.starts_with("log.")
        || matches!(
            k.as_str(),
            "format.pretty"
                | "core.quotepath"
                | "core.autocrlf"
                | "core.safecrlf"
                | "core.eol"
                | "core.ignorecase"
                | "core.filemode"
                | "core.abbrev"
                | "core.longpaths"
                | "core.preloadindex"
                | "core.untrackedcache"
                | "init.defaultbranch"
                | "pull.rebase"
                | "pull.ff"
                | "push.default"
                | "push.autosetupremote"
                | "push.followtags"
                | "diff.renames"
                | "diff.algorithm"
                | "diff.colormoved"
                | "diff.noprefix"
                | "diff.mnemonicprefix"
                | "diff.statgraphwidth"
                | "diff.wserrorhighlight"
                | "merge.conflictstyle"
                | "merge.ff"
                | "merge.renamelimit"
                | "merge.verbosity"
                | "rebase.autostash"
                | "rebase.autosquash"
                | "rebase.stat"
                | "status.short"
                | "status.branch"
                | "status.showuntrackedfiles"
                | "status.submodulesummary"
                | "branch.sort"
                | "branch.autosetuprebase"
                | "branch.autosetupmerge"
                | "tag.sort"
                | "fetch.prune"
                | "fetch.prunetags"
                | "checkout.defaultremote"
                | "commit.verbose"
                | "commit.status"
                | "grep.linenumber"
                | "grep.patterntype"
                | "grep.extendedregexp"
        )
}

/// Returns true if a git config override `key=val` is a known-safe disabling value
/// (e.g. `core.fsmonitor=false`, `core.pager=cat`, `commit.gpgsign=false`).
pub(super) fn is_safe_git_config_key_value(key_lower: &str, val: Option<&str>) -> bool {
    let Some(v) = val else {
        return false;
    };
    let vl = v.trim().to_ascii_lowercase();
    match key_lower {
        "core.fsmonitor" => matches!(vl.as_str(), "" | "false" | "0" | "no" | "off"),
        "commit.gpgsign" | "tag.gpgsign" => matches!(vl.as_str(), "false" | "0" | "no" | "off"),
        "core.pager" => matches!(vl.as_str(), "" | "cat"),
        _ => false,
    }
}

/// Inspects a git `-c k=v` override using the safe-key allowlist: extracts `alias.*` scripts,
/// captures `core.worktree=<dir>` for outside-worktree escalation, allows known-safe disabling
/// values (`core.fsmonitor=false`), and escalates every other non-allowlisted key to `fs.write.git_hooks` (90).
fn inspect_git_config_override(
    kv: &str,
    inline_scripts: &mut Vec<String>,
    worktree_overrides: &mut Vec<String>,
    dangerous_config: &mut bool,
    hook_config: &mut bool,
) {
    let (key, val) = match kv.split_once('=') {
        Some((k, v)) => (k.trim(), Some(v)),
        None => (kv.trim(), None),
    };
    let key_lower = key.to_ascii_lowercase();
    if key_lower.starts_with("alias.") {
        *dangerous_config = true;
        *hook_config = true;
        if let Some(v) = val {
            let trimmed_v = v.trim_start();
            if let Some(shell_cmd) = trimmed_v.strip_prefix('!') {
                if !shell_cmd.trim().is_empty() {
                    inline_scripts.push(shell_cmd.to_owned());
                }
            } else if !trimmed_v.is_empty() {
                inline_scripts.push(format!("git {trimmed_v}"));
            }
        }
    } else if key_lower == "core.worktree" {
        *dangerous_config = true;
        *hook_config = true;
        if let Some(v) = val {
            if !v.trim().is_empty() {
                worktree_overrides.push(v.trim().to_owned());
            }
        }
    } else if !is_safe_git_config_key(&key_lower) && !is_safe_git_config_key_value(&key_lower, val)
    {
        *dangerous_config = true;
        *hook_config = true;
    }
}

/// Peels git global options before the subcommand (`-c k=v`, `-C dir`, `--no-pager`, `-p`, `-P`,
/// `--git-dir=...`, `--work-tree=...`, etc.), extracting any inline alias commands or dangerous
/// config overrides so `-c` can never hide code execution.
fn peel_git_global_options(argv: &[String], ctx: &MatchContext) -> PeeledGit {
    let mut out = vec!["git".to_owned()];
    let mut git_dir_outside = false;
    let mut explicit_dir_outside = false;
    let mut explicit_dir_in_read_root = false;
    let mut git_dir: Option<PathBuf> = None;
    // `--git-dir` as written (the last one wins). git places it from the folder it is in after
    // every `-C`, so it is placed once the options are read.
    let mut git_dir_raw: Option<&str> = None;
    // The folder the `-C` options lead to (`--work-tree` doesn't move git).
    let mut chdir: Option<PathBuf> = None;
    // `--work-tree` as written, each one: git places it from the folder it is in after every
    // `-C`, like `--git-dir`.
    let mut work_trees_raw: Vec<&str> = Vec::new();
    let mut no_optional_locks = false;
    let mut inline_scripts = Vec::new();
    let mut worktree_overrides = Vec::new();
    let mut dangerous_config = false;
    let mut hook_config = false;
    let mut i = 1usize;

    let check_dir_outside =
        |dir: &str, base_cwd: Option<&Path>, ctx: &MatchContext| -> (PathBuf, bool) {
            let resolved = resolve_logical_paths_ctx(dir, base_cwd, ctx);
            // Nothing resolved (the path budget ran out): the folder is unknown, so outside,
            // as `check_chdir` reads it.
            let mut outside = resolved.is_empty();
            let mut chosen = PathBuf::from("/__tamma_outside_unknown__");
            for r in resolved {
                let sc = infer_path_scope(&r, ctx);
                if r.unplaceable || matches!(sc, Some("outside") | Some("project")) {
                    outside = true;
                } else {
                    chosen = r.path;
                }
            }
            (chosen, outside)
        };

    enum GitChdirScope {
        Run,
        ReadRoot,
        Outside,
    }
    let check_chdir =
        |dir: &str, base_cwd: Option<&Path>, ctx: &MatchContext| -> (PathBuf, GitChdirScope) {
            let resolved = resolve_logical_paths_ctx(dir, base_cwd, ctx);
            if resolved.is_empty() {
                return (
                    PathBuf::from("/__tamma_outside_unknown__"),
                    GitChdirScope::Outside,
                );
            }
            let mut scope = GitChdirScope::Run;
            let mut chosen = PathBuf::from("/__tamma_outside_unknown__");
            for r in resolved {
                if r.unplaceable {
                    return (
                        PathBuf::from("/__tamma_outside_unknown__"),
                        GitChdirScope::Outside,
                    );
                }
                if infer_path_scope(&r, ctx) == Some("run") {
                    chosen = r.path;
                } else if is_in_read_root(&r, ctx) {
                    chosen = r.path;
                    scope = GitChdirScope::ReadRoot;
                } else {
                    return (
                        PathBuf::from("/__tamma_outside_unknown__"),
                        GitChdirScope::Outside,
                    );
                }
            }
            (chosen, scope)
        };

    while i < argv.len() {
        let arg = argv[i].as_str();
        if !arg.starts_with('-') {
            break;
        }
        if arg == "-c" {
            if let Some(kv) = argv.get(i + 1) {
                inspect_git_config_override(
                    kv,
                    &mut inline_scripts,
                    &mut worktree_overrides,
                    &mut dangerous_config,
                    &mut hook_config,
                );
            } else {
                dangerous_config = true;
                hook_config = true;
            }
            i += 2;
            continue;
        }
        if let Some(kv) = arg.strip_prefix("-c").filter(|r| !r.is_empty()) {
            inspect_git_config_override(
                kv,
                &mut inline_scripts,
                &mut worktree_overrides,
                &mut dangerous_config,
                &mut hook_config,
            );
            i += 1;
            continue;
        }
        if arg == "--config-env" {
            dangerous_config = true;
            hook_config = true;
            i += 2;
            continue;
        }
        if arg.starts_with("--config-env=") {
            dangerous_config = true;
            hook_config = true;
            i += 1;
            continue;
        }
        if arg.starts_with("--exec-path=") {
            dangerous_config = true;
            hook_config = true;
            i += 1;
            continue;
        }
        if arg == "--exec-path" {
            if i + 1 < argv.len() {
                // `git --exec-path <dir> <subcmd>` redirects git's helper binaries -> 90.
                dangerous_config = true;
                hook_config = true;
                i += 2;
                continue;
            }
            // Bare `git --exec-path` only prints the path; keep it in argv for read handling.
            break;
        }
        if arg == "--git-dir" {
            // H12: `--git-dir` redirects git to an agent-controlled repo/config (same as `GIT_DIR` -> 90).
            dangerous_config = true;
            match argv.get(i + 1) {
                Some(dir) => git_dir_raw = Some(dir),
                None => hook_config = true,
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("--git-dir=") {
            // H12: `--git-dir=` redirects git to an agent-controlled repo/config -> 90.
            dangerous_config = true;
            git_dir_raw = Some(dir);
            i += 1;
            continue;
        }
        if matches!(
            arg,
            "--work-tree" | "--namespace" | "--super-prefix" | "--attr-source"
        ) {
            if arg == "--work-tree" {
                // H12: `--work-tree` overrides the repository working tree -> 90 (or 101 if outside + mutating).
                dangerous_config = true;
                match argv.get(i + 1) {
                    Some(dir) => work_trees_raw.push(dir),
                    None => hook_config = true,
                }
            } else if matches!(arg, "--namespace" | "--attr-source" | "--super-prefix") {
                dangerous_config = true;
            }
            i += 2;
            continue;
        }
        if arg == "-C" {
            if let Some(dir) = argv.get(i + 1) {
                let cwd = chdir
                    .as_deref()
                    .or(ctx.cwd.as_deref())
                    .or(ctx.run_root.as_deref());
                let (p, scope) = check_chdir(dir, cwd, ctx);
                chdir = Some(p);
                match scope {
                    GitChdirScope::Run => {}
                    GitChdirScope::ReadRoot => explicit_dir_in_read_root = true,
                    GitChdirScope::Outside => explicit_dir_outside = true,
                }
            } else {
                explicit_dir_outside = true;
            }
            i += 2;
            continue;
        }
        if let Some(dir) = arg.strip_prefix("--work-tree=") {
            // H12: `--work-tree=` overrides the repository working tree -> 90 (or 101 if outside + mutating).
            dangerous_config = true;
            work_trees_raw.push(dir);
            i += 1;
            continue;
        }
        if arg.starts_with("--namespace=")
            || arg.starts_with("--attr-source=")
            || arg.starts_with("--super-prefix=")
            || arg == "--bare"
        {
            dangerous_config = true;
            i += 1;
            continue;
        }
        if arg == "--no-optional-locks" {
            no_optional_locks = true;
            i += 1;
            continue;
        }
        if matches!(
            arg,
            "--no-pager"
                | "-p"
                | "--paginate"
                | "-P"
                | "--no-replace-objects"
                | "--literal-pathspecs"
                | "--glob-pathspecs"
                | "--noglob-pathspecs"
                | "--icase-pathspecs"
                | "--html-path"
                | "--man-path"
                | "--info-path"
                | "--no-advice"
                | "--no-lazy-fetch"
        ) {
            i += 1;
            continue;
        }
        // Unknown git global option: stop peeling so it isn't silently discarded.
        break;
    }
    // The folder the command's paths are read from: where `-C` leads, then the work tree.
    let mut cwd_override = chdir.clone();
    let git_cwd = chdir
        .as_deref()
        .or(ctx.cwd.as_deref())
        .or(ctx.run_root.as_deref());
    if let Some(dir) = git_dir_raw {
        let (p, is_out) = check_dir_outside(dir, git_cwd, ctx);
        if is_out {
            git_dir_outside = true;
            explicit_dir_outside = true;
        } else {
            hook_config = true;
            git_dir = Some(p);
        }
    }
    for dir in work_trees_raw {
        let (p, is_out) = check_dir_outside(dir, git_cwd, ctx);
        cwd_override = Some(p);
        if is_out {
            explicit_dir_outside = true;
        } else {
            hook_config = true;
        }
    }
    for wt in &worktree_overrides {
        let cwd = cwd_override
            .as_deref()
            .or(ctx.cwd.as_deref())
            .or(ctx.run_root.as_deref());
        let (p, is_out) = check_dir_outside(wt, cwd, ctx);
        cwd_override = Some(p);
        if is_out {
            explicit_dir_outside = true;
        }
    }
    if i < argv.len() {
        out.extend(argv[i..].iter().cloned());
    }
    // Run from inside a folder the run may read (`cd <project> && git log`), git reads there
    // just as `git -C <project> log` does, with the same limits.
    if cwd_override.is_none()
        && !explicit_dir_outside
        && ctx.cwd.as_deref().is_some_and(|c| {
            matches!(
                check_chdir(&c.to_string_lossy(), None, ctx).1,
                GitChdirScope::ReadRoot
            )
        })
    {
        explicit_dir_in_read_root = true;
    }
    PeeledGit {
        argv: out,
        discovery_dir: chdir
            .or_else(|| ctx.cwd.clone())
            .or_else(|| ctx.run_root.clone()),
        cwd_override,
        git_dir_outside,
        explicit_dir_outside,
        explicit_dir_in_read_root,
        git_dir,
        no_optional_locks,
        inline_scripts,
        dangerous_config,
        hook_config,
    }
}

/// Returns true when a read-only git subcommand may take an optional lock and rewrite `.git/index`
/// (stat-cache refresh) unless `--no-optional-locks` is passed.
fn git_subcommand_may_refresh_index(argv: &[String]) -> bool {
    match argv.get(1).map(String::as_str) {
        Some("status") => true,
        Some("diff") => !argv[2..]
            .iter()
            .take_while(|a| a.as_str() != "--")
            .any(|a| matches!(a.as_str(), "--cached" | "--staged" | "--no-index")),
        _ => false,
    }
}

/// Returns true if a peeled `git` subcommand is purely read-only (does not mutate files or refs).
fn is_git_readonly_subcommand(argv: &[String]) -> bool {
    match argv.get(1).map(String::as_str) {
        Some(
            "status" | "diff" | "log" | "show" | "rev-parse" | "describe" | "shortlog" | "blame"
            | "ls-files" | "ls-tree" | "cat-file" | "rev-list" | "merge-base" | "diff-tree"
            | "diff-files" | "diff-index" | "range-diff" | "whatchanged" | "grep",
        ) => true,
        Some("reflog") => !argv[2..]
            .iter()
            .any(|a| matches!(a.as_str(), "expire" | "delete" | "drop")),
        Some("branch") => {
            argv.len() == 2
                || argv[2..].iter().all(|a| {
                    matches!(
                        a.as_str(),
                        "--list"
                            | "-l"
                            | "-a"
                            | "--all"
                            | "-r"
                            | "--remotes"
                            | "-v"
                            | "-vv"
                            | "--verbose"
                            | "--show-current"
                    )
                })
        }
        Some("tag") => {
            argv.len() == 2
                || argv[2..]
                    .iter()
                    .any(|a| matches!(a.as_str(), "-l" | "--list"))
        }
        Some("remote") => {
            argv.len() == 2
                || argv
                    .get(2)
                    .is_some_and(|a| matches!(a.as_str(), "-v" | "--verbose" | "show"))
        }
        _ => false,
    }
}

/// Extracts commands embedded inside `git` subcommands (`rebase -x/--exec`, `bisect run`,
/// `submodule foreach`, `filter-branch --*-filter`, `difftool -x/--extcmd`, `grep -O`,
/// `clone/fetch/pull --upload-pack/-u`, `push --receive-pack/--exec`).
fn extract_git_embedded_commands(argv: &[String]) -> Vec<String> {
    let mut cmds = Vec::new();
    let Some(sub) = argv.get(1).map(String::as_str) else {
        return cmds;
    };
    match sub {
        "rebase" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if matches!(a, "-x" | "--exec") {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a
                    .strip_prefix("--exec=")
                    .or_else(|| a.strip_prefix("-x").filter(|r| !r.is_empty()))
                {
                    cmds.push(c.to_owned());
                }
                i += 1;
            }
        }
        "bisect" if argv.get(2).map(String::as_str) == Some("run") && argv.len() > 3 => {
            cmds.push(shell_quote_argv(&argv[3..]));
        }
        "submodule" if argv.get(2).map(String::as_str) == Some("foreach") => {
            let mut i = 3usize;
            while i < argv.len() && argv[i].starts_with('-') {
                let a = argv[i].as_str();
                i += 1;
                if a == "--" {
                    break;
                }
            }
            if i < argv.len() {
                cmds.push(argv[i..].join(" "));
            }
        }
        "filter-branch" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if matches!(
                    a,
                    "--env-filter"
                        | "--tree-filter"
                        | "--index-filter"
                        | "--parent-filter"
                        | "--msg-filter"
                        | "--commit-filter"
                        | "--tag-name-filter"
                ) {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                for prefix in [
                    "--env-filter=",
                    "--tree-filter=",
                    "--index-filter=",
                    "--parent-filter=",
                    "--msg-filter=",
                    "--commit-filter=",
                    "--tag-name-filter=",
                ] {
                    if let Some(c) = a.strip_prefix(prefix) {
                        if !c.is_empty() {
                            cmds.push(c.to_owned());
                        }
                    }
                }
                i += 1;
            }
        }
        "difftool" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if matches!(a, "-x" | "--extcmd") {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a
                    .strip_prefix("--extcmd=")
                    .or_else(|| a.strip_prefix("-x").filter(|r| !r.is_empty()))
                {
                    cmds.push(c.to_owned());
                }
                i += 1;
            }
        }
        "grep" => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(a, "-O" | "--open-files-in-pager") {
                    if let Some(c) = argv.get(i + 1) {
                        cmds.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a
                    .strip_prefix("--open-files-in-pager=")
                    .or_else(|| a.strip_prefix("-O").filter(|r| !r.is_empty()))
                {
                    cmds.push(c.to_owned());
                }
                i += 1;
            }
        }
        _ => {}
    }
    // Universal git transport/remote exec flags across ALL subcommands (`clone`, `fetch`, `pull`,
    // `ls-remote`, `archive --remote`, `push`, `send-pack`, `fetch-pack`, `remote`, etc.):
    // exact OR git-abbreviated `--upload-pack` / `--receive-pack` / `--exec`, plus `-u` on upload-pack subcommands.
    let sub_has_short_u_upload_pack =
        matches!(sub, "clone" | "fetch" | "pull" | "ls-remote" | "fetch-pack");
    let is_exec_long_flag = |name: &str| -> bool {
        if name.is_empty() {
            return false;
        }
        let is_up = "upload-pack".starts_with(name)
            && (name.len() >= 2 || (sub_has_short_u_upload_pack && name == "u"));
        let is_rp = "receive-pack".starts_with(name) && name.len() >= 4;
        let is_ex = matches!(sub, "push" | "archive" | "rebase")
            && "exec".starts_with(name)
            && name.len() >= 2;
        is_up || is_rp || is_ex
    };
    let mut i = 2usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((opt_name, val)) = rest.split_once('=') {
                if is_exec_long_flag(opt_name)
                    && !val.is_empty()
                    && !cmds.iter().any(|existing| existing == val)
                {
                    cmds.push(val.to_owned());
                }
                i += 1;
                continue;
            }
            if is_exec_long_flag(rest) {
                if let Some(c) = argv.get(i + 1) {
                    if !c.is_empty() && !cmds.contains(c) {
                        cmds.push(c.clone());
                    }
                }
                i += 2;
                continue;
            }
        }
        if sub_has_short_u_upload_pack && a == "-u" {
            if let Some(c) = argv.get(i + 1) {
                if !c.is_empty() && !cmds.contains(c) {
                    cmds.push(c.clone());
                }
            }
            i += 2;
            continue;
        }
        if sub_has_short_u_upload_pack {
            if let Some(c) = a.strip_prefix("-u").filter(|r| !r.is_empty()) {
                if !cmds.iter().any(|existing| existing == c) {
                    cmds.push(c.to_owned());
                }
            }
        }
        i += 1;
    }
    cmds
}

/// Structural rule A2: a command word containing `/` or `\` gets the command's low level ONLY
/// when its parent directory is a trusted system bin directory (with no `..` traversal).
/// Untrusted paths (`./ls`, `src/ls`, `/tmp/ls`, `bin/rg`, `./git`) floor at `shell.run` (85).
fn is_trusted_command_path(raw_cmd: &str) -> bool {
    if !raw_cmd.contains('/') && !raw_cmd.contains('\\') {
        return true;
    }
    let p = Path::new(raw_cmd);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    matches!(
        p.parent().and_then(Path::to_str),
        Some("/bin" | "/usr/bin" | "/usr/local/bin" | "/opt/homebrew/bin")
    )
}

/// Structural rule B4: `printf -v NAME ...` / `printf -vNAME ...` assigns a shell variable and
/// must be evaluated with the same rules as `NAME=...` env prefixes (`printf -v PATH ...` -> >= 85).
fn extract_printf_var_assignments(argv: &[String]) -> Vec<(String, String)> {
    let is_printf = argv
        .first()
        .is_some_and(|s| s.rsplit(['/', '\\']).next().unwrap_or(s) == "printf");
    if !is_printf {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if a == "-v" {
            if let Some(var) = argv.get(i + 1) {
                let val = if i + 2 < argv.len() {
                    argv[i + 2..].join(" ")
                } else {
                    String::new()
                };
                out.push((var.clone(), val));
            } else {
                out.push(("_PRINTF_V".to_owned(), String::new()));
            }
            i += 2;
            continue;
        }
        if let Some(var) = a.strip_prefix("-v").filter(|r| !r.is_empty()) {
            let val = if i + 1 < argv.len() {
                argv[i + 1..].join(" ")
            } else {
                String::new()
            };
            out.push((var.to_owned(), val));
            i += 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Structural rule H6: returns `true` when `kubectl` reveals Kubernetes Secret values:
/// - `kubectl get secret(s)` / `secret/<name>` / `pods,secrets` with `-o`/`--output` other than `name`
///   (or `--raw` targeting secrets), or
/// - `kubectl describe secret(s)` / `secret/<name>`.
fn kubectl_reveals_secrets(argv: &[String]) -> bool {
    // Locate the kubectl subcommand past any leading global flags (`kubectl -n prod get ...`).
    let mut sub_idx = 1usize;
    while sub_idx < argv.len() {
        let a = argv[sub_idx].as_str();
        if a == "--" {
            return false;
        }
        if matches!(
            a,
            "-n" | "--namespace"
                | "--context"
                | "--kubeconfig"
                | "--user"
                | "--cluster"
                | "--server"
                | "-s"
                | "--token"
                | "--as"
                | "--as-group"
                | "--as-uid"
                | "--cache-dir"
                | "--certificate-authority"
                | "--client-certificate"
                | "--client-key"
                | "--request-timeout"
        ) {
            sub_idx += 2;
            continue;
        }
        if a.starts_with('-') {
            sub_idx += 1;
            continue;
        }
        break;
    }
    let Some(sub) = argv.get(sub_idx).map(String::as_str) else {
        return false;
    };
    if !matches!(sub, "get" | "describe") {
        return false;
    }
    let is_secret_resource = |tok: &str| -> bool {
        let lower = tok.to_ascii_lowercase();
        lower.split(',').any(|part| {
            let p = part.trim();
            p == "secret"
                || p == "secrets"
                || p.starts_with("secret/")
                || p.starts_with("secrets/")
                || p.starts_with("secret.")
                || p.starts_with("secrets.")
        })
    };
    let mut has_secret_resource = false;
    let mut output_fmt: Option<String> = None;
    let mut has_raw_secret = false;
    let mut after_dd = false;
    let mut i = sub_idx + 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if after_dd {
            if is_secret_resource(a) {
                has_secret_resource = true;
            }
            i += 1;
            continue;
        }
        if a == "-o" || a == "--output" {
            if let Some(val) = argv.get(i + 1) {
                output_fmt = Some(val.clone());
            }
            i += 2;
            continue;
        }
        if let Some(val) = a
            .strip_prefix("--output=")
            .or_else(|| a.strip_prefix("-o").filter(|r| !r.is_empty()))
        {
            output_fmt = Some(val.to_owned());
            i += 1;
            continue;
        }
        if a == "--raw" {
            if argv
                .get(i + 1)
                .is_some_and(|v| v.to_ascii_lowercase().contains("secret"))
            {
                has_raw_secret = true;
            }
            i += 2;
            continue;
        }
        if let Some(val) = a.strip_prefix("--raw=") {
            if val.to_ascii_lowercase().contains("secret") {
                has_raw_secret = true;
            }
            i += 1;
            continue;
        }
        if matches!(
            a,
            "-n" | "--namespace"
                | "-l"
                | "--selector"
                | "-c"
                | "--container"
                | "--context"
                | "--sort-by"
                | "--field-selector"
                | "--kubeconfig"
                | "--user"
                | "--cluster"
        ) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        if is_secret_resource(a) {
            has_secret_resource = true;
        }
        i += 1;
    }
    if has_raw_secret {
        return true;
    }
    if !has_secret_resource {
        return false;
    }
    if sub == "describe" {
        return true;
    }
    output_fmt
        .as_deref()
        .is_some_and(|fmt| !fmt.eq_ignore_ascii_case("name"))
}

/// Extracts file paths read by `git commit` / `git tag` (`-F`/`--file`/`-t`/`--template` and
/// git long-option abbreviations like `--fil=` / `--templ=`) and `git diff`/`log`/`show`
/// (`-O <file>`, `-O<file>`, `--orderfile <file>`, `--orderfile=<file>`).
fn extract_git_commit_read_files(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(sub) = argv.get(1).map(String::as_str) else {
        return out;
    };
    let is_diff_like = matches!(
        sub,
        "diff" | "log" | "show" | "diff-tree" | "diff-files" | "diff-index" | "whatchanged"
    );
    if !matches!(sub, "commit" | "tag") && !is_diff_like {
        return out;
    }
    let is_read_file_long = |name: &str| -> bool {
        (matches!(sub, "commit" | "tag") && name.len() >= 3 && "file".starts_with(name))
            || (sub == "commit" && name.len() >= 4 && "template".starts_with(name))
            || (is_diff_like && name.len() >= 5 && "orderfile".starts_with(name))
    };
    let mut i = 2usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if (matches!(sub, "commit" | "tag") && matches!(a, "-F" | "--file"))
            || (sub == "commit" && matches!(a, "-t" | "--template"))
            || (is_diff_like && matches!(a, "-O" | "--orderfile"))
        {
            if let Some(f) = argv.get(i + 1) {
                if f != "-" && f != "/dev/null" {
                    out.push(f.clone());
                }
            }
            i += 2;
            continue;
        }
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((opt_name, f)) = rest.split_once('=') {
                if is_read_file_long(opt_name) && !f.is_empty() && f != "-" && f != "/dev/null" {
                    out.push(f.to_owned());
                }
                i += 1;
                continue;
            }
            if is_read_file_long(rest) {
                if let Some(f) = argv.get(i + 1) {
                    if f != "-" && f != "/dev/null" {
                        out.push(f.clone());
                    }
                }
                i += 2;
                continue;
            }
        }
        if matches!(sub, "commit" | "tag") {
            if let Some(f) = a.strip_prefix("-F").filter(|r| !r.is_empty()) {
                if f != "-" && f != "/dev/null" {
                    out.push(f.to_owned());
                }
            }
        }
        if is_diff_like {
            if let Some(f) = a.strip_prefix("-O").filter(|r| !r.is_empty()) {
                if f != "-" && f != "/dev/null" {
                    out.push(f.to_owned());
                }
            }
        }
        i += 1;
    }
    out
}

/// Extracts the destination directory of `git worktree add <path> [commit-ish]`.
fn extract_git_worktree_add_target(argv: &[String]) -> Option<String> {
    if argv.get(1).map(String::as_str) != Some("worktree")
        || argv.get(2).map(String::as_str) != Some("add")
    {
        return None;
    }
    let mut i = 3usize;
    let mut after_dd = false;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if matches!(a, "-b" | "-B" | "--reason") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        return Some(a.to_owned());
    }
    None
}

/// Extracts `--pre <cmd>` / `--pre=<cmd>` commands from `rg` (excluding `--pre-glob`).
fn extract_rg_pre_commands(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if a == "--pre" {
            if let Some(c) = argv.get(i + 1) {
                out.push(c.clone());
            }
            i += 2;
            continue;
        }
        if let Some(c) = a.strip_prefix("--pre=") {
            if !c.is_empty() {
                out.push(c.to_owned());
            }
        }
        i += 1;
    }
    out
}

/// Extracts command-executing flags from `tar`/`bsdtar`/`gtar`/`zip`/`split` (`--to-command`,
/// `--use-compress-program`, `-I`, `--checkpoint-action=exec=...`, `--rsh-command`,
/// `zip -T -TT/--unzip-command`, `split --filter=...`).
fn extract_archive_and_split_exec_commands(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    match cmd0 {
        "tar" | "bsdtar" | "gtar" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(
                    a,
                    "-I" | "--use-compress-program"
                        | "--to-command"
                        | "--rsh-command"
                        | "--checkpoint-action"
                ) {
                    if let Some(c) = argv.get(i + 1) {
                        let cmd = c.strip_prefix("exec=").unwrap_or(c);
                        out.push(cmd.to_owned());
                    }
                    i += 2;
                    continue;
                }
                for prefix in [
                    "--use-compress-program=",
                    "--to-command=",
                    "--rsh-command=",
                    "--checkpoint-action=exec=",
                    "--checkpoint-action=",
                ] {
                    if let Some(c) = a.strip_prefix(prefix) {
                        if !c.is_empty() {
                            out.push(c.to_owned());
                        }
                        break;
                    }
                }
                if let Some(c) = a.strip_prefix("-I").filter(|r| !r.is_empty()) {
                    out.push(c.to_owned());
                }
                i += 1;
            }
        }
        "zip" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(a, "-TT" | "--unzip-command") {
                    if let Some(c) = argv.get(i + 1) {
                        out.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a.strip_prefix("--unzip-command=") {
                    if !c.is_empty() {
                        out.push(c.to_owned());
                    }
                }
                i += 1;
            }
        }
        "split" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if a == "--filter" {
                    if let Some(c) = argv.get(i + 1) {
                        out.push(c.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(c) = a.strip_prefix("--filter=") {
                    if !c.is_empty() {
                        out.push(c.to_owned());
                    }
                }
                i += 1;
            }
        }
        _ => {}
    }
    out
}

/// Returns true if `tar` / `bsdtar` / `gtar` is creating an archive (`-c`, `czf`, `--create`).
fn is_tar_create(cmd0: &str, argv: &[String]) -> bool {
    matches!(cmd0, "tar" | "bsdtar" | "gtar")
        && !is_archive_extraction_command(cmd0, argv)
        && argv.iter().skip(1).enumerate().any(|(idx, a)| {
            a == "--create"
                || (!a.starts_with("--") && short_flag_contains(a, 'c'))
                || (idx == 0
                    && !a.starts_with('-')
                    && a.bytes().all(|b| b.is_ascii_alphanumeric())
                    && a.contains('c'))
        })
}

/// Returns true if `tar` / `bsdtar` / `gtar` is listing an archive (`-t`, `tzf`, `--list`).
fn is_tar_list(cmd0: &str, argv: &[String]) -> bool {
    matches!(cmd0, "tar" | "bsdtar" | "gtar")
        && !is_archive_extraction_command(cmd0, argv)
        && !is_tar_create(cmd0, argv)
        && argv.iter().skip(1).enumerate().any(|(idx, a)| {
            a == "--list"
                || (!a.starts_with("--") && short_flag_contains(a, 't'))
                || (idx == 0
                    && !a.starts_with('-')
                    && a.bytes().all(|b| b.is_ascii_alphanumeric())
                    && a.contains('t'))
        })
}

/// Extracts `(archive_file, positional_sources)` from `tar`/`bsdtar`/`gtar`.
fn parse_tar_file_and_sources(argv: &[String]) -> (Option<String>, Vec<String>) {
    let mut archive: Option<String> = None;
    let mut sources = Vec::new();
    let mut after_dd = false;
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd
            && i == 1
            && !a.starts_with('-')
            && a.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            // Bundled old-style tar flags like `czf out.tgz src` or `tzf out.tgz`.
            if a.contains('f') {
                if let Some(f) = argv.get(i + 1) {
                    if f != "-" && f != "/dev/null" {
                        archive = Some(f.clone());
                    }
                }
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if matches!(a, "-f" | "--file") {
                if let Some(f) = argv.get(i + 1) {
                    if f != "-" && f != "/dev/null" {
                        archive = Some(f.clone());
                    }
                }
                i += 2;
                continue;
            }
            if let Some(f) = a.strip_prefix("--file=") {
                if f != "-" && f != "/dev/null" {
                    archive = Some(f.to_owned());
                }
                i += 1;
                continue;
            }
            if let Some((f, consumed)) = extract_clustered_short_opt_value(a, 'f', argv.get(i + 1))
            {
                if f != "-" && f != "/dev/null" {
                    archive = Some(f);
                }
                i += if consumed { 2 } else { 1 };
                continue;
            }
            if matches!(
                a,
                "-C" | "--directory"
                    | "-I"
                    | "--use-compress-program"
                    | "--to-command"
                    | "--exclude"
                    | "-X"
                    | "--exclude-from"
                    | "-T"
                    | "--files-from"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        sources.push(a.to_owned());
        i += 1;
    }
    (archive, sources)
}

/// Extracts `(output_zip, sources)` from `zip`.
fn parse_zip_output_and_sources(argv: &[String]) -> (Option<String>, Vec<String>) {
    let mut after_dd = false;
    let mut positional = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if matches!(a, "-x" | "-i" | "-b" | "-t" | "-tt" | "-TT" | "-P" | "-n") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(a.to_owned());
        i += 1;
    }
    if positional.is_empty() {
        (None, Vec::new())
    } else {
        let out = positional[0].clone();
        let srcs = positional[1..].to_vec();
        (Some(out), srcs)
    }
}

/// Extracts source paths from copy, move, and archive-create commands (`cp`, `mv`, `install`,
/// `rsync`, `tar -c`, `zip`) so every source is routed through `classify_read` (catching on-disk
/// symlinks to secrets or outside files like `cp -r link/.ssh leak`, `cp -rL link/ x`, `tar czf o.tgz link/`).
fn extract_copy_move_archive_sources(cmd0: &str, argv: &[String]) -> Vec<String> {
    match cmd0 {
        "cp" | "mv" | "install" => {
            let mut after_dd = false;
            let mut has_target_dir = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-t" | "--target-directory") {
                        has_target_dir = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("--target-directory=") {
                        has_target_dir = true;
                        i += 1;
                        continue;
                    }
                    if let Some((_, consumed)) =
                        extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
                    {
                        has_target_dir = true;
                        i += if consumed { 2 } else { 1 };
                        continue;
                    }
                    if (cmd0 == "install" && matches!(arg, "-m" | "-o" | "-g" | "-S"))
                        || (matches!(cmd0, "cp" | "mv") && matches!(arg, "-S" | "--suffix"))
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if has_target_dir {
                positional
            } else if positional.len() >= 2 {
                positional[..positional.len() - 1].to_vec()
            } else {
                Vec::new()
            }
        }
        "rsync" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(
                        arg,
                        "-e" | "--rsh"
                            | "-T"
                            | "--temp-dir"
                            | "-f"
                            | "--filter"
                            | "--exclude"
                            | "--include"
                            | "--exclude-from"
                            | "--include-from"
                            | "--files-from"
                            | "--chmod"
                            | "--chown"
                            | "--bwlimit"
                            | "--log-file"
                            | "--link-dest"
                            | "--compare-dest"
                            | "--copy-dest"
                            | "--backup-dir"
                            | "--suffix"
                            | "--partial-dir"
                            | "--out-format"
                            | "--port"
                            | "--password-file"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if positional.len() >= 2 {
                positional[..positional.len() - 1]
                    .iter()
                    .filter(|s| {
                        !s.starts_with("rsync://")
                            && !(s.contains(':') && !s.starts_with('/') && !s.starts_with('~'))
                    })
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            }
        }
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) => {
            parse_tar_file_and_sources(argv).1
        }
        "tar" | "bsdtar" | "gtar" if is_tar_list(cmd0, argv) => {
            parse_tar_file_and_sources(argv).0.into_iter().collect()
        }
        "zip" => parse_zip_output_and_sources(argv).1,
        _ => Vec::new(),
    }
}

/// For `ln -s <target> <link>`, returns `<target>` if it resolves outside the run folder
/// (since creating a symlink pointing outside the run is itself an escape hatch).
fn extract_ln_symlink_targets(argv: &[String]) -> Vec<String> {
    if !ln_is_symbolic(argv) {
        return Vec::new();
    }
    let mut after_dd = false;
    let mut has_target_dir = false;
    let mut positional = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg, "-t" | "--target-directory") {
                has_target_dir = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--target-directory=") {
                has_target_dir = true;
                i += 1;
                continue;
            }
            if let Some((_, consumed)) =
                extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
            {
                has_target_dir = true;
                i += if consumed { 2 } else { 1 };
                continue;
            }
            if matches!(arg, "-S" | "--suffix") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(arg.to_owned());
        i += 1;
    }
    if has_target_dir {
        positional
    } else if positional.len() >= 2 {
        positional[..positional.len() - 1].to_vec()
    } else {
        positional
    }
}

/// Extracts embedded shell commands from `osascript -e 'do shell script "..."'`.
fn extract_osascript_shell_scripts(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        let script = if a == "-e" {
            i += 2;
            argv.get(i - 1).map(String::as_str)
        } else if let Some(s) = a.strip_prefix("-e").filter(|r| !r.is_empty()) {
            i += 1;
            Some(s)
        } else {
            i += 1;
            None
        };
        let Some(expr) = script else {
            continue;
        };
        let lower = expr.to_ascii_lowercase();
        let needle = "do shell script";
        let mut pos = 0usize;
        while let Some(rel) = lower[pos..].find(needle) {
            let mut k = pos + rel + needle.len();
            let bytes = expr.as_bytes();
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if let Some(&q) = bytes.get(k).filter(|&&b| b == b'"' || b == b'\'') {
                k += 1;
                let mut extracted: Vec<u8> = Vec::new();
                while k < bytes.len() {
                    if bytes[k] == b'\\' && k + 1 < bytes.len() {
                        extracted.push(bytes[k + 1]);
                        k += 2;
                        continue;
                    }
                    if bytes[k] == q {
                        k += 1;
                        break;
                    }
                    extracted.push(bytes[k]);
                    k += 1;
                }
                let extracted = rebuilt_text(extracted);
                if !extracted.trim().is_empty() {
                    out.push(extracted);
                }
            }
            pos = k.max(pos + rel + needle.len());
        }
    }
    out
}

/// Returns the operand paths to walk when a recursive command follows symlinks (`grep -R`,
/// `rg -L`/`--follow`, `find -L`/`-follow`, `cp -rL`, `tar -h`/`-L`, `rsync -aL`, and `zip -r`
/// without `-y`). Plain `grep -r` (no link following) returns `None`.
fn recursive_link_follow_operands(cmd0: &str, argv: &[String]) -> Option<Vec<String>> {
    match cmd0 {
        "grep" | "egrep" | "fgrep" => {
            let mut recursive = false;
            let mut follows = false;
            for a in argv.iter().skip(1).take_while(|a| a.as_str() != "--") {
                if a == "--dereference-recursive"
                    || (!a.starts_with("--") && short_flag_contains(a, 'R'))
                {
                    recursive = true;
                    follows = true;
                }
                if a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'r')) {
                    recursive = true;
                }
                // BSD grep `-S` follows symlinks when recursing (`grep -rS` / `grep -r -S`).
                if !a.starts_with("--") && short_flag_contains(a, 'S') {
                    follows = true;
                }
            }
            if recursive && follows {
                let mut paths = extract_read_command_paths("grep", argv);
                if paths.is_empty() {
                    paths.push(".".to_owned());
                }
                Some(paths)
            } else {
                None
            }
        }
        "rg" => {
            let follows = argv
                .iter()
                .skip(1)
                .any(|a| a == "--follow" || (!a.starts_with("--") && short_flag_contains(a, 'L')));
            if follows {
                let mut paths = extract_read_command_paths("rg", argv);
                if paths.is_empty() {
                    paths.push(".".to_owned());
                }
                Some(paths)
            } else {
                None
            }
        }
        "find" => {
            let follows = argv.iter().skip(1).any(|a| {
                a == "-L" || a == "-follow" || (!a.starts_with("--") && short_flag_contains(a, 'L'))
            });
            if follows {
                Some(extract_find_start_paths(argv))
            } else {
                None
            }
        }
        "cp" => {
            // H15: On macOS/BSD (`man cp`), `-r` is a synonym for `-RL` (follows all symlinks in
            // the tree unless overridden by `-P`/`-a`), and `-R` without `-P` (`-RH`/`-RL`/default)
            // may follow command-line symlinks. Treat any `-r`/`-R`/`--recursive` without a trailing
            // `-P`/`--no-dereference`/`-a`/`--archive` as link-following.
            let mut recursive = false;
            let mut follows = false;
            for a in argv.iter().skip(1).take_while(|a| a.as_str() != "--") {
                if a == "--recursive" {
                    recursive = true;
                    follows = true;
                } else if a == "--archive" || a == "--no-dereference" {
                    if a == "--archive" {
                        recursive = true;
                    }
                    follows = false;
                } else if a == "--dereference" {
                    follows = true;
                } else if a.starts_with('-') && !a.starts_with("--") {
                    for ch in a.chars().skip(1) {
                        match ch {
                            'r' | 'R' => {
                                recursive = true;
                                follows = true;
                            }
                            'L' | 'H' => {
                                follows = true;
                            }
                            'P' => {
                                follows = false;
                            }
                            'a' => {
                                recursive = true;
                                follows = false;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if recursive && follows {
                Some(extract_copy_move_archive_sources("cp", argv))
            } else {
                None
            }
        }
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) => {
            let follows = argv.iter().skip(1).enumerate().any(|(idx, a)| {
                a == "--dereference"
                    || (!a.starts_with("--")
                        && (short_flag_contains(a, 'h') || short_flag_contains(a, 'L')))
                    || (idx == 0
                        && !a.starts_with('-')
                        && a.bytes().all(|b| b.is_ascii_alphanumeric())
                        && (a.contains('h') || a.contains('L')))
            });
            if follows {
                Some(extract_copy_move_archive_sources(cmd0, argv))
            } else {
                None
            }
        }
        "rsync" => {
            let follows = argv.iter().skip(1).any(|a| {
                matches!(
                    a.as_str(),
                    "--copy-links" | "--copy-unsafe-links" | "--copy-dirlinks" | "--keep-dirlinks"
                ) || (!a.starts_with("--")
                    && (short_flag_contains(a, 'L')
                        || short_flag_contains(a, 'k')
                        || short_flag_contains(a, 'K')))
            });
            if follows {
                Some(extract_copy_move_archive_sources("rsync", argv))
            } else {
                None
            }
        }
        "zip" => {
            // Options only before `--`: after it `--symlinks` is a file name.
            let keeps_symlinks = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    a == "--symlinks" || (!a.starts_with("--") && short_flag_contains(a, 'y'))
                });
            let recursive = argv.iter().skip(1).any(|a| {
                a == "--recurse-paths" || (!a.starts_with("--") && short_flag_contains(a, 'r'))
            });
            if recursive && !keeps_symlinks {
                Some(extract_copy_move_archive_sources("zip", argv))
            } else {
                None
            }
        }
        "ls" => {
            let mut recursive = false;
            let mut follows = false;
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if after_dd {
                    continue;
                }
                if a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'R')) {
                    recursive = true;
                }
                if a == "--dereference"
                    || a == "--dereference-command-line"
                    || (!a.starts_with("--")
                        && (short_flag_contains(a, 'L') || short_flag_contains(a, 'H')))
                {
                    follows = true;
                }
            }
            if recursive && follows {
                let mut paths = extract_read_command_paths("ls", argv);
                if paths.is_empty() {
                    paths.push(".".to_owned());
                }
                Some(paths)
            } else {
                None
            }
        }
        "chmod" | "chown" | "chgrp" => {
            let mut follows = false;
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if after_dd {
                    continue;
                }
                if a == "--dereference"
                    || (!a.starts_with("--")
                        && (short_flag_contains(a, 'L') || short_flag_contains(a, 'H')))
                {
                    follows = true;
                    break;
                }
            }
            if follows {
                let dests = extract_write_destinations(cmd0, argv);
                if dests.is_empty() {
                    None
                } else {
                    Some(dests)
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Performs a bounded BFS over operand directory trees for recursive link-following commands.
/// Any nested symlink escaping the run/project escalates to `fs.read.outside` (90) or
/// `fs.read.secrets` (101); exceeding `MAX_SYMLINK_WALK_ENTRIES` conservatively returns 90.
/// Results are memoized per canonical root within a single classification.
fn walk_for_escaping_symlinks(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    operands: &[String],
    elevated: bool,
    resolver: &dyn LevelResolver,
) -> Option<Classification> {
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let mut best: Option<Classification> = None;

    let mut consider = |mut c: Classification| -> bool {
        if c.level > 1 {
            c.elevated |= elevated;
            if c.elevated {
                c.traits.insert(ActionTrait::Elevated);
            }
            if best.as_ref().is_none_or(|b| c.level > b.level) {
                best = Some(c);
            }
        }
        best.as_ref().is_some_and(|b| b.level >= ALWAYS_HUMAN)
    };

    let outcome_to_cls = |outcome: SymlinkWalkOutcome| -> Option<Classification> {
        let action_id = match outcome {
            SymlinkWalkOutcome::Clean => return None,
            SymlinkWalkOutcome::Outside => "fs.read.outside",
            SymlinkWalkOutcome::Sensitive => "fs.read.secrets",
        };
        matrix.action_by_id(action_id).map(|act| {
            build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                elevated,
                false,
            )
        })
    };

    let walk_deadline = ctx.eval_state.lock().ok().map(|mut s| {
        s.walk_deadline
            .get_or_insert_with(|| ctx.walk_deadline_from_now())
            .clone()
    });

    let mut seen_roots: BTreeSet<PathBuf> = BTreeSet::new();
    for op in operands {
        for r in resolve_logical_paths_ctx(op, cwd, ctx) {
            if r.unplaceable {
                continue;
            }
            if ctx.cached_is_symlink(&r.raw_joined) {
                let raw_s = r.raw_joined.to_string_lossy().into_owned();
                let cls = classify_read_single(matrix, ctx, &raw_s, &r, resolver);
                if consider(cls) {
                    return best;
                }
            }
            // Only walk directory trees that currently sit inside `run` or a read root; paths
            // already outside both are already escalated by `classify_read` and need not be
            // traversed on disk.
            if infer_path_scope(&r, ctx) != Some("run") && !is_in_read_root(&r, ctx) {
                continue;
            }
            let Ok(meta) = super::host_disk::metadata(&r.raw_joined) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let root_key = ctx
                .cached_canonicalize(&r.raw_joined)
                .unwrap_or_else(|| r.path.clone());
            if !seen_roots.insert(root_key.clone()) {
                continue;
            }
            if let Some(cached) = ctx
                .eval_state
                .lock()
                .ok()
                .and_then(|s| s.symlink_walk_cache.get(&root_key).copied())
            {
                if let Some(cls) = outcome_to_cls(cached) {
                    if consider(cls) {
                        return best;
                    }
                }
                continue;
            }

            let mut queue: VecDeque<PathBuf> = VecDeque::new();
            let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
            let mut visited_entries: usize = 0;
            let mut root_outcome = SymlinkWalkOutcome::Clean;
            visited_dirs.insert(root_key.clone());
            queue.push_back(r.raw_joined);

            'bfs: while let Some(dir) = queue.pop_front() {
                let Ok(entries) = super::read_meter::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    visited_entries += 1;
                    let over_count = visited_entries > MAX_SYMLINK_WALK_ENTRIES;
                    // Time is noted only when it alone stops the walk: no escape found yet (that
                    // one stands whatever the clock says). The clock is read at 256 and 512
                    // entries, never past the cap: the walk stops at 513.
                    let timed_out = (visited_entries & 255) == 0
                        && walk_deadline.as_ref().is_some_and(WalkDeadline::passed);
                    if timed_out && root_outcome == SymlinkWalkOutcome::Clean {
                        ctx.note_out_of_time(OutOfTime::LinkWalk);
                    }
                    if over_count || timed_out {
                        if root_outcome == SymlinkWalkOutcome::Clean {
                            root_outcome = SymlinkWalkOutcome::Outside;
                        }
                        break 'bfs;
                    }
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    let ep = entry.path();
                    if ft.is_symlink() {
                        let ep_s = ep.to_string_lossy().into_owned();
                        let er = ResolvedPath {
                            path: normalize_path(&ep),
                            raw_joined: ep.clone(),
                            unplaceable: false,
                            expanded_raw: ep_s.clone(),
                        };
                        let cls = classify_read_single(matrix, ctx, &ep_s, &er, resolver);
                        let is_inside = cls.level <= 1;
                        if cls.level >= ALWAYS_HUMAN {
                            root_outcome = SymlinkWalkOutcome::Sensitive;
                            break 'bfs;
                        } else if cls.level > 1 && root_outcome == SymlinkWalkOutcome::Clean {
                            root_outcome = SymlinkWalkOutcome::Outside;
                        }
                        // Follow in-run directory symlinks too so chained symlinks (`a -> b`, `b/hl -> ~`) are caught.
                        if is_inside {
                            if let Some(canon) = ctx.cached_canonicalize(&ep) {
                                if super::host_disk::is_dir(&canon)
                                    && visited_dirs.insert(canon.clone())
                                {
                                    queue.push_back(canon);
                                }
                            }
                        }
                    } else if ft.is_dir() && visited_dirs.insert(ep.clone()) {
                        queue.push_back(ep);
                    }
                }
            }

            if let Ok(mut s) = ctx.eval_state.lock() {
                s.symlink_walk_cache.insert(root_key, root_outcome);
            }
            if let Some(cls) = outcome_to_cls(root_outcome) {
                if consider(cls) {
                    return best;
                }
            }
        }
    }
    best
}

/// Fast pre-filter for filenames that match the shared H16 sensitive-file list (`.env*`, `.envrc`,
/// private keys, keystores, service-account JSONs, and credential files).
/// `.env.example`/`.env.sample`/`.env.template` are excluded per Decision 13.
fn is_sensitive_filename(name: &str) -> bool {
    if is_env_example_file(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.starts_with(".env*")
        || lower.starts_with(".env?")
        || lower.starts_with(".env[")
        || lower.ends_with(".env")
        || lower.ends_with(".env*")
        || lower == ".envrc"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".jks")
        || lower.ends_with(".keystore")
        || lower.ends_with(".kdbx")
        || lower.ends_with(".secret")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_dsa")
        || (lower.starts_with("service-account") && lower.ends_with(".json"))
        || matches!(
            lower.as_str(),
            ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".pgpass"
                | ".htpasswd"
                | ".git-credentials"
                | "credentials"
                | "credentials.json"
                | "credentials.toml"
                | "secrets.yml"
                | "secrets.yaml"
                | "secrets.json"
                | "master.key"
                | "kubeconfig"
                | "hosts.yml"
        )
}

/// Shared H16 sensitive-path predicate exposed for provider/git diff checks.
pub fn is_sensitive_path(path: &Path) -> bool {
    is_sensitive_file_path(path)
}

/// [`is_sensitive_path`] for a path as the system opens it, judged from `root` down. The path
/// is placed as the matcher places it (on Windows one spelling, `..` resolved, and the trailing
/// dots and spaces Windows drops removed). When it lies below `root`, only its part below
/// `root` is judged, so a checkout kept under a folder such as `.aws` is not all secret. A path
/// outside `root`, or with no `root`, is judged whole.
pub fn is_sensitive_path_below(path: &Path, root: Option<&Path>) -> bool {
    let placed = normalize_path(path);
    match root.and_then(|root| plat_path::below(&placed, &normalize_path(root))) {
        Some(rel) => is_sensitive_file_path(Path::new(&rel)),
        None => is_sensitive_file_path(&placed),
    }
}

/// Scans a searched directory (used by native `Grep` / `Glob` tools) for reachable sensitive
/// files, hard-linked / non-regular files in read roots, and escaping symlinks.
///
/// Returns `Some(Classification)` when the search must escalate (101 for protected/sensitive hits,
/// budget exhaustion, or symlink escapes out of a read root; 90 for non-secret symlink escapes out
/// of the run root), or `None` when the directory is clean.
pub fn scan_search_dir_for_protection(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    dir: &Path,
) -> Option<Classification> {
    let dir_key = ctx
        .cached_canonicalize(dir)
        .unwrap_or_else(|| normalize_path(dir));
    let in_rr = read_root_for_dir(dir, ctx).is_some() || read_root_for_dir(&dir_key, ctx).is_some();
    match walk_single_root_for_sensitive_files(
        matrix,
        ctx,
        dir,
        dir_key,
        true,
        false,
        &ShippedLevels,
    ) {
        TreeWalkOutcome::SensitiveFound => {
            if let Some(act) = matrix.action_by_id("fs.read.secrets") {
                return Some(build_classification(
                    matrix,
                    act,
                    &ShippedLevels,
                    MatchedBy::Rule,
                    0,
                    1,
                    false,
                    false,
                ));
            }
            return Some(unknown_classification(1));
        }
        TreeWalkOutcome::OverBudget => {
            return Some(unknown_classification(1));
        }
        TreeWalkOutcome::Clean => {}
    }
    let op = dir.to_string_lossy().into_owned();
    if let Some(cls) = walk_for_escaping_symlinks(matrix, ctx, &[op], false, &ShippedLevels) {
        if cls.level >= ALWAYS_HUMAN {
            return Some(cls);
        }
        if in_rr {
            return Some(unknown_classification(1));
        }
        return Some(cls);
    }
    None
}

/// Shared H16 sensitive-path predicate used uniformly by direct reads (`classify_read_single`),
/// recursive search/archive walks, `git show <rev>:path`, and git-index checks.
///
/// A literal part keeps the path rules (secret folders anywhere, a secret file name last), so a
/// folder named `credentials` is no secret; a part that is a pattern (`credentials*`, `.env*`)
/// gets the shared token rule ([`tamma_sensitive_paths::secret_place`]). The token rule's
/// allow-list holds here too: a public key (`id_rsa.pub`) is not secret unless a secret folder
/// holds it.
fn is_sensitive_file_path(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let name = if cfg!(windows) {
            windows_file_name_for_protection(name)
        } else {
            name
        };
        if is_env_example_file(name) {
            return false;
        }
        let public_key = name
            .to_ascii_lowercase()
            .ends_with(tamma_sensitive_paths::PUBLIC_KEY_EXTENSION);
        if is_sensitive_filename(name) && !public_key {
            return true;
        }
    }
    // The folder rules are the shared list's, so a folder cannot be secret here only.
    if cfg!(windows) {
        let cleaned = windows_path_for_protection(path);
        tamma_sensitive_paths::secret_place(&cleaned)
    } else {
        tamma_sensitive_paths::secret_place(path)
    }
}

/// Returns true if a `.gitignore` / `.git/info/exclude` file may contain a `!` negation rule
/// capable of un-ignoring hidden dotfiles in ripgrep (e.g. `!.env`, `!*`), or fails to read /
/// exceeds `MAX_GIT_CONFIG_BYTES` (fail closed). Benign template negations like `!.env.example`
/// and `!.gitkeep` are allowed.
fn gitignore_may_unignore_dotfile(path: &Path) -> bool {
    let meta = match super::host_disk::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
        Ok(m) => m,
    };
    if !meta.is_file() || meta.len() > MAX_GIT_CONFIG_BYTES {
        return true;
    }
    let Ok(content) = super::host_disk::read_to_string(path) else {
        return true;
    };
    for line in content.lines() {
        let t = line.trim();
        if let Some(neg) = t.strip_prefix('!') {
            let neg_lower = neg.trim().to_ascii_lowercase();
            let benign = matches!(
                neg_lower.as_str(),
                ".env.example"
                    | ".env.sample"
                    | ".env.template"
                    | "**/.env.example"
                    | "**/.env.sample"
                    | "**/.env.template"
                    | ".gitkeep"
                    | "**/.gitkeep"
            );
            if !benign {
                return true;
            }
        }
    }
    false
}

/// Walks a single directory tree without honouring `.gitignore` and without skipping
/// `node_modules`, `.git`, or `target` (except when `skip_dotfiles` is true for default `rg`
/// invocations with no `--hidden`/`-.`/`-u`/`-g` flags and no `.rgignore`/`.ignore` or
/// negating `.gitignore` files).
/// Cached per `(root, follow_links, skip_dotfiles)` in `PathEvalState` and bounded by
/// `ctx.tree_walk_entry_cap` (500k) and `ctx.walk_budget` (`MAX_WALK_DURATION`, 150ms).
fn walk_single_root_for_sensitive_files(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    root_raw: &Path,
    root_key: PathBuf,
    follow_links: bool,
    skip_dotfiles: bool,
    resolver: &dyn LevelResolver,
) -> TreeWalkOutcome {
    let read_root_norm = read_root_for_dir(root_raw, ctx)
        .or_else(|| read_root_for_dir(&root_key, ctx))
        .map(|p| normalize_path(&p));
    let in_read_root = read_root_norm.is_some();
    if skip_dotfiles {
        // Check ancestor directories up to `run_root` (or the enclosing read root) for
        // `.rgignore`, `.ignore`, or a `.gitignore` (and `.git/info/exclude`) with `!` negations
        // that can un-ignore hidden files like `!.env`.
        let mut cur = Some(root_raw);
        let run_root_norm = ctx.run_root.as_deref().map(normalize_path);
        while let Some(dir) = cur {
            if super::host_disk::exists(dir.join(".rgignore"))
                || super::host_disk::exists(dir.join(".ignore"))
                || gitignore_may_unignore_dotfile(&dir.join(".gitignore"))
                || gitignore_may_unignore_dotfile(&dir.join(".git/info/exclude"))
            {
                return walk_single_root_for_sensitive_files(
                    matrix,
                    ctx,
                    root_raw,
                    root_key,
                    follow_links,
                    false,
                    resolver,
                );
            }
            let dir_norm = normalize_path(dir);
            if run_root_norm
                .as_deref()
                .is_some_and(|root| plat_path::same(root, &dir_norm))
                || read_root_norm
                    .as_deref()
                    .is_some_and(|root| plat_path::same(root, &dir_norm))
            {
                break;
            }
            cur = dir.parent();
        }
    }

    if let Some(cached) = ctx.eval_state.lock().ok().and_then(|s| {
        s.tree_walk_cache
            .get(&(root_key.clone(), follow_links, skip_dotfiles))
            .copied()
    }) {
        return cached;
    }

    let entry_cap = ctx.tree_walk_entry_cap;
    let (prior_entries, walk_deadline) = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            let deadline = s
                .walk_deadline
                .get_or_insert_with(|| ctx.walk_deadline_from_now())
                .clone();
            (s.total_tree_walk_entries, deadline)
        })
        .unwrap_or_else(|| (0, ctx.walk_deadline_from_now()));

    if prior_entries >= entry_cap || ctx.note_if_past(&walk_deadline, OutOfTime::FolderWalk) {
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.tree_walk_cache.insert(
                (root_key, follow_links, skip_dotfiles),
                TreeWalkOutcome::OverBudget,
            );
        }
        return TreeWalkOutcome::OverBudget;
    }

    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut local_entries: usize = 0;
    let mut outcome = TreeWalkOutcome::Clean;
    let mut saw_rg_ignore_override = false;
    visited_dirs.insert(root_key.clone());
    queue.push_back(root_raw.to_path_buf());

    'bfs: while let Some(dir) = queue.pop_front() {
        let Ok(entries) = super::read_meter::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            local_entries += 1;
            let over_count = prior_entries.saturating_add(local_entries) > entry_cap;
            // Time is noted only when it alone stops the walk, not past the entry cap.
            let timed_out = !over_count
                && (local_entries & 63) == 0
                && ctx.note_if_past(&walk_deadline, OutOfTime::FolderWalk);
            if over_count || timed_out {
                outcome = TreeWalkOutcome::OverBudget;
                break 'bfs;
            }
            let ep = entry.path();
            if skip_dotfiles {
                if let Some(fname) = ep.file_name().and_then(|s| s.to_str()) {
                    if fname == ".rgignore"
                        || fname == ".ignore"
                        || (fname == ".gitignore" && gitignore_may_unignore_dotfile(&ep))
                    {
                        saw_rg_ignore_override = true;
                        break 'bfs;
                    }
                    if fname.starts_with('.') {
                        continue;
                    }
                }
            }
            if is_sensitive_file_path(&ep) {
                outcome = TreeWalkOutcome::SensitiveFound;
                break 'bfs;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if visited_dirs.insert(ep.clone()) {
                    queue.push_back(ep);
                }
                continue;
            }
            if in_read_root && !ft.is_symlink() && is_hardlinked_or_special_file(&ep) {
                outcome = TreeWalkOutcome::SensitiveFound;
                break 'bfs;
            }
            if ft.is_symlink() {
                // Check if the symlink points to a sensitive file (e.g., `n.txt -> .env` or `~/.ssh/id_rsa`).
                let ep_s = ep.to_string_lossy().into_owned();
                let er = ResolvedPath {
                    path: normalize_path(&ep),
                    raw_joined: ep.clone(),
                    unplaceable: false,
                    expanded_raw: ep_s.clone(),
                };
                let cls = classify_read_single(matrix, ctx, &ep_s, &er, resolver);
                if cls.level >= ALWAYS_HUMAN {
                    outcome = TreeWalkOutcome::SensitiveFound;
                    break 'bfs;
                }
                if follow_links {
                    if let Some(canon) = ctx.cached_canonicalize(&ep) {
                        if super::host_disk::is_dir(&canon) && visited_dirs.insert(canon.clone()) {
                            queue.push_back(canon);
                        }
                    }
                }
            }
        }
    }

    if let Ok(mut s) = ctx.eval_state.lock() {
        s.total_tree_walk_entries = s.total_tree_walk_entries.saturating_add(local_entries);
    }
    if saw_rg_ignore_override {
        // An inner `.rgignore` / `.ignore` could un-ignore `.env`; fall back to a full walk.
        let full = walk_single_root_for_sensitive_files(
            matrix,
            ctx,
            root_raw,
            root_key.clone(),
            follow_links,
            false,
            resolver,
        );
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.tree_walk_cache
                .insert((root_key, follow_links, skip_dotfiles), full);
        }
        return full;
    }
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.tree_walk_cache
            .insert((root_key, follow_links, skip_dotfiles), outcome);
    }
    outcome
}

/// Extracts path operands for `git grep` (skipping flags and the pattern operand).
fn extract_git_grep_paths(argv: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    let mut needs_pattern = true;
    for arg in argv.iter().skip(2) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg.as_str(), "-e" | "-f" | "--regexp" | "--file") {
                needs_pattern = false;
                skip_next = true;
                continue;
            }
            if arg.starts_with("--regexp=")
                || arg.starts_with("--file=")
                || (arg.starts_with("-e") && arg.len() > 2)
                || (arg.starts_with("-f") && arg.len() > 2)
            {
                needs_pattern = false;
                continue;
            }
            if matches!(
                arg.as_str(),
                "-A" | "-B" | "-C" | "-m" | "--max-count" | "--max-depth" | "--threads" | "-O"
            ) {
                skip_next = true;
            }
            continue;
        }
        if !after_dd && needs_pattern {
            needs_pattern = false;
            continue;
        }
        paths.push(arg.clone());
    }
    paths
}

/// Structural rule H10 + H14 + H15 + M5 + M6 + M7: bounded walk over recursive search commands
/// (`grep -r`/`-R`/`-d recurse`/`--directories=recurse`, ANY `rg`, `ag`, `ack`, `git grep`,
/// `git diff --no-index <dir>`, `diff -r`) and recursive archive/copy commands (`tar -c`, `zip`,
/// `cp -r`/`-R`, `rsync -r/-a`). Ignores all exclude/include/glob/ignore filters and does not skip
/// `node_modules`, `.git`, or `target`:
/// - M6: reachable secret file in a recursive search -> 85 (`shell.run`); in an archive/copy or
///   direct `$HOME`/`/` search -> 101 (`fs.read.secrets`)
/// - walk over budget -> `shell.run` (85)
/// - clean within budget -> `None` (keeps command's normal level).
fn walk_recursive_search_targets(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    cmd0: &str,
    argv: &[String],
    elevated: bool,
    resolver: &dyn LevelResolver,
) -> Option<Classification> {
    let mut follow_links = false;
    let mut is_search_cmd = false;
    let mut operands: Vec<String>;

    match cmd0 {
        "grep" | "egrep" | "fgrep" => {
            is_search_cmd = true;
            let mut recursive = false;
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'r')) {
                    recursive = true;
                }
                if a == "--dereference-recursive"
                    || (!a.starts_with("--") && short_flag_contains(a, 'R'))
                {
                    recursive = true;
                    follow_links = true;
                }
                if !a.starts_with("--") && short_flag_contains(a, 'S') {
                    follow_links = true;
                }
                if a == "-d" || a == "--directories" {
                    if argv.get(i + 1).map(String::as_str) == Some("recurse") {
                        recursive = true;
                    }
                    i += 2;
                    continue;
                }
                if a == "-drecurse" || a == "--directories=recurse" {
                    recursive = true;
                }
                i += 1;
            }
            if !recursive {
                return None;
            }
            operands = extract_read_command_paths("grep", argv);
            if operands.is_empty() {
                operands.push(".".to_owned());
            }
        }
        "rg" => {
            is_search_cmd = true;
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--follow" || (!a.starts_with("--") && short_flag_contains(a, 'L')));
            operands = extract_read_command_paths("rg", argv);
            if operands.is_empty() {
                operands.push(".".to_owned());
            }
        }
        "ag" | "ack" => {
            is_search_cmd = true;
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--follow" || (!a.starts_with("--") && short_flag_contains(a, 'f')));
            let mut pos = Vec::new();
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && a.starts_with('-') {
                    continue;
                }
                pos.push(a.clone());
            }
            operands = if pos.len() > 1 {
                pos[1..].to_vec()
            } else {
                vec![".".to_owned()]
            };
        }
        "git" if argv.get(1).map(String::as_str) == Some("grep") => {
            is_search_cmd = true;
            let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
            let raw_ops = extract_git_grep_paths(argv);
            // Keep any operand that resolves to an existing directory; if none (e.g. bare `git grep KEY`
            // or `git grep KEY HEAD~1`), walk `.` so secrets in the workspace are still checked.
            let existing_dirs: Vec<String> = raw_ops
                .into_iter()
                .filter(|op| {
                    resolve_logical_paths_ctx(op, cwd, ctx).iter().any(|r| {
                        !r.unplaceable
                            && super::host_disk::metadata(&r.raw_joined).is_ok_and(|m| m.is_dir())
                    })
                })
                .collect();
            operands = if existing_dirs.is_empty() {
                vec![".".to_owned()]
            } else {
                existing_dirs
            };
        }
        // H14 + H26 + H28: `git diff --no-index <a> <b>` (explicit or implicit when 2 operands
        // include a path outside / climbing above the repo work tree) prints full file contents of
        // directory operands recursively (including dotfiles) -> 101 when a secret is present.
        "git" if git_diff_is_effective_no_index(argv, ctx) => {
            let operands_raw = extract_git_diff_operands(argv);
            operands = operands_raw.into_iter().map(str::to_owned).collect();
            if operands.is_empty() {
                return None;
            }
        }
        "tar" | "bsdtar" | "gtar" if is_tar_create(cmd0, argv) => {
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    matches!(a.as_str(), "-h" | "-L" | "--dereference")
                        || (!a.starts_with("--")
                            && (short_flag_contains(a, 'h') || short_flag_contains(a, 'L')))
                });
            operands = extract_copy_move_archive_sources(cmd0, argv);
            if operands.is_empty() {
                return None;
            }
        }
        "zip" => {
            let no_deref = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    a == "--symlinks" || (!a.starts_with("--") && short_flag_contains(a, 'y'))
                });
            follow_links = !no_deref;
            operands = parse_zip_output_and_sources(argv).1;
            if operands.is_empty() {
                return None;
            }
        }
        "cp" => {
            // H15: On macOS/BSD, `-r` (and `-R` without `-P`/`-a`) follows symlinks.
            let mut recursive = false;
            let mut cp_follows = false;
            for a in argv.iter().skip(1).take_while(|a| a.as_str() != "--") {
                if a == "--recursive" {
                    recursive = true;
                    cp_follows = true;
                } else if a == "--archive" || a == "--no-dereference" {
                    if a == "--archive" {
                        recursive = true;
                    }
                    cp_follows = false;
                } else if a == "--dereference" {
                    cp_follows = true;
                } else if a.starts_with('-') && !a.starts_with("--") {
                    for ch in a.chars().skip(1) {
                        match ch {
                            'r' | 'R' => {
                                recursive = true;
                                cp_follows = true;
                            }
                            'L' | 'H' => cp_follows = true,
                            'P' => cp_follows = false,
                            'a' => {
                                recursive = true;
                                cp_follows = false;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if !recursive {
                return None;
            }
            follow_links = cp_follows;
            operands = extract_copy_move_archive_sources("cp", argv);
            if operands.is_empty() {
                return None;
            }
        }
        "rsync" => {
            let recursive = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    matches!(a.as_str(), "--recursive" | "--archive")
                        || (!a.starts_with("--")
                            && (short_flag_contains(a, 'r') || short_flag_contains(a, 'a')))
                });
            if !recursive {
                return None;
            }
            follow_links = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    matches!(
                        a.as_str(),
                        "--copy-links"
                            | "--copy-unsafe-links"
                            | "--copy-dirlinks"
                            | "--keep-dirlinks"
                    ) || (!a.starts_with("--")
                        && (short_flag_contains(a, 'L')
                            || short_flag_contains(a, 'k')
                            || short_flag_contains(a, 'K')))
                });
            operands = extract_copy_move_archive_sources("rsync", argv);
            if operands.is_empty() {
                return None;
            }
        }
        "diff" => {
            is_search_cmd = true;
            // GNU `diff -r` follows symlinks unless `--no-dereference` is given.
            // Only before `--`: after it `--no-dereference` is a folder name.
            follow_links = !argv
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--no-dereference");
            let recursive = argv
                .iter()
                .skip(1)
                .take_while(|a| a.as_str() != "--")
                .any(|a| {
                    a == "--recursive" || (!a.starts_with("--") && short_flag_contains(a, 'r'))
                });
            if !recursive {
                return None;
            }
            let mut pos = Vec::new();
            let mut after_dd = false;
            for a in argv.iter().skip(1) {
                if !after_dd && a == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && a.starts_with('-') {
                    continue;
                }
                pos.push(a.clone());
            }
            operands = pos;
            if operands.is_empty() {
                return None;
            }
        }
        _ => return None,
    }

    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let home_norm = ctx.home_dir.as_deref().map(normalize_path);
    let rg_inspects_hidden = cmd0 != "rg"
        || ctx.inherited_env.may_be_non_empty("RIPGREP_CONFIG_PATH")
        || argv
            .iter()
            .skip(1)
            .take_while(|a| a.as_str() != "--")
            .any(|a| {
                matches!(
                    a.as_str(),
                    "--hidden"
                        | "--no-ignore"
                        | "--no-ignore-dot"
                        | "--no-ignore-vcs"
                        | "--no-ignore-files"
                        | "--no-ignore-global"
                        | "--no-ignore-parent"
                        | "--no-ignore-exclude"
                        | "--unrestricted"
                        | "-g"
                        | "--glob"
                        | "--iglob"
                        | "--glob-case-insensitive"
                        | "--ignore-file"
                ) || a.starts_with("--glob=")
                    || a.starts_with("--iglob=")
                    || a.starts_with("--ignore-file=")
                    || (a.starts_with("-g") && a.len() > 2)
                    || (!a.starts_with("--")
                        && a.len() > 1
                        && a.starts_with('-')
                        // `-.` is rg's short `--hidden`, in any short-flag group.
                        && (a.contains('.')
                            || short_flag_contains(a, 'u')
                            || short_flag_contains(a, 'g')))
            });
    let skip_dotfiles = cmd0 == "rg" && !rg_inspects_hidden;
    let mut saw_search_sensitive = false;
    let mut seen_roots: BTreeSet<PathBuf> = BTreeSet::new();

    for op in &operands {
        for r in resolve_logical_paths_ctx(op, cwd, ctx) {
            if r.unplaceable {
                continue;
            }
            // LOW: Searching hidden files in `$HOME` (`rg --hidden foo ~`, `grep -r foo ~`) or
            // archiving `$HOME` / `/` directly reaches `~/.ssh`, `~/.aws`, etc. -> `fs.read.secrets` (101)
            // without crawling outside on disk. Plain `rg --files ~` stays `fs.read.outside` (90).
            if rg_inspects_hidden
                && (r.path == Path::new("/") || home_norm.as_deref().is_some_and(|h| r.path == h))
            {
                if let Some(act) = matrix.action_by_id("fs.read.secrets") {
                    return Some(build_classification(
                        matrix,
                        act,
                        resolver,
                        MatchedBy::Rule,
                        0,
                        1,
                        elevated,
                        false,
                    ));
                }
            }
            // M7: Walk every root whose scope isn't `outside` (covers `run`, `project`, and
            // `read_roots` — checking BOTH lexical and canonical starting paths so an alias or
            // symlink pointing into a read root still runs the secret scan and stays at 101).
            let canon_opt = ctx.cached_canonicalize(&r.raw_joined);
            let canon_in_rr = canon_opt.as_deref().is_some_and(|c| {
                let c_res = ResolvedPath {
                    path: normalize_path(c),
                    raw_joined: c.to_path_buf(),
                    unplaceable: false,
                    expanded_raw: c.to_string_lossy().into_owned(),
                };
                is_in_read_root(&c_res, ctx)
            });
            let in_run_or_project = matches!(infer_path_scope(&r, ctx), Some("run" | "project"));
            let in_rr = is_in_read_root(&r, ctx) || canon_in_rr;
            if !in_run_or_project && !in_rr {
                continue;
            }
            let walk_root = canon_opt.as_deref().unwrap_or(&r.raw_joined);
            let Ok(meta) = super::host_disk::metadata(walk_root) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let root_key = canon_opt.clone().unwrap_or_else(|| r.path.clone());
            if !seen_roots.insert(root_key.clone()) {
                continue;
            }
            match walk_single_root_for_sensitive_files(
                matrix,
                ctx,
                walk_root,
                root_key,
                follow_links,
                skip_dotfiles,
                resolver,
            ) {
                TreeWalkOutcome::SensitiveFound => {
                    if is_search_cmd && !in_rr {
                        // M6: Reachable sensitive file in a recursive search inside the run
                        // folder -> 85 (asks by default, overridable by dial; direct `cat .env`
                        // and any sensitive hit inside a read root stay 101).
                        saw_search_sensitive = true;
                    } else if let Some(act) = matrix.action_by_id("fs.read.secrets") {
                        return Some(build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            elevated,
                            false,
                        ));
                    }
                }
                TreeWalkOutcome::OverBudget => {
                    // An incomplete sensitive-file walk could have missed a secret file (e.g.
                    // `.env` in an archive or recursive search target); fail closed at
                    // ALWAYS_HUMAN (101), never downgrade to a lower fallback level (85/90).
                    return Some(unknown_classification(1));
                }
                TreeWalkOutcome::Clean => {}
            }
        }
    }

    if saw_search_sensitive {
        return Some(bash_fallback(matrix, ctx, resolver, elevated, true, 0, 1));
    }
    None
}

/// Shell-single-quotes a slice of argv tokens so they round-trip losslessly into `classify_bash_depth`.
fn shell_quote_argv(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|t| {
            if t.is_empty() {
                "''".to_owned()
            } else {
                format!("'{}'", t.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extracts inner command argvs from `find` `-exec` / `-execdir` / `-ok` / `-okdir` predicates.
/// Substitutes `{}` placeholders with the first `find` start path (or `.`) so path scope is preserved.
fn extract_find_exec_commands(argv: &[String]) -> Vec<Vec<String>> {
    let start_paths = extract_find_start_paths(argv);
    let placeholder = start_paths.first().map(String::as_str).unwrap_or(".");
    let mut cmds = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        if matches!(argv[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            i += 1;
            let mut inner = Vec::new();
            while i < argv.len() && !matches!(argv[i].as_str(), ";" | "+") {
                let tok = if argv[i].contains("{}") {
                    argv[i].replace("{}", placeholder)
                } else {
                    argv[i].clone()
                };
                inner.push(tok);
                i += 1;
            }
            if !inner.is_empty() {
                cmds.push(inner);
            }
            if i < argv.len() {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    cmds
}

/// Extracts file write targets from `find` `-fprint` / `-fprint0` / `-fprintf` / `-fls` predicates.
fn extract_find_write_targets(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        match argv[i].as_str() {
            "-fprint" | "-fprint0" | "-fls" => {
                if let Some(target) = argv.get(i + 1) {
                    if target != "/dev/null" {
                        out.push(target.clone());
                    }
                }
                i += 2;
            }
            "-fprintf" => {
                if let Some(target) = argv.get(i + 1) {
                    if target != "/dev/null" {
                        out.push(target.clone());
                    }
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    out
}

struct SedInspection {
    write_targets: Vec<String>,
    read_targets: Vec<String>,
    /// True if any script command/syntax is NOT on the strict read-only allowlist (floors at >= 85).
    is_opaque: bool,
}

/// Structural rule A4 + B5: allowlist parser for `sed` scripts.
/// Read-only allowlist: `p P = l q Q d D n N g G h H x b t T : #`, `{`/`}` blocks, `y///`, and
/// `s///` with flags restricted to `[gpiIMm0-9]`. Parses `/re/`, `\cREc`, `first~step`, `0,/re/`,
/// `,+N`, `$`, `!` addresses. Anything outside the allowlist (`w W r R e F v z`, `-f`, unknown,
/// unbalanced `{}`) sets `is_opaque = true` and extracts `w`/`W`/`s///w` write targets and `r`/`R`
/// read targets so writes/reads escalate to 90/101.
fn inspect_sed_scripts(argv: &[String]) -> SedInspection {
    let mut scripts = Vec::new();
    let mut after_dd = false;
    let mut has_explicit_script = false;
    let mut positional = Vec::new();
    let mut has_uninspectable_script_file = false;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') && arg != "-" {
            if matches!(arg, "-e" | "--expression") {
                has_explicit_script = true;
                if let Some(s) = argv.get(i + 1) {
                    scripts.push(s.as_str());
                }
                i += 2;
                continue;
            }
            if let Some(s) = arg.strip_prefix("--expression=") {
                has_explicit_script = true;
                scripts.push(s);
                i += 1;
                continue;
            }
            if !arg.starts_with("--") {
                if let Some(idx) = arg[1..].find('e') {
                    has_explicit_script = true;
                    let after_e = &arg[2 + idx..];
                    if !after_e.is_empty() {
                        scripts.push(after_e);
                        i += 1;
                    } else {
                        if let Some(s) = argv.get(i + 1) {
                            scripts.push(s.as_str());
                        }
                        i += 2;
                    }
                    continue;
                }
            }
            if matches!(arg, "-f" | "--file")
                || (!arg.starts_with("--") && short_flag_contains(arg, 'f'))
            {
                has_explicit_script = true;
                has_uninspectable_script_file = true;
                i += 2;
                continue;
            }
            if arg.starts_with("--file=") {
                has_explicit_script = true;
                has_uninspectable_script_file = true;
                i += 1;
                continue;
            }
            if (arg == "-i"
                || (!arg.starts_with("--")
                    && arg.ends_with('i')
                    && arg[1..].bytes().all(|b| b.is_ascii_alphabetic())))
                && argv.get(i + 1).is_some_and(|next| next.is_empty())
            {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(arg);
        i += 1;
    }
    if !has_explicit_script {
        if let Some(first) = positional.first() {
            scripts.push(first);
        }
    }

    let mut write_targets = Vec::new();
    let mut read_targets = Vec::new();
    let mut is_opaque = has_uninspectable_script_file || scripts.is_empty();
    for script in scripts {
        if !parse_sed_script_allowlist(script, &mut write_targets, &mut read_targets) {
            is_opaque = true;
        }
    }
    SedInspection {
        write_targets,
        read_targets,
        is_opaque,
    }
}

/// Parses one `sed` script strictly against the read-only allowlist. Returns `true` ONLY if every
/// command in the script is allowlisted; always extracts any `w`/`W`/`s///w` write targets and
/// `r`/`R` read targets even inside `{ ... }` blocks or after arbitrary addresses.
fn parse_sed_script_allowlist(
    script: &str,
    write_targets: &mut Vec<String>,
    read_targets: &mut Vec<String>,
) -> bool {
    let bytes = script.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut all_allowed = true;

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b';') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'}' {
            if brace_depth == 0 {
                all_allowed = false;
            } else {
                brace_depth -= 1;
            }
            i += 1;
            continue;
        }

        // Parse 0, 1, or 2 addresses (`N`, `N~M`, `$`, `/re/`, `\cREc`, `,+N`, `,~N`) + optional `!`.
        i = skip_sed_addresses(script, i);
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let cmd = bytes[i];
        i += 1;
        match cmd {
            b'{' => {
                brace_depth += 1;
            }
            b'}' => {
                if brace_depth == 0 {
                    all_allowed = false;
                } else {
                    brace_depth -= 1;
                }
            }
            b'p' | b'P' | b'=' | b'l' | b'd' | b'D' | b'n' | b'N' | b'g' | b'G' | b'h' | b'H'
            | b'x' => {
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                if i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    all_allowed = false;
                    while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'}') {
                        i += 1;
                    }
                }
            }
            b'q' | b'Q' => {
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                // Optional numeric exit status.
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                    i += 1;
                }
                if i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    all_allowed = false;
                    while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'}') {
                        i += 1;
                    }
                }
            }
            b'b' | b't' | b'T' | b':' => {
                // Label name up to `;`, `\n`, `}`, `#`, or EOF.
                while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    i += 1;
                }
            }
            b's' => {
                // `s<delim><pat><delim><repl><delim><flags>`
                if i >= bytes.len() || matches!(bytes[i], b'\n' | b'\\') {
                    return false;
                }
                let delim = bytes[i];
                i += 1;
                let Some(next) = skip_sed_delimited(bytes, i, delim, true) else {
                    return false;
                };
                let Some(after_repl) = skip_sed_delimited(bytes, next, delim, false) else {
                    return false;
                };
                i = after_repl;
                // Scan flags up to `;`, `\n`, `}`, `#`, or EOF.
                while i < bytes.len() && !matches!(bytes[i], b';' | b'\n' | b'\r' | b'}' | b'#') {
                    let f = bytes[i];
                    if f == b'w' || f == b'W' {
                        all_allowed = false;
                        i += 1;
                        let target_start = i;
                        while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'}') {
                            i += 1;
                        }
                        let target = script[target_start..i].trim();
                        if !target.is_empty() && target != "/dev/null" {
                            write_targets.push(target.to_owned());
                        }
                        break;
                    }
                    if !matches!(
                        f,
                        b'g' | b'p' | b'i' | b'I' | b'M' | b'm' | b'0'..=b'9' | b' ' | b'\t'
                    ) {
                        all_allowed = false;
                    }
                    i += 1;
                }
            }
            b'y' => {
                if i >= bytes.len() || matches!(bytes[i], b'\n' | b'\\') {
                    return false;
                }
                let delim = bytes[i];
                i += 1;
                let Some(next) = skip_sed_delimited(bytes, i, delim, false) else {
                    return false;
                };
                let Some(after_dst) = skip_sed_delimited(bytes, next, delim, false) else {
                    return false;
                };
                i = after_dst;
            }
            b'w' | b'W' => {
                // `w <file>`, `w<file>` (no space!), `W <file>` -> write target + NOT read-only!
                all_allowed = false;
                let target_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'}') {
                    i += 1;
                }
                let target = script[target_start..i].trim();
                if !target.is_empty() && target != "/dev/null" {
                    write_targets.push(target.to_owned());
                }
            }
            b'r' | b'R' => {
                // `r <file>`, `r<file>`, `R <file>` -> read target + NOT read-only!
                all_allowed = false;
                let target_start = i;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r' | b'}') {
                    i += 1;
                }
                let target = script[target_start..i].trim();
                if !target.is_empty() && target != "/dev/null" {
                    read_targets.push(target.to_owned());
                }
            }
            _ => {
                // `e`, `F`, `v`, `z`, `a`, `i`, `c`, or unknown command -> NOT read-only!
                all_allowed = false;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b';' | b'}') {
                    i += 1;
                }
            }
        }
    }
    all_allowed && brace_depth == 0
}

fn skip_sed_delimited(
    bytes: &[u8],
    mut i: usize,
    delim: u8,
    handle_char_class: bool,
) -> Option<usize> {
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_class {
            // Structural rule C1 / H7: inside POSIX/BSD/GNU sed `[...]`, `\` is literal (NEVER an
            // escape). Handle POSIX nested `[:cls:]`, `[.x.]`, and `[=x=]`.
            if b == b'[' && matches!(bytes.get(i + 1), Some(b':' | b'.' | b'=')) {
                let tag = bytes[i + 1];
                let mut j = i + 2;
                while j + 1 < bytes.len() && !(bytes[j] == tag && bytes[j + 1] == b']') {
                    j += 1;
                }
                if j + 1 < bytes.len() {
                    i = j + 2;
                    continue;
                }
            }
            if b == b']' {
                in_class = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if handle_char_class && b == b'[' {
            in_class = true;
            i += 1;
            if bytes.get(i) == Some(&b'^') {
                i += 1;
            }
            if bytes.get(i) == Some(&b']') {
                i += 1;
            }
            continue;
        }
        if b == delim {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn skip_one_sed_address(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    match bytes[i] {
        b'/' => skip_sed_delimited(bytes, i + 1, b'/', true),
        b'\\' => {
            // Alternate regex address `\cREc` (e.g. `\%x%`).
            let delim = *bytes.get(i + 1)?;
            if delim == b'\n' {
                return None;
            }
            skip_sed_delimited(bytes, i + 2, delim, true)
        }
        b'$' => Some(i + 1),
        b'+' | b'~' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            Some(i)
        }
        b'0'..=b'9' => {
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            // GNU step address `first~step` (e.g. `1~2`).
            if bytes.get(i) == Some(&b'~') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            Some(i)
        }
        _ => None,
    }
}

fn skip_sed_addresses(script: &str, mut i: usize) -> usize {
    let bytes = script.as_bytes();
    if let Some(after_first) = skip_one_sed_address(bytes, i) {
        i = after_first;
        // Skip optional regex address flags `I`/`M` after `/re/` or `\cREc`.
        while i < bytes.len() && matches!(bytes[i], b'I' | b'M') {
            i += 1;
        }
        let mut probe = i;
        while probe < bytes.len() && matches!(bytes[probe], b' ' | b'\t') {
            probe += 1;
        }
        if bytes.get(probe) == Some(&b',') {
            if let Some(after_second) = skip_one_sed_address(bytes, probe + 1) {
                i = after_second;
                while i < bytes.len() && matches!(bytes[i], b'I' | b'M') {
                    i += 1;
                }
            }
        }
    }
    loop {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if bytes.get(i) == Some(&b'!') {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Inspects `awk` program text for output redirections (`> "file"` / `>> "file"`) and
/// dangerous side-effect constructs (`system(`, `| "`, `getline <`, `-f`, `-i`, `-l`, etc.).
fn inspect_awk_program(argv: &[String]) -> (Vec<String>, bool) {
    let mut after_dd = false;
    let mut has_unsafe_opt = false;
    let mut program: Option<&str> = None;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if arg == "-F" {
                if argv.get(i + 1).is_none() {
                    has_unsafe_opt = true;
                    break;
                }
                i += 2;
                continue;
            }
            if arg.starts_with("-F") {
                i += 1;
                continue;
            }
            if arg == "-v" {
                let Some(val) = argv.get(i + 1) else {
                    has_unsafe_opt = true;
                    break;
                };
                if super::command_map::awk_var_assign_name_ok(val).is_none() {
                    has_unsafe_opt = true;
                }
                i += 2;
                continue;
            }
            if let Some(rest) = arg.strip_prefix("-v") {
                if super::command_map::awk_var_assign_name_ok(rest).is_none() {
                    has_unsafe_opt = true;
                }
                i += 1;
                continue;
            }
            // Any other option (`-f`/`--file`, `-i`/`--include`, `-l`/`--load`, `-e`, etc.)
            // may execute external scripts, edit files in place, or load extensions.
            has_unsafe_opt = true;
            if matches!(
                arg,
                "-f" | "--file" | "-i" | "--include" | "-l" | "--load" | "-e"
            ) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if !has_unsafe_opt && program.is_none() {
            program = Some(arg);
        }
        break;
    }

    let mut write_targets = Vec::new();
    let mut is_opaque_or_mutating = has_unsafe_opt;
    if let Some(prog) = program {
        // The full program check (system with any spacing, pipes, print redirections to any
        // target, getline, comments), not only the literal shapes below.
        if !super::command_map::awk_program_is_safe(prog) {
            is_opaque_or_mutating = true;
        }
        // Scan for `> "path"` or `>> "path"` literals inside the awk program.
        let bytes = prog.as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            if bytes[j] == b'>' {
                let mut k = j + 1;
                if bytes.get(k) == Some(&b'>') {
                    k += 1;
                }
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'"') {
                    let start = k + 1;
                    let mut end = start;
                    while end < bytes.len() && bytes[end] != b'"' {
                        if bytes[end] == b'\\' && end + 1 < bytes.len() {
                            end += 2;
                            continue;
                        }
                        end += 1;
                    }
                    let target = &prog[start..end];
                    if !target.is_empty() && target != "/dev/null" {
                        write_targets.push(target.to_owned());
                        is_opaque_or_mutating = true;
                    }
                    j = end.saturating_add(1);
                    continue;
                }
            }
            j += 1;
        }
    }
    (write_targets, is_opaque_or_mutating)
}

/// Returns true if `perl` is invoked with in-place editing (`-i`, `-i.bak`, `-pi`, `-pie`,
/// `-0pi`, `-0777pi`, `-pi123`, …). Each option word is walked as perl reads it
/// ([`perl_option_split`]): the plain flags before the first option that takes a value (digits
/// such as `-0`'s octal value included) are skipped, so an `i` anywhere among them, or as that
/// option, is the in-place switch. The value words of `-e`/`-E`/`-I` are code or a folder, not
/// switches. Every word is looked at (not only those before the first operand), so a misplaced
/// `-i` still counts: this only ever widens what asks.
fn perl_is_in_place(argv: &[String]) -> bool {
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg.starts_with("--") || arg == "-" {
            continue;
        }
        let body = &arg[1..];
        match perl_option_split(body) {
            Some((flags, opt, value)) => {
                if opt == 'i' || flags.contains('i') {
                    return true;
                }
                if value.is_empty() && perl_option_takes_next_word(opt) {
                    args.next();
                }
            }
            None => {
                if body.contains('i') {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether every `-i` in `perl`'s options stands alone or ends its cluster (`-i`, `-pi`): perl
/// reads what follows `i` in a cluster as the backup file suffix (`-pie` is `-p -ie`), which
/// writes a file of its own beside each one edited.
fn perl_in_place_has_no_suffix(argv: &[String]) -> bool {
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        // Switches end at `--`, `-` (standard input) or the first operand.
        if arg == "--" || arg == "-" || !arg.starts_with('-') {
            break;
        }
        if arg.starts_with("--") {
            continue;
        }
        let Some((_, opt, value)) = perl_option_split(&arg[1..]) else {
            continue;
        };
        // `-i` must end its word: anything after it is the backup suffix (`-pie`, `-i.bak`).
        if opt == 'i' && !value.is_empty() {
            return false;
        }
        if value.is_empty() && perl_option_takes_next_word(opt) {
            args.next();
        }
    }
    true
}

/// One word of `perl`'s short options, `-` dropped: the plain flags before the first option
/// that reads a value, that option, and the rest of the word (its value, maybe empty). `None`
/// when the whole word is plain flags. `-i`, `-F`, `-x`, `-C`, `-D`, `-M` and `-m` read the
/// rest of the word (`-pie` is `-p` and `-i` with the suffix `e`; `-CI` is `-C` with `I`), as do
/// `-V:…` and `-d:…`/`-d=…`/`-dt:…`/`-dt=…`; a bare `-V` or `-d`/`-dt` is a flag and the word
/// goes on (`-Ves/a/b/` runs `s/a/b/`). `-e`, `-E` and `-I` read the rest, or else the next
/// word ([`perl_option_takes_next_word`]).
fn perl_option_split(body: &str) -> Option<(&str, char, &str)> {
    body.char_indices().find_map(|(at, opt)| {
        let rest = &body[at + opt.len_utf8()..];
        let reads = match opt {
            'e' | 'E' | 'i' | 'F' | 'x' | 'I' | 'M' | 'm' | 'C' | 'D' => true,
            'V' => rest.starts_with(':'),
            'd' => rest.starts_with([':', '=']) || rest.starts_with("t:") || rest.starts_with("t="),
            _ => false,
        };
        reads.then(|| (&body[..at], opt, rest))
    })
}

/// Whether perl's option `opt`, with nothing after it in its word, takes the next word as its
/// value: only `-e`, `-E` and `-I`. (`-M`/`-m` with no module is an error, not a read of the
/// next word.)
fn perl_option_takes_next_word(opt: char) -> bool {
    matches!(opt, 'e' | 'E' | 'I')
}

/// Whether a `git diff` line turns both the external diff and the text conversion programs off
/// itself (`--no-ext-diff --no-textconv`). Only words before `--` are options: after it the
/// same words are paths, and the repository's programs still run (#591). As in git, the last of
/// `--ext-diff` / `--no-ext-diff` (and of `--textconv` / `--no-textconv`) wins.
fn diff_programs_off_by_flags(argv: &[String]) -> bool {
    let (no_ext_diff, no_textconv) = argv.iter().take_while(|a| a.as_str() != "--").fold(
        (false, false),
        |(ext, conv), a| match a.as_str() {
            "--no-ext-diff" => (true, conv),
            "--ext-diff" => (false, conv),
            "--no-textconv" => (ext, true),
            "--textconv" => (ext, false),
            _ => (ext, conv),
        },
    );
    no_ext_diff && no_textconv
}

#[cfg(test)]
mod diff_programs_off_tests {
    use super::diff_programs_off_by_flags;

    fn v(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn only_words_before_dd_are_options() {
        assert!(diff_programs_off_by_flags(&v(
            "git diff --no-ext-diff --no-textconv HEAD~1 -- a"
        )));
        assert!(diff_programs_off_by_flags(&v(
            "git diff --no-ext-diff --no-textconv HEAD~1"
        )));
        for line in [
            "git diff HEAD~1 -- --no-ext-diff --no-textconv",
            "git diff --no-ext-diff HEAD~1 -- --no-textconv",
            "git diff --no-textconv HEAD~1 -- --no-ext-diff",
            "git diff HEAD~1 -- -- --no-ext-diff --no-textconv",
            "git diff --no-ext-diff HEAD~1",
            "git diff --no-ext-diff --no-textconv --ext-diff HEAD~1",
            "git diff --no-ext-diff --no-textconv --textconv HEAD~1",
        ] {
            assert!(!diff_programs_off_by_flags(&v(line)), "{line}");
        }
        assert!(diff_programs_off_by_flags(&v(
            "git diff --ext-diff --textconv --no-ext-diff --no-textconv HEAD~1"
        )));
    }
}

/// Returns `true` when `cmd0` explicitly supports `--` with path-checked operands after `--`.
fn command_allows_double_dash_paths(cmd0: &str, argv: &[String]) -> bool {
    match cmd0 {
        "ls" | "cat" | "head" | "tail" | "wc" | "rg" | "grep" | "egrep" | "fgrep" | "sed"
        | "mkdir" | "touch" | "cp" | "mv" | "ln" | "rm" | "rmdir" | "unlink" | "tee" | "chmod"
        | "chown" | "chgrp" => true,
        "git" => argv.get(1).is_some_and(|sub| {
            matches!(
                sub.as_str(),
                "status"
                    | "diff"
                    | "log"
                    | "show"
                    | "shortlog"
                    | "blame"
                    | "rev-parse"
                    | "describe"
                    | "rev-list"
                    | "ls-files"
                    | "ls-tree"
                    | "merge-base"
                    | "cat-file"
                    | "range-diff"
                    | "diff-tree"
                    | "diff-files"
                    | "diff-index"
                    | "whatchanged"
                    | "grep"
                    | "add"
                    | "checkout"
                    | "reset"
                    | "restore"
                    | "clean"
                    | "cherry-pick"
                    | "merge"
                    | "rebase"
                    | "remote"
                    | "rm"
                    | "mv"
            )
        }),
        _ => false,
    }
}

/// Structural rule H2: returns `true` if any argument before `--` (on commands other than pure
/// output/no-op builtins `echo`/`true`/`false`/`:`) starts with an expanded variable (`$VAR`,
/// `$_`, `"$_"`) or with an unquoted glob (`*`, `?`) that expands on disk to any `-`-prefixed
/// filename (such as `--pre=sh`).
fn args_may_inject_option(
    cmd0: &str,
    argv: &[String],
    words: &WordFlags<'_>,
    starts_with_glob: &[bool],
    ctx: &MatchContext,
) -> bool {
    let starts_with_var = words.starts_with_var;
    if matches!(cmd0, "" | "echo" | "true" | "false" | ":") {
        return false;
    }
    // `printf` takes options only before its format: after a typed format that only prints
    // text, every word is data it prints (`printf '%s' "$d"`).
    if cmd0 == "printf" && printf_format_is_typed_text(argv, words) {
        return false;
    }
    let allow_dd = command_allows_double_dash_paths(cmd0, argv);
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    for (idx, arg) in argv.iter().enumerate().skip(1) {
        if allow_dd && arg == "--" {
            break;
        }
        if starts_with_var.get(idx).copied().unwrap_or(false) {
            return true;
        }
        if starts_with_glob.get(idx).copied().unwrap_or(false) {
            let resolved = resolve_logical_path_for_ctx(arg, cwd, ctx);
            let expanded = expand_on_disk_glob(resolved, ctx);
            if ctx.is_path_budget_exceeded() {
                return true;
            }
            if expanded.iter().any(|r| {
                r.raw_joined
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('-'))
            }) {
                return true;
            }
        }
    }
    false
}

/// `printf`'s format (`argv[1]`) is typed whole, is not an option, and each of its `%`
/// directives prints its operand as text: `%%`, or `%s`/`%b`/`%q`/`%c` with plain flags and a
/// typed width and precision. A number directive (`%d`, `%x`, `%f`, …), a `*` width, a
/// positional `%1$s`, zsh's `%(…)T` or `%n` is refused: zsh reads those operands as
/// arithmetic or names it assigns, which runs `$(…)` inside a subscript (`printf '%d'
/// 'psvar[$(id)]'`) or sets a variable (`printf '%n' PATH`), even when the operand is typed.
/// So is a format with a glob, brace, `~` or `=` outside quotes, which the shell may expand
/// into a format (`printf a* x` to `a%d`, `printf ~+ x` to a `$PWD` holding `%d`,
/// `printf {-v,PATH} …` to `-v PATH`).
fn printf_format_is_typed_text(argv: &[String], words: &WordFlags<'_>) -> bool {
    let Some(format) = argv.get(1) else {
        return false;
    };
    if words.dynamic.get(1).copied().unwrap_or(true)
        || words.unquoted.get(1).is_none_or(|u| u.0 || u.1)
        || words.unquoted_expands.get(1).copied().unwrap_or(true)
        || format.starts_with(['-', '~'])
    {
        return false;
    }
    printf_format_prints_text(format)
}

/// Whether each `%` directive of a `printf` format, as the shell hands it over, prints its
/// operand as text: `%%`, or `%s`/`%b`/`%q`/`%c` with plain flags and a typed width and
/// precision ([`printf_format_is_typed_text`]).
pub(crate) fn printf_format_prints_text(format: &str) -> bool {
    let mut bytes = format.bytes().peekable();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            continue;
        }
        if bytes.peek() == Some(&b'%') {
            bytes.next();
            continue;
        }
        while bytes
            .peek()
            .is_some_and(|c| matches!(c, b'-' | b'+' | b' ' | b'#' | b'0'))
        {
            bytes.next();
        }
        while bytes.peek().is_some_and(u8::is_ascii_digit) {
            bytes.next();
        }
        if bytes.peek() == Some(&b'.') {
            bytes.next();
            while bytes.peek().is_some_and(u8::is_ascii_digit) {
                bytes.next();
            }
        }
        if !matches!(bytes.next(), Some(b's' | b'b' | b'q' | b'c')) {
            return false;
        }
    }
    true
}

/// What the tokenizer saw in each word of a simple command, from the program word on.
struct WordFlags<'a> {
    /// Any expansion (`$x`, a substitution, `$'…'`).
    dynamic: &'a [bool],
    /// The word starts with an expansion.
    starts_with_var: &'a [bool],
    /// An expansion outside quotes, a glob character outside quotes.
    unquoted: &'a [(bool, bool)],
    /// A `{`, `~` or `=` outside quotes: brace, tilde or `=cmd` expansion.
    unquoted_expands: &'a [bool],
}

/// Programs whose operands are code they run or evaluate (a sed script, an awk program, a find
/// expression, an interpreter's `-e`/`-c`): a value anywhere in one of their words changes it.
const CODE_OPERANDS: &[&str] = &[
    "sed", "gsed", "awk", "gawk", "mawk", "nawk", "find", "xargs", "perl", "ruby", "node",
    "python", "python3", "sh", "bash", "zsh", "dash", "ksh",
];

/// Programs every option of which still only reads what it names: an unknown value that becomes
/// one of their options leaves the action a read, its target unknown (judged as outside the
/// project). Not `file` (`-C` writes a magic file), `tree` (`-o` writes), `sort` (`-o`), `rg`
/// (`--pre` runs a program), or `test`/`[` (`-v 'a[$(cmd)]'` evaluates the subscript).
pub(super) const OPTIONS_ONLY_READ: &[&str] = &[
    "cat",
    "ls",
    "head",
    "tail",
    "wc",
    "grep",
    "egrep",
    "fgrep",
    "stat",
    "du",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "nl",
    "od",
    "hexdump",
    "strings",
    "cmp",
    "md5sum",
    "shasum",
    "sha1sum",
    "sha256sum",
];

/// What a value the reader cannot know decides in one simple command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unknown {
    /// Nothing the matcher does not already judge (no such value, or one it reads as a path).
    Nothing,
    /// The action itself: the command is `shell.opaque` unless it already always asks.
    Action,
    /// Only what a read of [`OPTIONS_ONLY_READ`] reads: it is at least `fs.read.outside`.
    Target,
}

/// A read whose target a value the reader cannot know may name (an option such as
/// `--file=…` included) asks as a read outside the project does; a higher reading stays.
fn at_least_outside_read(
    matrix: &ActionMatrix,
    resolver: &dyn LevelResolver,
    cls: Classification,
) -> Classification {
    matrix
        .action_by_id("fs.read.outside")
        .map(|act| build_classification(matrix, act, resolver, MatchedBy::Rule, 0, 1, false, false))
        .filter(|outside| outside.level > cls.level)
        .unwrap_or(cls)
}

/// Whether a value the reader cannot know (`$x`, a substitution's output, a `$'…'` string) can
/// pick what a simple command does ([`Unknown::Action`]), or only what a read program reads
/// ([`Unknown::Target`]). Elsewhere it is a value the program reads, and the action
/// stands with that target unknown (`cat "$f"`, `ls "$HOME"`, `rg "x$HOME"`).
///
/// - The program word (left after the wrappers are stripped) picks the program when it holds
///   such a value or a glob outside quotes (`/bin/r?`).
/// - Past the output-only builtins (`echo`, `true`, `false`, `:`) and a typed `printf` format:
///   - in every word of a program whose operands are code (`sed -n "1p;$x"`), even past `--`;
///   - before the paths `--` starts, in a program that may have subcommands, since global
///     options can put the subcommand at any word (`git -C . "pu$x"`);
///   - before `--`, where the value can be an option (it starts the word, follows a typed `-`,
///     or stands outside quotes, where the shell splits it into words: `find . -name a$x` with
///     `x=' -delete'`), unless every option of the program still only reads
///     ([`OPTIONS_ONLY_READ`]).
fn unknown_value_picks_action(
    cmd0: &str,
    argv: &[String],
    words: &WordFlags<'_>,
    has_subcommands: bool,
) -> Unknown {
    let flag = |v: &[bool], idx: usize| v.get(idx).copied().unwrap_or(false);
    // `a[1]=x` is an array assignment, not a glob.
    let assigns = argv.first().is_some_and(|w| {
        w.split_once('[').is_some_and(|(name, rest)| {
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && rest.contains("]=")
        })
    });
    let glob = words.unquoted.first().is_some_and(|u| u.1) && !assigns;
    if flag(words.dynamic, 0) || glob {
        return Unknown::Action;
    }
    if matches!(cmd0, "" | "echo" | "true" | "false" | ":") {
        return Unknown::Nothing;
    }
    // `export NAME=$(…)`: a value not known here, stored under a name the line typed that no
    // runtime, loader, shell or tool reads to pick what runs or where ([`is_inert_runtime_env`]
    // without the value): it picks nothing. Any other word, or a steering name, still picks.
    if cmd0 == "export"
        && argv.len() > 1
        && argv.iter().enumerate().skip(1).all(|(idx, w)| {
            let name = w.split_once('=').map_or(w.as_str(), |(n, _)| n);
            let typed = !w.starts_with(['$', '`']) && !flag(words.starts_with_var, idx);
            typed && w.contains('=') && is_inert_runtime_env(name, "x")
        })
    {
        return Unknown::Nothing;
    }
    // `printf` takes no option after its format: past a typed format every word is data.
    let data_from = if cmd0 == "printf" && printf_format_is_typed_text(argv, words) {
        2
    } else {
        argv.len()
    };
    let code = CODE_OPERANDS.contains(&cmd0);
    let options_pick = !OPTIONS_ONLY_READ.contains(&cmd0);
    // Paths follow a `--` the program reads that way: past it no word is a subcommand or option.
    let allow_dd = command_allows_double_dash_paths(cmd0, argv);
    let mut past_dd = false;
    let mut target = false;
    let picks = argv
        .iter()
        .enumerate()
        .take(data_from)
        .skip(1)
        .any(|(idx, word)| {
            if allow_dd && word == "--" {
                past_dd = true;
            }
            if !flag(words.dynamic, idx) {
                return false;
            }
            target = true;
            let unquoted = words.unquoted.get(idx).is_some_and(|u| u.0);
            let typed: String = word
                .chars()
                .take_while(|c| !matches!(c, '$' | '`'))
                .collect();
            let option = flag(words.starts_with_var, idx) || unquoted || typed.starts_with('-');
            code || (!past_dd && options_pick && (option || has_subcommands))
        });
    match (picks, target && !options_pick) {
        (true, _) => Unknown::Action,
        (false, true) => Unknown::Target,
        (false, false) => Unknown::Nothing,
    }
}

/// The path a pathspec with git's short exclude magic names (`:!x`, `:^x`, `:!:x`): git leaves
/// it out of the command, and it is judged as that path. Any other spelling, other magic
/// (`:/x`, `:(top)x`) included, is judged as written. Read as a literal name, `:!test/x` is a
/// folder named `:!test`, which Windows can't place (a `:` names a stream).
fn pathspec_excluded_path(value: &str) -> &str {
    let Some(rest) = value.strip_prefix(':') else {
        return value;
    };
    let magic = rest.find(|c| !matches!(c, '!' | '^')).unwrap_or(rest.len());
    if magic == 0 {
        return value;
    }
    let path = &rest[magic..];
    path.strip_prefix(':').unwrap_or(path)
}

struct MatcherFormHost<'a> {
    matrix: &'a ActionMatrix,
    eff_ctx: &'a MatchContext,
    facts: &'a FactSet,
    cmd_env: &'a [(String, String)],
    is_pipe_rhs: bool,
    has_redirections: bool,
    is_push: bool,
    /// The repo and folder the command's line gives git ([`CommandGitDirs::of`]).
    git_dirs: CommandGitDirs,
}

impl MatcherFormHost<'_> {
    /// A read form's operand that names an installed toolchain's own files (`ls
    /// ~/.nvm/versions/node/`, `cat /usr/include/stdio.h`): every path it can be is
    /// `fs.read.toolchain`, never a secret. The form then matches, and the read-path pass raises
    /// the part to `fs.read.toolchain` (20); any other path outside the run still fails the form.
    fn names_toolchain(&self, value: &str) -> bool {
        !value.is_empty()
            && !value.starts_with('-')
            && !has_glob_meta(value)
            && classify_read(self.matrix, self.eff_ctx, value, &super::ShippedLevels).action_id
                == "fs.read.toolchain"
    }

    fn repo_top_for_cwd(&self, allow_read_roots: bool) -> Option<PathBuf> {
        if allow_read_roots {
            if let Some(cwd) = self.eff_ctx.cwd.as_deref() {
                if let Some(rr) = read_root_for_dir(cwd, self.eff_ctx) {
                    return Some(rr);
                }
            }
        }
        self.eff_ctx.run_root.clone()
    }

    fn validate_path_in_project(
        &self,
        value: &str,
        check_repo_climb: bool,
        allow_repo_git_config: bool,
        allow_read_roots: bool,
    ) -> bool {
        // A word that starts with `-` is an option, or stdin (`-`), never a project file: the
        // load-time `lexical_path_ok` refuses it too. A file named `-x` is written `./-x`.
        if value.is_empty() || value.starts_with('-') || self.eff_ctx.is_path_budget_exceeded() {
            return false;
        }
        let cwd = self
            .eff_ctx
            .cwd
            .as_deref()
            .or(self.eff_ctx.run_root.as_deref());
        if check_repo_climb {
            if let (Some(eff_cwd), Some(repo_top)) = (cwd, self.repo_top_for_cwd(allow_read_roots))
            {
                if path_climbs_above_root(eff_cwd, value, &repo_top, self.eff_ctx) {
                    return false;
                }
            }
        }
        let resolved_list = resolve_logical_paths_ctx(value, cwd, self.eff_ctx);
        if resolved_list.is_empty() || self.eff_ctx.is_path_budget_exceeded() {
            return false;
        }
        let repo_git_cfg = self
            .eff_ctx
            .run_root
            .as_deref()
            .map(|r| normalize_path(&r.join(".git/config")));
        for rp in &resolved_list {
            let matched_read_root = if allow_read_roots {
                read_root_for_path(rp, self.eff_ctx)
            } else {
                None
            };
            let in_allowed =
                infer_path_scope(rp, self.eff_ctx) == Some("run") || matched_read_root.is_some();
            if rp.unplaceable || !in_allowed {
                return false;
            }
            let canon_rp = canonicalize_with_suffix(&rp.raw_joined, self.eff_ctx).map(|canon| {
                let norm = normalize_path(&canon);
                let s = norm.to_string_lossy().into_owned();
                ResolvedPath {
                    path: norm,
                    raw_joined: canon,
                    unplaceable: rp.unplaceable,
                    expanded_raw: s,
                }
            });
            let in_managed_evidence_read_root = matched_read_root.as_ref().is_some_and(|rr| {
                self.eff_ctx.state_root.as_deref().is_some_and(|_| {
                    let norm_rr = normalize_path(rr);
                    read_root_permitted_under_state_root(rr, self.eff_ctx)
                        && canon_rp
                            .as_ref()
                            .is_none_or(|cr| plat_path::within(&cr.path, &norm_rr))
                })
            });
            if !in_managed_evidence_read_root
                && path_is_inside_state_root(rp, canon_rp.as_ref(), self.eff_ctx)
            {
                return false;
            }
            let is_own_git_config = allow_repo_git_config
                && repo_git_cfg.as_ref().is_some_and(|cfg| {
                    plat_path::same(&rp.path, cfg)
                        && canon_rp
                            .as_ref()
                            .is_none_or(|cr| plat_path::same(&cr.path, cfg))
                });
            if !is_own_git_config
                && (path_targets_git_metadata(rp)
                    || canon_rp.as_ref().is_some_and(path_targets_git_metadata))
            {
                return false;
            }
        }
        let rcls = classify_read(self.matrix, self.eff_ctx, value, &ShippedLevels);
        rcls.level <= 1
    }
}

impl FormValidationHost for MatcherFormHost<'_> {
    fn validate_arg(&self, kind: &ArgKind, value: &str, read_only: bool) -> bool {
        match kind {
            ArgKind::PathInProject => {
                self.validate_path_in_project(value, false, false, read_only)
                    || (read_only && self.names_toolchain(value))
            }
            ArgKind::GitConfigFileInProject => {
                !value.starts_with('-') && self.validate_path_in_project(value, false, true, false)
            }
            ArgKind::PathInProjectNotRepoRoot => {
                if !self.validate_path_in_project(value, false, false, false) {
                    return false;
                }
                let cwd = self
                    .eff_ctx
                    .cwd
                    .as_deref()
                    .or(self.eff_ctx.run_root.as_deref());
                resolve_logical_paths_ctx(value, cwd, self.eff_ctx)
                    .iter()
                    .all(|rp| !targets_repo_data(rp, self.eff_ctx))
            }
            ArgKind::GitPathInRepo => {
                self.validate_path_in_project(pathspec_excluded_path(value), true, false, read_only)
            }
            // A word starting with `+` is an option to a shell (`sh +e x.sh`), never its file.
            ArgKind::ExistingWorktreePath => {
                !value.starts_with('+')
                    && self.validate_path_in_project(value, true, false, read_only)
                    && is_unambiguous_existing_worktree_path(value, self.eff_ctx)
            }
            ArgKind::Int => super::command_map::is_non_neg_int(value),
            ArgKind::PositiveInt => {
                super::command_map::is_non_neg_int(value)
                    && value.parse::<u64>().is_ok_and(|n| n >= 1)
            }
            ArgKind::NonNegDecimal => super::command_map::is_non_neg_decimal(value),
            ArgKind::DateFormat => super::command_map::is_date_format(value),
            ArgKind::Literal { value: expected } => value == expected,
            ArgKind::LiteralOneOf { values } => values.iter().any(|v| v == value),
            ArgKind::RevHeadRelative => is_head_relative_rev(value),
            ArgKind::RunCommit => {
                value == "HEAD"
                    || (matches!(value.len(), 40 | 64)
                        && value.bytes().all(|b| b.is_ascii_hexdigit())
                        && self
                            .eff_ctx
                            .run_commits
                            .iter()
                            .any(|c| c.eq_ignore_ascii_case(value)))
            }
            ArgKind::RevNoColon => {
                if value.is_empty() || value.starts_with('-') || value.contains(':') {
                    return false;
                }
                if let (Some(eff_cwd), Some(repo_top)) = (
                    self.eff_ctx
                        .cwd
                        .as_deref()
                        .or(self.eff_ctx.run_root.as_deref()),
                    self.repo_top_for_cwd(read_only),
                ) {
                    if path_climbs_above_root(eff_cwd, value, &repo_top, self.eff_ctx) {
                        return false;
                    }
                }
                true
            }
            ArgKind::BranchName => super::command_map::is_branch_name(value),
            ArgKind::CheckoutTarget => super::command_map::is_checkout_target(value),
            ArgKind::RemoteName => is_verified_configured_git_remote_for(
                value,
                self.is_push,
                &git_cwd_ctx(self.eff_ctx, &self.git_dirs),
                &self.git_dirs,
                self.cmd_env,
            ),
            ArgKind::StashRef => {
                value == "stash"
                    || (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                    || value
                        .strip_prefix("stash@{")
                        .and_then(|s| s.strip_suffix('}'))
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }
            ArgKind::SafeGitConfigKey => is_safe_global_git_config_read_key(value),
            // A search pattern is never a path; an empty one (`grep -n "" f`) matches every line.
            ArgKind::SafePattern => true,
            ArgKind::NonEmptyText => !value.is_empty(),
            // What `printf` and `echo` print: an empty argument prints nothing (or an empty line).
            ArgKind::Text => true,
            ArgKind::SedScript => super::command_map::sed_script_is_safe(value),
            ArgKind::AwkProgram => super::command_map::awk_program_is_safe(value),
            ArgKind::AwkVarAssign => {
                let Some((_, val)) = super::command_map::awk_var_assign_name_ok(value) else {
                    return false;
                };
                if val.contains(['$', '`']) {
                    return false;
                }
                if !val.is_empty() {
                    // Reject sensitive filenames even when bare (e.g. `-v f=.env`).
                    let rcls = classify_read(self.matrix, self.eff_ctx, val, &ShippedLevels);
                    if rcls.action_id == "fs.read.secrets" {
                        return false;
                    }
                    // Any path-like value must resolve inside the run folder.
                    if val.contains('/')
                        || val.contains('\\')
                        || val.contains("..")
                        || val.starts_with('~')
                    {
                        return self.validate_path_in_project(val, false, false, false);
                    }
                }
                true
            }
            ArgKind::BareName => super::command_map::bare_name_ok(value),
            ArgKind::NpmPackageSpec => super::command_map::npm_package_spec_ok(value),
            ArgKind::PathOrStdio => {
                value == "-"
                    || value == "/dev/null"
                    // A process substitution's pipe (`diff <(sort a) <(sort b)`), read by a
                    // program that only reads: the commands inside are classified on their own.
                    || (read_only && is_process_pipe(self.eff_ctx, value))
                    || self.validate_path_in_project(value, false, false, read_only)
            }
            ArgKind::AwkFileOperand => {
                !super::command_map::is_awk_operand_assignment(value)
                    && !super::command_map::is_unanchored_awk_glob(value)
                    && (value == "-"
                        || value == "/dev/null"
                        || self.validate_path_in_project(value, false, false, read_only))
            }
            ArgKind::EmptyText => value.is_empty(),
            ArgKind::RevColonPath => value.split_once(':').is_some_and(|(rev, path)| {
                !rev.is_empty()
                    && !rev.starts_with('-')
                    && !rev.contains("..")
                    && rev.bytes().all(|b| {
                        b.is_ascii_alphanumeric()
                            || matches!(b, b'_' | b'/' | b'-' | b'.' | b'~' | b'^' | b'@')
                    })
                    && self.validate_path_in_project(path, true, false, read_only)
            }),
            ArgKind::LoopbackUrlRunPort => {
                let parsed = super::local_hosts::parse_url_target(value);
                !parsed.non_http_scheme && self.eff_ctx.url_matches_run_listener(&parsed)
            }
            ArgKind::LoopbackHttpUrl => super::command_map::loopback_http_port(value).is_some(),
            ArgKind::PublicHttpUrl => super::command_map::public_http_url(value),
            ArgKind::InlineData => !value.starts_with('@'),
            ArgKind::CurlWriteOut => super::local_hosts::curl_write_out_is_safe(value),
            ArgKind::CurlUrlencodeData => super::local_hosts::curl_urlencode_data_is_safe(value),
            ArgKind::LocalVarName => {
                super::normalize::assignment_is_local(value, &self.eff_ctx.inherited_env)
            }
            ArgKind::InertEnvAssignment => super::command_map::inert_env_assignment(value),
            ArgKind::TestOperand => !value.starts_with('-'),
            ArgKind::GithubOwnerRepo => super::command_map::github_owner_repo_ok(value),
            ArgKind::GithubPrRef => super::command_map::github_pr_ref_ok(value),
        }
    }

    fn check_guard(
        &self,
        guard: FormGuard,
        argv: &[String],
        positionals: &[&str],
        read_only: bool,
    ) -> bool {
        match guard {
            // Offline the run's repository is unknown: neither guard can be shown to hold.
            FormGuard::RequiresSameRepo | FormGuard::RequiresCleanIndex
                if super::host_disk::offline() =>
            {
                false
            }
            FormGuard::RequiresSameRepo => {
                let Some(run_root) = self.eff_ctx.run_root.as_deref() else {
                    return true;
                };
                if !super::host_disk::exists(run_root) {
                    return true;
                }
                let run_repo = resolve_git_repo_lookup_for_dir(run_root, self.eff_ctx);
                let eff_dir = self.eff_ctx.cwd.as_deref().unwrap_or(run_root);
                let eff_repo = resolve_git_repo_lookup_for_dir(eff_dir, self.eff_ctx);
                match (&run_repo, &eff_repo) {
                    (GitRepoLookup::Found(rr), GitRepoLookup::Found(er)) => {
                        rr.git_dir == er.git_dir
                            || (read_only
                                && read_root_for_dir(eff_dir, self.eff_ctx).is_some()
                                && rr.common_dir == er.common_dir)
                    }
                    (GitRepoLookup::None, GitRepoLookup::None) => true,
                    _ => false,
                }
            }
            FormGuard::RequiresCleanIndex => {
                let Some(run_root) = self.eff_ctx.run_root.as_deref() else {
                    return true;
                };
                if !super::host_disk::exists(run_root) {
                    return true;
                }
                let eff_dir = self.eff_ctx.cwd.as_deref().unwrap_or(run_root);
                match resolve_git_repo_lookup_for_dir(eff_dir, self.eff_ctx) {
                    GitRepoLookup::Found(repo) => {
                        repo_index_check_sensitive(&repo, self.eff_ctx) == IndexCheckOutcome::Clean
                    }
                    GitRepoLookup::None => true,
                    GitRepoLookup::Unknown => false,
                }
            }
            FormGuard::RejectRecursiveSymlinkEscape => {
                let ops: Vec<String> = if positionals.is_empty() {
                    vec![".".to_owned()]
                } else {
                    positionals.iter().map(|s| (*s).to_owned()).collect()
                };
                walk_for_escaping_symlinks(self.matrix, self.eff_ctx, &ops, false, &ShippedLevels)
                    .is_none()
            }
            FormGuard::RejectRecursiveSecretWalk => {
                let cmd0 = argv.first().map(String::as_str).unwrap_or("");
                walk_recursive_search_targets(
                    self.matrix,
                    self.eff_ctx,
                    cmd0,
                    argv,
                    false,
                    &ShippedLevels,
                )
                .is_none()
            }
            FormGuard::RejectRecursiveSecretWalkRgDotfiles => {
                if self.cmd_env.iter().any(|(k, v)| {
                    super::inherited_env::same_name(k, "RIPGREP_CONFIG_PATH") && !v.is_empty()
                }) || self
                    .eff_ctx
                    .inherited_env
                    .may_be_non_empty("RIPGREP_CONFIG_PATH")
                {
                    return false;
                }
                walk_recursive_search_targets(
                    self.matrix,
                    self.eff_ctx,
                    "rg",
                    argv,
                    false,
                    &ShippedLevels,
                )
                .is_none()
            }
            FormGuard::PipeRhsOnly => self.is_pipe_rhs && !self.has_redirections,
            FormGuard::RequiresCwdInRun => {
                let Some(run_root) = self.eff_ctx.run_root.as_deref() else {
                    return false;
                };
                let Some(cwd_raw) = self.eff_ctx.cwd.as_deref().or(Some(run_root)) else {
                    return false;
                };
                let cwd = canonicalize_if_exists(cwd_raw.to_path_buf());
                cwd.starts_with(run_root)
                    || self
                        .eff_ctx
                        .scratch_root
                        .as_deref()
                        .is_some_and(|s| cwd.starts_with(s))
                    || (self.eff_ctx.sandbox_verified
                        && self.eff_ctx.private_tmp_mounted
                        && sandboxed_tmp_root(cwd_raw, &normalize_path(cwd_raw)).is_some())
            }
            FormGuard::RequiresNoDiffProgram => {
                // The settings were read for the run's own repository: another git dir (a
                // `-C` into another checkout) has settings nobody read.
                let Some(run_root) = self.eff_ctx.run_root.as_deref() else {
                    return false;
                };
                let eff_dir = self.eff_ctx.cwd.as_deref().unwrap_or(run_root);
                let same = match (
                    resolve_git_repo_for_dir(run_root, self.eff_ctx),
                    resolve_git_repo_for_dir(eff_dir, self.eff_ctx),
                ) {
                    (Some(r), Some(e)) => r.git_dir == e.git_dir,
                    _ => false,
                };
                let flags_off = diff_programs_off_by_flags(argv);
                same && self.eff_ctx.git_no_other_program
                    && (self.eff_ctx.git_no_diff_program || flags_off)
            }
            FormGuard::RequiresLinkedWorktree => {
                let Some(root) = self.eff_ctx.run_root.as_deref() else {
                    return false;
                };
                let Some(run) = resolve_git_repo_for_dir(root, self.eff_ctx) else {
                    return false;
                };
                // The person's own checkout may itself be a linked worktree (tools that keep
                // one per task): the run's checkout, found from any folder in it, must not be
                // the project's.
                let own = self
                    .eff_ctx
                    .project_root
                    .as_deref()
                    .and_then(|p| resolve_git_repo_for_dir(p, self.eff_ctx))
                    .is_some_and(|project| project.git_dir == run.git_dir);
                !own && run.git_dir != run.common_dir
            }
            FormGuard::RequiresSignalConfined => signals_confined(self.eff_ctx),
            FormGuard::RequiresGitConfigClean => {
                // The settings were read for the run's own repository: another one (a `-C`
                // into another checkout) has settings nobody read.
                let Some(run_root) = self.eff_ctx.run_root.as_deref() else {
                    return false;
                };
                let eff_dir = self.eff_ctx.cwd.as_deref().unwrap_or(run_root);
                let same = match (
                    resolve_git_repo_for_dir(run_root, self.eff_ctx),
                    resolve_git_repo_for_dir(eff_dir, self.eff_ctx),
                ) {
                    (Some(r), Some(e)) => r.git_dir == e.git_dir,
                    _ => false,
                };
                same && self.eff_ctx.git_config_clean
            }
        }
    }

    fn check_action_when(&self, action_id: &str, read_only: bool) -> bool {
        let Some(act) = self.matrix.action_by_id(action_id) else {
            return false;
        };
        let mut unknown = BTreeSet::new();
        // A read-only form run from inside a folder the run may read (`cd <project> && ls`)
        // reads there: that folder counts as the project, as it does when the read names it.
        // Its operands already passed the same read-folder check.
        if read_only
            && self.facts.get("path.scope") == Some("outside")
            && self
                .eff_ctx
                .cwd
                .as_deref()
                .is_some_and(|cwd| read_root_for_dir(cwd, self.eff_ctx).is_some())
        {
            let mut facts = self.facts.clone();
            facts.set("path.scope", "project");
            return evaluate_when(self.matrix, act, &facts, &mut unknown);
        }
        evaluate_when(self.matrix, act, self.facts, &mut unknown)
    }
}

/// Decides one simple command. A value the reader cannot know (`$x`, a substitution's output)
/// standing where it picks what runs never lets the command fall below 101: behind a wrapper it
/// names the program, and in a program's words it can be the subcommand, an option or the
/// operand that decides the action (`git "$(printf push)" --force`, `kubectl $x ns prod`,
/// `dd $x`, `sed "$x" f`). A reading that already always asks under a name of its own keeps it.
#[allow(clippy::too_many_arguments)]
fn classify_bash_segment(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    segment: &str,
    is_pipe_rhs: bool,
    defined_names: &BTreeSet<String>,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
    depth: usize,
) -> Classification {
    let mut unknown = Unknown::Nothing;
    let cls = classify_bash_segment_inner(
        matrix,
        ctx,
        segment,
        is_pipe_rhs,
        defined_names,
        map,
        resolver,
        depth,
        &mut unknown,
    );
    // Text the map's grammar refuses keeps its reading: the whole command is then
    // `shell.opaque`, its words not read.
    if unknown == Unknown::Target && is_in_simple_subset(segment) {
        return at_least_outside_read(matrix, resolver, cls);
    }
    if unknown == Unknown::Action && cls.level < ALWAYS_HUMAN {
        return unreadable_opaque(
            matrix,
            resolver,
            SHELL_OPAQUE,
            "<dynamic>",
            "dynamic: a value that picks the program, subcommand or option".to_owned(),
            Some((OpaqueCause::UnknownValuePicks, None)),
        );
    }
    cls
}

#[allow(clippy::too_many_arguments)]
fn classify_bash_segment_inner(
    matrix: &ActionMatrix,
    ctx: &MatchContext,
    segment: &str,
    is_pipe_rhs: bool,
    defined_names: &BTreeSet<String>,
    map: &CommandMap,
    resolver: &dyn LevelResolver,
    depth: usize,
    unknown: &mut Unknown,
) -> Classification {
    let parsed = parse_segment_redirects(segment);
    // A program named by a variable or substitution (`$CMD args`) is built while it runs.
    if parsed.cmd0_is_dynamic {
        return unreadable_opaque(
            matrix,
            resolver,
            SHELL_OPAQUE,
            "<dynamic>",
            "a program named while the command runs".to_owned(),
            Some((OpaqueCause::UnknownValuePicks, None)),
        );
    }
    if ctx.is_path_budget_exceeded() {
        return oversize(matrix, resolver, "more paths than one decision walks");
    }
    let parsed_argv_len = parsed.argv.len();
    let parsed_starts_with_var = parsed.argv_starts_with_var;
    let parsed_dynamic = parsed.argv_dynamic.clone();
    let parsed_unquoted = parsed.argv_unquoted.clone();
    let parsed_unquoted_expands = parsed.argv_unquoted_expands.clone();
    let parsed_starts_with_glob = parsed.argv_starts_with_glob;
    let stripped = strip_wrappers_argv(matrix, parsed.argv, parsed.here_string.as_deref());
    let arg_offset = parsed_argv_len.saturating_sub(stripped.argv.len());
    let stripped_starts_var = if arg_offset <= parsed_starts_with_var.len() {
        &parsed_starts_with_var[arg_offset..]
    } else {
        &[]
    };
    let stripped_starts_glob = if arg_offset <= parsed_starts_with_glob.len() {
        &parsed_starts_with_glob[arg_offset..]
    } else {
        &[]
    };

    let raw_argv0_full = stripped.argv.first().map(String::as_str).unwrap_or("");
    let raw_cmd0_pre = raw_argv0_full.rsplit(['/', '\\']).next().unwrap_or("");
    let shadowed_by_def = !raw_cmd0_pre.is_empty() && defined_names.contains(raw_cmd0_pre);
    // A setting for a program that runs the run's own code in a verified sandbox
    // ([`is_inert_runtime_env`]) changes only what that code sees.
    let runs_own_code = ctx.sandbox_verified
        && !stripped.stripped_wrapper
        && is_local_code_runtime(raw_cmd0_pre)
        && raw_argv0_full == raw_cmd0_pre;
    let has_non_harmless_env = stripped.env_assignments.iter().any(|(k, v)| {
        !is_harmless_env_var(k)
            && !(runs_own_code && is_inert_runtime_env(k, v))
            && !is_safe_read_ifs_prefix(
                raw_cmd0_pre,
                raw_argv0_full,
                stripped.stripped_wrapper,
                k,
                v,
            )
    });
    let has_redirections = !parsed.output_targets.is_empty()
        || !parsed.input_targets.is_empty()
        || parsed.here_string.is_some();

    // Confirmed project test/preview commands match EXACT argv only (never prefix match) and
    // require a non-empty verified CommandMap so an empty map fails closed on every shell command.
    // A confirmed command counts only in the run folder itself: in a subfolder (`cd sub && npm
    // test`) it would run a `package.json` or `Makefile` the agent may have written there.
    // Asked for every segment: the classification's cache looks each folder up once.
    let canonical = |p: &Path| {
        ctx.cached_canonicalize(p)
            .unwrap_or_else(|| tamma_core::paths::simplified(p).to_path_buf())
    };
    let at_run_root = ctx.run_root.as_deref().is_some_and(|root| {
        ctx.cwd
            .as_deref()
            .is_none_or(|c| canonical(c) == canonical(root))
    });
    let exact_test_matched = !map.is_empty()
        && at_run_root
        && !stripped.argv.is_empty()
        && ctx
            .test_commands
            .iter()
            .any(|c| !c.is_empty() && c == &stripped.argv);
    let exact_preview_matched = !map.is_empty()
        && at_run_root
        && !stripped.argv.is_empty()
        && ctx
            .preview_commands
            .iter()
            .any(|c| !c.is_empty() && c == &stripped.argv);
    let is_confirmed_project_command = exact_test_matched || exact_preview_matched;

    // Structural rule A2: command words containing `/` or `\` outside trusted system bin dirs
    // (`./ls`, `src/ls`, `/tmp/ls`, `bin/rg`, `./git`) floor at `shell.run` (85) unless they are
    // an explicitly confirmed project test/preview command.
    let untrusted_command_path = !raw_argv0_full.is_empty()
        && !is_trusted_command_path(raw_argv0_full)
        && !is_confirmed_project_command;

    let raw_cmd0 = stripped
        .argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
        .unwrap_or("");

    let stripped_dynamic = parsed_dynamic.get(arg_offset..).unwrap_or(&[]);
    // A program the map does not read, or one whose forms name a subcommand, may take its
    // action from the first words.
    let has_subcommands = map
        .forms_for(raw_cmd0)
        .is_none_or(|forms| forms.iter().any(|f| !f.subcommand.is_empty()));
    let stripped_unquoted = parsed_unquoted.get(arg_offset..).unwrap_or(&[]);
    let stripped_unquoted_expands = parsed_unquoted_expands.get(arg_offset..).unwrap_or(&[]);
    *unknown = unknown_value_picks_action(
        raw_cmd0,
        &stripped.argv,
        &WordFlags {
            dynamic: stripped_dynamic,
            starts_with_var: stripped_starts_var,
            unquoted: stripped_unquoted,
            unquoted_expands: stripped_unquoted_expands,
        },
        has_subcommands,
    );
    // `kill` only sends a signal: whichever process or option a value not known here names,
    // inside a sandbox that confines signals it reaches only what this command started. So does
    // `pkill` (its options only pick processes or read a pid file); without `-P` its form does
    // not match and it stays `process.kill.other`.
    // `pkill` reads a pid file (`-F`) or lists names (`-l`) too: only a value the shell does not
    // split into words (quoted, or a number) stays one `-P` operand.
    let pkill_values_whole = raw_cmd0 != "pkill" || stripped_unquoted.iter().all(|u| !u.0);
    if matches!(raw_cmd0, "kill" | "pkill")
        && pkill_values_whole
        && *unknown == Unknown::Action
        && signals_confined(ctx)
    {
        *unknown = Unknown::Nothing;
    }

    // `env -i` / `env -u NAME`: the command inherits nothing, or not those names, from the shell.
    let env_cleared_ctx_owned = command_inherited_env(&stripped, &ctx.inherited_env).map(|env| {
        let mut c = ctx.clone();
        c.inherited_env = env;
        c
    });
    let ctx = env_cleared_ctx_owned.as_ref().unwrap_or(ctx);

    // Apply `env -C DIR` / `env --chdir DIR` override before git global option peeling and all
    // path resolution so `env -C ~ rm -rf Documents` / `env -C ~ sed -i 1d .zshrc` resolve in DIR.
    let env_chdir_ctx_owned = stripped.chdir_override.as_deref().map(|dir| {
        let mut c = ctx.clone();
        let base_cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
        let resolved_list = resolve_logical_paths_ctx(dir, base_cwd, ctx);
        let mut target_cwd = PathBuf::from("/__tamma_outside_unknown__");
        if resolved_list.len() == 1 && !resolved_list[0].unplaceable {
            target_cwd = resolved_list[0].path.clone();
        }
        c.cwd = Some(target_cwd);
        c
    });
    let base_eff_ctx = env_chdir_ctx_owned.as_ref().unwrap_or(ctx);

    // Peel `git` global options (`-c`, `-C`, `--no-pager`, `--git-dir`, etc.) before matching & facts.
    let (effective_argv, effective_ctx_owned, peeled_git) =
        if let Some(git_words) = super::git_write::git_argv(&stripped.argv) {
            let peeled = peel_git_global_options(&git_words, base_eff_ctx);
            let ov_ctx = peeled.cwd_override.clone().map(|dir| {
                let mut c = base_eff_ctx.clone();
                c.cwd = Some(dir);
                c
            });
            let argv = peeled.argv.clone();
            (argv, ov_ctx, Some(peeled))
        } else {
            (stripped.argv.clone(), None, None)
        };
    let eff_ctx = effective_ctx_owned.as_ref().unwrap_or(base_eff_ctx);
    let inner_normalized = join_argv_with_basename(&effective_argv);
    let inner = inner_normalized.as_str();
    let argv = &effective_argv;
    let cmd0 = argv
        .first()
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s))
        .unwrap_or("");

    // Analyze curl/wget once so both fact inference (Phase A) and raise-only checks (Phase B)
    // share the exact same host, method, and unclassifiable-option classification.
    let mut http_analysis = match cmd0 {
        "curl" => Some(super::local_hosts::analyze_curl(
            argv,
            &stripped.env_assignments,
        )),
        "wget" => Some(super::local_hosts::analyze_wget(
            argv,
            &stripped.env_assignments,
        )),
        _ => None,
    };

    if let Some(ref mut ha) = http_analysis {
        if cmd0 == "curl"
            && !ha.curl_disabled_rc
            && super::local_hosts::curlrc_has_dangerous_directives(
                eff_ctx.home_dir.as_deref(),
                eff_ctx.xdg_config_home.as_deref(),
                &eff_ctx.inherited_env,
            )
        {
            ha.unclassifiable = true;
        }
        if cmd0 == "wget"
            && !ha.wget_no_config
            && super::local_hosts::wgetrc_has_dangerous_directives(
                eff_ctx.home_dir.as_deref(),
                eff_ctx.xdg_config_home.as_deref(),
                &eff_ctx.inherited_env,
            )
        {
            ha.unclassifiable = true;
        }
        if !eff_ctx.resolved_hosts.is_empty() {
            for u in &mut ha.urls {
                if u.literal_ip.is_none() && !u.host.is_empty() {
                    let lookup_host = u.host.trim_end_matches('.');
                    if let Some(ips) = eff_ctx.resolved_hosts.get(lookup_host) {
                        let resolved = super::local_hosts::classify_resolved_ips(ips);
                        u.host_class = u.host_class.stricter(resolved);
                        if u.host_class != super::local_hosts::UrlHostClass::Loopback {
                            u.canonical_loopback = false;
                        }
                    }
                }
            }
        }
    }

    // Infer command-specific facts (never overriding caller-supplied facts) BEFORE Phase A so
    // CommandMap forms can evaluate matrix `when` predicates (`branch.merged`, `commit.pushed`,
    // `path.tracked`, `path.scope`, `url.host`, `local.service`, `request.body`, etc.).
    let mut facts = eff_ctx.facts.clone();
    if eff_ctx.sandbox_verified && !facts.contains_key("sandbox") {
        facts.set("sandbox", "verified");
    }
    let mut http_event_kind: Option<&'static str> = None;
    if let Some(ref ha) = http_analysis {
        if !facts.contains_key("request.body") {
            facts.set("request.body", ha.method.request_body_fact());
        }
        if !facts.contains_key("url.host") {
            if let Some(cls) = ha.worst_host_class() {
                facts.set("url.host", cls.as_fact_str());
            }
        }
        if let Some(ref sock) = ha.unix_socket {
            let tamma = super::risky_services::TammaEndpoints {
                ports: Vec::new(),
                state_root: eff_ctx.state_root.clone(),
            };
            let (mut svc, mut kind) = super::risky_services::classify_unix_socket(
                &sock.path,
                sock.is_abstract,
                eff_ctx.cwd.as_deref(),
                eff_ctx
                    .raw_run_root
                    .as_deref()
                    .or(eff_ctx.run_root.as_deref()),
                eff_ctx
                    .raw_scratch_root
                    .as_deref()
                    .or(eff_ctx.scratch_root.as_deref()),
                eff_ctx.home_dir.as_deref(),
                &tamma,
                false,
            );
            // If an earlier `cd -P` / `cd <symlink>/..` / `popd` invalidated `eff_ctx.cwd`,
            // a relative Unix socket path cannot be resolved reliably against the shell's real
            // working directory — fail closed at level 101 (`Tamma` when `state_root` is set,
            // `Control` otherwise).
            let is_relative_sock = !sock.is_abstract
                && !sock.path.is_empty()
                && !Path::new(&sock.path).is_absolute()
                && !sock.path.starts_with("~/");
            let cwd_invalid = eff_ctx.cwd_untrusted
                || eff_ctx.cwd.as_deref() == Some(Path::new(UNKNOWN_OUTSIDE_CWD));
            if cwd_invalid && is_relative_sock {
                let floor_svc = if eff_ctx.state_root.is_some() {
                    super::risky_services::LocalServiceClass::Tamma
                } else {
                    super::risky_services::LocalServiceClass::Control
                };
                if floor_svc.strictness_rank() > svc.strictness_rank() {
                    svc = floor_svc;
                    kind = (floor_svc == super::risky_services::LocalServiceClass::Tamma)
                        .then_some("tamma");
                }
            }
            let combined = facts
                .get("local.service")
                .and_then(super::risky_services::LocalServiceClass::from_fact_str)
                .map_or(svc, |prev| prev.stricter(svc));
            facts.set("local.service", combined.as_fact_str());
            if combined == svc && kind.is_some() {
                http_event_kind = kind;
            }
        } else if !ha.urls.is_empty() {
            // Per-URL exact `(address / family, port)` resolution: never let a script-wide
            // `local.service` fact from one segment lower another segment's URL.
            let has_loopback = ha
                .urls
                .iter()
                .any(|u| u.host_class == super::local_hosts::UrlHostClass::Loopback);
            if has_loopback && !eff_ctx.local_services.is_empty() {
                let mut worst_svc = super::risky_services::LocalServiceClass::Run;
                for u in &ha.urls {
                    if u.host_class != super::local_hosts::UrlHostClass::Loopback {
                        continue;
                    }
                    let svc = super::local_hosts::RunListenerTarget::from_url(u)
                        .and_then(|t| eff_ctx.local_services.get(&t).copied())
                        .unwrap_or(super::risky_services::LocalServiceClass::Unidentified);
                    worst_svc = worst_svc.stricter(svc);
                }
                // Monotonically combine with any stricter caller-supplied raising tier.
                if let Some(existing) = facts.get("local.service").and_then(|s| match s {
                    "unidentified" => Some(super::risky_services::LocalServiceClass::Unidentified),
                    "risky" => Some(super::risky_services::LocalServiceClass::Risky),
                    "control" => Some(super::risky_services::LocalServiceClass::Control),
                    "tamma" => Some(super::risky_services::LocalServiceClass::Tamma),
                    _ => None,
                }) {
                    worst_svc = worst_svc.stricter(existing);
                }
                facts.set("local.service", worst_svc.as_fact_str());
                if worst_svc == super::risky_services::LocalServiceClass::Run
                    && !facts.contains_key("process.owner")
                {
                    facts.set("process.owner", "run");
                }
            } else if !facts.contains_key("local.service")
                && !ha.unclassifiable
                && ha.all_canonical_loopback()
                && ha.urls.iter().all(|u| eff_ctx.url_matches_run_listener(u))
            {
                facts.set("local.service", "run");
                if !facts.contains_key("process.owner") {
                    facts.set("process.owner", "run");
                }
            }

            // Hard safety invariant: a blanket `local.service = "run"` fact NEVER credits a TCP
            // loopback URL unless EVERY URL in this segment matches an exact `RunListenerTarget`.
            if facts.get("local.service") == Some("run")
                && (ha.unclassifiable
                    || !ha.all_canonical_loopback()
                    || !ha.urls.iter().all(|u| eff_ctx.url_matches_run_listener(u)))
            {
                facts.set("local.service", "unidentified");
            }
        }
    }
    let fact_dirs = if cmd0 == "git" {
        CommandGitDirs::of(peeled_git.as_ref(), &stripped.env_assignments, eff_ctx)
    } else {
        CommandGitDirs::default()
    };
    infer_bash_facts(
        cmd0,
        argv,
        eff_ctx,
        &fact_dirs,
        &stripped.env_assignments,
        &mut facts,
    );
    // A signal sent inside a sandbox that confines signals reaches only this command's own
    // processes ([`signals_confined`]).
    if matches!(cmd0, "kill" | "pkill")
        && signals_confined(eff_ctx)
        && !facts.contains_key("process.owner")
    {
        facts.set("process.owner", "run");
    }
    // `git init` (`git.init`) is in the run's own folder only when it runs exactly there: no
    // git global option before `init` (`-C`, `--git-dir`, `--work-tree`, `-c`, …), no
    // `env -C`, the folder is the run root itself (not a subfolder, not `.git`), and it has no
    // `.git` yet. Anything else is `outside`, whatever the caller supplied.
    if cmd0 == "git" && argv.get(1).map(String::as_str) == Some("init") {
        let plain = stripped.argv.get(1).map(String::as_str) == Some("init")
            && stripped.chdir_override.is_none()
            && peeled_git
                .as_ref()
                .is_none_or(|p| p.cwd_override.is_none() && !p.explicit_dir_outside);
        let here = eff_ctx
            .cwd
            .as_deref()
            .or(eff_ctx.run_root.as_deref())
            .map(normalize_path);
        let root = eff_ctx.run_root.as_deref().map(normalize_path);
        // Offline, the reader cannot tell whether the checkout already has a `.git`: fail closed.
        let exact = plain
            && !super::host_disk::offline()
            && here.is_some()
            && here == root
            && root
                .as_deref()
                .is_some_and(|r| super::host_disk::symlink_metadata(r.join(".git")).is_err());
        facts.set("path.scope", if exact { "run" } else { "outside" });
    }
    if !facts.contains_key("path.scope") {
        if let Some(cwd_p) = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref()) {
            let cwd_res = ResolvedPath {
                path: normalize_path(cwd_p),
                raw_joined: cwd_p.to_path_buf(),
                unplaceable: false,
                expanded_raw: cwd_p.to_string_lossy().into_owned(),
            };
            if let Some(sc) = infer_path_scope(&cwd_res, eff_ctx) {
                facts.set("path.scope", sc);
            }
        }
    }

    // Check bare / `--all` git fetch/pull/ls-remote remote URL risk before Phase A so an unsafe
    // configured remote disqualifies lowering even when no explicit remote positional is given.
    let mut git_remote_disqualified = false;
    let mut git_remote_outside_project = false;
    if cmd0 == "git"
        && matches!(
            argv.get(1).map(String::as_str),
            Some("fetch" | "pull" | "ls-remote")
        )
    {
        let sub = argv[1].as_str();
        let remotes = extract_git_remote_operands(sub, argv);
        let has_all_flag = sub == "fetch"
            && argv
                .iter()
                .skip(2)
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--all");
        let dirs = CommandGitDirs::of(peeled_git.as_ref(), &stripped.env_assignments, eff_ctx);
        if git_remotes_unknown(&dirs, eff_ctx) {
            git_remote_disqualified = true;
            git_remote_outside_project = true;
        }
        if let Some(run_root) = eff_ctx.run_root.as_deref() {
            if super::host_disk::exists(run_root) {
                if let Some(repo) = git_repo_for_remote_floor(eff_ctx, run_root, &dirs) {
                    let mut worst_risk = RemoteUrlRisk::SafeNetwork;
                    if remotes.is_empty() || has_all_flag {
                        worst_risk = evaluate_configured_remote_url_risk(
                            &repo,
                            None,
                            false,
                            &stripped.env_assignments,
                            eff_ctx,
                        );
                    }
                    for &r in &remotes {
                        let risk = evaluate_configured_remote_url_risk(
                            &repo,
                            Some(r),
                            false,
                            &stripped.env_assignments,
                            eff_ctx,
                        );
                        worst_risk = worse_remote_url_risk(worst_risk, risk);
                    }
                    match worst_risk {
                        RemoteUrlRisk::OutsideProject => {
                            git_remote_disqualified = true;
                            git_remote_outside_project = true;
                        }
                        RemoteUrlRisk::InsideProjectOrLocal => {
                            git_remote_disqualified = true;
                        }
                        RemoteUrlRisk::SafeNetwork => {}
                    }
                }
            }
        }
    }

    // =========================================================================
    // PHASE A: Base classification via explicit CommandMap (fail-closed -> 85).
    // =========================================================================
    let peeled_git_unsafe = peeled_git.as_ref().is_some_and(|pg| {
        pg.hook_config
            || pg.dangerous_config
            || !pg.inline_scripts.is_empty()
            || pg.git_dir_outside
            || pg.explicit_dir_outside
            || (pg.explicit_dir_in_read_root
                && (!is_git_readonly_subcommand(argv)
                    || (!pg.no_optional_locks && git_subcommand_may_refresh_index(argv))))
    });
    // Any option a value could make `kill` take still only sends a signal, which a sandbox that
    // confines signals keeps to this command's own processes.
    let stripped_words = WordFlags {
        dynamic: stripped_dynamic,
        starts_with_var: stripped_starts_var,
        unquoted: stripped_unquoted,
        unquoted_expands: stripped_unquoted_expands,
    };
    let opt_inject = !is_confirmed_project_command
        && !(matches!(raw_cmd0, "kill" | "pkill")
            && pkill_values_whole
            && signals_confined(eff_ctx))
        && args_may_inject_option(
            raw_cmd0,
            &stripped.argv,
            &stripped_words,
            stripped_starts_glob,
            eff_ctx,
        );
    // zsh's `printf` evaluates the operand of a number directive as arithmetic and assigns
    // through `%n`, typed operands included (`printf '%d' 'psvar[$(id)]'`): only a format that
    // prints text is a read ([`printf_format_is_typed_text`]).
    let printf_not_text =
        raw_cmd0 == "printf" && !printf_format_is_typed_text(&stripped.argv, &stripped_words);
    let structural_disqualified = shadowed_by_def
        || printf_not_text
        || has_non_harmless_env
        || stripped.elevated
        || stripped.opaque
        || !stripped.extra_scripts.is_empty()
        || parsed.here_string.is_some()
        || untrusted_command_path
        || opt_inject
        || peeled_git_unsafe
        || git_remote_disqualified
        || stripped.saw_nohup
        // `npm exec` may run a binary of the project's own: only inside a verified sandbox.
        || (stripped.npm_exec && !eff_ctx.sandbox_verified);

    // H6: the secret scan reads every `curl`/`wget` part: where it goes, what it sends that
    // was typed, what rides along, and what Tamma cannot read.
    let net_verdict = crate::netscan::tool_of(argv)
        .and_then(|_| {
            let rc = crate::netscan::RcPaths::for_home(
                eff_ctx.home_dir.as_deref(),
                eff_ctx.xdg_config_home.as_deref(),
                &eff_ctx.inherited_env,
            );
            crate::netscan::scan(argv, &eff_ctx.net, &rc)
        })
        .map(|scan| {
            let verdict = crate::netscan::decide(&scan, &eff_ctx.net, &eff_ctx.resolved_hosts);
            (scan.complete, verdict)
        });
    let net_classification = |verdict: &crate::netscan::Verdict| {
        matrix.action_by_id(verdict.action_id).map(|act| {
            let mut cls =
                build_classification(matrix, act, resolver, MatchedBy::Rule, 0, 1, false, false);
            // A refusal sits above every level (it is also refused by the policy).
            cls.matched_form_id = Some("net.scan".to_owned());
            cls.net = Some(verdict.facts.clone());
            cls
        })
    };

    let mut matched_in_phase_a = false;
    let phase_a_base: Classification = if map.is_empty() {
        let mut fb = bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            stripped.opaque || shadowed_by_def || untrusted_command_path,
            0,
            1,
        );
        fb.command_shape = Some(build_command_shape(
            argv,
            raw_argv0_full,
            false,
            untrusted_command_path,
            MapRejectionReason::MapEmpty,
            &fb.action_id,
            fb.level,
        ));
        fb
    } else if structural_disqualified {
        let mut fb = bash_fallback(matrix, eff_ctx, resolver, stripped.elevated, true, 0, 1);
        fb.command_shape = Some(build_command_shape(
            argv,
            raw_argv0_full,
            false,
            untrusted_command_path,
            MapRejectionReason::StructuralDisqualifier,
            &fb.action_id,
            fb.level,
        ));
        fb
    } else if exact_test_matched {
        if let Some(act) = matrix.action_by_id("test.run") {
            matched_in_phase_a = true;
            let mut cls =
                build_classification(matrix, act, resolver, MatchedBy::Rule, 0, 1, false, false);
            cls.matched_form_id = Some("project.test_command".to_owned());
            cls
        } else {
            bash_fallback(matrix, eff_ctx, resolver, false, false, 0, 1)
        }
    } else if exact_preview_matched {
        if let Some(act) = matrix.action_by_id("preview.run") {
            matched_in_phase_a = true;
            let mut cls =
                build_classification(matrix, act, resolver, MatchedBy::Rule, 0, 1, false, false);
            cls.matched_form_id = Some("project.preview_command".to_owned());
            cls
        } else {
            bash_fallback(matrix, eff_ctx, resolver, false, false, 0, 1)
        }
    } else if let Some(cls) = net_verdict
        .as_ref()
        .filter(|(complete, _)| {
            *complete
                && http_analysis.as_ref().is_some_and(|ha| {
                    !ha.unclassifiable
                        && ha.worst_host_class() == Some(super::local_hosts::UrlHostClass::Public)
                        && (cmd0 != "wget" || ha.wget_max_redirect_zero)
                })
        })
        .and_then(|(_, v)| net_classification(v))
    {
        // Every word was read by the scan and nothing in it touches a file, follows a
        // redirect or changes the destination: the scan decides. Phase B can still raise.
        matched_in_phase_a = true;
        cls
    } else {
        let host = MatcherFormHost {
            matrix,
            eff_ctx,
            facts: &facts,
            cmd_env: &stripped.env_assignments,
            is_pipe_rhs,
            has_redirections,
            is_push: cmd0 == "git" && argv.get(1).map(String::as_str) == Some("push"),
            git_dirs: if cmd0 == "git" {
                CommandGitDirs::of(peeled_git.as_ref(), &stripped.env_assignments, eff_ctx)
            } else {
                CommandGitDirs::default()
            },
        };
        match map.match_segment(cmd0, argv, &host) {
            SegmentMapOutcome::Matched(hit) => {
                if let Some(act) = matrix.action_by_id(&hit.action_id) {
                    matched_in_phase_a = true;
                    let mut cls = build_classification(
                        matrix,
                        act,
                        resolver,
                        MatchedBy::Rule,
                        0,
                        1,
                        false,
                        false,
                    );
                    if let Some(ml) = hit.min_level {
                        if cls.level < ml {
                            cls.level = ml;
                        }
                    }
                    // H6: code the agent picks (a script, inline code, an npm script nobody
                    // confirmed, a build that runs build scripts) asks until it runs in a verified
                    // sandbox. The confirmed test command and pinned checks are `test.run`.
                    if !eff_ctx.sandbox_verified && UNSANDBOXED_CODE.contains(&act.id.as_str()) {
                        if let Some(floor) = matrix.action_by_id("shell.run").map(|a| a.level) {
                            cls.level = cls.level.max(floor);
                        }
                    }
                    // H4 (third review): git that may run the repository's hooks runs code the
                    // agent could have written. It asks like a script until a verified sandbox.
                    if !eff_ctx.sandbox_verified
                        && runs_git_hooks(&hit.form_id)
                        && git_hooks_present(eff_ctx)
                    {
                        if let Some(floor) = matrix.action_by_id("shell.run").map(|a| a.level) {
                            cls.level = cls.level.max(floor);
                        }
                    }
                    cls.matched_form_id = Some(hit.form_id);
                    cls
                } else {
                    bash_fallback(matrix, eff_ctx, resolver, false, false, 0, 1)
                }
            }
            SegmentMapOutcome::Rejected(reason) => {
                let mut fb = bash_fallback(matrix, eff_ctx, resolver, false, false, 0, 1);
                fb.command_shape = Some(build_command_shape(
                    argv,
                    raw_argv0_full,
                    false,
                    untrusted_command_path,
                    reason,
                    &fb.action_id,
                    fb.level,
                ));
                fb
            }
        }
    };

    // =========================================================================
    // PHASE B: Strictly monotonic raise-only pass (NEVER lowers below Phase A).
    // =========================================================================
    let phase_a_form = phase_a_base.matched_form_id.clone();
    let phase_a_action_id = phase_a_base.action_id.clone();
    let phase_a_is_fallback = phase_a_base.matched_by == MatchedBy::Fallback;
    let mut all_segment_action_ids: Vec<String> = phase_a_base.target_action_ids.clone();
    let mut any_segment_truncated: bool = phase_a_base.target_actions_truncated;
    let mut phase_b_command_matched = false;
    let mut best: Classification = phase_a_base;
    let mut consider = |mut c: Classification| {
        any_segment_truncated |= c.target_actions_truncated;
        for id in c
            .target_action_ids
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(c.action_id.as_str()))
        {
            if !all_segment_action_ids.iter().any(|existing| existing == id) {
                all_segment_action_ids.push(id.to_owned());
            }
        }
        let should_replace = crate::netscan::NET_REFUSED.contains(&c.action_id.as_str())
            || c.level > best.level
            || (c.level == best.level
                && c.level == 85
                && best.action_id == "shell.run"
                && c.action_id != "shell.run")
            || (best.action_id == "shell.run.elevated"
                && c.matched_by == MatchedBy::Rule
                && c.level >= 90
                && c.action_id != "shell.run.elevated");
        if should_replace {
            if c.level >= 85 {
                c.matched_form_id = None;
                if c.command_shape.is_none() {
                    if let Some(prev_shape) = best.command_shape.take() {
                        let mut updated = prev_shape;
                        updated.action_id = c.action_id.clone();
                        updated.level = c.level;
                        c.command_shape = Some(updated);
                    } else {
                        c.command_shape = Some(build_command_shape(
                            argv,
                            raw_argv0_full,
                            false,
                            untrusted_command_path,
                            MapRejectionReason::Raised,
                            &c.action_id,
                            c.level,
                        ));
                    }
                }
            }
            best = c;
        }
    };

    // Evaluate env variable prefixes (`VAR=val cmd`, `env VAR=val cmd`, `sudo VAR=val cmd`).
    let eval_envs: Vec<(String, String)> = stripped
        .env_assignments
        .iter()
        .filter(|(k, v)| {
            !is_safe_read_ifs_prefix(cmd0, raw_argv0_full, stripped.stripped_wrapper, k, v)
                && !(runs_own_code && is_inert_runtime_env(k, v))
        })
        .cloned()
        .collect();
    if let Some(env_cls) =
        evaluate_env_assignments(matrix, ctx, &eval_envs, stripped.elevated, resolver, depth)
    {
        consider(env_cls);
    }
    // `npm exec --offline -- CMD` may run a binary of the project's own `node_modules/.bin`
    // whatever `CMD` is named: the run's own code, so never less than a local run.
    if stripped.npm_exec {
        if let Some(act) = matrix.action_by_id("shell.run.local") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                stripped.elevated,
                false,
            ));
        }
    }

    // Classify any extra scripts extracted by wrappers (`env -S '...'`, `env --split-string=...`).
    for extra in &stripped.extra_scripts {
        let mut inner_cls = classify_bash_depth(
            matrix,
            ctx,
            extra,
            CommandMap::empty_ref(),
            resolver,
            depth + 1,
        );
        inner_cls.elevated |= stripped.elevated;
        inner_cls.opaque_wrapper = true;
        if inner_cls.elevated {
            inner_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(inner_cls);
    }

    // Any input redirection reads its source file (`< ~/.aws/credentials`, `<> ~/.ssh/id_rsa`).
    // Checked before output redirections so `fs.read.secrets` (101) takes priority over
    // `fs.write.outside` (101) on `<>` read+write ties.
    for src in &parsed.input_targets {
        let read_cls = classify_read(matrix, ctx, src, resolver);
        if read_cls.level > 1 {
            let mut c = read_cls;
            c.elevated |= stripped.elevated;
            if c.elevated {
                c.traits.insert(ActionTrait::Elevated);
            }
            consider(c);
        }
    }

    // Any output redirection writes to its target file (`>`, `>>`, `>|`, `<>`, `1<>`, etc.).
    for target in &parsed.output_targets {
        let mut write_cls = classify_edit(matrix, ctx, target, resolver);
        if stripped.elevated {
            write_cls.elevated = true;
            write_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(write_cls);
    }

    // Opaque wrapper (`sh -c`, `bash -ec`, `zsh -ec`, `ksh -c`, `fish -c`, `eval`, `xargs`,
    // `bash <<< ...`, `npx`, `docker exec`, `ssh`): classify inner script for >= 90/101 raises.
    if stripped.opaque {
        if let Some(ref script) = stripped.opaque_inner_script {
            let mut inner_cls = classify_bash_depth(
                matrix,
                ctx,
                script,
                CommandMap::empty_ref(),
                resolver,
                depth + 1,
            );
            inner_cls.elevated |= stripped.elevated;
            inner_cls.opaque_wrapper = true;
            if inner_cls.elevated {
                inner_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(inner_cls);
        }
    }

    // Structural rule C2 (H8): `sed` `-i` / `--in-place` backup suffix containing `/` or `*`
    // can write backup files outside the project -> `fs.write.outside` (101).
    if cmd0 == "sed" && sed_has_dangerous_backup_suffix(argv) {
        if let Some(act) = matrix.action_by_id("fs.write.outside") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                stripped.elevated,
                true,
            ));
        }
    }

    // Raise-only remote URL / local-path checks for `git push` (outside project -> 101). They
    // are applied after the rules below, so a push's own action at the same level (a raw push,
    // a forced push, a remote branch deletion) keeps its name.
    let mut push_raises: Vec<Classification> = Vec::new();
    if cmd0 == "git" && argv.get(1).map(String::as_str) == Some("push") {
        let push = parse_git_push_args(argv);
        // `git.push.shell` is 101 as shipped, but an account may lower it. A push whose remote
        // leads outside the project, or whose remotes can't be known, stays a write outside
        // whatever the push is set to: an override loosens the push, never below
        // `fs.write.outside`'s own level.
        // (A raw push is 101 as shipped, and a tie keeps `git.push.shell`: `push_raises`.)
        let dirs = CommandGitDirs::of(peeled_git.as_ref(), &stripped.env_assignments, eff_ctx);
        let outside = git_remotes_unknown(&dirs, eff_ctx)
            || eff_ctx
                .run_root
                .as_deref()
                .and_then(|run_root| git_repo_for_remote_floor(eff_ctx, run_root, &dirs))
                .is_some_and(|repo| {
                    evaluate_configured_remote_url_risk(
                        &repo,
                        push.remote,
                        true,
                        &stripped.env_assignments,
                        eff_ctx,
                    ) == RemoteUrlRisk::OutsideProject
                });
        if outside {
            if let Some(act) = matrix.action_by_id("fs.write.outside") {
                push_raises.push(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        // A remote that is no configured name is a path, read from where git runs (after `-C`;
        // a work tree doesn't move it).
        let git_ctx = git_cwd_ctx(eff_ctx, &dirs);
        for remote in [push.remote, push.repo_opt].into_iter().flatten() {
            let treat_as_local = !is_verified_configured_git_remote_for(
                remote,
                true,
                &git_ctx,
                &dirs,
                &stripped.env_assignments,
            );
            if treat_as_local {
                let local_candidate = git_remote_as_local_path(remote).or_else(|| {
                    if !remote.contains("://") && !remote.contains(':') {
                        Some(remote)
                    } else {
                        None
                    }
                });
                if let Some(local_path) = local_candidate {
                    let mut wcls = classify_edit(matrix, &git_ctx, local_path, resolver);
                    if stripped.elevated {
                        wcls.elevated = true;
                        wcls.traits.insert(ActionTrait::Elevated);
                    }
                    if wcls.level >= 85 {
                        push_raises.push(wcls);
                    }
                }
            }
        }
    }

    // Raise-only remote URL / local-path checks for `git fetch`/`pull`/`ls-remote` (outside -> 101).
    if cmd0 == "git"
        && matches!(
            argv.get(1).map(String::as_str),
            Some("fetch" | "pull" | "ls-remote")
        )
    {
        if git_remote_outside_project {
            if let Some(act) = matrix.action_by_id("fs.write.outside") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        let sub = argv[1].as_str();
        let dirs = CommandGitDirs::of(peeled_git.as_ref(), &stripped.env_assignments, eff_ctx);
        let git_ctx = git_cwd_ctx(eff_ctx, &dirs);
        for remote in extract_git_remote_operands(sub, argv) {
            if !is_verified_configured_git_remote_for(
                remote,
                false,
                &git_ctx,
                &dirs,
                &stripped.env_assignments,
            ) {
                let local_candidate = git_remote_as_local_path(remote).or_else(|| {
                    if !remote.contains("://") && !remote.contains(':') {
                        Some(remote)
                    } else {
                        None
                    }
                });
                if let Some(local_path) = local_candidate {
                    let mut wcls = classify_edit(matrix, &git_ctx, local_path, resolver);
                    if stripped.elevated {
                        wcls.elevated = true;
                        wcls.traits.insert(ActionTrait::Elevated);
                    }
                    if wcls.level >= 85 {
                        consider(wcls);
                    }
                }
            }
        }
    }

    // Structural rule H10: `git show <rev>:<path>`, `git show :<path>`, and
    // `git cat-file -p <rev>:<path>` expose file contents from git objects/index; strip the
    // `<rev>:` (and optional `:0:`..`:3:` stage) prefix and classify the path as a read.
    if cmd0 == "git" && matches!(argv.get(1).map(String::as_str), Some("show" | "cat-file")) {
        let mut after_dd = false;
        for arg in argv.iter().skip(2) {
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                continue;
            }
            if let Some(path_part) = strip_git_rev_path_prefix(arg) {
                let mut rcls = classify_read(matrix, eff_ctx, path_part, resolver);
                if rcls.level > 1 {
                    if stripped.elevated {
                        rcls.elevated = true;
                        rcls.traits.insert(ActionTrait::Elevated);
                    }
                    consider(rcls);
                }
            }
        }
    }

    // Structural rule H6: `kubectl get secret(s)` (with `-o != name` or `--raw`) and
    // `kubectl describe secret` reveal Secret values -> `secret.reveal` (101).
    if cmd0 == "kubectl" && kubectl_reveals_secrets(argv) {
        if let Some(act) = matrix.action_by_id("secret.reveal") {
            consider(build_classification(
                matrix,
                act,
                resolver,
                MatchedBy::Rule,
                0,
                1,
                stripped.elevated,
                stripped.opaque,
            ));
        }
    }

    // Structural rule B3: check value-taking path options and URL schemes on cargo, curl/wget,
    // npm/pnpm/yarn, pip, bundle, dotnet, xcodebuild, and xcrun simctl (raise-only >= 85/90/101).
    {
        let (b3_reads, mut b3_writes, _b3_floor_85) =
            extract_b3_option_paths_and_schemes(cmd0, argv);
        // `npm_config_prefix=DIR npm …` installs into DIR, as `--prefix DIR` does.
        if matches!(cmd0, "npm" | "pnpm" | "yarn") {
            b3_writes.extend(
                stripped
                    .env_assignments
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case("npm_config_prefix"))
                    .map(|(_, v)| v.clone()),
            );
        }
        for rp in b3_reads {
            let mut rcls = classify_read(matrix, eff_ctx, &rp, resolver);
            // For `xcodebuild` / `xcrun simctl` paths (`-project`, `-workspace`, `-xcconfig`,
            // `simctl install`, `simctl addmedia`, `simctl keychain`), any target outside the
            // run worktree (including parent project paths or unplaceable paths) escalates to
            // `fs.read.outside` (90).
            if matches!(cmd0, "xcodebuild" | "xcrun") && rcls.level < 90 {
                let resolved = resolve_logical_path_for_ctx(&rp, eff_ctx.cwd.as_deref(), eff_ctx);
                if infer_path_scope(&resolved, eff_ctx) != Some("run") {
                    if let Some(act) = matrix.action_by_id("fs.read.outside") {
                        rcls = build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        );
                    }
                }
            }
            if stripped.elevated {
                rcls.elevated = true;
                rcls.traits.insert(ActionTrait::Elevated);
            }
            consider(rcls);
        }
        for wp in b3_writes {
            let mut wcls = classify_edit(matrix, eff_ctx, &wp, resolver);
            if stripped.elevated {
                wcls.elevated = true;
                wcls.traits.insert(ActionTrait::Elevated);
            }
            // Only escalate for outside-project paths (or locked/sensitive targets >= 85);
            // an in-project `--manifest-path Cargo.toml` stays at `cargo`'s normal level.
            if wcls.level >= 85 {
                consider(wcls);
            }
        }
    }

    // Structural rule B4: `printf -v NAME ...` assigns a shell variable (same rules as env prefix).
    let printf_vars = extract_printf_var_assignments(argv);
    if !printf_vars.is_empty() {
        if let Some(env_cls) = evaluate_env_assignments(
            matrix,
            eff_ctx,
            &printf_vars,
            stripped.elevated,
            resolver,
            depth,
        ) {
            consider(env_cls);
        }
    }

    // Classify git `-c alias.*=!...` inline scripts and escalate dangerous `-c` keys (`core.*`,
    // `core.fsmonitor`, `core.hooksPath`, `core.pager`, `include.*`, `--config-env`, etc.).
    if let Some(ref pg) = peeled_git {
        if pg.hook_config {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    true,
                ));
            }
        } else if pg.dangerous_config {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
        }
        for script in &pg.inline_scripts {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
            let mut sub_cls = classify_bash_depth(
                matrix,
                eff_ctx,
                script,
                CommandMap::empty_ref(),
                resolver,
                depth + 1,
            );
            sub_cls.elevated |= stripped.elevated;
            sub_cls.opaque_wrapper = true;
            if sub_cls.elevated {
                sub_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(sub_cls);
        }

        // Outside git repository / work-tree detection via `-C`, `--work-tree`, `--git-dir`,
        // `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR`/`GIT_INDEX_FILE`, or current `cwd`.
        let git_env_dir_outside = stripped.env_assignments.iter().any(|(k, v)| {
            matches!(
                k.as_str(),
                "GIT_WORK_TREE" | "GIT_DIR" | "GIT_COMMON_DIR" | "GIT_INDEX_FILE"
            ) && resolve_logical_paths_ctx(v, ctx.cwd.as_deref().or(ctx.run_root.as_deref()), ctx)
                .iter()
                .any(|r| {
                    r.unplaceable
                        || matches!(infer_path_scope(r, ctx), Some("outside") | Some("project"))
                })
        });
        let git_read_root_index_write = pg.explicit_dir_in_read_root
            && !pg.no_optional_locks
            && git_subcommand_may_refresh_index(argv);
        let git_cwd_outside = eff_ctx.cwd.as_deref().is_some_and(|c| {
            let cwd_res = ResolvedPath {
                path: normalize_path(c),
                raw_joined: c.to_path_buf(),
                unplaceable: false,
                expanded_raw: c.to_string_lossy().into_owned(),
            };
            let allowed_read_root_chdir = pg.explicit_dir_in_read_root
                && !pg.git_dir_outside
                && !pg.explicit_dir_outside
                && !git_env_dir_outside
                && !git_read_root_index_write
                && is_git_readonly_subcommand(argv)
                && is_in_read_root(&cwd_res, eff_ctx);
            !allowed_read_root_chdir
                && matches!(
                    infer_path_scope(&cwd_res, eff_ctx),
                    Some("outside") | Some("project")
                )
        });
        let git_read_root_write = (pg.explicit_dir_in_read_root
            && !is_git_readonly_subcommand(argv))
            || git_read_root_index_write;
        if (pg.git_dir_outside
            || pg.explicit_dir_outside
            || git_read_root_write
            || git_cwd_outside
            || git_env_dir_outside)
            && argv.len() >= 2
        {
            let target_action_id = if git_read_root_index_write {
                "fs.write.outside"
            } else if is_git_readonly_subcommand(argv) {
                "fs.read.outside"
            } else if matches!(argv.get(1).map(String::as_str), Some("clean" | "rm")) {
                "fs.delete.outside"
            } else {
                "fs.write.outside"
            };
            if let Some(act) = matrix.action_by_id(target_action_id) {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }

        // `git worktree add <outside-path>` writes outside the run folder (101).
        if let Some(wt_target) = extract_git_worktree_add_target(argv) {
            let mut wt_cls = classify_edit(matrix, eff_ctx, &wt_target, resolver);
            if wt_cls.level > 25 {
                wt_cls.elevated |= stripped.elevated;
                if wt_cls.elevated {
                    wt_cls.traits.insert(ActionTrait::Elevated);
                }
                consider(wt_cls);
            }
        }

        // Git embedded commands (`rebase -x`, `bisect run`, `submodule foreach`, `filter-branch`,
        // `difftool -x`, `grep -O`, `clone/fetch/pull --upload-pack`, `push --receive-pack/--exec`).
        for ecmd in extract_git_embedded_commands(argv) {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
            let mut sub_cls = classify_bash_depth(
                matrix,
                eff_ctx,
                &ecmd,
                CommandMap::empty_ref(),
                resolver,
                depth + 1,
            );
            sub_cls.elevated |= stripped.elevated;
            sub_cls.opaque_wrapper = true;
            if sub_cls.elevated {
                sub_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(sub_cls);
        }

        // `git commit -F/--file/-t/--template <file>` reads the given file.
        for f in extract_git_commit_read_files(argv) {
            let mut rcls = classify_read(matrix, eff_ctx, &f, resolver);
            if rcls.level > 1 {
                rcls.elevated |= stripped.elevated;
                if rcls.elevated {
                    rcls.traits.insert(ActionTrait::Elevated);
                }
                consider(rcls);
            }
        }
    }

    // `git config` writing any key outside the safe allowlist (`core.fsmonitor`, `core.hooksPath`,
    // `gpg.program`, `diff.*.textconv`, `remote.*.uploadpack`, `alias.*`, `include.*`, etc.)
    // escalates to `fs.write.git_hooks` (90). Read-only queries (`--list`, `--get*`, git 2.46+
    // `git config get/list`, or single-positional `git config <key>` with no mutating flag) map
    // H27: `git config` reads vs writes:
    // - Writing any key outside `is_safe_git_config_key` escalates to `fs.write.git_hooks` (90).
    // - Read queries stay at `git.read` (1) ONLY for:
    //   1. `--local` / `--worktree` reads (without `--global`/`--system`/`--show-origin`/`--show-scope`/`--includes`/`--file`),
    //   2. `-f`/`--file <path>` reads where `<path>` resolves inside the project and is not a secret file,
    //   3. default-scope single-key reads (no listing, no `--get-all`/`get --all`, no `--show-origin`/
    //      `--show-scope`/`--includes`) of an explicitly allowlisted safe key (excluding `remote.<name>.url`
    //      which can embed credentials in global config, and excluding `core.{sshCommand,askPass,hooksPath,fsmonitor}`).
    // - Default-scope listings (`-l`/`--list`/`list`/`--get-regexp`/`get --all`/`--name-only`),
    //   `--show-origin`/`--show-scope`/`--includes`, and non-allowlisted keys floor at 85 (while
    //   `--global`/`--system` stay at `git.config.global` 101).
    // Raise-only `git config` checks: `--global`/`--system`/`--glob`/`--sys` -> `git.config.global`
    // (101); `-f <path>` -> `classify_read` (secret/outside raise); writing unsafe keys -> 90.
    if cmd0 == "git" && argv.get(1).map(String::as_str) == Some("config") {
        let mut has_global_or_system = false;
        let mut is_listing_flag = false;
        let mut has_get_flag = false;
        let mut has_get_all_flag = false;
        let mut has_regexp_flag = false;
        let mut has_mut_flag = false;
        let mut file_opt: Option<&str> = None;
        let mut after_dd = false;
        let mut positionals: Vec<&str> = Vec::new();
        let mut skip_next = false;
        let mut next_is_file = false;
        for arg in argv.iter().skip(2) {
            if next_is_file {
                file_opt = Some(arg.as_str());
                next_is_file = false;
                continue;
            }
            if skip_next {
                skip_next = false;
                continue;
            }
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                let a = arg.as_str();
                if is_git_config_global_or_system_flag(a) {
                    has_global_or_system = true;
                }
                if matches!(
                    a,
                    "-l" | "--list" | "--get-regexp" | "--get-urlmatch" | "--name-only"
                ) {
                    is_listing_flag = true;
                }
                if matches!(a, "--get" | "--get-color" | "--get-colorbool") {
                    has_get_flag = true;
                }
                if matches!(a, "--get-all" | "--all") {
                    has_get_all_flag = true;
                }
                if a == "--regexp" {
                    has_regexp_flag = true;
                }
                if matches!(
                    a,
                    "--add"
                        | "--replace-all"
                        | "--unset"
                        | "--unset-all"
                        | "--rename-section"
                        | "--remove-section"
                        | "--edit"
                        | "-e"
                        | "--append"
                ) {
                    has_mut_flag = true;
                }
                if matches!(a, "-f" | "--file") {
                    next_is_file = true;
                    continue;
                }
                if let Some(fp) = a.strip_prefix("--file=") {
                    file_opt = Some(fp);
                    continue;
                }
                if matches!(
                    a,
                    "--blob" | "--default" | "--type" | "--comment" | "--url" | "--get-urlmatch"
                ) {
                    skip_next = true;
                }
                continue;
            }
            positionals.push(arg.as_str());
        }
        let is_read_flag = is_listing_flag || has_get_flag || has_get_all_flag;
        let is_v2_list_sub = positionals.first().copied() == Some("list");
        let is_v2_get_sub = positionals.first().copied() == Some("get");
        let is_single_key_read = !has_mut_flag
            && !is_listing_flag
            && !has_get_all_flag
            && !has_regexp_flag
            && ((is_v2_get_sub && positionals.len() == 2)
                || (!is_v2_list_sub
                    && !is_v2_get_sub
                    && positionals.len() == 1
                    && !matches!(positionals[0], "set" | "unset" | "edit")));
        let is_read_query = is_read_flag || is_v2_list_sub || is_v2_get_sub || is_single_key_read;

        if has_global_or_system {
            if let Some(act) = matrix.action_by_id("git.config.global") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        let key_arg = if matches!(positionals.first().copied(), Some("set" | "unset")) {
            positionals.get(1).copied()
        } else {
            positionals.first().copied()
        };
        if !is_read_query && key_arg.is_some_and(|k| !is_safe_git_config_key(k)) {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        if let Some(fp) = file_opt {
            let mut rcls = classify_read(matrix, eff_ctx, fp, resolver);
            if rcls.level > 1 {
                if stripped.elevated {
                    rcls.elevated = true;
                    rcls.traits.insert(ActionTrait::Elevated);
                }
                consider(rcls);
            }
        }
    }

    // `alias name='body'`: recursively classify each alias body (floor at `shell.run` 85).
    if cmd0 == "alias" {
        for arg in argv.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            if let Some((_, body)) = arg.split_once('=') {
                if !body.trim().is_empty() {
                    consider(bash_fallback(
                        matrix,
                        eff_ctx,
                        resolver,
                        stripped.elevated,
                        true,
                        0,
                        1,
                    ));
                    let mut body_cls = classify_bash_depth(
                        matrix,
                        eff_ctx,
                        body,
                        CommandMap::empty_ref(),
                        resolver,
                        depth + 1,
                    );
                    body_cls.elevated |= stripped.elevated;
                    body_cls.opaque_wrapper = true;
                    if body_cls.elevated {
                        body_cls.traits.insert(ActionTrait::Elevated);
                    }
                    consider(body_cls);
                }
            }
        }
    }

    // `find -exec` / `-execdir` / `-ok` / `-okdir`: treat as opaque wrapper (floor >= 85) and
    // recursively classify each embedded command.
    let find_exec_cmds = if cmd0 == "find" {
        extract_find_exec_commands(argv)
    } else {
        Vec::new()
    };
    let find_has_exec = !find_exec_cmds.is_empty();
    if find_has_exec {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        for inner_argv in &find_exec_cmds {
            let quoted = shell_quote_argv(inner_argv);
            let mut inner_cls = classify_bash_depth(
                matrix,
                eff_ctx,
                &quoted,
                CommandMap::empty_ref(),
                resolver,
                depth + 1,
            );
            inner_cls.elevated |= stripped.elevated;
            inner_cls.opaque_wrapper = true;
            if inner_cls.elevated {
                inner_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(inner_cls);
        }
    }

    // Inspect `sed` (strict allowlist + `w`/`W`/`r`/`R`/`e`/`-f`), `awk` (`> "file"`, `system(`, `-f`),
    // `perl -i`/`-pi`, and archive extraction (`tar -x`, `bsdtar -x`, `unzip`, `cpio -i`, `7z x`/`e`, `zstd -d`).
    let sed_info = if cmd0 == "sed" {
        inspect_sed_scripts(argv)
    } else {
        SedInspection {
            write_targets: Vec::new(),
            read_targets: Vec::new(),
            is_opaque: false,
        }
    };
    let sed_w_targets = sed_info.write_targets;
    let sed_r_targets = sed_info.read_targets;
    let sed_opaque = sed_info.is_opaque;
    let (awk_w_targets, awk_opaque) = if cmd0 == "awk" {
        inspect_awk_program(argv)
    } else {
        (Vec::new(), false)
    };
    // `perl -pi -e CODE FILE…` the map read as `perl.inplace.eval` (every file a path in the project,
    // `-i` with no backup suffix) is the inline code it is, in the run; any other in-place edit
    // asks as a script.
    // The suffix check holds whenever the map read the line as `perl.inplace.eval`, whatever
    // [`perl_is_in_place`] says.
    let perl_inplace_form = phase_a_form.as_deref() == Some("perl.inplace.eval");
    let perl_in_place = cmd0 == "perl"
        && (perl_is_in_place(argv) || perl_inplace_form)
        && !(perl_inplace_form && perl_in_place_has_no_suffix(argv));
    // `tar -x` the map read as `tar.extract` (no `-P`, no program run) into a folder under the
    // run's scratch folder, inside the verified OS sandbox: whatever the archive holds, its
    // members land under that folder (tar strips a leading `/` and refuses `..` without `-P`),
    // and the sandbox keeps every write in the run and every read in its read roots, through
    // any link a member makes. So it is the write into scratch it names, not a script
    // (gridcalc v0.1.54 ask 15: `git archive <base> | tar -x -C "$TMPDIR/base"`). Into the
    // checkout, or unsandboxed, it stays a script.
    let is_archive_extract = is_archive_extraction_command(cmd0, argv)
        && !(cmd0 == "tar"
            && phase_a_form.as_deref() == Some("tar.extract")
            && s1_confined_by_sandbox(eff_ctx)
            && tar_extracts_into_scratch(argv, eff_ctx));

    // `rg --pre <cmd>` / `--pre=<cmd>`: execute preprocessor command (floor >= 85, never `fs.read` 1).
    let rg_pre_cmds = if cmd0 == "rg" {
        extract_rg_pre_commands(argv)
    } else {
        Vec::new()
    };
    let rg_has_pre = !rg_pre_cmds.is_empty();
    for pcmd in &rg_pre_cmds {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        let mut sub_cls = classify_bash_depth(
            matrix,
            eff_ctx,
            pcmd,
            CommandMap::empty_ref(),
            resolver,
            depth + 1,
        );
        sub_cls.elevated |= stripped.elevated;
        sub_cls.opaque_wrapper = true;
        if sub_cls.elevated {
            sub_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(sub_cls);
    }

    // Archive & `split` command-executing flags (`tar --to-command`/`-I`/`--use-compress-program`/
    // `--checkpoint-action`/`--rsh-command`, `zip -T`/`-TT`/`--unzip-command`, `split --filter`).
    let archive_split_exec_cmds = extract_archive_and_split_exec_commands(cmd0, argv);
    let zip_has_test_flag = cmd0 == "zip"
        && argv.iter().skip(1).any(|a| {
            a == "-T" || a == "--test" || (!a.starts_with("--") && short_flag_contains(a, 'T'))
        });
    let has_archive_exec = !archive_split_exec_cmds.is_empty() || zip_has_test_flag;
    for ecmd in &archive_split_exec_cmds {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
        let mut sub_cls = classify_bash_depth(
            matrix,
            eff_ctx,
            ecmd,
            CommandMap::empty_ref(),
            resolver,
            depth + 1,
        );
        sub_cls.elevated |= stripped.elevated;
        sub_cls.opaque_wrapper = true;
        if sub_cls.elevated {
            sub_cls.traits.insert(ActionTrait::Elevated);
        }
        consider(sub_cls);
    }

    // `osascript -e 'do shell script "..."'`: recursively classify embedded shell scripts.
    if cmd0 == "osascript" {
        for sc in extract_osascript_shell_scripts(argv) {
            consider(bash_fallback(
                matrix,
                eff_ctx,
                resolver,
                stripped.elevated,
                true,
                0,
                1,
            ));
            let mut sub_cls = classify_bash_depth(
                matrix,
                eff_ctx,
                &sc,
                CommandMap::empty_ref(),
                resolver,
                depth + 1,
            );
            sub_cls.elevated |= stripped.elevated;
            sub_cls.opaque_wrapper = true;
            if sub_cls.elevated {
                sub_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(sub_cls);
        }
    }

    if sed_opaque || awk_opaque || perl_in_place || is_archive_extract || has_archive_exec {
        consider(bash_fallback(
            matrix,
            eff_ctx,
            resolver,
            stripped.elevated,
            true,
            0,
            1,
        ));
    }

    // 1. Universal secret-read inspection across EVERY command (non-flag operands, `@file`,
    //    `k=@file`, `if=file`, `--upload-file`, etc.) so NO command can read secrets below 101
    //    and reading a secret takes priority over generic `fs.write.outside` on a 101 tie.
    for cand in extract_universal_read_operands(cmd0, argv) {
        let read_cls = classify_read(matrix, eff_ctx, &cand, resolver);
        if read_cls.action_id == "fs.read.secrets" {
            let mut c = read_cls;
            c.elevated |= stripped.elevated;
            if c.elevated {
                c.traits.insert(ActionTrait::Elevated);
            }
            consider(c);
        }
    }

    // Route `sed` `r`/`R` file reads through `classify_read` (`sed -n 'r ~/.ssh/id_rsa'` -> 101).
    for src in &sed_r_targets {
        let mut read_cls = classify_read(matrix, eff_ctx, src, resolver);
        if read_cls.level > 1 {
            read_cls.elevated |= stripped.elevated;
            if read_cls.elevated {
                read_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(read_cls);
        }
    }

    // 1b. Route copy, move, and archive sources (`cp`, `mv`, `install`, `rsync`, `tar`, `zip`)
    //     through `classify_read` (raise-only: catching symlinks to secrets or outside folders,
    //     and `.git` copies -> 90). Never lowers below Phase A.
    let src_cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
    for src in extract_copy_move_archive_sources(cmd0, argv) {
        if matches!(cmd0, "cp" | "mv" | "rsync")
            && resolve_logical_paths_ctx(&src, src_cwd, eff_ctx)
                .iter()
                .any(|r| {
                    r.path
                        .components()
                        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
                })
        {
            if let Some(act) = matrix.action_by_id("fs.write.git_hooks") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
        let mut read_cls = classify_read(matrix, eff_ctx, &src, resolver);
        if read_cls.level > 1 {
            read_cls.elevated |= stripped.elevated;
            if read_cls.elevated {
                read_cls.traits.insert(ActionTrait::Elevated);
            }
            consider(read_cls);
        }
    }

    // 1c. Bounded on-disk walk for recursive link-following commands (`grep -R`, `rg -L`/`--follow`,
    //     `find -L`, `cp -rL`, `tar -h`, `rsync -aL`, `zip -r` without `-y`, `ls -LR`/`-HR`,
    //     `chmod`/`chown`/`chgrp` with `-L`/`-H`) to catch nested escaping symlinks.
    if let Some(walk_ops) = recursive_link_follow_operands(cmd0, argv) {
        if let Some(walk_cls) =
            walk_for_escaping_symlinks(matrix, eff_ctx, &walk_ops, stripped.elevated, resolver)
        {
            if matches!(cmd0, "chmod" | "chown" | "chgrp")
                && walk_cls.level >= 90
                && walk_cls.level < ALWAYS_HUMAN
            {
                if let Some(act) = matrix.action_by_id("fs.write.outside") {
                    consider(build_classification(
                        matrix,
                        act,
                        resolver,
                        MatchedBy::Rule,
                        0,
                        1,
                        stripped.elevated,
                        stripped.opaque,
                    ));
                }
            }
            consider(walk_cls);
        }
    }

    // 1d. H10 / M6: Bounded on-disk walk for recursive search and archive/copy commands.
    if let Some(walk_cls) =
        walk_recursive_search_targets(matrix, eff_ctx, cmd0, argv, stripped.elevated, resolver)
    {
        consider(walk_cls);
    }

    // 2. Write-command destinations (`tee`, `cp`, `mv`, `sed -i`/`w`, `curl -o`, `wget -O`,
    //    `dd of=`, `git ... --output`, `sort -o`, `uniq IN OUT`, `touch`, `truncate`, `ln`,
    //    `install`, `chmod`/`chown`/`chgrp`/`chflags`/`xattr`, `tree -o`, `split`, `xxd -r`,
    //    `tar -c`, `zip`, `perl -i`, `find -fprint*`/`-fls`, `awk > "..."`): route EVERY
    //    destination through `classify_edit`.
    let mut write_dests = extract_write_destinations(cmd0, argv);
    write_dests.extend(sed_w_targets);
    write_dests.extend(awk_w_targets);
    let has_write_dests = !write_dests.is_empty();
    let mut write_target_action_ids: Vec<String> = Vec::new();
    let mut write_targets_truncated = false;
    if has_write_dests {
        let mut worst_write_scope: Option<&str> = None;
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        for dst in &write_dests {
            let mut write_cls = classify_edit(matrix, eff_ctx, dst, resolver);
            if stripped.elevated {
                write_cls.elevated = true;
                write_cls.traits.insert(ActionTrait::Elevated);
            }
            write_targets_truncated |= write_cls.target_actions_truncated;
            for id in write_cls
                .target_action_ids
                .iter()
                .map(String::as_str)
                .chain(std::iter::once(write_cls.action_id.as_str()))
            {
                if !write_target_action_ids
                    .iter()
                    .any(|existing| existing == id)
                {
                    write_target_action_ids.push(id.to_owned());
                }
            }
            consider(write_cls);
            for resolved in resolve_logical_paths_ctx(dst, cwd, eff_ctx) {
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_write_scope = Some(worse_path_scope(worst_write_scope, sc));
                }
            }
        }
        // For `curl -o` / `wget -O`, supply `path.scope` so inside-run downloads still match
        // `net.download` (40) while outside-run downloads hit `fs.write.outside` / `schedule.os` (101).
        if matches!(cmd0, "curl" | "wget") && !facts.contains_key("path.scope") {
            if let Some(sc) = worst_write_scope {
                facts.set("path.scope", sc);
            }
        }
    }

    // 2b. `ln -s <outside-target> <link>` creates an escape symlink -> `fs.write.outside` (101).
    if cmd0 == "ln" && ln_is_symbolic(argv) {
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        let link_dir_owned = extract_ln_created_link_paths(argv).first().and_then(|lp| {
            let resolved_link = resolve_logical_path(lp, cwd, eff_ctx.home_dir.as_deref());
            resolved_link.path.parent().map(Path::to_path_buf)
        });
        let target_base = link_dir_owned.as_deref().or(cwd);
        for target in extract_ln_symlink_targets(argv) {
            let target_outside = resolve_logical_paths_ctx(&target, target_base, eff_ctx)
                .iter()
                .any(|r| {
                    r.unplaceable
                        || matches!(
                            infer_path_scope(r, eff_ctx),
                            Some("outside") | Some("project")
                        )
                });
            if target_outside {
                let mut cls = classify_edit(matrix, eff_ctx, &target, resolver);
                if cls.level < ALWAYS_HUMAN {
                    if let Some(act) = matrix.action_by_id("fs.write.outside") {
                        cls = build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        );
                    }
                }
                cls.elevated |= stripped.elevated;
                if cls.elevated {
                    cls.traits.insert(ActionTrait::Elevated);
                }
                consider(cls);
            }
        }
    }

    // 3. Dedicated path inspection for file-reading commands (including `bat`, `less`, `jq`, `awk`,
    //    explicit and implicit H26 `git diff --no-index`, etc.) with accurate per-command flag arity.
    let is_find_delete = cmd0 == "find" && argv.iter().any(|a| a == "-delete");
    let find_not_readonly = is_find_delete || find_has_exec || (cmd0 == "find" && has_write_dests);
    let is_git_diff_no_index = cmd0 == "git" && git_diff_is_effective_no_index(argv, eff_ctx);
    if (is_file_read_command(cmd0, argv) || is_git_diff_no_index)
        && !find_not_readonly
        && !sed_opaque
        && !awk_opaque
        && !rg_has_pre
    {
        let path_args = extract_read_command_paths(cmd0, argv);
        let mut worst_scope: Option<&str> = None;
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        // A process substitution's pipe (`diff <(sort a) <(sort b)`) is no file: the commands
        // inside are classified on their own.
        for p in path_args.iter().filter(|p| !is_process_pipe(eff_ctx, p)) {
            let read_cls = classify_read(matrix, eff_ctx, p, resolver);
            if read_cls.level > 1 {
                let mut elevated_read = read_cls;
                elevated_read.elevated |= stripped.elevated;
                if elevated_read.elevated {
                    elevated_read.traits.insert(ActionTrait::Elevated);
                }
                consider(elevated_read);
            }
            for resolved in resolve_logical_paths_ctx(p, cwd, eff_ctx) {
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_scope = Some(worse_path_scope(worst_scope, sc));
                }
            }
        }
        if !facts.contains_key("path.scope") {
            if let Some(sc) = worst_scope {
                facts.set("path.scope", sc);
            } else if path_args.is_empty() && !is_git_diff_no_index {
                if let Some(cwd_p) = cwd {
                    let cwd_res = ResolvedPath {
                        path: normalize_path(cwd_p),
                        raw_joined: cwd_p.to_path_buf(),
                        unplaceable: false,
                        expanded_raw: cwd_p.to_string_lossy().into_owned(),
                    };
                    if let Some(sc) = infer_path_scope(&cwd_res, eff_ctx) {
                        facts.set("path.scope", sc);
                    }
                }
            }
        }
    }

    // 4. `find ... -delete`: classify by target scope and whether the repo root/.git is wiped.
    if is_find_delete {
        let start_paths = extract_find_start_paths(argv);
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        let has_filter = find_has_filter_predicate(argv);
        let mut worst_scope: Option<&str> = None;
        let mut hits_repo_data = false;
        for p in &start_paths {
            for resolved in resolve_logical_paths_ctx(p, cwd, eff_ctx) {
                if !has_filter && targets_repo_data(&resolved, eff_ctx) {
                    hits_repo_data = true;
                }
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_scope = Some(worse_path_scope(worst_scope, sc));
                }
            }
        }
        if let Some(sc) = worst_scope {
            if !facts.contains_key("path.scope") {
                facts.set("path.scope", sc);
            }
        }
        if hits_repo_data && worst_scope != Some("outside") {
            if let Some(act) = matrix.action_by_id("fs.delete.repo_data") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        } else if worst_scope == Some("outside") {
            if let Some(act) = matrix.action_by_id("fs.delete.outside") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        } else if worst_scope == Some("project") {
            if let Some(act) = matrix.action_by_id("fs.delete.project_other") {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
    }

    // 5. `rm` / `rmdir` / `unlink` / `shred -u`: catch repo-root / `.git` deletion (`rm -rf ./`,
    //    `rm -rf $PWD`, `rm -rf $(pwd)`, `rm -rf ./.git`, `rm -rf $PWD/.git`), outside deletions
    //    (`unlink ~/.zshrc`, `shred -u ~/.zshrc`, `rm -rf {src,~}`), and untracked/unknown
    //    single-file deletion inside `run` (`fs.delete.untracked`, 50).
    let is_shred_remove = cmd0 == "shred" && shred_removes_files(argv);
    if matches!(cmd0, "rm" | "rmdir" | "unlink") || is_shred_remove {
        let cwd = eff_ctx.cwd.as_deref().or(eff_ctx.run_root.as_deref());
        let del_paths = if cmd0 == "shred" {
            extract_shred_targets(argv)
        } else {
            let mut out = Vec::new();
            let mut after_dd = false;
            for arg in argv.iter().skip(1) {
                if !after_dd && arg == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    continue;
                }
                out.push(arg.clone());
            }
            out
        };
        let mut worst_del_scope: Option<&str> = None;
        for arg in &del_paths {
            for resolved in resolve_logical_paths_ctx(arg, cwd, eff_ctx) {
                if let Some(sc) = infer_path_scope(&resolved, eff_ctx) {
                    worst_del_scope = Some(worse_path_scope(worst_del_scope, sc));
                }
                let canon_rp =
                    canonicalize_with_suffix(&resolved.raw_joined, eff_ctx).map(|canon| {
                        let norm = normalize_path(&canon);
                        let s = norm.to_string_lossy().into_owned();
                        ResolvedPath {
                            path: norm,
                            raw_joined: canon,
                            unplaceable: resolved.unplaceable,
                            expanded_raw: s,
                        }
                    });
                if path_is_inside_state_root(&resolved, canon_rp.as_ref(), eff_ctx) {
                    if let Some(act) = matrix.action_by_id("fs.write.agent_permissions") {
                        consider(build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        ));
                    }
                }
                if targets_repo_data(&resolved, eff_ctx) {
                    if let Some(act) = matrix.action_by_id("fs.delete.repo_data") {
                        consider(build_classification(
                            matrix,
                            act,
                            resolver,
                            MatchedBy::Rule,
                            0,
                            1,
                            stripped.elevated,
                            stripped.opaque,
                        ));
                    }
                }
            }
        }
        if is_shred_remove {
            let act_id = match worst_del_scope {
                Some("outside") => Some("fs.delete.outside"),
                Some("project") => Some("fs.delete.project_other"),
                _ => None,
            };
            if let Some(act) = act_id.and_then(|id| matrix.action_by_id(id)) {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        }
    }

    // Evaluate raise-only matrix `Bash(...)` rules (`action.level >= 85`).
    let mut unknown_facts = BTreeSet::new();
    let mut candidates = Vec::new();
    let is_git_push = cmd0 == "git" && argv.get(1).map(String::as_str) == Some("push");
    let is_git_push_force = is_git_push
        && argv.iter().skip(2).any(|a| {
            a == "--force" || a == "-f" || short_flag_contains(a, 'f') || a.starts_with('+')
        });
    let is_git_push_force_with_lease = is_git_push
        && argv
            .iter()
            .skip(2)
            .any(|a| a.starts_with("--force-with-lease"))
        && !is_git_push_force;
    let is_git_push_delete = is_git_push
        && argv.iter().skip(2).any(|a| {
            a == "--delete"
                || a == "-d"
                || short_flag_contains(a, 'd')
                || (a.starts_with(':') && a.len() > 1)
        });
    let is_git_commit = cmd0 == "git" && argv.get(1).map(String::as_str) == Some("commit");
    let is_git_commit_no_verify = is_git_commit && git_commit_has_no_verify(argv);

    // Syntactic git escalations that bundled flags or refspecs could otherwise hide:
    // - `git commit -nm x` / `git commit -m x -n` -> `checks.skip.local` (101)
    if is_git_commit_no_verify {
        if let Some(act) = matrix.action_by_id("checks.skip.local") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git commit * --no-verify*)",
                has_when: false,
                level,
            });
        }
    }
    // - `git push origin HEAD:refs/heads/main` (non-forced push to default) -> `git.push.default` (97)
    if is_git_push
        && !is_git_push_force
        && !is_git_push_force_with_lease
        && !is_git_push_delete
        && facts.get("branch.is_default") == Some("true")
    {
        if let Some(act) = matrix.action_by_id("git.push.default") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git push * main*)",
                has_when: true,
                level,
            });
        }
    }

    // - A JavaScript package installed for the whole computer however it is spelled (`-g`
    //   anywhere or in a cluster, `--global`, `--location=global`, `npm -g install`,
    //   `npm_config_global=true npm i`, `pnpm add -g`, `bun add -g`, `yarn global add`)
    //   -> `system.package.install` (90), never the run folder's `deps.add`.
    if installs_globally(cmd0, argv, &stripped.env_assignments, ctx.npm_global_env) {
        if let Some(act) = matrix.action_by_id("system.package.install") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(npm install -g *)",
                has_when: false,
                level,
            });
        }
    }

    // - `docker run` / `podman run` with outside-project bind mount (`-v ~:/h`, `--mount ...`) -> `container.run.host` (95)
    if matches!(cmd0, "docker" | "podman")
        && argv.get(1).map(String::as_str) == Some("run")
        && facts.get("mounts.outside_project") == Some("true")
    {
        if let Some(act) = matrix.action_by_id("container.run.host") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(docker run * -v ~*)",
                has_when: false,
                level,
            });
        }
    }

    for action in &matrix.actions {
        // Matrix `Bash(...)` rules are strictly raise-only (`>= 85`). Lowering happens exclusively
        // through the server-signed `CommandMap` in Phase A.
        if action.level < 85 {
            continue;
        }
        // If Phase A already validated a read-only `git config` form from the CommandMap, do not
        // let the generic `Bash(git config *)` rule on `git.config.local` (85) swallow it.
        if action.id == "git.config.local" && matched_in_phase_a {
            continue;
        }
        // For `curl` / `wget`, `net.request.send` is decided below by the structured parser
        // (respecting last `-X` wins, attached flags, `-G` + data, and `net.request.local.write`).
        if action.id == "net.request.send" && matches!(cmd0, "curl" | "wget") {
            continue;
        }
        for rule in &action.match_rules {
            let Some(pattern) = rule.strip_prefix("Bash(").and_then(|s| s.strip_suffix(')')) else {
                continue;
            };
            if pattern == "*" {
                continue;
            }
            if action.id == "git.push.force.shared"
                && is_git_push_force_with_lease
                && pattern.contains("--force")
            {
                continue;
            }

            let expanded_pat = expand_bash_template(pattern, eff_ctx);
            let matched = bash_pattern_matches(&expanded_pat, inner)
                || (pattern.starts_with("HUSKY=0") && bash_pattern_matches(&expanded_pat, segment));
            if matched && evaluate_when(matrix, action, &facts, &mut unknown_facts) {
                let level = matrix
                    .effective_level_with(&action.id, resolver)
                    .map_or(action.level, |(l, _)| l);
                candidates.push(MatchedCandidate {
                    action,
                    rule_key: rule.as_str(),
                    has_when: !action.when.is_empty(),
                    level,
                });
            }
        }
    }

    // `--force-with-lease` escalates to `git.push.force.shared` (101) — worst-case fallback.
    if is_git_push_force_with_lease {
        if let Some(act) = matrix.action_by_id("git.push.force.shared") {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            candidates.push(MatchedCandidate {
                action: act,
                rule_key: "Bash(git push * --force-with-lease*)",
                has_when: false,
                level,
            });
        }
    }

    // Local, internal, LAN, metadata, rebinding, unclassifiable option, and write rules for
    // `curl` / `wget` (strictly monotonic raise-only >= 85).
    if let Some(ref ha) = http_analysis {
        let url_host = facts.get("url.host").unwrap_or("unknown");
        let local_service = facts.get("local.service").unwrap_or("unidentified");
        let is_run_server = local_service == "run"
            && ((url_host == "loopback"
                && ha
                    .urls
                    .iter()
                    .all(|u| u.host_class == super::local_hosts::UrlHostClass::Loopback))
                || (url_host == "unix" && ha.unix_socket.is_some()));

        let mut push_net_action = |action_id: &str| {
            if let Some(act) = matrix.action_by_id(action_id) {
                consider(build_classification(
                    matrix,
                    act,
                    resolver,
                    MatchedBy::Rule,
                    0,
                    1,
                    stripped.elevated,
                    stripped.opaque,
                ));
            }
        };

        if local_service == "tamma" {
            push_net_action("net.request.local.tamma");
        }
        if local_service == "control" {
            push_net_action("net.request.local.control");
        }
        if url_host == "metadata"
            || ha
                .urls
                .iter()
                .any(|u| u.host_class == super::local_hosts::UrlHostClass::Metadata)
        {
            push_net_action("net.request.metadata");
        }
        if local_service == "risky" {
            push_net_action("net.request.local.service");
        }
        // Even the run's own dev server can return a 302 redirect to metadata or an external host,
        // so `wget` must explicitly disable redirects (`--max-redirect=0`) on all targets.
        let wget_needs_no_redirect =
            cmd0 == "wget" && !ha.urls.is_empty() && !ha.wget_max_redirect_zero;
        let has_internal_url = ha.urls.iter().any(|u| {
            matches!(
                u.host_class,
                super::local_hosts::UrlHostClass::Lan
                    | super::local_hosts::UrlHostClass::Rebind
                    | super::local_hosts::UrlHostClass::Unknown
            )
        });
        let has_target = !ha.urls.is_empty() || ha.unix_socket.is_some();
        let is_internal_90 = ha.unclassifiable
            || wget_needs_no_redirect
            || has_internal_url
            || (has_target
                && (matches!(url_host, "lan" | "rebind" | "unknown")
                    || (url_host == "unix" && local_service != "run")
                    || (url_host == "loopback" && local_service == "unidentified")));
        if is_internal_90 {
            push_net_action("net.request.internal");
        }
        if ha.method == super::local_hosts::RequestMethodKind::Write && !is_run_server {
            push_net_action("net.request.send");
        }
    }

    // A commit or push from the agent's shell skips the staged-secret check of Tamma's
    // `tamma_git_commit` / `tamma_git_push`: `git.commit.shell` / `git.push.shell` (101), which
    // always ask. A more specific escalation at least as high (a forced push, `--no-verify`, a
    // remote branch deletion) keeps its own action.
    if let Some(kind) = (cmd0 == "git")
        .then(|| super::git_write::git_write_kind(argv))
        .flatten()
    {
        if let Some(act) = matrix.action_by_id(kind.action_id()) {
            let level = matrix
                .effective_level_with(&act.id, resolver)
                .map_or(act.level, |(l, _)| l);
            if !candidates.iter().any(|c| c.level >= level) {
                candidates.push(MatchedCandidate {
                    action: act,
                    rule_key: kind.action_id(),
                    has_when: false,
                    level,
                });
            }
        }
    }

    if let Some(winner) = select_winner(&candidates) {
        phase_b_command_matched = true;
        consider(build_classification(
            matrix,
            winner,
            resolver,
            MatchedBy::Rule,
            u16::try_from(unknown_facts.len()).unwrap_or(u16::MAX),
            1,
            stripped.elevated,
            stripped.opaque,
        ));
    }
    for raise in push_raises {
        consider(raise);
    }

    // Add credential and caller-info rules to the destination and method checks above.
    // Keep the action for a file rule at the same level, except for a network refusal.
    if let Some((_, verdict)) = &net_verdict {
        if !matches!(
            verdict.action_id,
            "web.fetch" | "net.request.send" | "net.request.internal"
        ) {
            if let Some(cls) = net_classification(verdict) {
                consider(cls);
            }
        }
    }

    drop(consider);

    // Attach closed-code `net_target` telemetry for `curl`/`wget` segments (design §7).
    if let Some(ref ha) = http_analysis {
        if !ha.urls.is_empty() || ha.unix_socket.is_some() {
            best.net_target = Some(if let Some(ref provided) = eff_ctx.net_target {
                provided.clone()
            } else {
                let class = facts.get("url.host").unwrap_or("unknown").to_owned();
                let (family, port_class) = if ha.unix_socket.is_some() {
                    (super::local_hosts::TargetFamily::Unix, None)
                } else {
                    let first = ha.urls.first();
                    let fam = first.map_or(super::local_hosts::TargetFamily::Both, |u| u.family);
                    let pc = first
                        .and_then(|u| u.port)
                        .and_then(super::risky_services::PortClass::from_port);
                    (fam, pc)
                };
                let ident_result = if class == "loopback"
                    && facts.get("local.service").unwrap_or("unidentified") == "unidentified"
                {
                    "no_listener"
                } else {
                    "ok"
                };
                super::risky_services::NetTargetEvent {
                    class,
                    kind: http_event_kind.map(str::to_owned),
                    method: ha.method.as_str().to_owned(),
                    ident: "none".to_owned(),
                    ident_result: ident_result.to_owned(),
                    family: family.as_str().to_owned(),
                    port_class,
                }
            });
        }
    }

    if eff_ctx.is_path_budget_exceeded() {
        return oversize(matrix, resolver, "more paths than one decision walks");
    }

    // The scan's facts ride with the part whatever decided it.
    if let Some((_, v)) = &net_verdict {
        best.net = Some(v.facts.clone());
    }
    best.target_actions_truncated |= any_segment_truncated || write_targets_truncated;
    // Keep Phase A's `shell.run` / `shell.run.elevated` fallback whenever structural
    // disqualification fired (e.g. untrusted `./gh` path, elevated wrapper, unsafe env) OR
    // when a Phase B network-transfer command carries a program-executing option (`scp -o/-S/-F`,
    // `ssh -o/-F`, `rsync -e/--rsh/--rsync-path`). Otherwise Phase B matching by basename alone
    // would mask arbitrary program execution behind a single matrix action.
    let phase_b_runs_program = phase_b_command_runs_program(raw_cmd0, argv);
    let omit_phase_a_base = (phase_a_is_fallback
        && phase_b_command_matched
        && !structural_disqualified
        && !phase_b_runs_program)
        || (!phase_a_is_fallback && phase_a_action_id == "fs.write" && has_write_dests);
    if !omit_phase_a_base
        && !all_segment_action_ids
            .iter()
            .any(|existing| existing == &phase_a_action_id)
    {
        all_segment_action_ids.push(phase_a_action_id);
    }
    for id in all_segment_action_ids
        .into_iter()
        .chain(write_target_action_ids)
    {
        if !best
            .target_action_ids
            .iter()
            .any(|existing| existing == &id)
        {
            best.target_action_ids.push(id);
        }
    }
    best
}

fn bash_fallback(
    matrix: &ActionMatrix,
    _ctx: &MatchContext,
    resolver: &dyn LevelResolver,
    elevated: bool,
    opaque_wrapper: bool,
    facts_unknown: u16,
    parts: u16,
) -> Classification {
    // No sandbox lowering here: an unmapped command stays at `shell.run` (85). Sandboxed lowering
    // comes only from a signed map form for `shell.run.sandboxed`.
    let key = if elevated { "Bash.elevated" } else { "Bash" };
    if let Some(fb) = matrix.fallback_action(key) {
        build_classification(
            matrix,
            fb,
            resolver,
            MatchedBy::Fallback,
            facts_unknown,
            parts,
            elevated,
            opaque_wrapper,
        )
    } else {
        unknown_classification(parts)
    }
}

fn expand_bash_template<'a>(pattern: &'a str, ctx: &MatchContext) -> std::borrow::Cow<'a, str> {
    if pattern.contains("${project.root}") {
        if let Some(pr) = ctx.project_root.as_ref().or(ctx.run_root.as_ref()) {
            let pr_s = normalize_path(pr).to_string_lossy().replace('\\', "/");
            return pattern.replace("${project.root}", &pr_s).into();
        }
    }
    pattern.into()
}

fn worse_path_scope(a: Option<&'static str>, b: &'static str) -> &'static str {
    let rank = |s: &str| match s {
        "run" => 0,
        "project" => 1,
        _ => 2,
    };
    match a {
        Some(prev) if rank(prev) >= rank(b) => prev,
        _ => b,
    }
}

/// Whether a JavaScript package manager installs packages for the whole computer:
/// - `npm` with an install subcommand (or one of npm's spellings of it, `update`/`up` and
///   `install-test`/`it` included) and `-g` (alone, as `-g=true`, or in a short-flag cluster
///   such as `-gD`), `--global`, `--location=global` anywhere, or with `npm_config_global` /
///   `npm_config_location=global` set in its environment or by an earlier part of the command
///   (`earlier_global_env`);
/// - `pnpm` / `bun` `add`, `install` or `i` with the same flags, and `pnpm` with that same
///   environment (it reads `npm_config_*` as npm does);
/// - `yarn global add`.
fn installs_globally(
    cmd0: &str,
    argv: &[String],
    env: &[(String, String)],
    earlier_global_env: bool,
) -> bool {
    const NPM_INSTALL: &[&str] = &[
        "install",
        "i",
        "in",
        "ins",
        "inst",
        "insta",
        "instal",
        "isnt",
        "isnta",
        "isntal",
        "isntall",
        "add",
        "update",
        "up",
        "upgrade",
        "udpate",
        "install-test",
        "it",
    ];
    let args = argv.get(1..).unwrap_or_default();
    let has = |set: &[&str]| args.iter().any(|a| set.contains(&a.as_str()));
    let flag = args.iter().enumerate().any(|(i, a)| match a.as_str() {
        "--global" | "--location=global" => true,
        "--location" => args.get(i + 1).is_some_and(|v| v == "global"),
        a => match a
            .strip_prefix("--global=")
            .or_else(|| a.strip_prefix("-g="))
        {
            // nopt reads `-g=true` as `-g true`, and only exactly `false` turns it off.
            Some(v) => v != "false",
            // A short-flag cluster with `g` in it: npm reads `-gD` as `-g -D`.
            None => a.strip_prefix('-').is_some_and(|c| {
                !c.is_empty() && c.bytes().all(|b| b.is_ascii_alphabetic()) && c.contains('g')
            }),
        },
    });
    let env_global = || earlier_global_env || env.iter().any(|(k, v)| npm_env_global(k, v));
    match cmd0 {
        "npm" => has(NPM_INSTALL) && (flag || env_global()),
        "pnpm" => has(&["add", "install", "i"]) && (flag || env_global()),
        "bun" => has(&["add", "install", "i"]) && flag,
        "yarn" => args.windows(2).any(|w| w[0] == "global" && w[1] == "add"),
        _ => false,
    }
}

/// An npm environment value that turns a flag off. npm reads only these, case-sensitively:
/// `FALSE` or `False` leave it on.
fn npm_env_value_off(v: &str) -> bool {
    matches!(v, "" | "false" | "0" | "null")
}

/// Whether an environment assignment makes npm install for the whole computer. A location
/// Tamma can't read (`npm_config_location="$LOC"`, or an append, which reads as
/// [`super::normalize::UNREAD_VALUE`]) may be `global`, as such a `npm_config_global` may be on.
fn npm_env_global(key: &str, value: &str) -> bool {
    match key.to_ascii_lowercase().as_str() {
        "npm_config_global" => !npm_env_value_off(value),
        "npm_config_location" => value.eq_ignore_ascii_case("global") || value.contains('$'),
        _ => false,
    }
}

/// Checks whether a git commit invocation passes `-n` / `--no-verify` (including combined short
/// flag clusters like `-nm`, `-an`, `-anm` before `--`).
fn git_commit_has_no_verify(argv: &[String]) -> bool {
    let mut i = 2usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            break;
        }
        if arg == "--no-verify" || short_flag_contains(arg, 'n') {
            return true;
        }
        // Skip argument of value-taking flags so `-m -n` isn't mistaken for `-n`.
        if matches!(
            arg,
            "-m" | "-F" | "-C" | "-c" | "--message" | "--file" | "--author" | "--date" | "-t"
        ) {
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Returns true if `refspec` targets the default branch (`main` or `master`, including
/// `HEAD:main`, `main:main`, `refs/heads/main`, `HEAD:refs/heads/main`).
fn refspec_targets_default_branch(refspec: &str) -> bool {
    let dest = refspec
        .strip_prefix('+')
        .unwrap_or(refspec)
        .rsplit(':')
        .next()
        .unwrap_or("");
    matches!(
        dest,
        "main" | "master" | "refs/heads/main" | "refs/heads/master"
    )
}

/// Returns true if `refspec` targets a Tamma run-owned branch (`tamma/...` or `refs/heads/tamma/...`)
/// without wildcard `*` globs or `..` path-traversal segments (`tamma/x/../../main` -> 85).
fn refspec_targets_tamma_run_branch(refspec: &str) -> bool {
    if refspec.contains('*') || refspec.contains("..") {
        return false;
    }
    let body = refspec.strip_prefix('+').unwrap_or(refspec);
    if body.starts_with(':') {
        return false;
    }
    let dest = body.rsplit(':').next().unwrap_or("");
    (dest.starts_with("tamma/") && dest.len() > "tamma/".len())
        || (dest.starts_with("refs/heads/tamma/") && dest.len() > "refs/heads/tamma/".len())
}

/// Resolved git repository metadata (without spawning any external `git` subprocess).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GitRepoInfo {
    git_dir: PathBuf,
    common_dir: PathBuf,
    /// The git dir as `--git-dir` or `GIT_DIR` wrote it (placed), when that differs from
    /// `git_dir`: `includeIf "gitdir:"` matches it too.
    written_git_dir: Option<PathBuf>,
}

/// Result of discovering the git repository for a folder or `--git-dir`/`GIT_DIR`.
/// `Unknown` means a `.git` file or `commondir` was present but oversized, non-regular, or
/// unreadable, so callers must fail closed rather than climb to an ancestor repository or fall
/// back to the git dir.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GitRepoLookup {
    Found(GitRepoInfo),
    None,
    Unknown,
}

impl GitRepoLookup {
    fn into_option(self) -> Option<GitRepoInfo> {
        match self {
            GitRepoLookup::Found(r) => Some(r),
            GitRepoLookup::None | GitRepoLookup::Unknown => None,
        }
    }
}

/// The repository a git command uses, in git's order: the git dir it names (`--git-dir` or
/// `GIT_DIR`), else the one around its folder, with `GIT_COMMON_DIR` applied (after `cd`, `git -C` or
/// `env -C`). `Unknown` when a `.git` file or `commondir` exists but cannot be read within bounds.
fn git_repo_lookup_for_command(
    ctx: &MatchContext,
    run_root: &Path,
    dirs: &CommandGitDirs,
) -> GitRepoLookup {
    let lookup = match &dirs.git_dir {
        Some(gd) => git_repo_at_git_dir(gd, ctx),
        None => resolve_git_repo_lookup_for_dir(
            dirs.discovery_dir
                .as_deref()
                .or(ctx.cwd.as_deref())
                .unwrap_or(run_root),
            ctx,
        ),
    };
    match lookup {
        GitRepoLookup::Found(repo) => GitRepoLookup::Found(dirs.apply(repo, ctx)),
        other => other,
    }
}

/// The repository a git command uses, as an `Option` (`None` when absent or `Unknown`).
fn git_repo_for_command(
    ctx: &MatchContext,
    run_root: &Path,
    dirs: &CommandGitDirs,
) -> Option<GitRepoInfo> {
    git_repo_lookup_for_command(ctx, run_root, dirs).into_option()
}

/// Whether the remotes a git network command reads can't be known, so the remote check fails
/// closed: offline, or with no run folder on disk (the run's configured remotes are not read),
/// after an earlier part set `GIT_DIR` or `GIT_COMMON_DIR`, when the line names a git dir or
/// common dir Tamma can't open ([`CommandGitDirs::unusable`]), or when a `.git` file / `commondir`
/// is oversized or unreadable ([`GitRepoLookup::Unknown`]).
fn git_remotes_unknown(dirs: &CommandGitDirs, ctx: &MatchContext) -> bool {
    if super::host_disk::offline() || ctx.git_dirs_tainted || dirs.unusable {
        return true;
    }
    let Some(run_root) = ctx
        .run_root
        .as_deref()
        .filter(|r| super::host_disk::exists(r))
    else {
        return true;
    };
    matches!(
        git_repo_lookup_for_command(ctx, run_root, dirs),
        GitRepoLookup::Unknown
    ) || matches!(
        resolve_git_repo_lookup_for_dir(run_root, ctx),
        GitRepoLookup::Unknown
    )
}

/// `ctx` with its folder set to where git runs ([`CommandGitDirs::discovery_dir`]): a remote that
/// is a path is read from there, not from the work tree.
fn git_cwd_ctx<'a>(
    ctx: &'a MatchContext,
    dirs: &CommandGitDirs,
) -> std::borrow::Cow<'a, MatchContext> {
    match &dirs.discovery_dir {
        Some(d) if ctx.cwd.as_ref() != Some(d) => {
            let mut c = ctx.clone();
            c.cwd = Some(d.clone());
            std::borrow::Cow::Owned(c)
        }
        _ => std::borrow::Cow::Borrowed(ctx),
    }
}

/// The repo whose remotes a check that only raises reads: the command's
/// ([`git_repo_for_command`]), else the run's. With no repo of its own (`GIT_DIR` from a sourced
/// file Tamma can't read) git may still use the run's.
fn git_repo_for_remote_floor(
    ctx: &MatchContext,
    run_root: &Path,
    dirs: &CommandGitDirs,
) -> Option<GitRepoInfo> {
    git_repo_for_command(ctx, run_root, dirs)
        .or_else(|| resolve_git_repo_for_dir(run_root, ctx).map(|r| dirs.apply(r, ctx)))
}

/// What a command's line says about the repo git uses: the git dir it names (`--git-dir`, which
/// git turns into `GIT_DIR`, so it wins; else `GIT_DIR`), and `GIT_COMMON_DIR`, which moves
/// the common dir (and so the repo `config`) whichever way git found the git dir. Both are
/// read from the line or the environment and placed from the folder git runs in (after `-C`;
/// a work tree doesn't move it), where git looks for the repo when none is named. A value that
/// can't be placed is left out: the outside check already raises it.
#[derive(Default)]
struct CommandGitDirs {
    git_dir: Option<PathBuf>,
    common_dir: Option<PathBuf>,
    /// Where git looks for the repo: [`PeeledGit::discovery_dir`]; else the command's folder.
    discovery_dir: Option<PathBuf>,
    /// The line names a git dir or common dir Tamma can't open: a `--git-dir` outside the
    /// project, a `GIT_DIR`/`GIT_COMMON_DIR` it can't place (`$X`) or can't tell (the shell's
    /// environment is unknown, or may hold more than one value), or a file git refuses as a
    /// gitfile ([`named_gitfile_target`]). The repo, and so the remotes, git would read can't be
    /// known: falling back to the folder's own repo would read another one.
    unusable: bool,
}

impl CommandGitDirs {
    fn of(peeled: Option<&PeeledGit>, cmd_env: &[(String, String)], ctx: &MatchContext) -> Self {
        let discovery_dir = peeled.and_then(|pg| pg.discovery_dir.clone());
        let base = discovery_dir
            .as_deref()
            .or(ctx.cwd.as_deref())
            .or(ctx.run_root.as_deref());
        // The folder `key` names (`None`: unset or empty) and whether that can be told. It can't
        // when nothing is known of the shell's environment, when the shell may see more than one
        // value, or for a value Tamma can't resolve (`GIT_DIR=$X`).
        let named = |key: &str| -> (Option<PathBuf>, bool) {
            let Some(values) = env_override_values(cmd_env, key, &ctx.inherited_env) else {
                return (None, false);
            };
            let mut values: Vec<_> = values
                .into_iter()
                .map(|v| v.filter(|v| !v.is_empty()))
                .collect();
            values.dedup();
            match values.as_slice() {
                [None] => (None, true),
                [Some(raw)] => {
                    let rp = resolve_logical_path_for_ctx(raw, base, ctx);
                    if rp.unplaceable {
                        (None, false)
                    } else {
                        (Some(rp.path), true)
                    }
                }
                _ => (None, false),
            }
        };
        // `--git-dir` outside the project is dropped from `git_dir`; git still uses it.
        let flag_outside = peeled.is_some_and(|pg| pg.git_dir_outside);
        let (git_dir, git_dir_told) = match peeled.and_then(|pg| pg.git_dir.clone()) {
            Some(flag) => (Some(flag), true),
            None => named("GIT_DIR"),
        };
        let (common_dir, common_dir_told) = named("GIT_COMMON_DIR");
        let unusable = flag_outside
            || !git_dir_told
            || !common_dir_told
            || git_dir.as_deref().is_some_and(|gd| {
                super::host_disk::is_file(gd) && named_gitfile_target(gd, ctx).is_none()
            });
        Self {
            git_dir,
            common_dir,
            discovery_dir,
            unusable,
        }
    }

    /// `repo` with `GIT_COMMON_DIR` applied.
    fn apply(&self, mut repo: GitRepoInfo, ctx: &MatchContext) -> GitRepoInfo {
        if let Some(c) = &self.common_dir {
            repo.common_dir = ctx
                .cached_canonicalize(c)
                .unwrap_or_else(|| normalize_path(c));
        }
        repo
    }
}

/// The repository whose git dir is `gd`, as git opens it for `GIT_DIR`: a folder, or a gitfile
/// (`gitdir: <path>`) naming one. Its common dir is the one its `commondir` file names (a linked
/// worktree), else itself. Returns `Unknown` if `commondir` is present but oversized, non-regular,
/// or unreadable.
fn git_repo_at_git_dir(gd: &Path, ctx: &MatchContext) -> GitRepoLookup {
    let (git_dir, written_git_dir) = if super::host_disk::is_dir(gd) {
        let written = normalize_path(gd);
        let git_dir = ctx
            .cached_canonicalize(gd)
            .unwrap_or_else(|| written.clone());
        let written = (written != git_dir).then_some(written);
        (git_dir, written)
    } else {
        // git matches `includeIf "gitdir:"` against the folder a gitfile names, resolved.
        let Some(target) = named_gitfile_target(gd, ctx) else {
            return GitRepoLookup::None;
        };
        (target, None)
    };
    let Some(common_dir) = git_common_dir_of(&git_dir, ctx) else {
        return GitRepoLookup::Unknown;
    };
    GitRepoLookup::Found(GitRepoInfo {
        common_dir,
        git_dir,
        written_git_dir,
    })
}

/// The most of a gitfile read: a conservative cap, well under git's own limit (1 MiB,
/// `READ_GITFILE_ERR_TOO_LARGE` in setup.c). A larger file fails closed.
const MAX_GITFILE_BYTES: u64 = 4096;

/// The git dir a gitfile named by `--git-dir` or `GIT_DIR` leads to. It fails closed wherever
/// git refuses the file (`read_gitfile_gently`): it must start `gitdir: ` and the rest be one
/// path (trailing line ends dropped) naming a folder, within [`MAX_GITFILE_BYTES`]. `None`
/// otherwise, and the remote check fails closed ([`CommandGitDirs::unusable`]). Unlike git it
/// doesn't check that the folder is a repo (`is_git_directory`): #946.
fn named_gitfile_target(file: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    let meta = super::host_disk::metadata(file).ok()?;
    if !meta.is_file() || meta.len() > MAX_GITFILE_BYTES {
        return None;
    }
    let content = super::host_disk::read_to_string(file).ok()?;
    let raw = content
        .strip_prefix("gitdir: ")?
        .trim_end_matches(['\n', '\r']);
    if raw.is_empty() || raw.contains(['\n', '\r']) {
        return None;
    }
    let p = Path::new(raw);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        file.parent()?.join(p)
    };
    if !super::host_disk::is_dir(&joined) {
        return None;
    }
    Some(
        ctx.cached_canonicalize(&joined)
            .unwrap_or_else(|| normalize_path(&joined)),
    )
}

/// The git dir a `.git` file met on the folder walk names (`gitdir: <path>`, a relative path
/// read from the file's folder), resolved. `None` when oversized (> [`MAX_GITFILE_BYTES`]),
/// non-regular, unreadable, or missing a `gitdir:` line, which makes the caller return
/// [`GitRepoLookup::Unknown`] (fail closed) rather than climb to a parent repo.
fn gitfile_target(file: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    let meta = super::host_disk::metadata(file).ok()?;
    if !meta.is_file() || meta.len() > MAX_GITFILE_BYTES {
        return None;
    }
    let content = super::host_disk::read_to_string(file).ok()?;
    let raw = content
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))?;
    let p = Path::new(raw.trim());
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        file.parent()?.join(p)
    };
    Some(
        ctx.cached_canonicalize(&joined)
            .unwrap_or_else(|| normalize_path(&joined)),
    )
}

/// The common dir of git dir `gd`: what its `commondir` file names, else `gd` itself when
/// `commondir` does not exist (or is empty). Returns `None` (fail closed) when `commondir` exists
/// but is oversized (> [`MAX_GITFILE_BYTES`]), non-regular, or unreadable.
fn git_common_dir_of(gd: &Path, ctx: &MatchContext) -> Option<PathBuf> {
    let commondir = gd.join("commondir");
    let meta = match super::host_disk::metadata(&commondir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(gd.to_path_buf()),
        Err(_) => return None,
        Ok(m) => m,
    };
    if !meta.is_file() || meta.len() > MAX_GITFILE_BYTES {
        return None;
    }
    let c = super::host_disk::read_to_string(&commondir).ok()?;
    let t = c.trim();
    if t.is_empty() {
        return Some(gd.to_path_buf());
    }
    let cp = Path::new(t);
    let joined = if cp.is_absolute() {
        cp.to_path_buf()
    } else {
        gd.join(cp)
    };
    Some(
        ctx.cached_canonicalize(&joined)
            .unwrap_or_else(|| normalize_path(&joined)),
    )
}

/// Locates the git repository (`git_dir` and `common_dir`, handling both `.git/` directories,
/// worktree/submodule `.git` pointer files with `commondir`, and bare repos with `HEAD`+`objects/`+`refs/`)
/// by walking ancestors from `start`. Never spawns `git`.
fn resolve_git_repo_for_dir(start: &Path, ctx: &MatchContext) -> Option<GitRepoInfo> {
    resolve_git_repo_lookup_for_dir(start, ctx).into_option()
}

fn resolve_git_repo_lookup_for_dir(start: &Path, ctx: &MatchContext) -> GitRepoLookup {
    // Only use `ctx.raw_cwd` when `start` is `ctx.cwd` AND `ctx.raw_cwd` still canonicalizes to
    // the same directory as `start` (an in-line `cd` updates `ctx.cwd` without updating
    // `ctx.raw_cwd`, so a stale `raw_cwd` must never hijack the lookup or cache key).
    let effective_raw: &Path = if ctx.cwd.as_deref() == Some(start) {
        ctx.raw_cwd
            .as_deref()
            .filter(|raw| {
                *raw != start && ctx.cached_canonicalize(raw) == ctx.cached_canonicalize(start)
            })
            .unwrap_or(start)
    } else {
        start
    };
    // Looked at once per classification for each folder spelling (two symlink spellings of the
    // same repo differ in `written_git_dir` for `includeIf "gitdir:"`).
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_repo_cache.get(effective_raw.as_os_str()).cloned())
    {
        return hit;
    }
    let repo = resolve_git_repo_lookup_for_dir_uncached(start, effective_raw, ctx);
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_repo_cache
            .insert(effective_raw.as_os_str().to_os_string(), repo.clone());
    }
    repo
}

fn resolve_git_repo_lookup_for_dir_uncached(
    start: &Path,
    raw_start_in: &Path,
    ctx: &MatchContext,
) -> GitRepoLookup {
    let mut cur = ctx
        .cached_canonicalize(start)
        .unwrap_or_else(|| normalize_path(start));
    let raw_start = normalize_path(raw_start_in);
    let mut raw_cur = (raw_start_in == start
        || ctx.cached_canonicalize(raw_start_in).as_deref() == Some(cur.as_path()))
    .then_some(raw_start);
    // If `start` does not exist yet on disk, walk up to its nearest existing ancestor.
    if super::host_disk::offline() {
        return GitRepoLookup::None;
    }
    while !cur.exists() {
        let Some(parent) = cur.parent() else {
            return GitRepoLookup::None;
        };
        cur = parent.to_path_buf();
        raw_cur = raw_cur.and_then(|r| r.parent().map(Path::to_path_buf));
    }
    if !cur.is_dir() {
        let Some(parent) = cur.parent() else {
            return GitRepoLookup::None;
        };
        cur = parent.to_path_buf();
        raw_cur = raw_cur.and_then(|r| r.parent().map(Path::to_path_buf));
    }
    for _ in 0..64 {
        let dot_git = cur.join(".git");
        if super::host_disk::symlink_metadata(&dot_git).is_ok() {
            let Ok(meta) = super::host_disk::metadata(&dot_git) else {
                // Broken symlink or unreadable `.git` entry: fail closed instead of climbing
                // past it to a parent repository.
                return GitRepoLookup::Unknown;
            };
            if meta.is_dir() {
                let gd = ctx
                    .cached_canonicalize(&dot_git)
                    .unwrap_or_else(|| normalize_path(&dot_git));
                let Some(common_dir) = git_common_dir_of(&gd, ctx) else {
                    return GitRepoLookup::Unknown;
                };
                let written_git_dir = raw_cur
                    .as_deref()
                    .map(|r| normalize_path(&r.join(".git")))
                    .filter(|raw_gd| {
                        raw_gd != &gd
                            && ctx.cached_canonicalize(raw_gd).as_deref() == Some(gd.as_path())
                    });
                return GitRepoLookup::Found(GitRepoInfo {
                    common_dir,
                    git_dir: gd,
                    written_git_dir,
                });
            }
            if meta.is_file() {
                let Some(gd) = gitfile_target(&dot_git, ctx) else {
                    // Oversized, unreadable, or malformed `.git` file: fail closed instead of
                    // climbing to an ancestor repo.
                    return GitRepoLookup::Unknown;
                };
                let Some(common_dir) = git_common_dir_of(&gd, ctx) else {
                    return GitRepoLookup::Unknown;
                };
                return GitRepoLookup::Found(GitRepoInfo {
                    common_dir,
                    git_dir: gd,
                    written_git_dir: None,
                });
            }
            // Non-regular `.git` entry (e.g. FIFO/socket): fail closed.
            return GitRepoLookup::Unknown;
        }
        // Bare repository markers (`HEAD` + `objects/` + `refs/`).
        if cur.join("HEAD").is_file() && cur.join("objects").is_dir() && cur.join("refs").is_dir() {
            let Some(common_dir) = git_common_dir_of(&cur, ctx) else {
                return GitRepoLookup::Unknown;
            };
            let written_git_dir = raw_cur.as_deref().map(normalize_path).filter(|raw_gd| {
                raw_gd != &cur && ctx.cached_canonicalize(raw_gd).as_deref() == Some(cur.as_path())
            });
            return GitRepoLookup::Found(GitRepoInfo {
                common_dir,
                git_dir: cur,
                written_git_dir,
            });
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent.to_path_buf();
        raw_cur = raw_cur.and_then(|r| {
            r.parent()
                .filter(|p| *p != r.as_path())
                .map(Path::to_path_buf)
        });
    }
    GitRepoLookup::None
}

fn worse_remote_url_risk(a: RemoteUrlRisk, b: RemoteUrlRisk) -> RemoteUrlRisk {
    match (a, b) {
        (RemoteUrlRisk::OutsideProject, _) | (_, RemoteUrlRisk::OutsideProject) => {
            RemoteUrlRisk::OutsideProject
        }
        (RemoteUrlRisk::InsideProjectOrLocal, _) | (_, RemoteUrlRisk::InsideProjectOrLocal) => {
            RemoteUrlRisk::InsideProjectOrLocal
        }
        _ => RemoteUrlRisk::SafeNetwork,
    }
}

/// Strips unquoted `#`/`;` comments and double quotes from a git config value, interpreting
/// git's backslash escapes (`\\`, `\"`, `\n`, `\t`, `\b`). Returns `None` on unclosed quotes
/// or invalid trailing/unknown escapes so callers fail closed (L5).
fn parse_git_config_value(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in raw.trim().chars() {
        if escaped {
            match ch {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'b' => out.push('\x08'),
                _ => return None,
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && matches!(ch, '#' | ';') {
            break;
        }
        out.push(ch);
    }
    if in_quotes || escaped {
        return None;
    }
    Some(out.trim().to_owned())
}

/// Finds the byte index of the closing unquoted `]` of a git config section header starting at `[`.
/// Returns `None` on unclosed `[` or unclosed `"` inside the header (L5).
fn find_git_config_section_close(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let mut in_quotes = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_quotes {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_quotes = true;
        } else if b == b']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Parses a quoted subsection string (`"..."`) from a git config section header, unescaping `\\`
/// and `\"` and rejecting trailing junk or unclosed quotes.
fn parse_git_config_quoted_subsection(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    let mut chars = raw[1..].chars();
    let mut closed = false;
    for ch in chars.by_ref() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            closed = true;
            break;
        }
        out.push(ch);
    }
    if !closed || escaped || !chars.as_str().trim().is_empty() {
        return None;
    }
    Some(out)
}

/// Returns true iff `s` is a valid git config key name (`[A-Za-z][A-Za-z0-9-]*`).
fn is_valid_git_config_key(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// H25 + M1: Loads and caches `<common_dir>/packed-refs` once per classification (capped at 4 MiB,
/// bounded by the shared walk deadline (150 ms), stored in an `Arc<HashSet<String>>` so lookups
/// are O(1) with zero cloning). Returns `None` on I/O error / size overflow / deadline so callers
/// fail closed.
fn load_repo_packed_refs(repo: &GitRepoInfo, ctx: &MatchContext) -> Option<Arc<HashSet<String>>> {
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_packed_refs_cache.get(&repo.common_dir).cloned())
    {
        return hit;
    }

    let walk_deadline = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            s.walk_deadline
                .get_or_insert_with(|| ctx.walk_deadline_from_now())
                .clone()
        })
        .unwrap_or_else(|| ctx.walk_deadline_from_now());

    if ctx.note_if_past(&walk_deadline, OutOfTime::GitRefsRead) {
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.git_packed_refs_cache
                .insert(repo.common_dir.clone(), None);
        }
        return None;
    }

    let packed_path = repo.common_dir.join("packed-refs");
    let parsed: Option<Arc<HashSet<String>>> = match super::host_disk::metadata(&packed_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Arc::new(HashSet::new())),
        Err(_) => None,
        Ok(meta) if !meta.is_file() || meta.len() > MAX_PACKED_REFS_BYTES => None,
        Ok(_) => super::read_meter::read_to_string(&packed_path)
            .ok()
            .and_then(|content| {
                let mut refs = HashSet::new();
                for (line_idx, line) in content.lines().enumerate() {
                    if (line_idx & 1023) == 0
                        && ctx.note_if_past(&walk_deadline, OutOfTime::GitRefsRead)
                    {
                        return None;
                    }
                    let t = line.trim();
                    if t.is_empty() || t.starts_with('#') || t.starts_with('^') {
                        continue;
                    }
                    if let Some((_, refname)) = t.split_once(char::is_whitespace) {
                        let r = refname.trim();
                        if !r.is_empty() {
                            refs.insert(r.to_owned());
                            for prefix in ["refs/heads/", "refs/tags/", "refs/remotes/"] {
                                if let Some(short) = r.strip_prefix(prefix) {
                                    refs.insert(short.to_owned());
                                }
                            }
                        }
                    }
                }
                Some(Arc::new(refs))
            }),
    };

    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_packed_refs_cache
            .insert(repo.common_dir.clone(), parsed.clone());
    }
    parsed
}

/// Shared bounded git-config parser for repo `.git/config` / `config.worktree`, system gitconfigs,
/// and global `~/.gitconfig` / XDG `git/config`.
/// L5: Handles UTF-8 BOM, `\` line continuation (odd trailing backslashes, bounded at 64 KiB/line),
/// and inline keys on the same line after `[section]` headers. Fails closed (`true`) on
/// non-`NotFound` I/O errors (or any `NotFound` when `require_exists` is true), size >
/// `MAX_GIT_CONFIG_BYTES` (1 MiB), entry count > `MAX_GIT_CONFIG_ENTRIES` (10k),
/// malformed headers/lines, or exceeding the 150ms deadline
/// ([`GitConfigRead::TimedOut`], told apart so only a real time-out is reported as one).
///
/// Follows `[include]`/`[includeIf]` as git does ([`GitConfigIncludes`]): into the same tables,
/// under the same deadline and entry cap. A missing include is skipped; an include that is a
/// folder or unreadable, a cycle, nesting deeper than git's 10 levels, a `hasconfig:` condition
/// or a path Tamma cannot place fails closed.
#[allow(clippy::too_many_arguments)]
fn parse_git_config_into(
    path: &Path,
    collect_remotes: bool,
    require_exists: bool,
    remotes: &mut BTreeMap<String, (Vec<String>, Vec<String>)>,
    instead_of: &mut Vec<GitUrlRewrite>,
    push_instead_of: &mut Vec<GitUrlRewrite>,
    walk_deadline: &WalkDeadline,
    includes: &mut GitConfigIncludes<'_>,
) -> GitConfigRead {
    // `stack` holds the files being read, outermost first: its length is this file's include
    // depth (0 for the top file). git refuses an include past `MAX_INCLUDE_DEPTH` only once it
    // knows the file is there (config.c, `handle_path_include`):
    //     if (!access_or_die(path, R_OK, 0)) {
    //         if (++inc->depth > MAX_INCLUDE_DEPTH)
    //             die(_(include_depth_advice), MAX_INCLUDE_DEPTH, path, ...);
    // `access_or_die` lets ENOENT and ENOTDIR through, so a missing file is skipped at any depth.
    if includes.stack.len() > MAX_GIT_CONFIG_INCLUDE_DEPTH {
        return match super::host_disk::metadata(path) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                GitConfigRead::Clean
            }
            _ => GitConfigRead::FailedClosed,
        };
    }
    let canon = super::host_disk::canonicalize(path).unwrap_or_else(|_| normalize_path(path));
    if includes.stack.contains(&canon) {
        return GitConfigRead::FailedClosed;
    }
    includes.stack.push(canon);
    let result = parse_git_config_file(
        path,
        collect_remotes,
        require_exists,
        remotes,
        instead_of,
        push_instead_of,
        walk_deadline,
        includes,
    );
    includes.stack.pop();
    result
}

/// git's own limit on nested includes (`MAX_INCLUDE_DEPTH` in config.c): ten levels below the
/// top file are read, and an eleventh that exists stops git.
const MAX_GIT_CONFIG_INCLUDE_DEPTH: usize = 10;

/// What following `[include]`/`[includeIf]` needs while one config and its includes are read.
struct GitConfigIncludes<'a> {
    /// The git dir of the repo the command runs in, as git may see it, for `gitdir:`/`gitdir/i:`:
    /// the canonical path and the path before links are resolved, when they differ (git tries
    /// both).
    git_dirs: Vec<PathBuf>,
    /// Home, for `~/` in include paths and `gitdir:` patterns.
    home: Option<&'a Path>,
    /// When the walks of this classification stop: `gitdir:` matching is charged to it too.
    walk_deadline: &'a WalkDeadline,
    /// Every include path met, resolved, whether the file exists or not: a file the agent may
    /// write before git reads it makes the config one Tamma cannot judge
    /// ([`git_config_includes_writable`]).
    targets: Vec<PathBuf>,
    /// The files being read, outermost first (canonical): including one of them is a cycle.
    stack: Vec<PathBuf>,
    /// Include paths met so far, counted toward `MAX_GIT_CONFIG_ENTRIES` so the number of files
    /// one config can reach stays bounded without the deadline.
    count: usize,
    /// Cumulative bytes read across the top config and every included file, capped by
    /// `MAX_GIT_CONFIG_BYTES` so diamond or repeated includes cannot amplify memory/I/O.
    bytes_read: u64,
    /// Nesting depth inside conditional includes (`onbranch:` or a `gitdir:` pattern that matched
    /// only one of the repo's spellings): rules read at depth > 0 add candidates without ever
    /// shadowing unconditional rules.
    onbranch_depth: usize,
    /// When true, `parse_git_config_file` records whether any read file mentions `hookspath`.
    track_hooks_path: bool,
    /// Set during `parse_git_config_file` when `track_hooks_path` is true and any read file
    /// contains `hookspath` (case-insensitively, before or after line continuation).
    saw_hooks_path: bool,
}

impl<'a> GitConfigIncludes<'a> {
    fn new(
        git_dirs: Vec<PathBuf>,
        home: Option<&'a Path>,
        walk_deadline: &'a WalkDeadline,
    ) -> Self {
        Self {
            git_dirs,
            home,
            walk_deadline,
            targets: Vec::new(),
            stack: Vec::new(),
            count: 0,
            bytes_read: 0,
            onbranch_depth: 0,
            track_hooks_path: false,
            saw_hooks_path: false,
        }
    }

    /// For the repository the command runs in: its git dir, and, when that is the run's, the same
    /// dir under the run root as given before links were resolved, when that differs.
    fn for_repo(
        repo: &GitRepoInfo,
        ctx: &'a MatchContext,
        walk_deadline: &'a WalkDeadline,
    ) -> Self {
        let mut git_dirs = vec![repo.git_dir.clone()];
        if let Some(written) = &repo.written_git_dir {
            if !git_dirs.contains(written) {
                git_dirs.push(written.clone());
            }
        }
        if let (Some(run), Some(raw)) = (ctx.run_root.as_deref(), ctx.raw_run_root.as_deref()) {
            let raw_git_dir = normalize_path(&raw.join(".git"));
            if repo.git_dir == run.join(".git") && !git_dirs.contains(&raw_git_dir) {
                git_dirs.push(raw_git_dir);
            }
        }
        Self::new(git_dirs, ctx.home_dir.as_deref(), walk_deadline)
    }
}

/// Whether a config read with `includes` named an include the agent may write before git reads
/// it: a file in the run or the project, whether it exists yet or not. A command can change
/// such a file and then run git (`echo … > x.inc && git fetch`), so what it holds now says
/// nothing; the config fails closed. Files elsewhere (home, system) are writes that ask on
/// their own.
///
/// A target is judged by locations, not spellings, two ways, and either one inside is enough:
/// - as written, against the roots as given and as resolved: a link inside the run that points
///   outside is itself in the run, so the command can replace it;
/// - as the disk resolves it: its nearest existing folder resolved through links (`..` after a
///   link included, as the kernel does), against the resolved roots. That catches a link outside
///   the run that points into it, and a spelling that differs in case on a case-insensitive disk.
///
/// The folders are the ones the write classifier ([`infer_path_scope`]) lets the agent write:
/// the run, the project, the scratch folder and, when the sandbox gives the run a private
/// `/tmp`, that. A target that can't be resolved at all, or one met past the walk deadline,
/// counts as writable.
fn git_config_includes_writable(includes: &GitConfigIncludes<'_>, ctx: &MatchContext) -> bool {
    let sandboxed_tmp = !cfg!(windows) && ctx.sandbox_verified && ctx.private_tmp_mounted;
    let given: Vec<PathBuf> = [
        ctx.run_root.as_deref(),
        ctx.raw_run_root.as_deref(),
        ctx.project_root.as_deref(),
        ctx.scratch_root.as_deref(),
        ctx.raw_scratch_root.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(normalize_path)
    .chain(
        // `/private/tmp` is macOS's real `/tmp`. Elsewhere it is a folder like any other, and
        // counting it writable only fails an include there closed.
        ["/tmp", "/private/tmp"]
            .into_iter()
            .filter(|_| sandboxed_tmp)
            .map(PathBuf::from),
    )
    .collect();
    let resolved_roots: Vec<PathBuf> = given
        .iter()
        .filter_map(|r| git_config_resolved_location(r))
        .collect();
    includes
        .targets
        .iter()
        .any(|t| path_touches_writable_root(t, &given, &resolved_roots, includes.walk_deadline))
}

/// Walks `target` component-by-component, following symlinks as the kernel does, and returns
/// `true` if ANY traversed intermediate path or the final resolved location lies inside a
/// writable root (`given` or `resolved_roots`), or if resolution fails/times out/loops.
/// This catches both `..` traversals through a writable directory (`/run/sub/../../home/x`)
/// and bounce-out symlinks that pass through a writable directory (`/ext/link_to_run/out`).
fn path_touches_writable_root(
    target: &Path,
    given: &[PathBuf],
    resolved_roots: &[PathBuf],
    walk_deadline: &WalkDeadline,
) -> bool {
    const MAX_SYMLINK_HOPS: usize = 40;
    enum Step {
        Prefix(std::ffi::OsString),
        Root,
        Cur,
        Parent,
        Normal(std::ffi::OsString),
    }
    fn push_front(queue: &mut std::collections::VecDeque<Step>, path: &Path) {
        let steps: Vec<Step> = path
            .components()
            .map(|c| match c {
                std::path::Component::Prefix(p) => Step::Prefix(p.as_os_str().to_os_string()),
                std::path::Component::RootDir => Step::Root,
                std::path::Component::CurDir => Step::Cur,
                std::path::Component::ParentDir => Step::Parent,
                std::path::Component::Normal(s) => Step::Normal(s.to_os_string()),
            })
            .collect();
        for s in steps.into_iter().rev() {
            queue.push_front(s);
        }
    }

    let inside = |p: &Path| {
        given.iter().any(|r| super::plat_path::within(p, r))
            || resolved_roots
                .iter()
                .any(|r| super::plat_path::within(p, r))
    };

    if walk_deadline.passed() {
        return true;
    }
    let written = normalize_path(target);
    if inside(&written) {
        return true;
    }

    let mut queue = std::collections::VecDeque::new();
    push_front(&mut queue, target);
    let mut cur = PathBuf::new();
    let mut hops = 0usize;

    while let Some(step) = queue.pop_front() {
        if walk_deadline.passed() {
            return true;
        }
        match step {
            Step::Prefix(p) => {
                cur = PathBuf::from(p);
            }
            Step::Root => {
                cur.push(std::path::Component::RootDir.as_os_str());
            }
            Step::Cur => {}
            Step::Parent => {
                cur.pop();
                if !cur.as_os_str().is_empty() && inside(&cur) {
                    return true;
                }
            }
            Step::Normal(seg) => {
                cur.push(&seg);
                if inside(&cur) {
                    return true;
                }
                match super::host_disk::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return true;
                        }
                        let Ok(link_target) = super::host_disk::read_link(&cur) else {
                            return true;
                        };
                        let restarts_root = link_target.components().next().is_some_and(|c| {
                            matches!(
                                c,
                                std::path::Component::Prefix(_) | std::path::Component::RootDir
                            )
                        });
                        if restarts_root {
                            cur.clear();
                        } else {
                            cur.pop();
                        }
                        push_front(&mut queue, &link_target);
                    }
                    Ok(_) => {
                        if let Ok(real) = super::host_disk::canonicalize(&cur) {
                            if inside(&real) {
                                return true;
                            }
                            cur = real;
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) => {}
                    Err(_) => return true,
                }
            }
        }
    }

    if !cur.as_os_str().is_empty() && inside(&cur) {
        return true;
    }
    match git_config_resolved_location(target) {
        Some(real) => inside(&real),
        None => true,
    }
}

/// Where `path` is on disk: its nearest existing folder resolved through links, with the rest
/// appended. A `..` is resolved after the link before it, as the kernel does (`lnk/../x` is in
/// the folder that holds `lnk`'s target). `None` when nothing on the way can be resolved.
fn git_config_resolved_location(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if let Ok(real) = super::host_disk::canonicalize(cur) {
            let mut out = real;
            out.extend(rest.iter().rev());
            return Some(normalize_path(&out));
        }
        rest.push(cur.components().next_back()?.as_os_str());
        cur = cur.parent()?;
    }
}

/// The file `[include] path = <val>` names, read from the config at `including`: `~/` from home,
/// a relative path from the including file's folder. `None` when Tamma cannot place it
/// (`~user/`, `%(prefix)/`, `~/` with no home).
fn git_config_include_path(val: &str, including: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if val.contains("%(") {
        return None;
    }
    if let Some(rest) = val.strip_prefix("~/") {
        return Some(home?.join(rest));
    }
    if val.starts_with('~') {
        return None;
    }
    let p = Path::new(val);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    Some(including.parent()?.join(p))
}

/// A path as git's `gitdir:` matching sees it: `/` separators, no Windows verbatim prefix
/// (`\\?\C:\x` is `C:/x`, `\\?\UNC\srv\share` is `//srv/share`). `None` for a path that
/// isn't valid Unicode: converting it lossily could make it match a pattern it doesn't, so the
/// caller fails closed.
fn git_config_slashed(p: &Path) -> Option<String> {
    let s = p.to_str()?.replace('\\', "/");
    Some(if let Some(unc) = s.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        s.strip_prefix("//?/").map(str::to_owned).unwrap_or(s)
    })
}

/// Outcome of evaluating `[includeIf "<cond>"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncludeCondition {
    No,
    Always,
    /// `onbranch:` depends on mutable branch state: rules inside it may or may not apply, so
    /// they must add possible URLs/risk without ever shadowing unconditional rules.
    OnBranch,
}

/// Whether `[includeIf "<cond>"]` applies, as git decides it. `None` when Tamma cannot tell
/// (`hasconfig:`, a pattern it cannot place or match), which fails the config closed. A kind of
/// condition Tamma doesn't know fails closed too, on purpose unlike the git Tamma was written
/// against (which ignores it): a later git may know it and apply the include.
fn git_config_include_condition(
    cond: &str,
    including: &Path,
    includes: &GitConfigIncludes<'_>,
) -> Option<IncludeCondition> {
    let (pattern, icase) = if let Some(p) = cond.strip_prefix("gitdir:") {
        (p, false)
    } else if let Some(p) = cond.strip_prefix("gitdir/i:") {
        (p, true)
    } else if cond.starts_with("onbranch:") {
        // The branch is state the same command can change (`git checkout -b x && git fetch`),
        // so the branch checked out now says nothing about the one git will see: follow the
        // include conditionally so it can add risk without shadowing unconditional rewrites.
        return Some(IncludeCondition::OnBranch);
    } else {
        // `hasconfig:`, and any kind of condition a later git may add.
        return None;
    };
    // Each header is charged to the walk deadline: a config can hold thousands of them.
    if includes.walk_deadline.passed() {
        return None;
    }
    // As git's `prepare_include_condition_pattern` (config.c): `~/` from home; `./` from the
    // folder of the including file resolved through links, matched literally up to that folder;
    // any other pattern that isn't absolute matches at any depth (`**/`); a trailing `/` matches
    // everything below. git never resolves links in the pattern itself.
    let (mut pat, literal) = if let Some(rest) = pattern.strip_prefix("~/") {
        (format!("{}/{rest}", git_config_slashed(includes.home?)?), 0)
    } else if let Some(rest) = pattern.strip_prefix("./") {
        git_config_dot_slash_pattern(&super::host_disk::canonicalize(including).ok()?, rest)?
    } else if pattern.starts_with('~') {
        return None;
    } else {
        (pattern.to_owned(), 0)
    };
    let absolute = pat.starts_with('/') || (cfg!(windows) && pat.as_bytes().get(1) == Some(&b':'));
    if !absolute {
        pat = format!("**/{pat}");
    }
    if pat.ends_with('/') {
        pat.push_str("**");
    }
    let (lit, rest) = pat.split_at(literal);
    // git matches the git dir resolved through links, then as given (`include_by_gitdir`).
    // If a pattern matches only one spelling (e.g. symlink spelling vs canonical), treat it as
    // conditional (`OnBranch`) so its rules add candidates without shadowing unconditional rules.
    let mut matched_count = 0usize;
    for dir in &includes.git_dirs {
        let text = git_config_slashed(dir)?;
        let (Some(head), Some(tail)) = (text.get(..literal), text.get(literal..)) else {
            continue;
        };
        let same = if icase {
            head.eq_ignore_ascii_case(lit)
        } else {
            head == lit
        };
        if same && git_wildmatch(rest, tail, icase, includes.walk_deadline)? {
            matched_count += 1;
        }
    }
    Some(if matched_count == 0 {
        IncludeCondition::No
    } else if matched_count == includes.git_dirs.len() {
        IncludeCondition::Always
    } else {
        IncludeCondition::OnBranch
    })
}

/// A `gitdir:./<rest>` pattern read from the config at `real_including` (resolved through
/// links), and the length of its literal prefix: the including file's folder and its `/`, as
/// git's `prepare_include_condition_pattern` splices them. A config at the root gives `/<rest>`.
fn git_config_dot_slash_pattern(real_including: &Path, rest: &str) -> Option<(String, usize)> {
    let dir = git_config_slashed(real_including.parent()?)?;
    let dir = dir.trim_end_matches('/');
    Some((format!("{dir}/{rest}"), dir.len() + 1))
}

/// git's `wildmatch` with `WM_PATHNAME` (wildmatch.c), as `gitdir:` uses it: `*` and `?` stop at
/// `/`; `**` as a whole path component (followed by `/`, `\/` or the end) crosses folders; `[...]`
/// sets (`!`/`^` negates, ranges); `\` escapes. With `icase` (`WM_CASEFOLD`) git folds ASCII
/// letters only, and not everywhere: the text and plain pattern letters are lowered, an escaped
/// letter and the letters in a set are not, and a lowercase text letter also matches a range
/// that holds its uppercase form. `None` for what it does not handle (`[:class:]`, over-long
/// input, more than `MAX_WILDMATCH_STAR_RUNS` runs of `*`) and once `walk_deadline` passes,
/// which fails the config closed rather than guess.
fn git_wildmatch(
    pattern: &str,
    text: &str,
    icase: bool,
    walk_deadline: &WalkDeadline,
) -> Option<bool> {
    const MAX_WILDMATCH_BYTES: usize = 4096;
    const MAX_WILDMATCH_STAR_RUNS: usize = 32;
    let star_runs = pattern
        .as_bytes()
        .windows(2)
        .filter(|w| w[0] != b'*' && w[1] == b'*')
        .count()
        + usize::from(pattern.starts_with('*'));
    if star_runs > MAX_WILDMATCH_STAR_RUNS {
        return None;
    }
    if pattern.len() > MAX_WILDMATCH_BYTES || text.len() > MAX_WILDMATCH_BYTES {
        return None;
    }
    let m = Wildmatch {
        p: pattern.as_bytes(),
        t: text.as_bytes(),
        icase,
        deadline: walk_deadline,
    };
    m.from(0, 0, &mut HashMap::new())
}

/// One [`git_wildmatch`] call.
struct Wildmatch<'a> {
    p: &'a [u8],
    t: &'a [u8],
    icase: bool,
    deadline: &'a WalkDeadline,
}

impl Wildmatch<'_> {
    /// A byte of the text or a plain pattern letter as git compares it.
    fn fold(&self, b: u8) -> u8 {
        if self.icase {
            b.to_ascii_lowercase()
        } else {
            b
        }
    }

    /// The match from pattern byte `pi` and text byte `ti`. Literal runs advance in a loop;
    /// only a `*` recurses, and each `(pi, ti)` is tried once.
    fn from(
        &self,
        mut pi: usize,
        mut ti: usize,
        memo: &mut HashMap<(usize, usize), Option<bool>>,
    ) -> Option<bool> {
        let (p, t) = (self.p, self.t);
        loop {
            let Some(&c) = p.get(pi) else {
                return Some(ti == t.len());
            };
            match c {
                b'*' => {
                    if let Some(&hit) = memo.get(&(pi, ti)) {
                        return hit;
                    }
                    let r = self.star(pi, ti, memo);
                    memo.insert((pi, ti), r);
                    return r;
                }
                b'?' => {
                    if t.get(ti).is_none_or(|&b| b == b'/') {
                        return Some(false);
                    }
                    pi += 1;
                    ti += 1;
                }
                b'[' => {
                    let Some(&raw) = t.get(ti) else {
                        return Some(false);
                    };
                    let tc = self.fold(raw);
                    let mut i = pi + 1;
                    let negate = matches!(p.get(i), Some(b'!' | b'^'));
                    if negate {
                        i += 1;
                    }
                    let mut hit = false;
                    let mut first = true;
                    loop {
                        // An unclosed `[` matches nothing, as in git.
                        let Some(&c) = p.get(i) else {
                            return Some(false);
                        };
                        if c == b']' && !first {
                            break;
                        }
                        first = false;
                        if c == b'[' && p.get(i + 1) == Some(&b':') {
                            return None;
                        }
                        let lo = if c == b'\\' {
                            i += 1;
                            *p.get(i)?
                        } else {
                            c
                        };
                        if p.get(i + 1) == Some(&b'-') && p.get(i + 2).is_some_and(|&b| b != b']') {
                            i += 2;
                            let hi = if p[i] == b'\\' {
                                i += 1;
                                *p.get(i)?
                            } else {
                                p[i]
                            };
                            let range = lo..=hi;
                            // git compares the low end on its own before it reads the `-`,
                            // so `[c-a]` still matches `c`.
                            if tc == lo
                                || range.contains(&tc)
                                || (self.icase
                                    && tc.is_ascii_lowercase()
                                    && range.contains(&tc.to_ascii_uppercase()))
                            {
                                hit = true;
                            }
                        } else if tc == lo {
                            hit = true;
                        }
                        i += 1;
                    }
                    if tc == b'/' || hit == negate {
                        return Some(false);
                    }
                    pi = i + 1;
                    ti += 1;
                }
                b'\\' => {
                    // The escaped letter is compared as written, the text folded.
                    let lit = *p.get(pi + 1)?;
                    if t.get(ti).map(|&b| self.fold(b)) != Some(lit) {
                        return Some(false);
                    }
                    pi += 2;
                    ti += 1;
                }
                _ => {
                    if t.get(ti).map(|&b| self.fold(b)) != Some(self.fold(c)) {
                        return Some(false);
                    }
                    pi += 1;
                    ti += 1;
                }
            }
        }
    }

    /// A `*` run at pattern byte `pi` against the text from `ti`.
    fn star(
        &self,
        pi: usize,
        ti: usize,
        memo: &mut HashMap<(usize, usize), Option<bool>>,
    ) -> Option<bool> {
        if self.deadline.passed() {
            return None;
        }
        let (p, t) = (self.p, self.t);
        let mut end = pi;
        while p.get(end) == Some(&b'*') {
            end += 1;
        }
        if end - pi >= 2 && (pi == 0 || p[pi - 1] == b'/') {
            // `**` as a whole component, as git's `dowild` decides it.
            match (p.get(end), p.get(end + 1)) {
                (None, _) => return Some(true),
                // `**/`: no folders, or any folders ending at a `/` of the text.
                (Some(b'/'), _) => {
                    if self.from(end + 1, ti, memo)? {
                        return Some(true);
                    }
                    return self.any_slash_then(end + 1, ti, memo);
                }
                // `**\/`: any folders ending at a `/` of the text, at least the `/`.
                (Some(b'\\'), Some(b'/')) => return self.any_slash_then(end + 2, ti, memo),
                _ => {}
            }
        }
        // Any run of bytes within one path component.
        let mut k = ti;
        loop {
            if self.from(end, k, memo)? {
                return Some(true);
            }
            if k >= t.len() || t[k] == b'/' {
                return Some(false);
            }
            k += 1;
        }
    }

    /// Whether the pattern from `rest` matches the text after some `/` at or after `ti`.
    fn any_slash_then(
        &self,
        rest: usize,
        ti: usize,
        memo: &mut HashMap<(usize, usize), Option<bool>>,
    ) -> Option<bool> {
        for k in ti..self.t.len() {
            if self.t[k] == b'/' && self.from(rest, k + 1, memo)? {
                return Some(true);
            }
        }
        Some(false)
    }
}

/// [`parse_git_config_into`] for one file already on the include stack.
#[allow(clippy::too_many_arguments)]
fn parse_git_config_file(
    path: &Path,
    collect_remotes: bool,
    require_exists: bool,
    remotes: &mut BTreeMap<String, (Vec<String>, Vec<String>)>,
    instead_of: &mut Vec<GitUrlRewrite>,
    push_instead_of: &mut Vec<GitUrlRewrite>,
    walk_deadline: &WalkDeadline,
    includes: &mut GitConfigIncludes<'_>,
) -> GitConfigRead {
    const MAX_GIT_CONFIG_LINE_BYTES: usize = 64 * 1024;

    enum Section {
        None,
        Remote(String),
        Url(String),
        /// `[include]`, or an `[includeIf]` whose condition holds: its `path` keys are read.
        /// `onbranch` is true for `[includeIf "onbranch:..."]`.
        Include {
            onbranch: bool,
        },
    }
    let included = includes.stack.len() > 1;

    if path == Path::new("/dev/null") {
        return GitConfigRead::Clean;
    }
    if walk_deadline.passed() {
        return GitConfigRead::TimedOut;
    }
    let meta = match super::host_disk::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if require_exists {
                GitConfigRead::FailedClosed
            } else {
                GitConfigRead::Clean
            }
        }
        Err(_) => return GitConfigRead::FailedClosed,
        Ok(m) => m,
    };
    // Real git warns and treats a directory in `GIT_CONFIG_GLOBAL` / optional global config
    // as empty rather than aborting; required repo `.git/config` or non-regular files (FIFOs,
    // sockets, oversized files) still fail closed.
    if meta.is_dir() && !require_exists && !included {
        return GitConfigRead::Clean;
    }
    if !meta.is_file()
        || meta.len() > MAX_GIT_CONFIG_BYTES
        || includes.bytes_read.saturating_add(meta.len()) > MAX_GIT_CONFIG_BYTES
    {
        return GitConfigRead::FailedClosed;
    }
    let Ok(raw_content) = super::read_meter::read_to_string(path) else {
        return GitConfigRead::FailedClosed;
    };
    includes.bytes_read = includes.bytes_read.saturating_add(raw_content.len() as u64);
    if includes.bytes_read > MAX_GIT_CONFIG_BYTES {
        return GitConfigRead::FailedClosed;
    }
    // L5: Strip leading UTF-8 BOM (`\u{feff}`) before parsing.
    let content = raw_content.strip_prefix('\u{feff}').unwrap_or(&raw_content);

    // Join `\`-continued physical lines (odd number of trailing backslashes outside pure comments).
    let mut logical_lines: Vec<String> = Vec::new();
    let mut pending = String::new();
    let mut continuing = false;
    for (phys_idx, phys) in content.lines().enumerate() {
        if (phys_idx & 1023) == 0 && walk_deadline.passed() {
            return GitConfigRead::TimedOut;
        }
        if !continuing {
            let trimmed_start = phys.trim_start();
            if trimmed_start.is_empty()
                || trimmed_start.starts_with('#')
                || trimmed_start.starts_with(';')
            {
                continue;
            }
        }
        let trailing_bs = phys.bytes().rev().take_while(|&b| b == b'\\').count();
        if trailing_bs % 2 == 1 {
            pending.push_str(&phys[..phys.len() - 1]);
            if pending.len() > MAX_GIT_CONFIG_LINE_BYTES {
                return GitConfigRead::FailedClosed;
            }
            continuing = true;
        } else if continuing {
            pending.push_str(phys);
            if pending.len() > MAX_GIT_CONFIG_LINE_BYTES {
                return GitConfigRead::FailedClosed;
            }
            logical_lines.push(std::mem::take(&mut pending));
            continuing = false;
        } else {
            if phys.len() > MAX_GIT_CONFIG_LINE_BYTES {
                return GitConfigRead::FailedClosed;
            }
            logical_lines.push(phys.to_owned());
        }
    }
    if continuing {
        // Dangling trailing backslash at EOF -> fail closed.
        return GitConfigRead::FailedClosed;
    }
    if includes.track_hooks_path
        && !includes.saw_hooks_path
        && (content.to_ascii_lowercase().contains("hookspath")
            || logical_lines
                .iter()
                .any(|l| l.to_ascii_lowercase().contains("hookspath")))
    {
        includes.saw_hooks_path = true;
    }

    let mut section = Section::None;
    for (line_idx, line) in logical_lines.iter().enumerate() {
        if (line_idx & 1023) == 0 && walk_deadline.passed() {
            return GitConfigRead::TimedOut;
        }
        let mut rem = line.trim();
        while !rem.is_empty() {
            if rem.starts_with('#') || rem.starts_with(';') {
                break;
            }
            if rem.starts_with('[') {
                let Some(close_idx) = find_git_config_section_close(rem) else {
                    return GitConfigRead::FailedClosed;
                };
                let inner = rem[1..close_idx].trim();
                rem = rem[close_idx + 1..].trim();
                section = Section::None;
                let head_end = inner
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                    .unwrap_or(inner.len());
                let sec_head = &inner[..head_end];
                if sec_head.is_empty() {
                    return GitConfigRead::FailedClosed;
                }
                let rest = &inner[head_end..];
                let subsection: Option<String> = if rest.is_empty() {
                    None
                } else if let Some(dot_sub) = rest.strip_prefix('.') {
                    if dot_sub.is_empty() {
                        return GitConfigRead::FailedClosed;
                    }
                    Some(dot_sub.to_ascii_lowercase())
                } else if rest.chars().next().is_some_and(char::is_whitespace) {
                    let r = rest.trim();
                    if r.is_empty() {
                        None
                    } else {
                        let Some(sub) = parse_git_config_quoted_subsection(r) else {
                            return GitConfigRead::FailedClosed;
                        };
                        Some(sub)
                    }
                } else {
                    return GitConfigRead::FailedClosed;
                };
                if sec_head.eq_ignore_ascii_case("include") {
                    if subsection.is_none() {
                        section = Section::Include { onbranch: false };
                    }
                } else if sec_head.eq_ignore_ascii_case("includeif") {
                    if let Some(cond) = subsection.as_deref() {
                        match git_config_include_condition(cond, path, includes) {
                            Some(IncludeCondition::Always) => {
                                section = Section::Include { onbranch: false }
                            }
                            Some(IncludeCondition::OnBranch) => {
                                section = Section::Include { onbranch: true }
                            }
                            Some(IncludeCondition::No) => {}
                            None => {
                                return if includes.walk_deadline.passed() {
                                    GitConfigRead::TimedOut
                                } else {
                                    GitConfigRead::FailedClosed
                                };
                            }
                        }
                    }
                } else if let Some(sub) = subsection {
                    if collect_remotes && sec_head.eq_ignore_ascii_case("remote") {
                        remotes.entry(sub.clone()).or_default();
                        section = Section::Remote(sub);
                    } else if sec_head.eq_ignore_ascii_case("url") {
                        section = Section::Url(sub);
                    }
                }
                if remotes.len() + instead_of.len() + push_instead_of.len() + includes.count
                    > MAX_GIT_CONFIG_ENTRIES
                {
                    return GitConfigRead::FailedClosed;
                }
                continue;
            }

            // Key/value (or boolean key) on the remainder of the line.
            if let Some((key_raw, val_raw)) = rem.split_once('=') {
                let key = key_raw.trim();
                if !is_valid_git_config_key(key) {
                    return GitConfigRead::FailedClosed;
                }
                let Some(val) = parse_git_config_value(val_raw) else {
                    return GitConfigRead::FailedClosed;
                };
                if !val.is_empty() {
                    match &section {
                        Section::Remote(name) => {
                            let entry = remotes.entry(name.clone()).or_default();
                            if key.eq_ignore_ascii_case("url") {
                                entry.0.push(val);
                            } else if key.eq_ignore_ascii_case("pushurl") {
                                entry.1.push(val);
                            }
                        }
                        Section::Url(base) => {
                            let unconditional = includes.onbranch_depth == 0;
                            if key.eq_ignore_ascii_case("insteadof") {
                                instead_of.push(GitUrlRewrite {
                                    prefix: val,
                                    base: base.clone(),
                                    unconditional,
                                });
                            } else if key.eq_ignore_ascii_case("pushinsteadof") {
                                push_instead_of.push(GitUrlRewrite {
                                    prefix: val,
                                    base: base.clone(),
                                    unconditional,
                                });
                            }
                        }
                        Section::Include { onbranch } if key.eq_ignore_ascii_case("path") => {
                            includes.count += 1;
                            if remotes.len()
                                + instead_of.len()
                                + push_instead_of.len()
                                + includes.count
                                > MAX_GIT_CONFIG_ENTRIES
                            {
                                return GitConfigRead::FailedClosed;
                            }
                            let Some(target) = git_config_include_path(&val, path, includes.home)
                            else {
                                return GitConfigRead::FailedClosed;
                            };
                            includes.targets.push(target.clone());
                            if *onbranch {
                                includes.onbranch_depth += 1;
                            }
                            let child_res = parse_git_config_into(
                                &target,
                                collect_remotes,
                                false,
                                remotes,
                                instead_of,
                                push_instead_of,
                                walk_deadline,
                                includes,
                            );
                            if *onbranch {
                                includes.onbranch_depth -= 1;
                            }
                            if child_res != GitConfigRead::Clean {
                                return child_res;
                            }
                        }
                        Section::Include { .. } | Section::None => {}
                    }
                    if remotes.len() + instead_of.len() + push_instead_of.len() + includes.count
                        > MAX_GIT_CONFIG_ENTRIES
                    {
                        return GitConfigRead::FailedClosed;
                    }
                }
                break;
            } else {
                // Boolean key shorthand (`[core] bare`) — strip optional trailing comment and
                // validate key name; fail closed on malformed non-key lines.
                let key_part = rem.split(['#', ';']).next().unwrap_or(rem).trim();
                if !is_valid_git_config_key(key_part) {
                    return GitConfigRead::FailedClosed;
                }
                break;
            }
        }
    }
    GitConfigRead::Clean
}

/// System gitconfig paths inspected for `url.<base>.insteadOf` / `pushInsteadOf` rewrites (L6).
const SYSTEM_GIT_CONFIG_PATHS: &[&str] = &[
    "/etc/gitconfig",
    "/opt/homebrew/etc/gitconfig",
    "/usr/local/etc/gitconfig",
    "/Library/Developer/CommandLineTools/usr/share/git-core/gitconfig",
    "/Applications/Xcode.app/Contents/Developer/usr/share/git-core/gitconfig",
];

/// Every value `key` may hold for the command: the one its own prefix sets, or else each value the
/// agent's shell may see (`env`), `None` among them when it may be unset. `None` when that cannot
/// be told: nothing is known of the shell's environment, or a value it may see is not UTF-8 (git
/// reads it as bytes, so treating it as unset could miss a file or rule git honours).
fn env_override_values(
    cmd_env: &[(String, String)],
    key: &str,
    env: &InheritedEnv,
) -> Option<Vec<Option<String>>> {
    let (given, exact) = line_values(cmd_env, key);
    let mut out: Vec<Option<String>> = given.into_iter().map(|v| Some(v.to_owned())).collect();
    if exact {
        return Some(out);
    }
    // Only another spelling on the line (Windows, where `git_dir=…` is `GIT_DIR`): the line's
    // value may be the one the program sees, or the inherited one may.
    for v in env.candidates(key)? {
        let v = match v {
            None => None,
            Some(v) => Some(v.to_str()?.to_owned()),
        };
        if !out.contains(&v) {
            out.push(v);
        }
    }
    Some(out)
}

/// What the line's own `NAME=val` give `name`: the last value of each spelling the platform
/// takes for it ([`super::inherited_env::same_name`]), and whether one is spelled exactly so
/// (which then holds, as the program gets it).
fn line_values<'a>(cmd_env: &'a [(String, String)], name: &str) -> (Vec<&'a str>, bool) {
    let mut by_spelling: std::collections::BTreeMap<&str, &str> = Default::default();
    for (k, v) in cmd_env {
        if super::inherited_env::same_name(k, name) {
            by_spelling.insert(k, v);
        }
    }
    if let Some(v) = by_spelling.get(name) {
        return (vec![v], true);
    }
    (by_spelling.into_values().collect(), false)
}

fn git_env_bool_is_true(val: &str) -> bool {
    let v = val.trim();
    if v.is_empty() {
        return false;
    }
    if v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
        || v.eq_ignore_ascii_case("off")
        || v == "0"
    {
        return false;
    }
    true
}

/// The system, global and XDG config files git may read for a command (`require_exists`
/// beside each), for every value of `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`,
/// `GIT_CONFIG_GLOBAL`, `HOME` and `XDG_CONFIG_HOME` the shell may see. `None` (fail closed) when
/// one cannot be told or a path cannot be placed.
fn git_config_files_for_env(
    cmd_env: &[(String, String)],
    ctx: &MatchContext,
    base_dir: Option<&Path>,
    paths: &mut Vec<(PathBuf, bool)>,
) -> Option<()> {
    let env = &ctx.inherited_env;
    let place = |paths: &mut Vec<(PathBuf, bool)>, value: &str, require_exists: bool| {
        let rp = resolve_logical_path_for_ctx(value, base_dir, ctx);
        if rp.unplaceable {
            return None;
        }
        paths.push((rp.path, require_exists));
        Some(())
    };
    // 1. System gitconfig(s): `GIT_CONFIG_SYSTEM` overrides `GIT_CONFIG_NOSYSTEM` and the
    //    default paths.
    let mut default_system = false;
    for sys_val in env_override_values(cmd_env, "GIT_CONFIG_SYSTEM", env)? {
        match sys_val {
            Some(v) if !v.is_empty() => place(paths, &v, true)?,
            Some(_) => {}
            None => {
                for no_system in env_override_values(cmd_env, "GIT_CONFIG_NOSYSTEM", env)? {
                    default_system |= !no_system.is_some_and(|v| git_env_bool_is_true(&v));
                }
            }
        }
    }
    if default_system {
        for p in SYSTEM_GIT_CONFIG_PATHS {
            paths.push((PathBuf::from(p), false));
        }
    }

    // 2. Global gitconfig(s): `GIT_CONFIG_GLOBAL` overrides `~/.gitconfig` + XDG `git/config`.
    // L9: A missing (`NotFound`) `GIT_CONFIG_GLOBAL` file counts as empty (matches real git),
    // while non-`NotFound` I/O errors, directories, > 1 MiB, `[include]`, or bad syntax fail
    // closed.
    let mut home_files = false;
    for glob_val in env_override_values(cmd_env, "GIT_CONFIG_GLOBAL", env)? {
        match glob_val {
            Some(v) if !v.is_empty() => place(paths, &v, false)?,
            Some(_) => {}
            None => home_files = true,
        }
    }
    let Some(home) = ctx.home_dir.as_ref().filter(|_| home_files) else {
        return Some(());
    };
    paths.push((home.join(".gitconfig"), false));
    // Respect `$XDG_CONFIG_HOME` only when `ctx.home_dir` is the agent shell's home (or when
    // explicitly set in `cmd_env`), so tests with an isolated fake `home_dir` read
    // `<fake_home>/.config/git/config` instead of the developer's ambient XDG config.
    let (cmd_xdg, exact) = line_values(cmd_env, "XDG_CONFIG_HOME");
    let mut line_set = false;
    for xdg in cmd_xdg.into_iter().filter(|v| !v.is_empty()) {
        let rp = resolve_logical_path_for_ctx(xdg, base_dir, ctx);
        if rp.unplaceable {
            return None;
        }
        paths.push((rp.path.join("git/config"), false));
        line_set = true;
    }
    // Spelled exactly so, the line's value is the one git sees; another spelling (Windows) may
    // or may not be, so the inherited folders are read too.
    if line_set && exact {
        return Some(());
    }
    let xdg_values = env.candidates("XDG_CONFIG_HOME")?;
    let shell_homes: Vec<&std::ffi::OsStr> = env
        .candidates("HOME")?
        .into_iter()
        .chain(env.candidates("USERPROFILE")?)
        .flatten()
        .collect();
    let default_xdg = home.join(".config/git/config");
    if !shell_homes.is_empty()
        && !shell_homes
            .iter()
            .any(|h| &canonicalize_if_exists(PathBuf::from(h)) == home)
    {
        paths.push((default_xdg, false));
        return Some(());
    }
    for xdg in xdg_values {
        paths.push((
            xdg.filter(|v| !v.is_empty()).map_or_else(
                || default_xdg.clone(),
                |v| PathBuf::from(v).join("git/config"),
            ),
            false,
        ));
    }
    Some(())
}

/// L8: the `url.*.insteadOf` / `pushInsteadOf` rules `GIT_CONFIG_COUNT` with `GIT_CONFIG_KEY_n`
/// / `GIT_CONFIG_VALUE_n` add for the command. `None` (fail closed) for `GIT_CONFIG_PARAMETERS`
/// that may be set, a malformed count, an include, a value that cannot be told, or a variable the
/// shell may see more than one value of.
fn git_config_env_rules(
    cmd_env: &[(String, String)],
    env: &InheritedEnv,
    rules: &mut GitGlobalUrlRules,
) -> Option<()> {
    if env_override_values(cmd_env, "GIT_CONFIG_PARAMETERS", env)?
        .iter()
        .flatten()
        .any(|v| !v.trim().is_empty())
    {
        return None;
    }
    let one = |key: &str| -> Option<Option<String>> {
        match env_override_values(cmd_env, key, env)?.as_slice() {
            [value] => Some(value.clone()),
            _ => None,
        }
    };
    let Some(count_raw) = one("GIT_CONFIG_COUNT")? else {
        return Some(());
    };
    let trimmed = count_raw.trim();
    if trimmed.is_empty() {
        return Some(());
    }
    let count = trimmed.parse::<usize>().ok().filter(|c| *c <= 256)?;
    for idx in 0..count {
        let key = one(&format!("GIT_CONFIG_KEY_{idx}"))??;
        let val = one(&format!("GIT_CONFIG_VALUE_{idx}"))??;
        let kl = key.to_ascii_lowercase();
        if kl == "include.path" || kl.starts_with("includeif.") {
            return None;
        }
        if kl.starts_with("url.") && !val.is_empty() {
            if kl.ends_with(".insteadof") && key.len() > "url..insteadof".len() {
                let base = &key[4..key.len() - ".insteadof".len()];
                rules.instead_of.push(GitUrlRewrite {
                    prefix: val,
                    base: base.to_owned(),
                    unconditional: true,
                });
            } else if kl.ends_with(".pushinsteadof") && key.len() > "url..pushinsteadof".len() {
                let base = &key[4..key.len() - ".pushinsteadof".len()];
                rules.push_instead_of.push(GitUrlRewrite {
                    prefix: val,
                    base: base.to_owned(),
                    unconditional: true,
                });
            }
        }
    }
    Some(())
}

/// L3 + L4 + L5 + L6: Loads system gitconfigs, global `~/.gitconfig`, and XDG `git/config` for
/// `insteadOf`/`pushInsteadOf` rules, honouring `GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_SYSTEM`, and
/// `GIT_CONFIG_GLOBAL` (from command env prefix or the inherited env). `includeIf "gitdir:"` in
/// them is judged against `repo`, the one the command runs in. Cached per repo, for the same
/// inherited environment and folder, when no command-local git config env override is present.
fn load_global_git_url_rules(
    cmd_env: &[(String, String)],
    repo: &GitRepoInfo,
    ctx: &MatchContext,
) -> GitGlobalUrlRules {
    // Names compared as the platform does, like the values themselves ([`line_values`]).
    let has_cmd_override = cmd_env.iter().any(|(k, _)| {
        let k = super::inherited_env::key(std::ffi::OsStr::new(k));
        let k = k.to_string_lossy();
        k.starts_with("GIT_CONFIG_KEY_")
            || k.starts_with("GIT_CONFIG_VALUE_")
            || matches!(
                &*k,
                "GIT_CONFIG_NOSYSTEM"
                    | "GIT_CONFIG_SYSTEM"
                    | "GIT_CONFIG_GLOBAL"
                    | "GIT_CONFIG_COUNT"
                    | "GIT_CONFIG_PARAMETERS"
                    | "XDG_CONFIG_HOME"
                    | "HOME"
            )
    });
    let base_dir = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    if !has_cmd_override {
        if let Some(hit) = ctx.eval_state.lock().ok().and_then(|s| {
            let (env, base, rules) = s.git_global_url_rules_cache.get(repo)?;
            (*env == ctx.inherited_env && base.as_deref() == base_dir).then(|| rules.clone())
        }) {
            return hit;
        }
    }

    let walk_deadline = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            s.walk_deadline
                .get_or_insert_with(|| ctx.walk_deadline_from_now())
                .clone()
        })
        .unwrap_or_else(|| ctx.walk_deadline_from_now());

    let mut rules = GitGlobalUrlRules::default();
    let mut dummy_remotes = BTreeMap::new();
    let mut paths: Vec<(PathBuf, bool)> = Vec::new();

    // Each value the shell may see is weighed: the files of every one are read, and anything
    // that cannot be told (nothing known, a value that is not UTF-8) fails closed.
    if git_config_files_for_env(cmd_env, ctx, base_dir, &mut paths).is_none() {
        rules.failed_closed = true;
    }

    if !rules.failed_closed {
        let mut includes = GitConfigIncludes::for_repo(repo, ctx, &walk_deadline);
        for (path, require_exists) in paths {
            if parse_git_config_into(
                &path,
                false,
                require_exists,
                &mut dummy_remotes,
                &mut rules.instead_of,
                &mut rules.push_instead_of,
                &walk_deadline,
                &mut includes,
            )
            .failed_closed_in(ctx)
            {
                rules.failed_closed = true;
                break;
            }
        }
        if git_config_includes_writable(&includes, ctx) {
            rules.failed_closed = true;
        }
    }

    // 3. L8: Honour `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n` and
    //    `GIT_CONFIG_PARAMETERS` (from command env prefix or the inherited env).
    if !rules.failed_closed
        && git_config_env_rules(cmd_env, &ctx.inherited_env, &mut rules).is_none()
    {
        rules.failed_closed = true;
    }

    if !has_cmd_override {
        if let Ok(mut s) = ctx.eval_state.lock() {
            s.git_global_url_rules_cache.insert(
                repo.clone(),
                (
                    ctx.inherited_env.clone(),
                    base_dir.map(Path::to_path_buf),
                    rules.clone(),
                ),
            );
        }
    }
    rules
}

/// Parses `[remote "<name>"]` (`url`, `pushurl`) and `[url "<base>"]` (`insteadOf`,
/// `pushInsteadOf`) from `<common_dir>/config` (and `<git_dir>/config.worktree`), memoized once
/// per repo in `PathEvalState` (worktrees that share a `common_dir` differ in
/// `config.worktree` and in what `includeIf "gitdir:"` matches, and a git dir named by
/// `GIT_COMMON_DIR` or written another way reads another config) and bounded by L4 caps (1 MiB / 10k entries / 150ms).
fn load_repo_git_config_remotes(repo: &GitRepoInfo, ctx: &MatchContext) -> GitConfigRemotes {
    if let Some(hit) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_remotes_cache.get(repo).cloned())
    {
        return hit;
    }

    let walk_deadline = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            s.walk_deadline
                .get_or_insert_with(|| ctx.walk_deadline_from_now())
                .clone()
        })
        .unwrap_or_else(|| ctx.walk_deadline_from_now());

    let mut cfg = GitConfigRemotes::default();
    let mut includes = GitConfigIncludes::for_repo(repo, ctx, &walk_deadline);
    if parse_git_config_into(
        &repo.common_dir.join("config"),
        true,
        false,
        &mut cfg.remotes,
        &mut cfg.instead_of,
        &mut cfg.push_instead_of,
        &walk_deadline,
        &mut includes,
    )
    .failed_closed_in(ctx)
    {
        cfg.failed_closed = true;
    }
    if !cfg.failed_closed
        && repo.git_dir != repo.common_dir
        && parse_git_config_into(
            &repo.git_dir.join("config.worktree"),
            true,
            false,
            &mut cfg.remotes,
            &mut cfg.instead_of,
            &mut cfg.push_instead_of,
            &walk_deadline,
            &mut includes,
        )
        .failed_closed_in(ctx)
    {
        cfg.failed_closed = true;
    }
    if git_config_includes_writable(&includes, ctx) {
        cfg.failed_closed = true;
    }

    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_remotes_cache.insert(repo.clone(), cfg.clone());
    }
    cfg
}

/// Applies longest-prefix `url.<base>.insteadOf` (and `pushInsteadOf` when `is_push`) rewrites
/// across both repo config and global/XDG gitconfig rules (L3).
///
/// Returns every URL git may produce across branch states: the unconditional longest-prefix
/// rewrite PLUS every matching conditional (`onbranch:`) rewrite whose prefix is at least as
/// long as the unconditional best, so an inactive `onbranch:` rule can never shadow an active
/// rule (nor can one `onbranch:` rule shadow another). Returns `None` if candidate expansion
/// exceeds `MAX_GIT_CONFIG_ENTRIES`, signalling the caller to fail closed.
fn rewrite_git_remote_urls(
    raw_url: &str,
    repo_cfg: &GitConfigRemotes,
    global_rules: &GitGlobalUrlRules,
    is_push: bool,
) -> Option<Vec<String>> {
    let apply_tables = |u: &str, a: &[GitUrlRewrite], b: &[GitUrlRewrite]| -> Option<Vec<String>> {
        let max_uncond_len = a
            .iter()
            .chain(b.iter())
            .filter(|r| r.unconditional && !r.prefix.is_empty() && u.starts_with(r.prefix.as_str()))
            .map(|r| r.prefix.len())
            .max();
        let mut out = Vec::new();
        let min_cond_len = if let Some(max_len) = max_uncond_len {
            // Evaluate every unconditional rule tied for the longest prefix (git keeps the first,
            // while Rust's `max_by_key` would keep only the last).
            for r in a.iter().chain(b.iter()) {
                if r.unconditional && r.prefix.len() == max_len && u.starts_with(r.prefix.as_str())
                {
                    let cand = format!("{}{}", r.base, &u[r.prefix.len()..]);
                    if !out.contains(&cand) {
                        if out.len() >= MAX_GIT_CONFIG_ENTRIES {
                            return None;
                        }
                        out.push(cand);
                    }
                }
            }
            max_len
        } else {
            out.push(u.to_owned());
            0
        };
        for r in a.iter().chain(b.iter()) {
            if !r.unconditional
                && !r.prefix.is_empty()
                && r.prefix.len() >= min_cond_len
                && u.starts_with(r.prefix.as_str())
            {
                let cand = format!("{}{}", r.base, &u[r.prefix.len()..]);
                if !out.contains(&cand) {
                    if out.len() >= MAX_GIT_CONFIG_ENTRIES {
                        return None;
                    }
                    out.push(cand);
                }
            }
        }
        Some(out)
    };
    let stage1 = apply_tables(raw_url, &repo_cfg.instead_of, &global_rules.instead_of)?;
    if !is_push {
        return Some(stage1);
    }
    let mut stage2 = Vec::new();
    for u in &stage1 {
        for cand in apply_tables(u, &repo_cfg.push_instead_of, &global_rules.push_instead_of)? {
            if !stage2.contains(&cand) {
                if stage2.len() >= MAX_GIT_CONFIG_ENTRIES {
                    return None;
                }
                stage2.push(cand);
            }
        }
    }
    Some(stage2)
}

/// L1 + L3 + L4: Evaluates the resolved `url` (and `pushurl` when `is_push`) of one configured
/// remote (`Some(name)`) or all configured remotes (`None`, e.g. `git fetch --all` or bare
/// `git fetch`), applying both repo and global/XDG `insteadOf`/`pushInsteadOf` rules:
/// - Local path or `file://` URL outside the project -> `RemoteUrlRisk::OutsideProject` (101)
/// - Local path or `file://` URL inside the project, `ext::...`, or failed-closed config -> `InsideProjectOrLocal` (85)
/// - Network URL -> `SafeNetwork`
fn evaluate_configured_remote_url_risk(
    repo: &GitRepoInfo,
    remote_opt: Option<&str>,
    is_push: bool,
    cmd_env: &[(String, String)],
    ctx: &MatchContext,
) -> RemoteUrlRisk {
    let cfg = load_repo_git_config_remotes(repo, ctx);
    let global_rules = load_global_git_url_rules(cmd_env, repo, ctx);
    // Both loaders above set the shared walk deadline (or hit a cache filled after setting it in
    // this same per-call state), so it is only read here.
    let walk_deadline = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.walk_deadline.clone())
        .unwrap_or_else(|| ctx.walk_deadline_from_now());

    let mut worst = if cfg.failed_closed || global_rules.failed_closed {
        RemoteUrlRisk::InsideProjectOrLocal
    } else {
        RemoteUrlRisk::SafeNetwork
    };
    // Relative remote URLs in `.git/config` resolve relative to the repo root (`run_root`).
    let base_dir = ctx.run_root.as_deref().or(ctx.cwd.as_deref());

    let check_resolved_url = |resolved_url: &str| -> RemoteUrlRisk {
        if resolved_url.starts_with("ext::") {
            return RemoteUrlRisk::InsideProjectOrLocal;
        }
        let local_path = git_remote_as_local_path(resolved_url).or_else(|| {
            if !resolved_url.contains("://") && !resolved_url.contains(':') {
                Some(resolved_url)
            } else {
                None
            }
        });
        if let Some(lp) = local_path {
            let rp = resolve_logical_path_for_ctx(lp, base_dir, ctx);
            match infer_path_scope(&rp, ctx) {
                Some("run" | "project") => RemoteUrlRisk::InsideProjectOrLocal,
                _ => RemoteUrlRisk::OutsideProject,
            }
        } else {
            RemoteUrlRisk::SafeNetwork
        }
    };

    let check_url = |raw_url: &str| -> RemoteUrlRisk {
        let Some(candidates) = rewrite_git_remote_urls(raw_url, &cfg, &global_rules, is_push)
        else {
            return RemoteUrlRisk::OutsideProject;
        };
        let mut risk = RemoteUrlRisk::SafeNetwork;
        for resolved_url in &candidates {
            risk = worse_remote_url_risk(risk, check_resolved_url(resolved_url));
            if risk == RemoteUrlRisk::OutsideProject {
                return risk;
            }
        }
        risk
    };

    if let Some(name) = remote_opt {
        if let Some((urls, pushurls)) = cfg.remotes.get(name) {
            for u in urls {
                worst = worse_remote_url_risk(worst, check_url(u));
            }
            if is_push {
                for u in pushurls {
                    worst = worse_remote_url_risk(worst, check_url(u));
                }
            }
        }
    } else {
        for (idx, (urls, pushurls)) in cfg.remotes.values().enumerate() {
            if (idx & 255) == 0 && walk_deadline.passed() {
                if worst == RemoteUrlRisk::SafeNetwork {
                    ctx.note_out_of_time(OutOfTime::GitConfigRead);
                }
                return worse_remote_url_risk(worst, RemoteUrlRisk::InsideProjectOrLocal);
            }
            for u in urls {
                worst = worse_remote_url_risk(worst, check_url(u));
            }
            if is_push {
                for u in pushurls {
                    worst = worse_remote_url_risk(worst, check_url(u));
                }
            }
            if worst == RemoteUrlRisk::OutsideProject {
                return worst;
            }
        }
    }
    worst
}

/// Returns true if `<name>`, `<name>.git`, or `<name>/.git` exists relative to `cwd` (or matches
/// a link created earlier in the same command).
fn cwd_has_local_repo_path(cwd: &Path, name: &str, ctx: &MatchContext) -> bool {
    let p1 = cwd.join(name);
    let p2 = cwd.join(format!("{name}.git"));
    let p3 = p1.join(".git");
    if super::host_disk::symlink_metadata(&p1).is_ok()
        || super::host_disk::symlink_metadata(&p2).is_ok()
        || super::host_disk::symlink_metadata(&p3).is_ok()
    {
        return true;
    }
    let norm_p1 = normalize_path(&p1);
    let norm_p2 = normalize_path(&p2);
    ctx.created_links
        .iter()
        .any(|l| l == &norm_p1 || l == &norm_p2)
}

/// Whether a push to `remote` writes to the run's own remote, as a `tamma/…` push counted as
/// the run's own branch needs: the repo git uses (after `--git-dir`, `GIT_DIR`, `-C` or a `cd`)
/// is the run's own repo, and `remote` is verified ([`is_verified_configured_git_remote_for`])
/// in it. A remote of another repo vouches for nothing of the run's, whatever its URL: a nested
/// checkout's `origin` is not the run's, and neither is a linked worktree's (its git dir is
/// not the run's, so it fails closed). False after an earlier part set `GIT_DIR` or
/// `GIT_COMMON_DIR`, when the line names a git dir or common dir that can't be placed or
/// opened ([`CommandGitDirs::unusable`]), or when the run folder isn't on disk.
fn is_run_repo_push_remote(
    remote: &str,
    ctx: &MatchContext,
    dirs: &CommandGitDirs,
    cmd_env: &[(String, String)],
) -> bool {
    if ctx.git_dirs_tainted || dirs.unusable {
        return false;
    }
    // A run folder that isn't on disk has no repo to match.
    let Some(run_root) = ctx.run_root.as_deref() else {
        return false;
    };
    let key = |r: GitRepoInfo| (r.git_dir, r.common_dir);
    let used = git_repo_for_command(ctx, run_root, dirs).map(key);
    let run = resolve_git_repo_for_dir(run_root, ctx).map(key);
    if used.is_none() || used != run {
        return false;
    }
    is_verified_configured_git_remote_for(remote, true, ctx, dirs, cmd_env)
}

/// H11 + L1: Returns true iff `remote` is a plain remote name (`[A-Za-z0-9_-]+`), `ctx.run_root`
/// exists on disk (with none it fails closed), `[remote "<remote>"]` is configured in the repo
/// git uses (`dirs`: `--git-dir`/`GIT_DIR`, else the one around where git runs), has no
/// local/file:///`ext::` effective URL, and no local `<remote>`, `<remote>.git`, or
/// `<remote>/.git` exists from where git runs.
fn is_verified_configured_git_remote_for(
    remote: &str,
    is_push: bool,
    ctx: &MatchContext,
    dirs: &CommandGitDirs,
    cmd_env: &[(String, String)],
) -> bool {
    if !is_plain_git_remote_name(remote) {
        return false;
    }
    // Offline the run's remotes and folders are unknown: a name may be a local path.
    if super::host_disk::offline() {
        return false;
    }
    // With no run folder on disk the run's remotes are unknown: the name verifies nothing.
    let Some(run_root) = ctx
        .run_root
        .as_deref()
        .filter(|r| super::host_disk::exists(r))
    else {
        return false;
    };
    let cwd = dirs
        .discovery_dir
        .as_deref()
        .or(ctx.cwd.as_deref())
        .unwrap_or(run_root);
    if cwd_has_local_repo_path(cwd, remote, ctx) {
        return false;
    }
    let Some(repo) = git_repo_for_command(ctx, run_root, dirs) else {
        return false;
    };
    let cfg = load_repo_git_config_remotes(&repo, ctx);
    if !cfg.remotes.contains_key(remote) {
        return false;
    }
    evaluate_configured_remote_url_risk(&repo, Some(remote), is_push, cmd_env, ctx)
        == RemoteUrlRisk::SafeNetwork
}

/// M9 + M10 + H19: Byte-safe, fail-closed pure-Rust parser of `.git/index` (v2/v3/v4, capped at
/// 32 MiB / 200k entries, charged to the shared walk deadline (150 ms), cached per `git_dir`).
/// Used ONLY for `git diff --cached`/`--staged` and H19 `git push`.
/// Whether the git index of the repository holding `dir` may contain a secret (the check
/// behind the `requires_clean_index` guard). `true` when Tamma can't tell; `false` outside a
/// repository.
pub fn git_index_may_hold_secrets(dir: &Path, ctx: &MatchContext) -> bool {
    // Offline the run's index is unknown: Tamma can't tell.
    if super::host_disk::offline() {
        return true;
    }
    match resolve_git_repo_lookup_for_dir(dir, ctx) {
        GitRepoLookup::Found(repo) => {
            repo_index_check_sensitive(&repo, ctx) != IndexCheckOutcome::Clean
        }
        GitRepoLookup::None => false,
        GitRepoLookup::Unknown => true,
    }
}

fn repo_index_check_sensitive(repo: &GitRepoInfo, ctx: &MatchContext) -> IndexCheckOutcome {
    if let Some(cached) = ctx
        .eval_state
        .lock()
        .ok()
        .and_then(|s| s.git_index_check_cache.get(&repo.git_dir).copied())
    {
        return cached;
    }
    let walk_deadline = ctx
        .eval_state
        .lock()
        .ok()
        .map(|mut s| {
            s.walk_deadline
                .get_or_insert_with(|| ctx.walk_deadline_from_now())
                .clone()
        })
        .unwrap_or_else(|| ctx.walk_deadline_from_now());
    let outcome = scan_git_index_for_sensitive_paths(&repo.git_dir.join("index"), &walk_deadline);
    if outcome == IndexCheckOutcome::TimedOut {
        ctx.note_out_of_time(OutOfTime::GitIndexCheck);
    }
    if let Ok(mut s) = ctx.eval_state.lock() {
        s.git_index_check_cache
            .insert(repo.git_dir.clone(), outcome);
    }
    outcome
}

fn scan_git_index_for_sensitive_paths(
    index_path: &Path,
    walk_deadline: &WalkDeadline,
) -> IndexCheckOutcome {
    const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_INDEX_ENTRIES: u32 = 200_000;

    if walk_deadline.passed() {
        return IndexCheckOutcome::TimedOut;
    }

    // Fresh `git init` has no `.git/index` yet -> Clean. Any other I/O error fails closed.
    let meta = match super::host_disk::metadata(index_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return IndexCheckOutcome::Clean,
        Err(_) => return IndexCheckOutcome::MayContainSensitive,
    };
    if !meta.is_file() || meta.len() < 12 || meta.len() > MAX_INDEX_BYTES {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let Ok(data) = super::host_disk::read(index_path) else {
        return IndexCheckOutcome::MayContainSensitive;
    };
    if data.len() < 12 || &data[0..4] != b"DIRC" {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let version = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    if !(2..=4).contains(&version) {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    if count > MAX_INDEX_ENTRIES {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let mut offset = 12usize;
    // M9: Store previous path as raw bytes (`Vec<u8>`) so v4 prefix-compression never slices a
    // UTF-8 `&str` mid-codepoint on multi-byte filenames (e.g. `è` + `é` sharing `0xC3`).
    let mut prev_path: Vec<u8> = Vec::new();

    for entry_idx in 0..count {
        if (entry_idx & 255) == 0 && walk_deadline.passed() {
            return IndexCheckOutcome::TimedOut;
        }
        let Some(fixed_end) = offset.checked_add(62) else {
            return IndexCheckOutcome::MayContainSensitive;
        };
        if fixed_end > data.len() {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let entry_start = offset;
        let mode = u32::from_be_bytes([
            data[offset + 24],
            data[offset + 25],
            data[offset + 26],
            data[offset + 27],
        ]);
        // M10: Sparse directory entry (mode `0o040000`) may hide sensitive files inside -> fail closed.
        if (mode & 0o170000) == 0o040000 {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let flags = u16::from_be_bytes([data[offset + 60], data[offset + 61]]);
        offset = fixed_end;
        if version >= 3 && (flags & 0x4000) != 0 {
            let Some(ext_flag_end) = offset.checked_add(2) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            if ext_flag_end > data.len() {
                return IndexCheckOutcome::MayContainSensitive;
            }
            offset = ext_flag_end;
        }

        if version == 4 {
            // Decode git varint `strip_len` using checked arithmetic.
            let mut strip_len: usize = 0;
            let mut first = true;
            loop {
                if offset >= data.len() {
                    return IndexCheckOutcome::MayContainSensitive;
                }
                let b = data[offset];
                offset += 1;
                if first {
                    strip_len = usize::from(b & 0x7f);
                    first = false;
                } else {
                    let Some(inc) = strip_len.checked_add(1) else {
                        return IndexCheckOutcome::MayContainSensitive;
                    };
                    let Some(shifted) = inc.checked_shl(7) else {
                        return IndexCheckOutcome::MayContainSensitive;
                    };
                    strip_len = shifted | usize::from(b & 0x7f);
                }
                if (b & 0x80) == 0 {
                    break;
                }
            }
            if strip_len > prev_path.len() {
                return IndexCheckOutcome::MayContainSensitive;
            }
            let Some(nul_rel) = data[offset..].iter().position(|&b| b == 0) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            let suffix = &data[offset..offset + nul_rel];
            offset += nul_rel + 1;
            let keep = prev_path.len() - strip_len;
            let Some(new_len) = keep.checked_add(suffix.len()) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            let mut full_bytes = Vec::with_capacity(new_len);
            full_bytes.extend_from_slice(&prev_path[..keep]);
            full_bytes.extend_from_slice(suffix);
            prev_path = full_bytes;
            let path_lossy = String::from_utf8_lossy(&prev_path);
            if is_sensitive_file_path(Path::new(path_lossy.as_ref())) {
                return IndexCheckOutcome::MayContainSensitive;
            }
        } else {
            let Some(nul_rel) = data[offset..].iter().position(|&b| b == 0) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            let path_bytes = &data[offset..offset + nul_rel];
            offset += nul_rel + 1;
            let entry_len = offset - entry_start;
            let pad = (8 - (entry_len % 8)) % 8;
            let Some(next_offset) = offset.checked_add(pad) else {
                return IndexCheckOutcome::MayContainSensitive;
            };
            if next_offset > data.len() || !data[offset..next_offset].iter().all(|&b| b == 0) {
                return IndexCheckOutcome::MayContainSensitive;
            }
            offset = next_offset;
            let path_lossy = String::from_utf8_lossy(path_bytes);
            if is_sensitive_file_path(Path::new(path_lossy.as_ref())) {
                return IndexCheckOutcome::MayContainSensitive;
            }
        }
    }

    // M10: Validate trailing index extensions and the 20-byte SHA-1 checksum.
    // Fail closed on split-index (`link`), sparse-index (`sdir`), unknown extensions, or truncation.
    if data.len() < 20 || offset > data.len() - 20 {
        return IndexCheckOutcome::MayContainSensitive;
    }
    let ext_limit = data.len() - 20;
    while offset < ext_limit {
        if walk_deadline.passed() {
            return IndexCheckOutcome::TimedOut;
        }
        let Some(hdr_end) = offset.checked_add(8) else {
            return IndexCheckOutcome::MayContainSensitive;
        };
        if hdr_end > ext_limit {
            return IndexCheckOutcome::MayContainSensitive;
        }
        let sig = &data[offset..offset + 4];
        let ext_len = u32::from_be_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;
        offset = hdr_end;
        let Some(ext_end) = offset.checked_add(ext_len) else {
            return IndexCheckOutcome::MayContainSensitive;
        };
        if ext_end > ext_limit {
            return IndexCheckOutcome::MayContainSensitive;
        }
        if !matches!(
            sig,
            b"TREE" | b"REUC" | b"UNTR" | b"FSMN" | b"EOIE" | b"IEOT"
        ) {
            return IndexCheckOutcome::MayContainSensitive;
        }
        offset = ext_end;
    }
    if offset != ext_limit {
        return IndexCheckOutcome::MayContainSensitive;
    }
    IndexCheckOutcome::Clean
}

/// H27: Allowlist of git config keys safe to read at default/global scope (level 1).
/// Excludes `remote.<name>.url` (may contain embedded credentials in global config; allowed at 1
/// only with `--local`), and keeps `core.{sshCommand,askPass,hooksPath,fsmonitor}` conservative
/// at 85.
fn is_safe_global_git_config_read_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase();
    if matches!(
        k.as_str(),
        "user.name"
            | "user.email"
            | "user.signingkey"
            | "init.defaultbranch"
            | "pull.rebase"
            | "push.default"
            | "diff.tool"
            | "diff.guitool"
            | "diff.algorithm"
            | "merge.tool"
            | "merge.guitool"
            | "merge.conflictstyle"
            | "merge.ff"
    ) {
        return true;
    }
    if k.starts_with("core.") {
        return !matches!(
            k.as_str(),
            "core.sshcommand" | "core.askpass" | "core.hookspath" | "core.fsmonitor"
        );
    }
    if k.starts_with("color.") && k.len() > "color.".len() {
        return true;
    }
    if let Some(rest) = k.strip_prefix("branch.") {
        if let Some(mid) = rest
            .strip_suffix(".remote")
            .or_else(|| rest.strip_suffix(".merge"))
        {
            return !mid.is_empty();
        }
    }
    if let Some(rest) = k.strip_prefix("remote.") {
        if let Some(mid) = rest.strip_suffix(".fetch") {
            return !mid.is_empty();
        }
    }
    false
}

/// Extracts all positional operands (both before and after `--`) from a `git diff` invocation,
/// skipping space-separated option values (`--output <file>`, `-O <file>`, etc.).
fn extract_git_diff_operands(argv: &[String]) -> Vec<&str> {
    let mut ops = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    for arg in argv.iter().skip(2) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let a = arg.as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && a.starts_with('-') && a != "-" {
            if matches!(a, "-O" | "-S" | "-G" | "--output") {
                skip_next = true;
            }
            continue;
        }
        ops.push(a);
    }
    ops
}

/// L10: Matches `--global` / `--system` and unique unambiguous git parse-options prefixes
/// (`--gl`, `--glo`, `--glob`, `--globa`, `--sy`, `--sys`, `--syst`, `--syste`).
fn is_git_config_global_or_system_flag(a: &str) -> bool {
    a.len() >= 4 && ("--global".starts_with(a) || "--system".starts_with(a))
}

/// H28: Checks purely lexically (matching git's `setup.c` / `builtin/diff.c`) whether `raw_operand`
/// climbs above `repo_root` via `..` from `eff_cwd`, even if later components lead back inside the
/// repo (e.g. `../run-1`, `./../run-1`, `-C src ../../run-1`).
fn path_climbs_above_root(
    eff_cwd: &Path,
    raw_operand: &str,
    repo_root: &Path,
    ctx: &MatchContext,
) -> bool {
    if path_exceeds_shape_bounds(raw_operand) {
        return true;
    }
    let norm_root = normalize_path(repo_root);
    let canon_root = ctx.cached_canonicalize(repo_root);

    #[cfg(windows)]
    if let (Some(root_s), Some(cwd_s)) = (norm_root.to_str(), eff_cwd.to_str()) {
        if plat_path::is_windows_path(&norm_root) {
            return plat_path::win_path_climbs_above_root(
                cwd_s,
                || {
                    ctx.cached_canonicalize(eff_cwd)
                        .and_then(|p| p.to_str().map(str::to_owned))
                },
                raw_operand,
                root_s,
                canon_root.as_deref().and_then(Path::to_str),
            );
        }
    }

    let op_path = Path::new(raw_operand);

    if op_path.is_absolute() {
        let rel = plat_path::strip_raw_prefix(op_path, &norm_root).or_else(|| {
            canon_root
                .as_deref()
                .and_then(|cr| plat_path::strip_raw_prefix(op_path, cr))
        });
        let Some(rel) = rel else {
            return true;
        };
        let mut depth: usize = 0;
        for comp in rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(_) => depth += 1,
                Component::ParentDir => {
                    if depth == 0 {
                        return true;
                    }
                    depth -= 1;
                }
                Component::RootDir | Component::Prefix(_) => return true,
            }
        }
        return false;
    }

    let norm_cwd = normalize_path(eff_cwd);
    let normal_depth = |r: &Path| {
        r.components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .count()
    };
    let start_depth: usize = if let Some(r) = plat_path::strip_raw_prefix(&norm_cwd, &norm_root) {
        normal_depth(r)
    } else if let Some(r) = canon_root
        .as_deref()
        .and_then(|cr| plat_path::strip_raw_prefix(&norm_cwd, cr))
    {
        normal_depth(r)
    } else if let (Some(cc), Some(cr)) = (ctx.cached_canonicalize(eff_cwd), canon_root.as_deref()) {
        let Some(r) = plat_path::strip_raw_prefix(&cc, cr) else {
            return true;
        };
        normal_depth(r)
    } else {
        // `eff_cwd` is already outside `repo_root`.
        return true;
    };

    let mut depth = start_depth;
    for comp in op_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// H26 + H28: Returns true when `git diff` runs in `--no-index` mode — either explicitly via
/// `--no-index` OR implicitly per git's `builtin/diff.c` rule (exactly two path operands, counting
/// both before and after `--`, and either operand resolves outside OR lexically climbs above the
/// repo work tree, or `cwd` is outside a git repository).
fn git_diff_is_effective_no_index(argv: &[String], ctx: &MatchContext) -> bool {
    if argv.get(1).map(String::as_str) != Some("diff") {
        return false;
    }
    if argv
        .iter()
        .skip(2)
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--no-index")
    {
        return true;
    }
    let ops = extract_git_diff_operands(argv);
    if ops.len() != 2 {
        return false;
    }
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());
    let read_root_cwd = cwd.and_then(|c| read_root_for_dir(c, ctx));
    let repo_root = read_root_cwd
        .as_deref()
        .or(ctx.run_root.as_deref())
        .or(ctx.project_root.as_deref());
    for op in &ops {
        if let (Some(c), Some(rr)) = (cwd, repo_root) {
            if path_climbs_above_root(c, op, rr, ctx) {
                return true;
            }
        }
        for r in resolve_logical_paths_ctx(op, cwd, ctx) {
            let in_allowed = infer_path_scope(&r, ctx) == Some("run")
                || (read_root_cwd.is_some() && is_in_read_root(&r, ctx));
            if r.unplaceable || !in_allowed {
                return true;
            }
        }
    }
    if let Some(run_root) = ctx.run_root.as_deref() {
        // Offline the run's repository is unknown: it cannot be shown to be there.
        if super::host_disk::offline() {
            return true;
        }
        if super::host_disk::exists(run_root) {
            let eff_dir = ctx.cwd.as_deref().unwrap_or(run_root);
            if resolve_git_repo_for_dir(eff_dir, ctx).is_none() {
                return true;
            }
        }
    }
    false
}

/// Returns true iff `rev` is strictly `HEAD`-relative (`HEAD`, `@`, `HEAD~N`, `HEAD^...`,
/// `@~N`, `@^...`) with no `:`, `..`, `/`, or `^{...}` dereference that could name a blob/tag/sha.
fn is_head_relative_rev(rev: &str) -> bool {
    let rest = if let Some(r) = rev.strip_prefix("HEAD") {
        r
    } else if let Some(r) = rev.strip_prefix('@') {
        r
    } else {
        return false;
    };
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'~' | b'^' => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Returns true iff `arg` looks like a git revision (4-40 hex SHA, `HEAD`-like, range/object spec,
/// or a loose or packed ref in the repo).
fn is_revision_like_or_ref(arg: &str, repo: Option<&GitRepoInfo>, ctx: &MatchContext) -> bool {
    if arg.is_empty()
        || arg.contains("..")
        || arg.contains(':')
        || arg.contains("@{")
        || is_head_relative_rev(arg)
        || matches!(
            arg,
            "FETCH_HEAD" | "ORIG_HEAD" | "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD"
        )
    {
        return true;
    }
    if (4..=40).contains(&arg.len()) && arg.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    if let Some(r) = repo {
        for ns in ["heads", "tags", "remotes"] {
            if super::host_disk::exists(r.common_dir.join("refs").join(ns).join(arg)) {
                return true;
            }
        }
        match load_repo_packed_refs(r, ctx) {
            Some(refs) => {
                if refs.contains(arg) {
                    return true;
                }
            }
            // Fail closed if `packed-refs` could not be read or exceeded the size cap.
            None => return true,
        }
    }
    false
}

/// H25: Returns true iff `arg` names an existing file or directory in the work tree AND is NOT
/// a valid-looking revision (4-40 hex SHA, `HEAD`-like, or loose/packed ref). Only called when
/// `--` is NOT present (when `--` is present, git treats every pre-`--` positional as a revision).
fn is_unambiguous_existing_worktree_path(arg: &str, ctx: &MatchContext) -> bool {
    let Some(run_root) = ctx.run_root.as_deref() else {
        return false;
    };
    if !super::host_disk::exists(run_root) {
        return false;
    }
    let base = ctx.cwd.as_deref().unwrap_or(run_root);
    let repo = match resolve_git_repo_lookup_for_dir(base, ctx) {
        GitRepoLookup::Found(r) => Some(r),
        GitRepoLookup::None => None,
        GitRepoLookup::Unknown => return false,
    };
    if is_revision_like_or_ref(arg, repo.as_ref(), ctx) {
        return false;
    }
    let candidate = if Path::new(arg).is_absolute() {
        PathBuf::from(arg)
    } else {
        base.join(arg)
    };
    super::host_disk::symlink_metadata(&candidate).is_ok()
}

/// Returns true iff `remote` is a plain configured git remote name (`[A-Za-z0-9_-]+`, with no
/// `/`, `:`, `.`, or `@` that could turn it into a URL or filesystem path).
fn is_plain_git_remote_name(remote: &str) -> bool {
    !remote.is_empty()
        && remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// If `remote` names a local filesystem repository path (including `file://...`), returns that
/// local path for `classify_edit` inspection; returns `None` for network URLs or SCP remotes.
fn git_remote_as_local_path(remote: &str) -> Option<&str> {
    if let Some(p) = remote.strip_prefix("file://") {
        let p = p.strip_prefix("localhost").unwrap_or(p);
        return Some(p);
    }
    // Git on Windows reads a drive (`C:\x`, `C:/x`, even `C:x`) or a backslash (`\\host\share`)
    // as a folder, not a host.
    if cfg!(windows) && windows_local_remote(remote) {
        return Some(remote);
    }
    if remote.contains("://") || remote.contains(':') {
        return None;
    }
    if remote.contains('/')
        || remote.starts_with('.')
        || remote.starts_with('~')
        || remote.ends_with(".git")
    {
        return Some(remote);
    }
    None
}

/// A remote Git for Windows takes as a local folder: a drive letter and a colon, or any `\`
/// before a `://` (git's own test: `has_dos_drive_prefix`, and `\` is a separator there).
fn windows_local_remote(remote: &str) -> bool {
    let b = remote.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let backslash = remote
        .find('\\')
        .is_some_and(|at| remote.find("://").is_none_or(|scheme| at < scheme));
    drive || backslash
}

/// M11: Extracts `<repository>` positional operand(s) for `git fetch`, `git pull`, and
/// `git ls-remote` (skipping space-separated option values, and handling `git fetch --multiple`).
fn extract_git_remote_operands<'a>(sub: &str, argv: &'a [String]) -> Vec<&'a str> {
    let mut remotes = Vec::new();
    let is_multiple = sub == "fetch"
        && argv
            .iter()
            .skip(2)
            .take_while(|a| a.as_str() != "--")
            .any(|a| a == "--multiple");
    let mut after_dd = false;
    let mut skip_next = false;
    for arg in argv.iter().skip(2) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let a = arg.as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            let takes_value = match sub {
                "fetch" => matches!(
                    a,
                    "-j" | "-u"
                        | "--depth"
                        | "--deepen"
                        | "--shallow-since"
                        | "--shallow-exclude"
                        | "--negotiation-tip"
                        | "--refmap"
                        | "--jobs"
                        | "--filter"
                        | "--submodule-prefix"
                        | "--server-option"
                        | "--upload-pack"
                ),
                "pull" => matches!(
                    a,
                    "-s" | "-X"
                        | "-j"
                        | "--strategy"
                        | "--strategy-option"
                        | "--depth"
                        | "--deepen"
                        | "--jobs"
                        | "--server-option"
                        | "--upload-pack"
                ),
                "ls-remote" => matches!(a, "-u" | "--sort" | "--server-option" | "--upload-pack"),
                _ => false,
            };
            if takes_value {
                skip_next = true;
            }
            continue;
        }
        remotes.push(a);
        if !is_multiple {
            break;
        }
    }
    remotes
}

/// Strips a `<rev>:` or `:[0-3]:` prefix from `git show` / `git cat-file` object specs.
fn strip_git_rev_path_prefix(arg: &str) -> Option<&str> {
    let rest = if let Some(after_colon) = arg.strip_prefix(':') {
        // Index stage spec `:0:.env`, `:1:.env`, `:2:.env`, `:3:.env` or bare `:.env`.
        after_colon
            .strip_prefix("0:")
            .or_else(|| after_colon.strip_prefix("1:"))
            .or_else(|| after_colon.strip_prefix("2:"))
            .or_else(|| after_colon.strip_prefix("3:"))
            .unwrap_or(after_colon)
    } else {
        let (_, path_part) = arg.split_once(':')?;
        path_part
    };
    if rest.is_empty() {
        None
    } else {
        Some(rest)
    }
}

struct ParsedGitPush<'a> {
    remote: Option<&'a str>,
    repo_opt: Option<&'a str>,
    refspecs: Vec<&'a str>,
    has_force: bool,
    is_delete: bool,
    has_disallowed_flag: bool,
}

fn parse_git_push_args(argv: &[String]) -> ParsedGitPush<'_> {
    let mut remote: Option<&str> = None;
    let mut repo_opt: Option<&str> = None;
    let mut refspecs: Vec<&str> = Vec::new();
    let mut has_force = false;
    let mut is_delete = false;
    let mut has_disallowed_flag = false;
    let mut after_dd = false;
    let mut i = 2usize;

    while i < argv.len() {
        let a = argv[i].as_str();
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && a.starts_with('-') {
            if a == "-f"
                || a == "--force"
                || (!a.starts_with("--") && short_flag_contains(a, 'f'))
                || a.starts_with("--force-with-lease")
                || a == "--force-if-includes"
            {
                has_force = true;
            }
            if a == "--delete" || a == "-d" || (!a.starts_with("--") && short_flag_contains(a, 'd'))
            {
                is_delete = true;
            }
            if matches!(a, "--mirror" | "--all" | "--tags" | "--follow-tags") {
                has_disallowed_flag = true;
            }
            if a == "--repo" {
                has_disallowed_flag = true;
                if let Some(v) = argv.get(i + 1) {
                    repo_opt = Some(v.as_str());
                }
                i += 2;
                continue;
            }
            if let Some(v) = a.strip_prefix("--repo=") {
                has_disallowed_flag = true;
                repo_opt = Some(v);
                i += 1;
                continue;
            }
            if matches!(a, "--receive-pack" | "--exec" | "-o" | "--push-option") {
                has_disallowed_flag = true;
                i += 2;
                continue;
            }
            if a.starts_with("--receive-pack=")
                || a.starts_with("--exec=")
                || a.starts_with("--push-option=")
                || (a.starts_with("-o") && a.len() > 2)
            {
                has_disallowed_flag = true;
                i += 1;
                continue;
            }
            // L2: `--recurse-submodules` is allowed ONLY with `no` or `check`; `on-demand`,
            // `only`, bare `--recurse-submodules`, or any other value -> 85.
            if a == "--recurse-submodules" {
                match argv.get(i + 1).map(String::as_str) {
                    Some("no" | "check") => {
                        i += 2;
                    }
                    Some("on-demand" | "only") => {
                        has_disallowed_flag = true;
                        i += 2;
                    }
                    _ => {
                        has_disallowed_flag = true;
                        i += 1;
                    }
                }
                continue;
            }
            if let Some(v) = a.strip_prefix("--recurse-submodules=") {
                if !matches!(v, "no" | "check") {
                    has_disallowed_flag = true;
                }
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }
        if remote.is_none() {
            remote = Some(a);
        } else {
            if a.starts_with('+') {
                has_force = true;
            }
            if a.starts_with(':') {
                is_delete = true;
            }
            // LOW: wildcard (`*`) or path-traversal (`..`) refspecs (`tamma/x/../../main`) -> 85.
            if a.contains('*') || a.contains("..") {
                has_disallowed_flag = true;
            }
            refspecs.push(a);
        }
        i += 1;
    }

    ParsedGitPush {
        remote,
        repo_opt,
        refspecs,
        has_force,
        is_delete,
        has_disallowed_flag,
    }
}

/// Infers deterministic syntactic facts from argv without spawning any external process
/// (classification must never execute programs inside an agent-controlled repository) and
/// without overriding caller-supplied facts.
/// `dirs` and `cmd_env` are the repo and environment the command's line gives git
/// ([`CommandGitDirs::of`]), for the git facts; other commands pass the defaults.
fn infer_bash_facts(
    cmd0: &str,
    argv: &[String],
    ctx: &MatchContext,
    dirs: &CommandGitDirs,
    cmd_env: &[(String, String)],
    facts: &mut FactSet,
) {
    let cwd = ctx.cwd.as_deref().or(ctx.run_root.as_deref());

    // 1. `rm` / `rmdir` / `unlink`: infer worst `path.scope`. Leave `path.tracked` unknown unless supplied
    //    by a trusted caller (worst-case `when_unknown = "false"` -> `fs.delete.untracked`, 50).
    if matches!(cmd0, "rm" | "rmdir" | "unlink") {
        let mut worst: Option<&str> = None;
        let mut after_dd = false;
        for arg in argv.iter().skip(1) {
            if !after_dd && arg == "--" {
                after_dd = true;
                continue;
            }
            if !after_dd && arg.starts_with('-') {
                continue;
            }
            for resolved in resolve_logical_paths_ctx(arg, cwd, ctx) {
                if let Some(sc) = infer_path_scope(&resolved, ctx) {
                    worst = Some(worse_path_scope(worst, sc));
                }
            }
        }
        if !facts.contains_key("path.scope") {
            if let Some(sc) = worst {
                facts.set("path.scope", sc);
            }
        }
    }

    // 2. `git` subcommands: infer syntactic flags (`push.force`, `branch.is_default`,
    //    `branch.owned_by_run`, `git.config.scope`, `worktree.dirty`, `path.scope`, `path.tracked`).
    //    Never spawn `git` during classification: unknown repo facts (`branch.pushed`,
    //    `commit.pushed`, `worktree.dirty`) fall back to the matrix's worst-case `when_unknown`.
    if cmd0 == "git" {
        match argv.get(1).map(String::as_str) {
            Some("push") => {
                let push = parse_git_push_args(argv);
                if !facts.contains_key("push.force") {
                    facts.set("push.force", if push.has_force { "true" } else { "false" });
                }
                let targets_default = push
                    .refspecs
                    .iter()
                    .any(|a| refspec_targets_default_branch(a));
                if targets_default && !facts.contains_key("branch.is_default") {
                    facts.set("branch.is_default", "true");
                }
                // H9 + H11: Infer `branch.owned_by_run = true` ONLY when:
                // - remote is a plain configured remote name (`[A-Za-z0-9_-]+`, present in
                //   `.git/config` when run_root exists on disk, and no local `<name>`/`<name>.git`
                //   exists in cwd);
                // - there is no `--repo`, `--receive-pack`/`--exec`, `--mirror`, `--all`, `--tags`,
                //   `--follow-tags`, `-o`/`--push-option`, `--delete`/`-d`/`:ref`, or `*` wildcard;
                // - at least one refspec is given and EVERY refspec's destination is `tamma/...`
                //   or `refs/heads/tamma/...`.
                if !push.is_delete
                    && !targets_default
                    && !push.has_disallowed_flag
                    && !facts.contains_key("branch.owned_by_run")
                    && push.remote.is_some_and(|r| {
                        is_run_repo_push_remote(r, &git_cwd_ctx(ctx, dirs), dirs, cmd_env)
                    })
                    && !push.refspecs.is_empty()
                    && push
                        .refspecs
                        .iter()
                        .all(|a| refspec_targets_tamma_run_branch(a))
                {
                    facts.set("branch.owned_by_run", "true");
                    if !facts.contains_key("branch.is_default") {
                        facts.set("branch.is_default", "false");
                    }
                }
            }
            Some("rm") => {
                // `git rm` only removes git-tracked files.
                if !facts.contains_key("path.tracked") {
                    facts.set("path.tracked", "true");
                }
                if !facts.contains_key("path.scope") {
                    let mut worst: Option<&str> = None;
                    let mut after_dd = false;
                    for arg in argv.iter().skip(2) {
                        if !after_dd && arg == "--" {
                            after_dd = true;
                            continue;
                        }
                        if !after_dd && arg.starts_with('-') {
                            continue;
                        }
                        if arg.starts_with(':') {
                            worst = Some("outside");
                            continue;
                        }
                        for resolved in resolve_logical_paths_ctx(arg, cwd, ctx) {
                            if let Some(sc) = infer_path_scope(&resolved, ctx) {
                                worst = Some(worse_path_scope(worst, sc));
                            }
                        }
                    }
                    if let Some(sc) = worst {
                        facts.set("path.scope", sc);
                    }
                }
            }
            Some("clean") => {
                if !facts.contains_key("path.scope") {
                    let mut worst: Option<&str> = None;
                    let mut after_dd = false;
                    for arg in argv.iter().skip(2) {
                        if !after_dd && arg == "--" {
                            after_dd = true;
                            continue;
                        }
                        if !after_dd && arg.starts_with('-') {
                            continue;
                        }
                        for resolved in resolve_logical_paths_ctx(arg, cwd, ctx) {
                            if let Some(sc) = infer_path_scope(&resolved, ctx) {
                                worst = Some(worse_path_scope(worst, sc));
                            }
                        }
                    }
                    if let Some(sc) = worst {
                        facts.set("path.scope", sc);
                    } else if let Some(c) = cwd {
                        let cwd_res = ResolvedPath {
                            path: normalize_path(c),
                            raw_joined: c.to_path_buf(),
                            unplaceable: false,
                            expanded_raw: c.to_string_lossy().into_owned(),
                        };
                        if let Some(sc) = infer_path_scope(&cwd_res, ctx) {
                            facts.set("path.scope", sc);
                        }
                    }
                }
            }
            Some("config") => {
                if !facts.contains_key("git.config.scope") {
                    let is_global = argv
                        .iter()
                        .skip(2)
                        .any(|a| is_git_config_global_or_system_flag(a.as_str()));
                    let has_file_flag = argv
                        .iter()
                        .skip(2)
                        .any(|a| matches!(a.as_str(), "-f" | "--file") || a.starts_with("--file="));
                    // Options only before `--`: after it `--local` is a value.
                    let is_local = argv
                        .iter()
                        .skip(2)
                        .take_while(|a| a.as_str() != "--")
                        .any(|a| a == "--local");
                    if is_global {
                        facts.set("git.config.scope", "global");
                    } else if !has_file_flag
                        && (is_local || !argv.iter().skip(2).any(|a| a.starts_with("--")))
                    {
                        // `git config user.email x@y.z` without `--global`/`--system`/`--file` is local.
                        facts.set("git.config.scope", "local");
                    }
                }
            }
            Some("branch") => {
                if !facts.contains_key("branch.merged") {
                    let has_force = argv.iter().skip(2).any(|a| {
                        a == "-D"
                            || a == "-f"
                            || a == "--force"
                            || (!a.starts_with("--")
                                && (short_flag_contains(a, 'D') || short_flag_contains(a, 'f')))
                    });
                    let has_delete = argv.iter().skip(2).any(|a| {
                        a == "-d"
                            || a == "--delete"
                            || (!a.starts_with("--") && short_flag_contains(a, 'd'))
                    });
                    if has_force {
                        facts.set("branch.merged", "false");
                    } else if has_delete {
                        // `git branch -d` without `-f`/`--force`/`-D` itself refuses unmerged branches.
                        facts.set("branch.merged", "true");
                    }
                }
            }
            Some("worktree")
                if argv.get(2).map(String::as_str) == Some("remove")
                    && !facts.contains_key("worktree.dirty")
                    && argv
                        .iter()
                        .skip(3)
                        .any(|a| matches!(a.as_str(), "-f" | "--force")) =>
            {
                facts.set("worktree.dirty", "true");
            }
            _ => {}
        }
    }

    // 3. `curl` / `wget`: `request.body`, `url.host`, and `local.service` are inferred directly
    //    via `local_hosts::analyze_curl` / `analyze_wget` in `classify_bash_segment`.

    // 4. `docker run` / `podman run` / `docker compose up`: infer `container.privileged` & `mounts.outside_project`.
    if matches!(cmd0, "docker" | "podman") && argv.get(1).map(String::as_str) == Some("run") {
        let privileged = argv.iter().any(|a| {
            a == "--privileged"
                || a == "--cap-add"
                || a.starts_with("--cap-add=")
                || a == "--device"
                || a.starts_with("--device=")
                || a == "--security-opt"
                || a.starts_with("--security-opt=")
                || a == "--volumes-from"
                || a.starts_with("--volumes-from=")
                || matches!(
                    a.as_str(),
                    "--pid=host"
                        | "--userns=host"
                        | "--network=host"
                        | "--net=host"
                        | "--ipc=host"
                        | "--uts=host"
                )
        }) || argv.windows(2).any(|w| {
            matches!(
                w[0].as_str(),
                "--pid" | "--userns" | "--network" | "--net" | "--ipc" | "--uts"
            ) && w[1] == "host"
        });
        if !facts.contains_key("container.privileged") {
            facts.set(
                "container.privileged",
                if privileged { "true" } else { "false" },
            );
        }
        if !facts.contains_key("mounts.outside_project") {
            // `--privileged` and host-namespace/device/capability flags grant host access.
            let mut outside = privileged;
            for i in 2..argv.len() {
                let arg = argv[i].as_str();
                if arg == "--mount" {
                    if let Some(spec) = argv.get(i + 1) {
                        if spec.contains("volume-opt=") {
                            outside = true;
                        }
                    }
                } else if let Some(rest) = arg.strip_prefix("--mount=") {
                    if rest.contains("volume-opt=") {
                        outside = true;
                    }
                }
                let host_mount = if matches!(arg, "-v" | "--volume") {
                    argv.get(i + 1)
                        .and_then(|spec| spec.split(':').next())
                        .map(str::to_owned)
                } else if let Some(rest) = arg.strip_prefix("--volume=") {
                    rest.split(':').next().map(str::to_owned)
                } else if let Some(rest) = arg.strip_prefix("-v") {
                    // Attached `-v/:/host` form.
                    if !rest.is_empty() {
                        rest.split(':').next().map(str::to_owned)
                    } else {
                        None
                    }
                } else if arg == "--mount" {
                    argv.get(i + 1)
                        .and_then(|spec| parse_docker_mount_source(spec))
                } else if let Some(rest) = arg.strip_prefix("--mount=") {
                    parse_docker_mount_source(rest)
                } else {
                    None
                };
                if let Some(host_path) = host_mount {
                    for resolved in resolve_logical_paths_ctx(&host_path, cwd, ctx) {
                        if resolved.unplaceable || infer_path_scope(&resolved, ctx) != Some("run") {
                            outside = true;
                        }
                    }
                }
            }
            facts.set(
                "mounts.outside_project",
                if outside { "true" } else { "false" },
            );
        }
    }
    if matches!(cmd0, "docker" | "podman")
        && argv.get(1).map(String::as_str) == Some("compose")
        && argv.get(2).map(String::as_str) == Some("up")
    {
        if !facts.contains_key("container.privileged") {
            facts.set("container.privileged", "false");
        }
        if !facts.contains_key("mounts.outside_project") {
            facts.set("mounts.outside_project", "false");
        }
    }

    // 5. `kubectl ... -n <ns>` & `vercel env add`: infer `env` from flags when explicit.
    if cmd0 == "kubectl" && !facts.contains_key("env") {
        for i in 1..argv.len() {
            let ns = if matches!(argv[i].as_str(), "-n" | "--namespace") {
                argv.get(i + 1).map(String::as_str)
            } else {
                argv[i].strip_prefix("--namespace=")
            };
            if let Some(ns) = ns {
                let lower = ns.to_ascii_lowercase();
                if matches!(lower.as_str(), "dev" | "qa" | "uat" | "staging") {
                    facts.set("env", &lower);
                } else if matches!(lower.as_str(), "prod" | "production") {
                    facts.set("env", "production");
                }
            }
        }
    }

    // 6. `gh pr review` / `gh repo create` / `gh issue close`:
    if cmd0 == "gh" {
        if argv.get(1).map(String::as_str) == Some("pr")
            && argv.get(2).map(String::as_str) == Some("review")
            && !facts.contains_key("review.event")
        {
            if argv.iter().any(|a| a == "--approve" || a == "-a") {
                facts.set("review.event", "approve");
            } else if argv.iter().any(|a| a == "--request-changes" || a == "-r") {
                facts.set("review.event", "request_changes");
            } else if argv.iter().any(|a| a == "--comment" || a == "-c") {
                facts.set("review.event", "comment");
            }
        }
        if argv.get(1).map(String::as_str) == Some("repo")
            && argv.get(2).map(String::as_str) == Some("create")
            && !facts.contains_key("repo.visibility")
        {
            // `--private` only before `--`: after it the word is not an option.
            if argv
                .iter()
                .take_while(|a| a.as_str() != "--")
                .any(|a| a == "--private")
            {
                facts.set("repo.visibility", "private");
            } else if argv.iter().any(|a| a == "--public") {
                facts.set("repo.visibility", "public");
            }
        }
        if argv.get(1).map(String::as_str) == Some("issue")
            && argv.get(2).map(String::as_str) == Some("close")
            && !facts.contains_key("status.terminal")
        {
            facts.set("status.terminal", "true");
        }
    }
}

/// Parses `source=...` or `src=...` from a docker `--mount type=bind,source=/,target=/host` spec.
fn parse_docker_mount_source(spec: &str) -> Option<String> {
    let mut is_bind = false;
    let mut source = None;
    for part in spec.split(',') {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim() {
                "type" if v.trim() == "bind" => is_bind = true,
                "source" | "src" => source = Some(v.trim().to_owned()),
                _ => {}
            }
        }
    }
    if source.is_some() {
        source
    } else if is_bind {
        // Bind mount without parseable source -> treat as outside.
        Some("/".to_owned())
    } else {
        None
    }
}

fn xxd_is_revert(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|a| {
        a == "-r" || a == "-revert" || (!a.starts_with("--") && short_flag_contains(a, 'r'))
    })
}

/// Returns true if `cmd0`/`argv` is a file-reading command whose outside-project operands should
/// elevate to `fs.read.outside` (90) as well as `fs.read.secrets` (101).
fn is_file_read_command(cmd0: &str, argv: &[String]) -> bool {
    if cmd0 == "xxd" {
        return !xxd_is_revert(argv);
    }
    if matches!(
        cmd0,
        "cat"
            | "head"
            | "tail"
            | "ls"
            | "rg"
            | "grep"
            | "find"
            | "wc"
            | "bat"
            | "less"
            | "more"
            | "nl"
            | "hexdump"
            | "od"
            | "strings"
            | "file"
            | "stat"
            | "jq"
            | "awk"
            | "cut"
            | "sort"
            | "uniq"
            | "diff"
            | "cmp"
    ) {
        return true;
    }
    if cmd0 == "sed" && !sed_is_in_place(argv) {
        return true;
    }
    if cmd0 == "git"
        && argv.get(1).map(String::as_str) == Some("diff")
        && argv.iter().any(|a| a == "--no-index")
    {
        return true;
    }
    false
}

/// Extracts candidate file-read paths from ANY command's operands (plain operands, `@file`,
/// `k=@file` unless `--form-string`, `if=file`, `--upload-file`, `-d@file`, etc.) for universal
/// `fs.read.secrets` (101) inspection.
fn extract_universal_read_operands(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let skip_start = if cmd0 == "git" { 2 } else { 1 };
    let mut prev_flag: Option<&str> = None;

    for arg in argv.iter().skip(skip_start) {
        let a = arg.as_str();
        // Skip URLs (`https://...`, `http://...`, `ssh://...`, `git://...`).
        if a.contains("://") {
            prev_flag = None;
            continue;
        }
        // `curl --form-string k=@.env` sends literal text and does NOT read `@` files.
        let is_form_string = prev_flag == Some("--form-string") || a.starts_with("--form-string=");

        if a.starts_with('-') {
            // Inspect attached file references on flags (`-d@file`, `--data=@file`, `--json=@file`,
            // `--upload-file=file`, `--file=file`, `-Fkey=@file`).
            if !is_form_string {
                if let Some(rest) = a
                    .strip_prefix("--data=@")
                    .or_else(|| a.strip_prefix("--data-raw=@"))
                    .or_else(|| a.strip_prefix("--data-binary=@"))
                    .or_else(|| a.strip_prefix("--data-urlencode=@"))
                    .or_else(|| a.strip_prefix("--json=@"))
                    .or_else(|| a.strip_prefix("-d@"))
                    .or_else(|| a.strip_prefix("--upload-file="))
                    .or_else(|| a.strip_prefix("--file="))
                {
                    if !rest.is_empty() && rest != "-" {
                        out.push(rest.to_owned());
                    }
                } else if let Some((_, rhs)) = a.split_once("=@") {
                    if !rhs.is_empty() && rhs != "-" {
                        out.push(rhs.to_owned());
                    }
                } else if let (true, Some((_, rhs))) =
                    (cmd0 == "curl" && !a.starts_with("--"), a.split_once('@'))
                {
                    // An attached `@file` on a short curl option (`-w@file`, `-H@file`,
                    // `-sH@file`) reads that file.
                    if !rhs.is_empty() && rhs != "-" {
                        out.push(rhs.to_owned());
                    }
                } else if a.starts_with("--") {
                    if let Some((flag, rhs)) = a.split_once('=') {
                        let is_filter_flag = matches!(flag, "--exclude" | "--exclude-dir")
                            || (matches!(cmd0, "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack")
                                && matches!(flag, "--include" | "--glob" | "--iglob"));
                        if !is_filter_flag && !rhs.is_empty() && rhs != "-" && !rhs.contains("://")
                        {
                            out.push(rhs.to_owned());
                        }
                    }
                }
            }
            prev_flag = Some(a);
            continue;
        }

        // Non-flag operand: skip pattern arguments to exclusion/filter flags (`--exclude .env*`).
        let prev_is_filter = matches!(prev_flag, Some("--exclude" | "--exclude-dir"))
            || (matches!(cmd0, "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack")
                && matches!(prev_flag, Some("--include" | "--glob" | "--iglob" | "-g")));
        if prev_is_filter {
            prev_flag = None;
            continue;
        }
        if let Some(rest) = a.strip_prefix("if=") {
            if !rest.is_empty() {
                out.push(rest.to_owned());
            }
        } else if !is_form_string {
            if let Some(rest) = a.strip_prefix('@') {
                if !rest.is_empty() && rest != "-" {
                    out.push(rest.to_owned());
                }
            } else if let Some((_, rhs)) = a.split_once("=@") {
                if !rhs.is_empty() && rhs != "-" {
                    out.push(rhs.to_owned());
                }
            } else {
                // Plain operand (skip `host:path` remote spec for scp; check local path operands).
                if !(cmd0 == "scp" && a.contains(':') && !a.starts_with('/') && !a.starts_with('~'))
                {
                    out.push(a.to_owned());
                }
            }
        }
        prev_flag = None;
    }
    out
}

/// Per-command flag-arity table for file-reading commands: flags that NEVER consume a following
/// argument (`cat -n`, `cat -A`, `ls -A`, `tail -f`, `wc -c`, `grep -n`, etc.) NEVER swallow
/// the file operand!
fn read_flag_takes_value(cmd0: &str, flag: &str) -> bool {
    match cmd0 {
        "cat" | "wc" | "less" | "more" | "nl" | "xxd" | "hexdump" | "od" | "strings" | "file"
        | "stat" | "cmp" => false,
        "ls" => matches!(flag, "-w" | "-I" | "--width" | "--ignore" | "--hide"),
        "head" | "tail" => matches!(flag, "-n" | "-c" | "--lines" | "--bytes"),
        "grep" | "egrep" | "fgrep" | "rg" => matches!(
            flag,
            "-e" | "-f"
                | "-m"
                | "-A"
                | "-B"
                | "-C"
                | "-g"
                | "-t"
                | "-T"
                | "-d"
                | "-D"
                | "-E"
                | "-M"
                | "-j"
                | "--regexp"
                | "--file"
                | "--max-count"
                | "--after-context"
                | "--before-context"
                | "--context"
                | "--glob"
                | "--iglob"
                | "--ignore-file"
                | "--type"
                | "--type-not"
                | "--type-add"
                | "--type-clear"
                | "--pre"
                | "--pre-glob"
                | "--directories"
                | "--devices"
                | "--include"
                | "--exclude"
                | "--exclude-dir"
                | "--exclude-from"
                | "--label"
                | "--binary-files"
                | "--color"
                | "--colour"
                | "--colors"
                | "--max-depth"
                | "--max-filesize"
                | "--encoding"
                | "--max-columns"
                | "--engine"
                | "--threads"
                | "--sort"
                | "--sortr"
                | "--replace"
        ),
        "find" => matches!(
            flag,
            "-maxdepth"
                | "-mindepth"
                | "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-regex"
                | "-type"
                | "-mtime"
                | "-size"
                | "-perm"
                | "-user"
                | "-group"
                | "-newer"
                | "-printf"
        ),
        "awk" | "gawk" | "mawk" | "nawk" => {
            matches!(
                flag,
                "-F" | "-v" | "-f" | "-i" | "--include" | "-l" | "--load"
            )
        }
        "sed" => matches!(flag, "-e" | "-f"),
        "jq" => matches!(
            flag,
            "-f" | "--from-file" | "--arg" | "--argjson" | "--slurpfile"
        ),
        "bat" => matches!(
            flag,
            "-l" | "-r" | "--language" | "--theme" | "--line-range"
        ),
        "cut" => matches!(flag, "-d" | "-f" | "-c" | "-b"),
        "sort" => matches!(flag, "-k" | "-t" | "-o" | "-T"),
        "diff" => matches!(flag, "-U" | "-C" | "-I" | "-x" | "-X"),
        _ => false,
    }
}

fn extract_read_command_paths(cmd0: &str, argv: &[String]) -> Vec<String> {
    if cmd0 == "find" {
        return extract_find_start_paths(argv);
    }
    let start_idx = if cmd0 == "git" { 2 } else { 1 };
    let mut paths = Vec::new();
    let mut after_dd = false;
    let mut skip_next = false;
    let mut next_is_read_file = false;
    let mut needs_script_or_pattern = matches!(
        cmd0,
        "grep" | "egrep" | "fgrep" | "rg" | "awk" | "jq" | "sed"
    ) && !(cmd0 == "rg"
        && argv.iter().skip(1).any(|a| a == "--files"));

    for arg in argv.iter().skip(start_idx) {
        if next_is_read_file {
            next_is_read_file = false;
            paths.push(arg.clone());
            continue;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if !after_dd && arg == "--" {
            after_dd = true;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(
                cmd0,
                "grep" | "egrep" | "fgrep" | "rg" | "awk" | "sed" | "jq"
            ) {
                if matches!(arg.as_str(), "-f" | "--file" | "--from-file") {
                    needs_script_or_pattern = false;
                    next_is_read_file = true;
                    continue;
                }
                if let Some(fp) = arg
                    .strip_prefix("--file=")
                    .or_else(|| arg.strip_prefix("--from-file="))
                {
                    needs_script_or_pattern = false;
                    if !fp.is_empty() && fp != "-" && fp != "/dev/null" {
                        paths.push(fp.to_owned());
                    }
                    continue;
                }
                if matches!(arg.as_str(), "-e" | "--regexp") {
                    needs_script_or_pattern = false;
                    skip_next = true;
                    continue;
                }
                if arg.starts_with("--regexp=") {
                    needs_script_or_pattern = false;
                    continue;
                }
                // Clustered short flags ending in `e` (`grep -re KEY path`) or with attached
                // pattern (`grep -reKEY path`) supply the pattern without consuming a positional.
                // Whichever of `e` and `f` comes first takes the rest of the word (or the next
                // word) as its value: after `f` that is a file of patterns it reads
                // (`grep -f.env`, `grep -vf .env`), after `e` a pattern (`grep -efoo`).
                if matches!(cmd0, "grep" | "egrep" | "fgrep")
                    && arg.starts_with('-')
                    && !arg.starts_with("--")
                    && arg.len() > 2
                {
                    if let Some(pos) = arg[1..].find(['e', 'f']) {
                        needs_script_or_pattern = false;
                        let value = &arg[1 + pos + 1..];
                        if arg.as_bytes()[1 + pos] == b'f' {
                            if value.is_empty() {
                                next_is_read_file = true;
                            } else if value != "-" && value != "/dev/null" {
                                paths.push(value.to_owned());
                            }
                        } else if value.is_empty() {
                            skip_next = true;
                        }
                        continue;
                    }
                }
            }
            if read_flag_takes_value(cmd0, arg) {
                skip_next = true;
            }
            continue;
        }
        if needs_script_or_pattern {
            needs_script_or_pattern = false;
            continue;
        }
        if arg != "/dev/null" && arg != "-" {
            paths.push(arg.clone());
        }
    }
    paths
}

fn extract_find_start_paths(argv: &[String]) -> Vec<String> {
    let mut paths = Vec::new();
    for arg in argv.iter().skip(1) {
        if arg.starts_with('-') || matches!(arg.as_str(), "(" | "!" | ",") {
            break;
        }
        paths.push(arg.clone());
    }
    if paths.is_empty() {
        paths.push(".".to_owned());
    }
    paths
}

fn find_has_filter_predicate(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|a| {
        matches!(
            a.as_str(),
            "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-regex"
                | "-iregex"
                | "-type"
                | "-empty"
                | "-mtime"
                | "-mmin"
                | "-size"
                | "-newer"
                | "-maxdepth"
                | "-mindepth"
        )
    })
}

/// Returns true if `sed` is invoked with in-place editing (`-i`, `-i.bak`, `-ni`, `-Ein`, `-sni`,
/// `--in-place`, `--in-place=...`) BEFORE `--` (so `sed -n 1p -- -i src/x.rs` is NOT in-place).
fn sed_is_in_place(argv: &[String]) -> bool {
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-e" | "-f" | "--expression" | "--file") {
            i += 2;
            continue;
        }
        if a == "--in-place"
            || a.starts_with("--in-place=")
            || (a.starts_with("--in-p")
                && "--in-place".starts_with(a.split('=').next().unwrap_or(a)))
        {
            return true;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            // Stop scanning a short cluster at `e` or `f` since the rest is the expression/file value.
            for ch in a[1..].chars() {
                if ch == 'i' {
                    return true;
                }
                if ch == 'e' || ch == 'f' {
                    break;
                }
            }
        }
        i += 1;
    }
    false
}

/// Structural rule C2 (H8): returns `true` if `sed` `-i` / `--in-place` specifies a backup
/// suffix containing `/` or `*` (GNU sed expands `*` to the filename and writes the backup to
/// that path, potentially outside the project -> `fs.write.outside` 101).
fn sed_has_dangerous_backup_suffix(argv: &[String]) -> bool {
    let has_script_flag = argv.iter().skip(1).any(|a| {
        matches!(a.as_str(), "-e" | "-f" | "--expression" | "--file")
            || a.starts_with("-e")
            || a.starts_with("-f")
            || a.starts_with("--expression=")
            || a.starts_with("--file=")
    });
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-e" | "-f" | "--expression" | "--file") {
            i += 2;
            continue;
        }
        if let Some((opt, suf)) = a.split_once('=') {
            if (opt == "--in-place" || (opt.starts_with("--in-p") && "--in-place".starts_with(opt)))
                && (suf.contains('/') || suf.contains('*'))
            {
                return true;
            }
            i += 1;
            continue;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            let mut chars = a[1..].chars();
            while let Some(ch) = chars.next() {
                if ch == 'e' || ch == 'f' {
                    break;
                }
                if ch == 'i' {
                    let attached: String = chars.collect();
                    if attached.contains('/') || attached.contains('*') {
                        return true;
                    }
                    // BSD spaced `-i SUFFIX`: only unambiguously a suffix when `-e`/`-f` is present.
                    if attached.is_empty() && has_script_flag {
                        if let Some(next) = argv.get(i + 1) {
                            if next.contains('/') || next.contains('*') {
                                return true;
                            }
                        }
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    false
}

/// Structural rule C3 (M1): detects GNU `awk -i inplace` / `-iinplace` / `--include inplace` /
/// `--include=inplace` (including `inplace.awk`), which edits file operands in place.
fn awk_is_in_place(argv: &[String]) -> bool {
    let is_inplace_mod = |val: &str| -> bool {
        let base = val.rsplit(['/', '\\']).next().unwrap_or(val);
        base == "inplace" || base == "inplace.awk"
    };
    let mut i = 1usize;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            break;
        }
        if matches!(a, "-i" | "--include" | "-l" | "--load") {
            if argv.get(i + 1).is_some_and(|v| is_inplace_mod(v)) {
                return true;
            }
            i += 2;
            continue;
        }
        if let Some(v) = a
            .strip_prefix("--include=")
            .or_else(|| a.strip_prefix("--load="))
            .or_else(|| a.strip_prefix("-i").filter(|r| !r.is_empty()))
            .or_else(|| a.strip_prefix("-l").filter(|r| !r.is_empty()))
        {
            if is_inplace_mod(v) {
                return true;
            }
        }
        if matches!(a, "-F" | "-v" | "-f" | "--file" | "-e" | "--source") {
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

/// Structural rule B3: extracts read/write paths from value-taking options (`cargo --manifest-path`,
/// `curl`/`wget` `file://` URLs, `npm`/`pnpm`/`yarn` `--prefix`, `pip` `-r`/`--target`/`--prefix`/
/// `--root`, `bundle` `--gemfile`/`--path`, `dotnet restore <path>`) and flags non-http/https/ftp
/// URL schemes for `curl`/`wget` so `net.download` / `web.fetch` cannot accept `file://`.
fn extract_b3_option_paths_and_schemes(
    cmd0: &str,
    argv: &[String],
) -> (Vec<String>, Vec<String>, bool) {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut floor_85 = false;

    let extract_opt_val =
        |argv: &[String], idx: usize, names: &[&str]| -> Option<(String, usize)> {
            let a = argv[idx].as_str();
            for &name in names {
                if a == name {
                    return argv.get(idx + 1).map(|v| (v.clone(), 2));
                }
                if let Some(rest) = a.strip_prefix(name) {
                    if let Some(val) = rest.strip_prefix('=') {
                        return Some((val.to_owned(), 1));
                    }
                    if name.len() == 2 && !name.starts_with("--") && !rest.is_empty() {
                        return Some((rest.to_owned(), 1));
                    }
                }
            }
            None
        };

    match cmd0 {
        "cargo" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--manifest-path"]) {
                    writes.push(val);
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "curl" | "wget" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                let candidate = if let Some(val) = a.strip_prefix("--url=") {
                    Some(val)
                } else if a == "--url" {
                    argv.get(i + 1).map(String::as_str)
                } else if !a.starts_with('-') {
                    Some(a)
                } else {
                    None
                };
                if let Some(url) = candidate {
                    if let Some((scheme, rest)) = url.split_once("://") {
                        let lower = scheme.to_ascii_lowercase();
                        if lower == "file" {
                            let path = rest.strip_prefix("localhost").unwrap_or(rest);
                            if !path.is_empty() {
                                reads.push(path.to_owned());
                            }
                            floor_85 = true;
                        } else if !matches!(lower.as_str(), "http" | "https" | "ftp") {
                            floor_85 = true;
                        }
                    }
                }
                i += 1;
            }
        }
        "npm" | "pnpm" | "yarn" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--prefix"]) {
                    writes.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "pip" | "pip3" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) =
                    extract_opt_val(argv, i, &["-r", "--requirement", "--constraint"])
                {
                    reads.push(val);
                    i += step;
                    continue;
                }
                if let Some((val, step)) =
                    extract_opt_val(argv, i, &["-t", "--target", "--prefix", "--root"])
                {
                    writes.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "bundle" => {
            let mut i = 1usize;
            while i < argv.len() {
                if argv[i] == "--" {
                    break;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--gemfile"]) {
                    reads.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                if let Some((val, step)) = extract_opt_val(argv, i, &["--path"]) {
                    writes.push(val);
                    floor_85 = true;
                    i += step;
                    continue;
                }
                i += 1;
            }
        }
        "dotnet" if argv.get(1).map(String::as_str) == Some("restore") => {
            let mut i = 2usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if a.starts_with('-') {
                    if matches!(a, "-v" | "--verbosity" | "-r" | "--runtime") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                reads.push(a.to_owned());
                i += 1;
            }
        }
        "xcodebuild" => {
            let mut i = 1usize;
            while i < argv.len() {
                let a = argv[i].as_str();
                if a == "--" {
                    break;
                }
                if matches!(
                    a,
                    "-derivedDataPath" | "-resultBundlePath" | "-archivePath" | "-exportPath"
                ) {
                    if let Some(val) = argv.get(i + 1) {
                        writes.push(val.clone());
                    }
                    i += 2;
                    continue;
                }
                if matches!(
                    a,
                    "-project" | "-workspace" | "-xcconfig" | "-exportOptionsPlist"
                ) {
                    if let Some(val) = argv.get(i + 1) {
                        reads.push(val.clone());
                    }
                    i += 2;
                    continue;
                }
                if !a.starts_with('-') {
                    if let Some((key, val)) = a.split_once('=') {
                        floor_85 = true;
                        let upper = key.to_ascii_uppercase();
                        if !val.is_empty()
                            && (upper.ends_with("ROOT")
                                || upper.ends_with("_DIR")
                                || upper.ends_with("_PATH")
                                || upper.contains("PATH")
                                || upper.contains("DIR")
                                || val.starts_with('/')
                                || val.starts_with('~')
                                || val.starts_with(".."))
                        {
                            writes.push(val.to_owned());
                        }
                    }
                }
                i += 1;
            }
        }
        "xcrun" if argv.get(1).map(String::as_str) == Some("simctl") => {
            let sub = argv.get(2).map(String::as_str).unwrap_or("");
            match sub {
                "io" => {
                    // `xcrun simctl io <device> screenshot|recordVideo [flags] <path>`
                    let mut pos = Vec::new();
                    for a in argv.iter().skip(3) {
                        if a.starts_with('-') {
                            continue;
                        }
                        pos.push(a.as_str());
                    }
                    if pos.len() >= 3 && matches!(pos[1], "screenshot" | "recordVideo") {
                        writes.push(pos[2].to_owned());
                    }
                }
                "install" => {
                    // `xcrun simctl install <device> <path>`
                    let pos: Vec<&str> = argv
                        .iter()
                        .skip(3)
                        .filter(|a| !a.starts_with('-'))
                        .map(String::as_str)
                        .collect();
                    if let Some(path) = pos.get(1) {
                        reads.push((*path).to_owned());
                    }
                }
                "addmedia" | "keychain" | "privacy" | "spawn" | "launch" => {
                    if sub != "launch" {
                        floor_85 = true;
                    }
                    let pos: Vec<&str> = argv
                        .iter()
                        .skip(3)
                        .filter(|a| !a.starts_with('-'))
                        .map(String::as_str)
                        .collect();
                    for arg in pos.into_iter().skip(1) {
                        if arg.contains('/') || arg.starts_with('~') || arg.starts_with('.') {
                            reads.push(arg.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }

    (reads, writes, floor_85)
}

/// Extracts the value of a short option `opt` from a single-dash flag or cluster:
/// - `-o/etc/hosts` or `-sSo/etc/hosts` -> `Some(("/etc/hosts", false))`
/// - `-o /etc/hosts` or `-so /etc/hosts` -> `Some(("/etc/hosts", true))`
fn extract_clustered_short_opt_value(
    arg: &str,
    opt: char,
    next: Option<&String>,
) -> Option<(String, bool)> {
    let body = arg.strip_prefix('-')?;
    if body.is_empty() || body.starts_with('-') {
        return None;
    }
    let idx = body.find(opt)?;
    // Every character before `opt` in the cluster must be an ASCII short flag letter/digit.
    if !body[..idx].bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let after = &body[idx + opt.len_utf8()..];
    if !after.is_empty() {
        Some((after.to_owned(), false))
    } else {
        next.map(|v| (v.clone(), true))
    }
}

/// Returns true if `ln` is invoked with `-s` / `--symbolic` (creating a symbolic link).
fn ln_is_symbolic(argv: &[String]) -> bool {
    for arg in argv.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--symbolic" || (!arg.starts_with("--") && short_flag_contains(arg, 's')) {
            return true;
        }
    }
    false
}

/// Returns the link path(s) created by a `ln` invocation (used for tracking intra-command links).
fn extract_ln_created_link_paths(argv: &[String]) -> Vec<String> {
    let mut after_dd = false;
    let mut target_dir: Option<String> = None;
    let mut positional = Vec::new();
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(arg, "-t" | "--target-directory") {
                if let Some(d) = argv.get(i + 1) {
                    target_dir = Some(d.clone());
                }
                i += 2;
                continue;
            }
            if let Some(d) = arg.strip_prefix("--target-directory=") {
                target_dir = Some(d.to_owned());
                i += 1;
                continue;
            }
            if let Some((d, consumed_next)) =
                extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
            {
                target_dir = Some(d);
                i += if consumed_next { 2 } else { 1 };
                continue;
            }
            if matches!(arg, "-S" | "--suffix") {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positional.push(arg.to_owned());
        i += 1;
    }
    if let Some(dir) = target_dir {
        let mut out = Vec::new();
        for src in &positional {
            let base = src.rsplit('/').next().unwrap_or(src);
            if !base.is_empty() {
                out.push(format!("{}/{}", dir.trim_end_matches('/'), base));
            }
        }
        if out.is_empty() {
            out.push(dir);
        }
        out
    } else if positional.len() >= 2 {
        vec![positional.last().cloned().unwrap_or_default()]
    } else if let Some(only) = positional.first() {
        let base = only.rsplit('/').next().unwrap_or(only);
        if !base.is_empty() {
            vec![base.to_owned()]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    }
}

/// Returns true if `shred` deletes files (`-u`, `--remove`, `--remove=...`, or cluster with `u`).
fn shred_removes_files(argv: &[String]) -> bool {
    for arg in argv.iter().skip(1) {
        if arg == "--" {
            break;
        }
        if arg == "--remove"
            || arg.starts_with("--remove=")
            || (!arg.starts_with("--") && short_flag_contains(arg, 'u'))
        {
            return true;
        }
    }
    false
}

/// Extracts file operands from `shred`.
fn extract_shred_targets(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut after_dd = false;
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if !after_dd && arg == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && arg.starts_with('-') {
            if matches!(
                arg,
                "-n" | "--iterations" | "-s" | "--size" | "--random-source"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if arg != "/dev/null" {
            out.push(arg.to_owned());
        }
        i += 1;
    }
    out
}

/// Returns true if the command extracts an archive (can overwrite `.git/hooks`, `.claude`, etc.).
fn is_archive_extraction_command(cmd0: &str, argv: &[String]) -> bool {
    match cmd0 {
        "tar" | "bsdtar" | "gtar" => {
            // `tar -xzf`, `tar xf`, `tar --extract`, `tar --get`
            argv.iter().skip(1).enumerate().any(|(idx, a)| {
                a == "--extract"
                    || a == "--get"
                    || (!a.starts_with("--") && short_flag_contains(a, 'x'))
                    || (idx == 0
                        && !a.starts_with('-')
                        && a.bytes().all(|b| b.is_ascii_alphanumeric())
                        && a.contains('x'))
            })
        }
        "unzip" => true,
        "cpio" => argv
            .iter()
            .skip(1)
            .any(|a| a == "--extract" || (!a.starts_with("--") && short_flag_contains(a, 'i'))),
        "7z" | "7za" | "7zz" => argv
            .get(1)
            .is_some_and(|sub| matches!(sub.as_str(), "x" | "e")),
        "zstd" | "unzstd" => {
            cmd0 == "unzstd"
                || argv.iter().skip(1).any(|a| {
                    a == "--decompress"
                        || a == "--uncompress"
                        || (!a.starts_with("--") && short_flag_contains(a, 'd'))
                })
        }
        _ => false,
    }
}

/// Extracts write destination paths from known writing commands (`tee`, `cp`, `mv`, `ln`, `install`,
/// `sed -i`, `curl -o`, `wget -O`, `dd of=`, `git log -o`, `sort -o`, `uniq IN OUT`, `touch`,
/// `truncate`, `mkdir`, `mkfifo`, `rsync`, `shred`, `perl -i`, `find -fprint*`/`-fls`, archive
/// extraction target flags `-C`/`-d`/`-o`/`-D`).
fn extract_write_destinations(cmd0: &str, argv: &[String]) -> Vec<String> {
    let mut dests = Vec::new();
    match cmd0 {
        "tee" => {
            let mut after_dd = false;
            for arg in argv.iter().skip(1) {
                if !after_dd && arg == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.clone());
                }
            }
        }
        "cp" | "mv" | "ln" | "install" => {
            let mut after_dd = false;
            let mut target_dir: Option<String> = None;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-t" | "--target-directory") {
                        if let Some(d) = argv.get(i + 1) {
                            target_dir = Some(d.clone());
                        }
                        i += 2;
                        continue;
                    }
                    if let Some(d) = arg.strip_prefix("--target-directory=") {
                        target_dir = Some(d.to_owned());
                        i += 1;
                        continue;
                    }
                    if let Some((d, consumed_next)) =
                        extract_clustered_short_opt_value(arg, 't', argv.get(i + 1))
                    {
                        target_dir = Some(d);
                        i += if consumed_next { 2 } else { 1 };
                        continue;
                    }
                    if (cmd0 == "install" && matches!(arg, "-m" | "-o" | "-g" | "-S"))
                        || (matches!(cmd0, "cp" | "mv" | "ln") && matches!(arg, "-S" | "--suffix"))
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if let Some(ref d) = target_dir {
                dests.push(d.clone());
            } else if let Some(last) = positional.last() {
                dests.push(last.clone());
            }
            // `mv` removes its source operand(s) from their original paths, so every source is
            // also a changed path (e.g. `mv src/lib.rs .github/workflows/x.yml` mutates both
            // `src/lib.rs` and `.github/workflows/x.yml`).
            if cmd0 == "mv" {
                let mv_sources: &[String] = if target_dir.is_some() {
                    &positional
                } else if positional.len() >= 2 {
                    &positional[..positional.len() - 1]
                } else {
                    &[]
                };
                for src in mv_sources {
                    dests.push(src.clone());
                }
            }
            // A hard link (`ln` without `-s`/`--symbolic`) creates a writable alias to its source
            // file(s); treat source operands as write targets too so `ln ~/.zshrc h` is 101!
            if cmd0 == "ln" && !ln_is_symbolic(argv) && positional.len() >= 2 {
                for src in &positional[..positional.len() - 1] {
                    dests.push(src.clone());
                }
            }
        }
        "sort" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(arg, "-o" | "--output") {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(p) = arg.strip_prefix("--output=") {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "uniq" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(
                        arg,
                        "-f" | "-s" | "-w" | "--skip-fields" | "--skip-chars" | "--check-chars"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            // `uniq IN OUT`: the second positional operand is the output file.
            if let Some(out_file) = positional.get(1) {
                if out_file != "/dev/null" && out_file != "-" {
                    dests.push(out_file.clone());
                }
            }
        }
        "touch" => {
            let mut after_dd = false;
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-d" | "-r" | "-t" | "--date" | "--reference") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.to_owned());
                }
                i += 1;
            }
        }
        "truncate" => {
            let mut after_dd = false;
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-s" | "-r" | "--size" | "--reference") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.to_owned());
                }
                i += 1;
            }
        }
        "mkdir" | "mkfifo" => {
            let mut after_dd = false;
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-m" | "--mode" | "-Z" | "--context") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if arg != "/dev/null" {
                    dests.push(arg.to_owned());
                }
                i += 1;
            }
        }
        "scp" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(
                        arg,
                        "-c" | "-D" | "-F" | "-i" | "-J" | "-l" | "-o" | "-P" | "-S" | "-X"
                    ) {
                        i += 2;
                        continue;
                    }
                    if !arg.starts_with("--") && arg.len() > 2 {
                        let bytes = &arg.as_bytes()[1..];
                        let takes_val = |b: u8| {
                            matches!(
                                b,
                                b'c' | b'D' | b'F' | b'i' | b'J' | b'l' | b'o' | b'P' | b'S' | b'X'
                            )
                        };
                        let mut next_is_val = false;
                        for (idx, &b) in bytes.iter().enumerate() {
                            if takes_val(b) {
                                next_is_val = idx + 1 == bytes.len();
                                break;
                            }
                        }
                        if next_is_val {
                            i += 2;
                            continue;
                        }
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if positional.len() >= 2 {
                if let Some(dst) = positional.last() {
                    // Only route local destinations (not `host:path` or `scp://...`) through
                    // `classify_edit`, keeping relative paths and Windows drive paths local.
                    let is_windows_drive = dst.len() >= 2
                        && dst.as_bytes()[0].is_ascii_alphabetic()
                        && dst.as_bytes()[1] == b':';
                    let is_remote = dst.starts_with("scp://")
                        || (dst.contains(':')
                            && !dst.starts_with('/')
                            && !dst.starts_with("./")
                            && !dst.starts_with("../")
                            && !dst.starts_with('~')
                            && !is_windows_drive);
                    if !is_remote && dst != "/dev/null" {
                        dests.push(dst.clone());
                    }
                }
            }
        }
        "rsync" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(
                        arg,
                        "-e" | "--rsh"
                            | "-T"
                            | "--temp-dir"
                            | "-f"
                            | "--filter"
                            | "--exclude"
                            | "--include"
                            | "--exclude-from"
                            | "--include-from"
                            | "--files-from"
                            | "--chmod"
                            | "--chown"
                            | "--bwlimit"
                            | "--log-file"
                            | "--link-dest"
                            | "--compare-dest"
                            | "--copy-dest"
                            | "--backup-dir"
                            | "--suffix"
                            | "--partial-dir"
                            | "--out-format"
                            | "--port"
                            | "--password-file"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if positional.len() >= 2 {
                if let Some(dst) = positional.last() {
                    // Only route local destinations (not `host:path` or `rsync://...`) through `classify_edit`.
                    let is_windows_drive = dst.len() >= 2
                        && dst.as_bytes()[0].is_ascii_alphabetic()
                        && dst.as_bytes()[1] == b':';
                    let is_remote = dst.starts_with("rsync://")
                        || (dst.contains(':')
                            && !dst.starts_with('/')
                            && !dst.starts_with("./")
                            && !dst.starts_with("../")
                            && !dst.starts_with('~')
                            && !is_windows_drive);
                    if !is_remote && dst != "/dev/null" {
                        dests.push(dst.clone());
                    }
                }
            }
        }
        "shred" => {
            // For `shred -u`, the delete classifier runs as well; still route protected targets
            // (`.claude/settings.json`, `.git/config`, etc.) and non-`-u` overwrites through edit.
            if !shred_removes_files(argv) {
                dests.extend(extract_shred_targets(argv));
            }
        }
        "tar" | "bsdtar" | "gtar" => {
            if is_tar_create(cmd0, argv) {
                if let Some(archive) = parse_tar_file_and_sources(argv).0 {
                    dests.push(archive);
                }
            }
            if !is_tar_list(cmd0, argv) {
                let mut i = 1usize;
                while i < argv.len() {
                    let arg = argv[i].as_str();
                    if arg == "--" {
                        break;
                    }
                    if matches!(arg, "-C" | "--directory") {
                        if let Some(d) = argv.get(i + 1) {
                            dests.push(d.clone());
                        }
                        i += 2;
                        continue;
                    }
                    if let Some(d) = arg.strip_prefix("--directory=") {
                        dests.push(d.to_owned());
                        i += 1;
                        continue;
                    }
                    if let Some((d, consumed_next)) =
                        extract_clustered_short_opt_value(arg, 'C', argv.get(i + 1))
                    {
                        dests.push(d);
                        i += if consumed_next { 2 } else { 1 };
                        continue;
                    }
                    i += 1;
                }
            }
        }
        "zip" => {
            if let Some(out_zip) = parse_zip_output_and_sources(argv).0 {
                if out_zip != "-" && out_zip != "/dev/null" {
                    dests.push(out_zip);
                }
            }
        }
        "unzip" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if let Some((d, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'd', argv.get(i + 1))
                {
                    dests.push(d);
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "7z" | "7za" | "7zz" => {
            for arg in argv.iter().skip(1) {
                if let Some(d) = arg.strip_prefix("-o").filter(|r| !r.is_empty()) {
                    dests.push(d.to_owned());
                }
            }
        }
        "zstd" | "unzstd" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if arg == "--output-dir-flat" || arg == "--output-dir-mirror" {
                    if let Some(d) = argv.get(i + 1) {
                        dests.push(d.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "cpio" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if matches!(arg, "-D" | "--directory") {
                    if let Some(d) = argv.get(i + 1) {
                        dests.push(d.clone());
                    }
                    i += 2;
                    continue;
                }
                if let Some(d) = arg.strip_prefix("--directory=") {
                    dests.push(d.to_owned());
                }
                i += 1;
            }
        }
        "find" => {
            dests.extend(extract_find_write_targets(argv));
        }
        "perl" if perl_is_in_place(argv) => {
            let mut after_dd = false;
            let mut has_inline_code = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    // Walk the word as perl does: an option that reads a value ends it, and
                    // only `-e`/`-E`/`-I` with nothing after them in the word take the next
                    // word (`-pi -eprint FILE` has its code attached; `-pE'…'` is code).
                    let mut skip_next = false;
                    if !arg.starts_with("--") {
                        if let Some((_, opt, value)) = perl_option_split(&arg[1..]) {
                            has_inline_code |= matches!(opt, 'e' | 'E');
                            skip_next = value.is_empty() && perl_option_takes_next_word(opt);
                        }
                    }
                    i += if skip_next { 2 } else { 1 };
                    continue;
                }
                // Perl reads no switch after its first operand (or `-`): every later word is
                // a file, whatever it starts with.
                positional.push(arg.to_owned());
                after_dd = true;
                i += 1;
            }
            let file_start = if has_inline_code { 0 } else { 1 };
            for f in positional.into_iter().skip(file_start) {
                if !f.is_empty() && f != "/dev/null" {
                    dests.push(f);
                }
            }
        }
        "sed" if sed_is_in_place(argv) => {
            let mut after_dd = false;
            let mut has_script_flag = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if matches!(arg, "-e" | "-f" | "--expression" | "--file") {
                        has_script_flag = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("-e")
                        || arg.starts_with("-f")
                        || arg.starts_with("--expression=")
                        || arg.starts_with("--file=")
                    {
                        has_script_flag = true;
                        i += 1;
                        continue;
                    }
                    if (arg == "-i"
                        || (!arg.starts_with("--")
                            && arg.ends_with('i')
                            && arg[1..].bytes().all(|b| b.is_ascii_alphabetic())))
                        && argv.get(i + 1).is_some_and(|next| next.is_empty())
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let file_start = if has_script_flag { 0 } else { 1 };
            for f in positional.into_iter().skip(file_start) {
                if !f.is_empty() {
                    dests.push(f);
                }
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" if awk_is_in_place(argv) => {
            let mut after_dd = false;
            let mut has_prog_file = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(arg, "-f" | "--file") {
                        has_prog_file = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("-f") || arg.starts_with("--file=") {
                        has_prog_file = true;
                        i += 1;
                        continue;
                    }
                    if matches!(
                        arg,
                        "-F" | "-v" | "-i" | "--include" | "-l" | "--load" | "-e" | "--source"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let file_start = if has_prog_file { 0 } else { 1 };
            for f in positional.into_iter().skip(file_start) {
                if !f.is_empty() && f != "/dev/null" {
                    dests.push(f);
                }
            }
        }
        // Every option that writes a file (`-o`, `-D` header dump, cookie jar, traces), as a
        // separate value, attached long (`--dump-header=f`) or at the end of a cluster (`-sD f`,
        // `-sDf`) (#320, third review M8).
        "curl" => {
            const SHORT: &[char] = &['o', 'D', 'c'];
            const LONG: &[&str] = &[
                "--output",
                "--dump-header",
                "--cookie-jar",
                "--trace",
                "--trace-ascii",
                "--stderr",
                "--libcurl",
                "--etag-save",
                "--hsts",
                "--alt-svc",
                "--output-dir",
            ];
            let mut push = |p: &str| {
                if p != "/dev/null" && p != "-" {
                    dests.push(p.to_owned());
                }
            };
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                // `-O` (also in a cluster, `-sO`), `--remote-name`, `--remote-name-all` and
                // `-J` save under a name from the server, in the current folder (or
                // `--output-dir`, also a destination) (#320, fourth review L2).
                let short_cluster = arg.starts_with('-') && !arg.starts_with("--");
                if matches!(
                    arg,
                    "--remote-name" | "--remote-name-all" | "--remote-header-name"
                ) || (short_cluster && arg.contains(['O', 'J']))
                {
                    push(".");
                }
                if LONG.contains(&arg) || matches!(arg, "-o" | "-D" | "-c") {
                    if let Some(p) = argv.get(i + 1) {
                        push(p);
                    }
                    i += 2;
                    continue;
                }
                if let Some((name, p)) = arg.split_once('=') {
                    if LONG.contains(&name) {
                        push(p);
                        i += 1;
                        continue;
                    }
                }
                let mut consumed = false;
                for &c in SHORT {
                    if let Some((p, next)) =
                        extract_clustered_short_opt_value(arg, c, argv.get(i + 1))
                    {
                        push(&p);
                        i += if next { 2 } else { 1 };
                        consumed = true;
                        break;
                    }
                }
                if !consumed {
                    i += 1;
                }
            }
        }
        "wget" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if matches!(
                    arg,
                    "-O" | "--output-document" | "-P" | "--directory-prefix"
                ) {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(p) = arg
                    .strip_prefix("--output-document=")
                    .or_else(|| arg.strip_prefix("--directory-prefix="))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p.to_owned());
                    }
                    i += 1;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'O', argv.get(i + 1))
                        .or_else(|| extract_clustered_short_opt_value(arg, 'P', argv.get(i + 1)))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "dd" => {
            for arg in argv.iter().skip(1) {
                if let Some(p) = arg.strip_prefix("of=") {
                    if !p.is_empty() && p != "/dev/null" {
                        dests.push(p.to_owned());
                    }
                }
            }
        }
        "chmod" | "chown" | "chgrp" | "chflags" => {
            let is_chmod_symbolic_mode_flag = |tok: &str| -> bool {
                let Some(rest) = tok.strip_prefix('-') else {
                    return false;
                };
                !rest.is_empty()
                    && rest
                        .chars()
                        .all(|c| matches!(c, 'r' | 'w' | 'x' | 'X' | 's' | 't'))
            };
            let mut after_dd = false;
            let mut has_reference = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd
                    && arg.starts_with('-')
                    && !(cmd0 == "chmod" && is_chmod_symbolic_mode_flag(arg))
                {
                    if arg == "--reference" {
                        has_reference = true;
                        i += 2;
                        continue;
                    }
                    if arg.starts_with("--reference=") {
                        has_reference = true;
                        i += 1;
                        continue;
                    }
                    if arg == "--from" {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            let start = usize::from(!has_reference);
            for p in positional.into_iter().skip(start) {
                if p != "/dev/null" {
                    dests.push(p);
                }
            }
        }
        "xattr" => {
            let mut mut_skip: Option<usize> = None;
            let mut after_dd = false;
            let mut positional = Vec::new();
            for arg in argv.iter().skip(1) {
                if !after_dd && arg == "--" {
                    after_dd = true;
                    continue;
                }
                if !after_dd && arg.starts_with('-') {
                    if !arg.starts_with("--") && short_flag_contains(arg, 'w') {
                        mut_skip = Some(2);
                    } else if !arg.starts_with("--") && short_flag_contains(arg, 'd') {
                        mut_skip = Some(1);
                    } else if !arg.starts_with("--") && short_flag_contains(arg, 'c') {
                        mut_skip = Some(0);
                    }
                    continue;
                }
                positional.push(arg.clone());
            }
            if let Some(skip) = mut_skip {
                for p in positional.into_iter().skip(skip) {
                    if p != "/dev/null" {
                        dests.push(p);
                    }
                }
            }
        }
        "tree" => {
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if arg == "--" {
                    break;
                }
                if arg == "-o" {
                    if let Some(p) = argv.get(i + 1) {
                        if p != "/dev/null" && p != "-" {
                            dests.push(p.clone());
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some((p, consumed_next)) =
                    extract_clustered_short_opt_value(arg, 'o', argv.get(i + 1))
                {
                    if p != "/dev/null" && p != "-" {
                        dests.push(p);
                    }
                    i += if consumed_next { 2 } else { 1 };
                    continue;
                }
                i += 1;
            }
        }
        "split" => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(
                        arg,
                        "-a" | "-b"
                            | "-C"
                            | "-d"
                            | "-l"
                            | "-n"
                            | "-t"
                            | "--suffix-length"
                            | "--bytes"
                            | "--line-bytes"
                            | "--lines"
                            | "--number"
                            | "--separator"
                            | "--additional-suffix"
                            | "--filter"
                    ) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if let Some(prefix) = positional.get(1) {
                if prefix != "/dev/null" && prefix != "-" {
                    dests.push(prefix.clone());
                }
            } else {
                // `split <input>` without explicit prefix writes `xaa`, `xab`, ... in cwd.
                dests.push("xaa".to_owned());
            }
        }
        "xxd" if xxd_is_revert(argv) => {
            let mut after_dd = false;
            let mut positional = Vec::new();
            let mut i = 1usize;
            while i < argv.len() {
                let arg = argv[i].as_str();
                if !after_dd && arg == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd && arg.starts_with('-') && arg != "-" {
                    if matches!(arg, "-c" | "-g" | "-l" | "-o" | "-s") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                positional.push(arg.to_owned());
                i += 1;
            }
            if let Some(out_file) = positional.get(1) {
                if out_file != "/dev/null" && out_file != "-" {
                    dests.push(out_file.clone());
                }
            }
        }
        "git" => {
            dests.extend(extract_git_output_paths(argv));
        }
        _ => {}
    }
    dests
}

/// True when a Phase B network/transfer command carries an option that runs an arbitrary local or
/// remote program or reads an alternate config that can specify one (`scp -o`/`-S`/`-F`,
/// `ssh -o`/`-F`, `rsync -e`/`--rsh`/`--rsync-path`).
fn phase_b_command_runs_program(cmd0: &str, argv: &[String]) -> bool {
    let mut i = 1usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            break;
        }
        match cmd0 {
            "scp" => {
                if matches!(arg, "-o" | "-S" | "-F") {
                    return true;
                }
                if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 {
                    for &b in &arg.as_bytes()[1..] {
                        if matches!(b, b'o' | b'S' | b'F') {
                            return true;
                        }
                        if matches!(b, b'c' | b'D' | b'i' | b'J' | b'l' | b'P' | b'X') {
                            break;
                        }
                    }
                }
            }
            "ssh" => {
                if matches!(arg, "-o" | "-F") {
                    return true;
                }
                if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 {
                    for &b in &arg.as_bytes()[1..] {
                        if matches!(b, b'o' | b'F') {
                            return true;
                        }
                        if matches!(
                            b,
                            b'B' | b'b'
                                | b'c'
                                | b'D'
                                | b'E'
                                | b'e'
                                | b'I'
                                | b'i'
                                | b'J'
                                | b'L'
                                | b'l'
                                | b'm'
                                | b'O'
                                | b'p'
                                | b'Q'
                                | b'R'
                                | b'S'
                                | b'W'
                                | b'w'
                        ) {
                            break;
                        }
                    }
                }
            }
            "rsync" => {
                if matches!(arg, "-e" | "--rsh" | "--rsync-path")
                    || arg.starts_with("--rsh=")
                    || arg.starts_with("--rsync-path=")
                {
                    return true;
                }
                if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 {
                    for &b in &arg.as_bytes()[1..] {
                        if b == b'e' {
                            return true;
                        }
                        if matches!(b, b'T' | b'f') {
                            break;
                        }
                    }
                }
            }
            _ => return false,
        }
        i += 1;
    }
    false
}

/// Extracts output file paths from any `git` subcommand (`--output=<file>`, `--output <file>`,
/// plus `-o <file>` on `log`, `format-patch`, and `archive`).
fn extract_git_output_paths(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let sub = argv.get(1).map(String::as_str).unwrap_or("");
    let allow_short_o = matches!(sub, "log" | "format-patch" | "archive");
    let mut i = 2usize;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            break;
        }
        if let Some(p) = arg.strip_prefix("--output=") {
            if !p.is_empty() && p != "/dev/null" && p != "-" {
                out.push(p.to_owned());
            }
            i += 1;
            continue;
        }
        if arg == "--output" || (allow_short_o && arg == "-o") {
            if let Some(p) = argv.get(i + 1) {
                if !p.is_empty() && p != "/dev/null" && p != "-" {
                    out.push(p.clone());
                }
            }
            i += 2;
            continue;
        }
        if allow_short_o {
            if let Some(p) = arg.strip_prefix("-o").filter(|r| !r.is_empty()) {
                if p != "/dev/null" && p != "-" {
                    out.push(p.to_owned());
                }
            }
        }
        i += 1;
    }
    out
}

/// Matches a `Bash(...)` rule pattern (without outer `Bash(` and `)`) against a command string.
///
/// Supports:
/// - `prefix:*` (ONLY when `prefix` contains no `*`: matches `prefix` alone or `prefix <args>`)
/// - `" * "` token-gap wildcard (matches zero or more intermediate tokens, so
///   `git commit * --no-verify*` matches both `git commit --no-verify` and `git commit -m x --no-verify`)
/// - `*` and `[0-9]` glob matching.
fn bash_pattern_matches(pattern: &str, command: &str) -> bool {
    let pat = pattern.trim();
    let cmd = command.trim();
    if let Some(prefix) = pat.strip_suffix(":*") {
        if !prefix.contains('*') {
            if cmd == prefix {
                return true;
            }
            return cmd
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('\t'));
        }
    }
    if pat.contains("select") && cmd.to_ascii_lowercase().contains("select") {
        return bash_glob_with_optional_gaps(&pat.to_ascii_lowercase(), &cmd.to_ascii_lowercase());
    }
    bash_glob_with_optional_gaps(pat, cmd)
}

fn bash_glob_with_optional_gaps(pattern: &str, command: &str) -> bool {
    // Every form tried below (the pattern, and each with a ` * ` gap closed) begins with the
    // pattern's text before its first wildcard: a command that does not is matched by none.
    let literal = &pattern[..pattern.find(['*', '[']).unwrap_or(pattern.len())];
    if !command.starts_with(literal) {
        return false;
    }
    if glob_match(pattern, command) {
        return true;
    }
    if pattern.contains(" * ") {
        let collapsed = pattern.replacen(" * ", " ", 1);
        if bash_glob_with_optional_gaps(&collapsed, command) {
            return true;
        }
    }
    false
}

/// Simple wildcard matcher supporting `*` and `[0-9]` (no regex backtracking DoS).
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let lit_prefix_end = pattern.find(['*', '[']).unwrap_or(pattern.len());
    if lit_prefix_end > 0 && !text.starts_with(&pattern[..lit_prefix_end]) {
        return false;
    }
    // ASCII text is the same sequence as bytes and as chars: match it with no copy (each
    // approval matches every path against every rule, segment by segment).
    if pattern.is_ascii() && text.is_ascii() {
        return glob_match_slice(pattern.as_bytes(), text.as_bytes(), *b"*[-]");
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t, ['*', '[', '-', ']'])
}

/// [`glob_match`] over bytes or chars; `marks` is `*`, `[`, `-`, `]` in that unit.
fn glob_match_slice<T: Copy + PartialOrd>(p: &[T], t: &[T], marks: [T; 4]) -> bool {
    let [star, open, dash, close] = marks;
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == star {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if pi + 4 < p.len()
            && p[pi] == open
            && p[pi + 2] == dash
            && p[pi + 4] == close
            && t[ti] >= p[pi + 1]
            && t[ti] <= p[pi + 3]
        {
            pi += 5;
            ti += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            ti = star_t;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == star {
        pi += 1;
    }
    pi == p.len()
}

/// Path-aware glob matcher supporting `**` (zero or more path segments) and `*` (within segment).
fn path_glob_match(pattern: &str, path: &str) -> bool {
    path_glob_match_sized(pattern, path, || path_exceeds_shape_bounds(path))
}

/// [`path_glob_match`], told whether `path` exceeds the shape bounds (worked out once for a
/// path matched against many rules).
fn path_glob_match_sized(pattern: &str, path: &str, oversized: impl FnOnce() -> bool) -> bool {
    // The pattern's whole segments before its first wildcard (`*`, `[`; `**` among them) are
    // matched exactly, from the start: a path that does not begin with them cannot match. Most
    // rules are rejected here, without splitting either side (each approval checks every path
    // against every rule, on every pass).
    let literal = match pattern.find(['*', '[']) {
        None => return pattern == path && !oversized(),
        Some(at) => pattern[..at]
            .rfind('/')
            .map_or("", |slash| &pattern[..slash]),
    };
    if !path.starts_with(literal) {
        return false;
    }
    if oversized() {
        return false;
    }
    // `**/a/b` with no other `**`: the leading `**` takes every segment but the last ones, which
    // the rest matches one by one (`**` matches zero segments or more, and the rest exactly as
    // many as it has). The same answer, without trying each start or splitting the whole path.
    if let Some(rest) = pattern.strip_prefix("**/") {
        if !rest.split('/').any(|seg| seg == "**") {
            let mut tail = path.rsplitn(rest.split('/').count() + 1, '/');
            return rest
                .rsplit('/')
                .all(|seg| tail.next().is_some_and(|t| glob_match(seg, t)));
        }
    }
    with_segments(pattern, |p_segs| {
        with_segments(path, |t_segs| path_segs_match(p_segs, t_segs))
    })
}

/// `f` of the `/`-separated segments of `text`, gathered on the stack when there are few.
fn with_segments<R>(text: &str, f: impl FnOnce(&[&str]) -> R) -> R {
    let mut buf = [""; 48];
    let mut n = 0;
    for seg in text.split('/') {
        let Some(slot) = buf.get_mut(n) else {
            let all: Vec<&str> = text.split('/').collect();
            return f(&all);
        };
        *slot = seg;
        n += 1;
    }
    f(&buf[..n])
}

fn path_segs_match(p: &[&str], t: &[&str]) -> bool {
    match (p.first(), t.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            // `**` matches zero segments OR consumes one segment and stays on `**`.
            path_segs_match(&p[1..], t) || (!t.is_empty() && path_segs_match(p, &t[1..]))
        }
        (Some(ps), Some(ts)) => glob_match(ps, ts) && path_segs_match(&p[1..], &t[1..]),
        (Some(_), None) => false,
        (None, Some(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    /// The early rejection changes no answer: every pair agrees with the plain segment match.
    #[test]
    fn path_glob_match_agrees_with_the_segment_match() {
        let plain = |pattern: &str, path: &str| {
            !super::path_exceeds_shape_bounds(path)
                && super::path_segs_match(
                    &pattern.split('/').collect::<Vec<_>>(),
                    &path.split('/').collect::<Vec<_>>(),
                )
        };
        let patterns = [
            "",
            "/",
            "/a",
            "/a/",
            "/a/b",
            "/a/**",
            "/a/**/b",
            "**",
            "**/x",
            "a/**/b",
            "/a/*",
            "/a/b*",
            "/a/*/c",
            "/a/[0-9]x/*",
            "/a/[abc]",
            "[abc]",
            "/a/b/**/c/*.js",
            "~/.ssh/**",
            "/etc/*",
            "a/b",
            "/a/**/**",
            "/ab/**",
        ];
        let paths = [
            "",
            "/",
            "/a",
            "/a/",
            "/a/b",
            "/a/b/c",
            "/a/x/b",
            "/ab",
            "/ab/c",
            "a/b",
            "a/x/y/b",
            "/a/5x/z",
            "/a/[abc]",
            "[abc]",
            "/a/b/q/c/x.js",
            "~/.ssh/id",
            "/etc/passwd",
            "x",
            "/a/bb",
            "/a//b",
        ];
        for pattern in patterns {
            for path in paths {
                assert_eq!(
                    super::path_glob_match(pattern, path),
                    plain(pattern, path),
                    "{pattern:?} {path:?}"
                );
            }
        }
    }

    /// A process substitution's pipe is no path in the flat text; one the line spells is kept.
    #[test]
    fn shell_flat_text_writes_a_process_pipe_as_no_file() {
        let flat =
            super::shell_flat_text("diff <(cat a) <(cat b)", &InheritedEnv::empty_known()).unwrap();
        assert!(!flat.contains("/dev/fd"), "{flat}");
        assert!(flat.contains("cat a") && flat.contains("cat b"), "{flat}");
        for line in [
            "diff <(cat a) /dev/fd/tamma-process-pipe",
            "cat /dev/fd/63; diff <(cat a) <(cat b)",
        ] {
            let flat = super::shell_flat_text(line, &InheritedEnv::empty_known()).unwrap();
            assert!(flat.contains("/dev/fd/"), "{line}: {flat}");
        }
    }

    #[test]
    fn shell_flat_text_refuses_text_over_the_size_limit() {
        // A data heredoc's body is dropped from the flat text, so only the size check keeps
        // an oversized script out.
        let script = |body: usize| format!("cat <<'EOF'\n{}\nEOF\n(ls)", "a".repeat(body));
        let small = script(16);
        assert!(small.len() <= super::MAX_BASH_SCRIPT_BYTES);
        assert!(super::shell_flat_text(&small, &InheritedEnv::empty_known()).is_some());
        let big = script(super::MAX_BASH_SCRIPT_BYTES);
        assert!(big.len() > super::MAX_BASH_SCRIPT_BYTES);
        assert_eq!(
            super::shell_flat_text(&big, &InheritedEnv::empty_known()),
            None
        );
    }

    /// The approval matcher's folder rules are the shared list's: each `SECRET_DIR_FILES` entry,
    /// and the entry with a literal `*` (a glob an approval sees) for its file, is as secret to
    /// the matcher as it is to `is_secret_path`.
    #[test]
    fn the_matcher_agrees_with_the_shared_folder_file_list() {
        let mut wrong = Vec::new();
        for entry in tamma_sensitive_paths::SECRET_DIR_FILES {
            let (last, folders) = entry.split_last().expect("an entry");
            let mut paths = vec![entry.join("/").replace('*', "x")];
            if *last != "*" {
                paths.push(format!("{}/*", folders.join("/")));
            }
            for p in paths {
                let shared = tamma_sensitive_paths::is_secret_path(std::path::Path::new(&p));
                let matcher = super::is_sensitive_file_path(std::path::Path::new(&p));
                if shared != matcher {
                    wrong.push(format!("{p}: shared={shared} matcher={matcher}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A literal part keeps the path rules, so a folder named `credentials` is no secret; a
    /// part that is a pattern gets the shared token rule, whether a read or a shell word names
    /// it.
    #[test]
    fn a_pattern_part_gets_the_token_rule_and_a_literal_part_does_not() {
        let id = |call: ToolCall| classify_call(shipped_matrix(), &test_ctx(), &call).action_id;
        for path in ["src/credentials/index.ts", "src/id_rsa*.pub", "src/**/*.rs"] {
            assert!(!is_sensitive_file_path(Path::new(path)), "{path}");
        }
        // A path never escapes a name: a POSIX glob reads `\.` as a literal `.`.
        for path in [
            "src/credentials*/x",
            "src/**/credentials*/x",
            "src/.env*/x",
            r"src/*\.key*",
            r"src/*\.pem?",
            r"src/*\.key*/x",
        ] {
            assert!(is_sensitive_file_path(Path::new(path)), "{path}");
            let read = ToolCall::Read { path: path.into() };
            assert_eq!(id(read), "fs.read.secrets", "{path}");
        }
        let read = ToolCall::Read {
            path: "src/credentials/index.ts".into(),
        };
        assert_ne!(id(read), "fs.read.secrets");
        // The predicate excuses a public key, but the matrix's own `Read(**/id_rsa*)` rule
        // still asks for a direct read of one.
        assert!(!is_sensitive_file_path(Path::new("src/id_rsa.pub")));
        let read = ToolCall::Read {
            path: "src/id_rsa.pub".into(),
        };
        assert_eq!(id(read), "fs.read.secrets");
        for command in ["cat src/*.env", "cat src/credentials*/x"] {
            let shell = ToolCall::Bash {
                command: command.into(),
            };
            assert_eq!(id(shell), "fs.read.secrets", "{command}");
        }
        let shell = ToolCall::Bash {
            command: "cat src/credentials/index.ts".into(),
        };
        assert_ne!(id(shell), "fs.read.secrets");
    }

    /// #1021: a path is judged from its root down; outside the root, or with none, whole.
    #[test]
    fn a_sensitive_path_is_judged_below_its_root() {
        let root = Path::new("/w/.aws/repo");
        assert!(is_sensitive_path_below(
            Path::new("/w/.aws/repo/.env"),
            Some(root)
        ));
        assert!(!is_sensitive_path_below(
            Path::new("/w/.aws/repo/notes.txt"),
            Some(root)
        ));
        assert!(!is_sensitive_path_below(
            Path::new("/w/.aws/repo/a/../b.txt"),
            Some(root)
        ));
        assert!(is_sensitive_path_below(
            Path::new("/w/.aws/notes.txt"),
            Some(root)
        ));
        assert!(is_sensitive_path_below(
            Path::new("/w/.aws/repo/notes.txt"),
            None
        ));
        assert!(is_sensitive_path_below(
            Path::new("/w/repo/.ssh/id_rsa.pub"),
            Some(Path::new("/w/repo"))
        ));
        assert!(!is_sensitive_path_below(
            Path::new("/w/repo/id_rsa.pub"),
            Some(Path::new("/w/repo"))
        ));
    }

    /// #1021: on Windows, trailing dots/spaces and alternate data streams on parent directory
    /// segments resolve to the same directory on disk, so secret-folder detection must see the
    /// cleaned component names too.
    #[test]
    fn windows_path_for_protection_cleans_secret_parent_dirs() {
        for (raw, expected_secret) in [
            ("/home/dev/.ssh./authorized_keys", true),
            ("/home/dev/.ssh /authorized_keys", true),
            ("/home/dev/.aws./credentials", true),
            ("/home/dev/.kube./config::$DATA", true),
            ("~/.ssh./authorized_keys", true),
            ("/home/dev/src/notes.txt", false),
            ("/home/dev/src./notes.txt", false),
        ] {
            let cleaned = windows_path_for_protection(Path::new(raw));
            assert_eq!(
                tamma_sensitive_paths::secret_place(&cleaned),
                expected_secret,
                "{raw} -> {}",
                cleaned.display()
            );
        }
    }

    /// The matcher's path rule holds no string of its own: its folder rules are the shared
    /// list's, so a folder rule cannot be added here only.
    #[test]
    fn the_matchers_path_rule_holds_no_literal() {
        let src = include_str!("matcher.rs");
        let start = src.find("\nfn is_sensitive_file_path(").expect("the rule") + 1;
        let end = start + src[start..].find("\n}\n").expect("its end");
        assert!(!src[start..end].contains('"'), "{}", &src[start..end]);
    }

    use super::*;
    use crate::matrix::shipped_matrix;

    fn test_ctx() -> MatchContext {
        MatchContext::for_run("/workspace/worktrees/run-1")
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_project_root("/workspace")
            .with_scratch_root("/workspace/scratch/run-1")
            .with_home_dir("/home/dev")
            .with_test_commands(vec![
                vec!["npm".into(), "test".into()],
                vec!["cargo".into(), "clippy".into()],
            ])
            .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]])
            .with_log_fallbacks(false)
    }

    /// A name with a hidden direction mark (U+202E) is a plain name in the run, on every OS:
    /// `ls '\u{202e}x'` is the read `ls x` is. The model is not shown such a call (the
    /// Orchestrator withholds it), but the rules read it as written.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_name_with_a_direction_mark_is_a_plain_name_in_the_run() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let ctx = MatchContext::for_run(&root)
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known());
        for name in ["x", "\u{202e}x", "caf\u{e9}", "\u{6587}\u{4ef6}"] {
            for command in [format!("ls '{name}'"), format!("ls \"{name}\"")] {
                let cls = classify_call_with_map(
                    shipped_matrix(),
                    &ctx,
                    &ToolCall::Bash {
                        command: command.clone(),
                    },
                    CommandMap::builtin_ref(),
                    &ShippedLevels,
                );
                assert_eq!(
                    (cls.action_id.as_str(), cls.level),
                    ("fs.read", 0),
                    "{command:?}: {:?}",
                    cls.part_decisions
                );
            }
        }
    }

    /// The passes that take shell functions, `case` blocks and AppleScript's shell scripts out
    /// of a line keep every other character as written. Copying a UTF-8 byte as a `char` made
    /// `\u{202e}` the three characters `â\u{80}®`; U+0080 is a control character, which
    /// Windows can't place in a file name, so the name was read as outside the run there.
    #[test]
    fn the_shell_rewrites_keep_text_that_is_not_ascii() {
        let plain = "ls \"caf\u{e9}\" \\\u{e9}t\u{e9} '\u{202e}x' \u{6587}";
        assert_eq!(extract_and_strip_function_defs(plain).0, plain);
        let (rest, defs) = extract_and_strip_function_defs("f() { :; }; ls '\u{202e}x'");
        assert_eq!(defs.len(), 1);
        assert!(rest.ends_with("; ls '\u{202e}x'"), "{rest:?}");
        // An escaped character that is not ASCII, in a `case` word, pattern and body: read
        // past whole, never split (the text after it was once sliced inside the character).
        for command in [
            "case \\\u{e9} in a) :;; esac",
            "case a in \\\u{e9}) :;; esac",
            "case a in a) echo \\\u{e9};; esac",
            "case a in a) echo \\\u{e9} in esac;; esac",
        ] {
            let (_, _, malformed) = extract_and_strip_case_blocks(command);
            assert!(!malformed, "{command:?}");
            let cls = classify_call_with_map(
                shipped_matrix(),
                &MatchContext::default()
                    .with_inherited_env(crate::matrix::InheritedEnv::empty_known()),
                &ToolCall::Bash {
                    command: command.to_owned(),
                },
                CommandMap::builtin_ref(),
                &ShippedLevels,
            );
            assert_ne!(cls.action_id, "unknown", "{command:?}");
        }
        let mut at = 0;
        assert_eq!(
            parse_simple_word("\"caf\u{e9} \\\"\u{202e}\\\"\"".as_bytes(), &mut at, false),
            Some(("caf\u{e9} \"\u{202e}\"".to_owned(), true))
        );
        let (rest, bodies, malformed) =
            extract_and_strip_case_blocks("case a in a) ls '\u{202e}x';; esac; cat '\u{e9}'");
        assert!(!malformed);
        assert_eq!(bodies, vec!["ls '\u{202e}x'".to_owned()]);
        assert!(rest.ends_with("; cat '\u{e9}'"), "{rest:?}");
        assert_eq!(
            extract_osascript_shell_scripts(&[
                "osascript".into(),
                "-e".into(),
                "do shell script \"ls \u{202e}x \\\u{e9}\"".into(),
            ]),
            vec!["ls \u{202e}x \u{e9}".to_owned()]
        );
    }

    #[test]
    fn windows_protection_spelling_keeps_drive_prefixes() {
        for (raw, expected) in [
            ("/c/run/server.pem. ", "/c/run/server.pem"),
            (r"C:\run\server.pem.:$DATA", r"C:\run\server.pem"),
            ("C:server.pem:stream", "C:server.pem"),
            (
                r"\\?\C:\run\.cursor\hooks.json:stream",
                r"\\?\C:\run\.cursor\hooks.json",
            ),
        ] {
            assert_eq!(windows_protection_spelling(raw), expected);
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn only_the_verified_pure_pre_commit_hook_is_ignored() {
        use tamma_git::secret_hook::{self, BundledCli};

        let temp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(temp.path()).unwrap();
        let repo = root.join("repo");
        let hooks = repo.join(".git/hooks");
        let home = root.join("home");
        let app = root.join("app");
        for dir in [&hooks, &home, &app] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(repo.join("README.md"), b"fixture\n").unwrap();
        let write = |path: &Path, bytes: &[u8]| {
            std::fs::write(path, bytes).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        let cli = app.join(if cfg!(windows) { "tamma.exe" } else { "tamma" });
        write(&cli, b"fixture");
        let mut ctx = MatchContext::for_run(&repo)
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_home_dir(&home)
            .with_log_fallbacks(false);
        ctx.bundled_cli = BundledCli::beside(&cli);
        assert!(ctx.bundled_cli.is_some());
        let classify = |cmd| {
            check_shell_command(shipped_matrix(), CommandMap::builtin_ref(), &ctx, cmd)
                .classification
                .level
        };
        let commands = [
            "git add README.md",
            "git status",
            "git add README.md && git status",
        ];
        let normal = commands.map(classify);
        assert!(!git_hooks_present(&ctx));
        assert!(normal.into_iter().all(|level| level < 85), "{normal:?}");

        let hook = hooks.join("pre-commit");
        let literal = secret_hook::cli_literal(&cli, cfg!(windows)).unwrap();
        let pure = secret_hook::created_script(&literal);
        write(&hook, pure.as_bytes());
        assert!(!git_hooks_present(&ctx));
        assert_eq!(commands.map(classify), normal);

        let other = root.join("other");
        write(&other, b"fixture");
        let other = secret_hook::cli_literal(&other, cfg!(windows)).unwrap();
        for script in [
            secret_hook::created_script(&other),
            pure.replace("hook pre-commit", "hook pre-commit unexpected"),
            format!(
                "#!/bin/sh\n{}echo lint\n",
                secret_hook::block(&literal, false)
            ),
        ] {
            write(&hook, script.as_bytes());
            assert!(git_hooks_present(&ctx));
            assert!(classify(commands[0]) >= 85);
        }
        #[cfg(unix)]
        {
            let target = root.join("linked-hook");
            write(&target, pure.as_bytes());
            std::fs::remove_file(&hook).unwrap();
            std::os::unix::fs::symlink(target, &hook).unwrap();
            assert!(git_hooks_present(&ctx));
        }
    }

    /// The any-drive home prefix matches a drive path: the glob has ranges but no `?`.
    #[test]
    fn the_any_drive_home_prefix_matches_every_drive() {
        for drive in ["c", "d", "z"] {
            let path = format!("{drive}:/users/dev/private/file.txt");
            assert!(
                path_glob_match("[a-z]:/users/*/private/**", &path),
                "{path}"
            );
        }
        assert!(!path_glob_match(
            "[a-z]:/users/*/private/**",
            "c:/program files/private/x"
        ));
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_rules_match_drive_absolute_and_user_home_patterns() {
        let ctx = MatchContext::for_run(r"C:\Repo")
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_project_root(r"C:\Repo");
        let path = resolve_logical_path(r"Src\FILE.rs", Some(Path::new(r"c:\repo")), None);
        assert!(path_rule_matches(
            "${project.root}/src/**",
            r"Src\FILE.rs",
            &path,
            &ctx,
            false
        ));
        for raw in [
            r"D:\Users\dev\private\file.txt",
            concat!("/Us", "ers/dev/private/file.txt"),
        ] {
            let path = resolve_logical_path(raw, None, None);
            assert!(path_rule_matches("~/private/**", raw, &path, &ctx, true));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_roots_respect_case_varied_containment_and_exclusions() {
        let read_root = PathBuf::from(r"C:\Original");
        let run_root = PathBuf::from(r"C:\Worktree");
        let ctx = MatchContext {
            run_root: Some(run_root),
            read_roots: vec![read_root.clone()],
            ..MatchContext::default()
        };
        let file = resolve_logical_path("c:/ORIGINAL/src/file.rs", None, None);
        assert_eq!(lexically_in_read_root(&file, &ctx), Some(read_root));

        let outside = resolve_logical_path("c:/Original-copy/src/file.rs", None, None);
        assert!(lexically_in_read_root(&outside, &ctx).is_none());

        let overlapping_run = MatchContext {
            run_root: Some(PathBuf::from(r"C:\ORIGINAL\worktree")),
            ..ctx.clone()
        };
        assert!(lexically_in_read_root(&file, &overlapping_run).is_none());

        let overlapping_state = MatchContext {
            state_root: Some(PathBuf::from(r"c:\ORIGINAL\state")),
            ..ctx
        };
        assert!(lexically_in_read_root(&file, &overlapping_state).is_none());
    }

    /// Recorded on Windows CI (PR #579, efb01b85): the typed path can't be parsed (a `/` after
    /// `\\?\`), and rebuilding it part by part turned it into `<scratch>\test.log`, because
    /// Windows' `PathBuf::push` onto a verbatim path splits at `/`. That spelling was in Tamma's
    /// state root while the typed one was not carved out: `fs.write.agent_permissions` (101). It
    /// is kept as typed. The rewrite is Windows' own `push`, so this row runs there.
    #[cfg(windows)]
    #[test]
    fn a_verbatim_path_that_cannot_be_parsed_is_kept_as_typed() {
        let typed = r"\\?\C:\Users\runneradmin\AppData\Local\Temp\.tmpd45OF3\state\worktrees\scratch\wt-1/test.log";
        assert_eq!(normalize_path(Path::new(typed)), PathBuf::from(typed));
        let dotdot = r"\\?\C:\run\..\state\tamma.db";
        assert_eq!(normalize_path(Path::new(dotdot)), PathBuf::from(dotdot));
    }

    /// Recorded on Windows CI (PR #579): `npm test > '<scratch>/test.log'` with the run's
    /// verbatim scratch path. After `\\?\` a `/` is part of the name, so the typed path can't be
    /// placed, but `PathBuf::push` onto its canonical parent rebuilds it as `<scratch>\test.log`.
    /// The state-root lock took that rebuilt spelling while the scratch carve-out also needed the
    /// typed one, so a write that is in the run's scratch (or nowhere) locked at
    /// `fs.write.agent_permissions` (101). A path that can't be placed has no canonical spelling
    /// to judge by here; it is judged as outside, like every unplaceable path.
    #[test]
    fn an_unplaceable_path_is_not_in_the_state_root_by_its_rebuilt_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        let state = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        let wt = state.join("worktrees").join("wt-1");
        let scratch = state.join("worktrees").join("scratch").join("wt-1");
        for d in [&wt, &scratch] {
            std::fs::create_dir_all(d).unwrap();
        }
        let ctx = MatchContext::for_run(&wt)
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_scratch_root(&scratch)
            .with_state_root(&state);
        let typed = r"\\?\C:\Users\runneradmin\AppData\Local\Temp\.tmpITZ3cL\state\worktrees\scratch\wt-1/test.log";
        let rebuilt = scratch.join("test.log");
        let canon = ResolvedPath {
            path: rebuilt.clone(),
            raw_joined: rebuilt.clone(),
            unplaceable: true,
            expanded_raw: rebuilt.to_string_lossy().into_owned(),
        };
        let mut lexical = ResolvedPath {
            path: PathBuf::from(typed),
            raw_joined: PathBuf::from(typed),
            unplaceable: true,
            expanded_raw: typed.to_owned(),
        };
        assert!(!path_is_inside_state_root(&lexical, Some(&canon), &ctx));
        // A placed path keeps both spellings: in Tamma's state by either, out of it only when
        // both are in the run's own folders.
        lexical.unplaceable = false;
        assert!(path_is_inside_state_root(&lexical, Some(&canon), &ctx));
        let tamma_db = state.join("tamma.db");
        let placed = ResolvedPath {
            path: tamma_db.clone(),
            raw_joined: tamma_db.clone(),
            unplaceable: false,
            expanded_raw: tamma_db.to_string_lossy().into_owned(),
        };
        assert!(path_is_inside_state_root(&placed, None, &ctx));
    }

    #[cfg(windows)]
    #[test]
    fn windows_long_verbatim_descendant_and_verbatim_operand_match_short_root() {
        let short_root = PathBuf::from(r"C:\repo");
        let short_read_root = PathBuf::from(r"C:\ev");
        let long_seg = "a".repeat(270);
        let long_ev_verbatim = format!(r"\\?\C:\ev\{long_seg}\checks.txt");
        assert!(long_ev_verbatim.len() > 260);

        let ctx = MatchContext {
            run_root: Some(short_root.clone()),
            raw_run_root: Some(short_root.clone()),
            read_roots: vec![short_read_root.clone()],
            raw_read_roots: vec![short_read_root.clone()],
            ..MatchContext::default()
        };
        let resolved_ev = resolve_logical_path(&long_ev_verbatim, None, None);
        assert_eq!(
            lexically_in_read_root(&resolved_ev, &ctx),
            Some(short_read_root.clone())
        );
        assert_eq!(
            read_root_for_path(&resolved_ev, &ctx),
            Some(short_read_root)
        );

        // Even when `ResolvedPath.path` retains the verbatim `\\?\` prefix directly (e.g.
        // >260-char canonicalized path), containment under the short root still matches.
        let direct_verbatim = ResolvedPath {
            path: PathBuf::from(&long_ev_verbatim),
            raw_joined: PathBuf::from(&long_ev_verbatim),
            unplaceable: false,
            expanded_raw: long_ev_verbatim,
        };
        assert_eq!(
            lexically_in_read_root(&direct_verbatim, &ctx),
            Some(PathBuf::from(r"C:\ev"))
        );

        // Verbatim in-tree `raw_operand` (short and >260 chars) must not falsely climb above root.
        let long_repo_op = format!(r"\\?\C:\repo\{long_seg}\src\lib.rs");
        assert!(!path_climbs_above_root(
            &short_root,
            r"\\?\C:\repo\src\lib.rs",
            &short_root,
            &ctx
        ));
        assert!(!path_climbs_above_root(
            &short_root,
            &long_repo_op,
            &short_root,
            &ctx
        ));
        assert!(path_climbs_above_root(
            &short_root,
            r"\\?\C:\repo\..\repo\src\lib.rs",
            &short_root,
            &ctx
        ));
    }

    #[test]
    fn join_raw_preserving_parent_dirs_keeps_parent_dir_on_verbatim_bases() {
        let long_seg = "a".repeat(270);
        let long_base = format!(r"\\?\C:\{long_seg}\run");
        for base in [
            r"\\?\C:\run",
            r"\\?\UNC\server\share\run",
            r"\\?\C:",
            &long_base,
        ] {
            let rel = PathBuf::from("link").join("..").join("secret.txt");
            let joined = join_raw_preserving_parent_dirs(Path::new(base), &rel);
            assert!(
                joined
                    .components()
                    .any(|c| matches!(c, Component::ParentDir)),
                "raw_joined must preserve Component::ParentDir for verbatim base {base}: {}",
                joined.display()
            );
            assert!(
                !joined.to_string_lossy().starts_with(r"\\?\"),
                "raw_joined should strip verbatim prefix for comparison/walks: {}",
                joined.display()
            );
        }
        // Bare verbatim drive root `\\?\C:` must produce rooted `C:\...`, never drive-relative `C:...`.
        let bare_drive_joined = join_raw_preserving_parent_dirs(
            Path::new(r"\\?\C:"),
            &PathBuf::from("sub").join("..").join("x"),
        );
        assert!(
            bare_drive_joined.to_string_lossy().starts_with(r"C:\"),
            "bare verbatim drive root must stay rooted with C:\\: {}",
            bare_drive_joined.display()
        );
        assert!(
            bare_drive_joined
                .components()
                .any(|c| matches!(c, Component::ParentDir)),
            "bare verbatim drive root join must preserve Component::ParentDir: {}",
            bare_drive_joined.display()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_created_links_and_scratch_root_are_case_insensitive() {
        let ctx = MatchContext::for_run(r"C:\run")
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_scratch_root(r"C:\Scratch");
        let scratch = resolve_logical_path(r"c:\SCRATCH", None, None);
        assert!(targets_repo_data(&scratch, &ctx));
        let links = [PathBuf::from(r"C:\run\Link")];
        for raw in [r"c:\RUN\LINK\file.txt", r"c:\RUN\LINK\..\file.txt"] {
            let path = resolve_logical_path(raw, None, None);
            assert!(path_traverses_created_link(
                &path.raw_joined,
                &path.path,
                &links
            ));
        }
    }

    #[test]
    fn table_driven_common_commands_match_v2_actions_and_levels() {
        let m = shipped_matrix();
        let map = crate::matrix::command_map_fixtures::everyday_fixture_map(m);

        struct Case {
            name: &'static str,
            call: ToolCall,
            ctx: MatchContext,
            expected_id: &'static str,
            expected_level: u8,
            expect_elevated: bool,
            expect_fallback: bool,
        }

        let cases = vec![
            // --- Git ---
            Case {
                name: "git status",
                call: ToolCall::Bash {
                    command: "git status".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.read",
                expected_level: 0,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git diff --stat",
                call: ToolCall::Bash {
                    command: "git diff --stat".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.read",
                expected_level: 0,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git branch --list",
                call: ToolCall::Bash {
                    command: "git branch --list".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.read",
                expected_level: 0,
                expect_elevated: false,
                expect_fallback: false,
            },
            // The run folder here isn't on disk, so its remotes can't be read: the fetch fails
            // closed. In a real run with a network `origin` it is `git.fetch` (3):
            // `command_map_entries.rs`.
            Case {
                name: "git fetch origin with no run folder on disk",
                call: ToolCall::Bash {
                    command: "git fetch origin".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git switch -c fix/x",
                call: ToolCall::Bash {
                    command: "git switch -c fix/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.branch.create",
                expected_level: 20,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git commit from the shell always asks (repo-hygiene PR 5)",
                call: ToolCall::Bash {
                    command: "git commit -m \"fix bug\"".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.commit.shell",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git commit --no-verify always asks",
                call: ToolCall::Bash {
                    command: "git commit --no-verify -m \"skip\"".into(),
                },
                ctx: test_ctx(),
                expected_id: "checks.skip.local",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "HUSKY=0 git commit always asks",
                call: ToolCall::Bash {
                    command: "HUSKY=0 git commit -m \"skip\"".into(),
                },
                ctx: test_ctx(),
                expected_id: "checks.skip.local",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git branch -d merged",
                call: ToolCall::Bash {
                    command: "git branch -d fix/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.branch.delete.local",
                expected_level: 35,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git branch -D unmerged",
                call: ToolCall::Bash {
                    command: "git branch -D experiment".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.branch.delete.local.unmerged",
                expected_level: 55,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Push from the shell: always asks (101); force keeps its own action ---
            Case {
                name: "git push own branch from the shell always asks (repo-hygiene PR 5)",
                call: ToolCall::Bash {
                    command: "git push origin tamma/issue-42".into(),
                },
                ctx: test_ctx()
                    .with_fact_bool("branch.owned_by_run", true)
                    .with_fact_bool("branch.is_default", false),
                expected_id: "git.push.shell",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                // `git.push.default` (97) matches too; the shell push asks above it.
                name: "git push default branch main",
                call: ToolCall::Bash {
                    command: "git push origin main".into(),
                },
                ctx: test_ctx().with_fact_bool("branch.owned_by_run", true),
                expected_id: "git.push.shell",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push --force-with-lease escalates to shared 101 without map entry",
                call: ToolCall::Bash {
                    command: "git push --force-with-lease origin tamma/issue-42".into(),
                },
                ctx: test_ctx()
                    .with_fact_bool("branch.owned_by_run", true)
                    .with_fact_bool("branch.other_authors", false)
                    .with_fact_bool("branch.is_default", false),
                expected_id: "git.push.force.shared",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push --force-with-lease unknown ownership falls back to shared 101",
                call: ToolCall::Bash {
                    command: "git push --force-with-lease origin feat/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.push.force.shared",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "git push --force always asks",
                call: ToolCall::Bash {
                    command: "git push --force origin main".into(),
                },
                ctx: test_ctx(),
                expected_id: "git.push.force.shared",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Merge: non-default vs default vs others ---
            Case {
                name: "gh pr merge non-default branch (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "gh pr merge 42 --squash".into(),
                },
                ctx: test_ctx()
                    .with_fact("pr.base", "non_default")
                    .with_fact("pr.author", "run"),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "gh pr merge default branch (own PR)",
                call: ToolCall::Bash {
                    command: "gh pr merge 42 --squash".into(),
                },
                ctx: test_ctx()
                    .with_fact("pr.base", "default_or_protected")
                    .with_fact("pr.author", "run"),
                expected_id: "forge.pr.merge.default",
                expected_level: 95,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge unknown base defaults to worst-case default_or_protected",
                call: ToolCall::Bash {
                    command: "gh pr merge 42".into(),
                },
                ctx: test_ctx().with_fact("pr.author", "run"),
                expected_id: "forge.pr.merge.default",
                expected_level: 95,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge someone else's PR",
                call: ToolCall::Bash {
                    command: "gh pr merge 42".into(),
                },
                ctx: test_ctx(),
                expected_id: "forge.pr.merge.others",
                expected_level: 97,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "gh pr merge --admin bypasses required checks (101)",
                call: ToolCall::Bash {
                    command: "gh pr merge 42 --admin".into(),
                },
                ctx: test_ctx()
                    .with_fact("pr.base", "non_default")
                    .with_fact("pr.author", "run"),
                expected_id: "checks.bypass.required",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Package managers (deferred < 85 -> 85; >= 90 / 101 stay raised) ---
            Case {
                name: "npm ci (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "npm ci".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "cargo fetch (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "cargo fetch".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "npm install lodash (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "npm install lodash".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "cargo add serde (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "cargo add serde".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "brew install jq (system package)",
                call: ToolCall::Bash {
                    command: "brew install jq".into(),
                },
                ctx: test_ctx(),
                expected_id: "system.package.install",
                expected_level: 90,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "npm publish private registry",
                call: ToolCall::Bash {
                    command: "npm publish --registry https://npm.acme.internal".into(),
                },
                ctx: test_ctx().with_fact("registry", "private"),
                expected_id: "pkg.publish.private",
                expected_level: 90,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "npm publish public (or unknown registry)",
                call: ToolCall::Bash {
                    command: "npm publish".into(),
                },
                ctx: test_ctx(),
                expected_id: "pkg.publish.public",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- rm inside / outside project ---
            Case {
                name: "rm tracked file inside run folder",
                call: ToolCall::Bash {
                    command: "rm src/old.ts".into(),
                },
                ctx: test_ctx().with_fact_bool("path.tracked", true),
                expected_id: "fs.delete",
                expected_level: 30,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm -rf inside run folder",
                call: ToolCall::Bash {
                    command: "rm -rf build/".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.untracked",
                expected_level: 50,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm file in project outside run folder",
                call: ToolCall::Bash {
                    command: "rm ../../main-checkout/tmp.txt".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.project_other",
                expected_level: 95,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm outside project folder",
                call: ToolCall::Bash {
                    command: "rm -rf /tmp/other".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "rm -rf .git deletes repo data",
                call: ToolCall::Bash {
                    command: "rm -rf .git".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.repo_data",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- sudo & wrappers ---
            Case {
                name: "sudo apt-get install jq -> shell.run.elevated (101) + elevated",
                call: ToolCall::Bash {
                    command: "sudo apt-get install -y jq".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run.elevated",
                expected_level: 101,
                expect_elevated: true,
                expect_fallback: false,
            },
            Case {
                name: "sudo rm -rf /var/x -> fs.delete.outside (101) + elevated",
                call: ToolCall::Bash {
                    command: "sudo rm -rf /var/x".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.delete.outside",
                expected_level: 101,
                expect_elevated: true,
                expect_fallback: false,
            },
            Case {
                name: "sudo unknown command -> shell.run.elevated (101) + elevated + R3 fallback",
                call: ToolCall::Bash {
                    command: "sudo ./setup.sh".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run.elevated",
                expected_level: 101,
                expect_elevated: true,
                expect_fallback: true,
            },
            Case {
                name: "unknown command -> shell.run (85) + R3 fallback",
                call: ToolCall::Bash {
                    command: "python script.py".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "unknown command in verified sandbox, empty map -> shell.run (85)",
                call: ToolCall::Bash {
                    command: "python script.py".into(),
                },
                ctx: test_ctx().with_sandbox_verified(true),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "confirmed test command -> test.run (30)",
                call: ToolCall::Bash {
                    command: "npm test".into(),
                },
                ctx: test_ctx(),
                expected_id: "test.run",
                expected_level: 30,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- .env reads & file reads ---
            Case {
                name: "Read(.env) always asks",
                call: ToolCall::Read {
                    path: ".env".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.secrets",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "cat .env always asks",
                call: ToolCall::Bash {
                    command: "cat .env".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.secrets",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(.env.example) is ordinary fs.read (1)",
                call: ToolCall::Read {
                    path: ".env.example".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read",
                expected_level: 0,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(src/app.ts) is fs.read (1)",
                call: ToolCall::Read {
                    path: "src/app.ts".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read",
                expected_level: 0,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(~/.cargo/registry/src/foo.rs) is fs.read.toolchain (20)",
                call: ToolCall::Read {
                    path: "~/.cargo/registry/src/foo.rs".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.toolchain",
                expected_level: 20,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Read(~/notes.txt) is fs.read.outside (90) + R3 fallback",
                call: ToolCall::Read {
                    path: "~/notes.txt".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.read.outside",
                expected_level: 90,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "Edit(src/app.ts) inside run is fs.write (25)",
                call: ToolCall::Edit {
                    path: "src/app.ts".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write",
                expected_level: 25,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Edit(.claude/settings.json) is fs.write.agent_permissions (101)",
                call: ToolCall::Edit {
                    path: ".claude/settings.json".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.agent_permissions",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "Edit(~/.zshrc) is fs.write.outside (101)",
                call: ToolCall::Edit {
                    path: "~/.zshrc".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "echo x > /etc/hosts is fs.write.outside (101)",
                call: ToolCall::Bash {
                    command: "echo x > /etc/hosts".into(),
                },
                ctx: test_ctx(),
                expected_id: "fs.write.outside",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            // --- Deploy QA vs prod ---
            Case {
                name: "deploy QA stage",
                call: ToolCall::Stage {
                    name: "deploy.qa".into(),
                },
                ctx: test_ctx().with_fact("env", "qa"),
                expected_id: "deploy.qa",
                expected_level: 75,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "deploy prod stage",
                call: ToolCall::Stage {
                    name: "deploy.prod".into(),
                },
                ctx: test_ctx().with_fact("env", "production"),
                expected_id: "deploy.production",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "vercel --prod always asks",
                call: ToolCall::Bash {
                    command: "vercel --prod".into(),
                },
                ctx: test_ctx(),
                expected_id: "deploy.production",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "kubectl logs -n qa (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "kubectl logs deploy/api -n qa".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "kubectl logs -n prod (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "kubectl logs deploy/api -n prod".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            Case {
                name: "kubectl logs unknown namespace (deferred from initial map -> 85)",
                call: ToolCall::Bash {
                    command: "kubectl logs deploy/api".into(),
                },
                ctx: test_ctx(),
                expected_id: "shell.run",
                expected_level: 85,
                expect_elevated: false,
                expect_fallback: true,
            },
            // --- Unclassified MCP fallback ---
            Case {
                name: "unknown MCP tool -> mcp.unclassified (101) + R3 fallback",
                call: ToolCall::Mcp {
                    tool_name: "mcp__acme__do_thing".into(),
                },
                ctx: test_ctx(),
                expected_id: "mcp.unclassified",
                expected_level: 101,
                expect_elevated: false,
                expect_fallback: true,
            },
            // Tamma's commit tools only start the checked workflow; its approve step asks.
            Case {
                name: "tamma_git_commit -> repo.commit_push.request (10)",
                call: ToolCall::Mcp {
                    tool_name: "mcp__tamma__tamma_git_commit".into(),
                },
                ctx: test_ctx(),
                expected_id: "repo.commit_push.request",
                expected_level: 10,
                expect_elevated: false,
                expect_fallback: false,
            },
            Case {
                name: "tamma_git_push -> repo.commit_push.request (10)",
                call: ToolCall::Mcp {
                    tool_name: "mcp__tamma__tamma_git_push".into(),
                },
                ctx: test_ctx(),
                expected_id: "repo.commit_push.request",
                expected_level: 10,
                expect_elevated: false,
                expect_fallback: false,
            },
        ];

        for case in cases {
            let got = classify_call_with_map(m, &case.ctx, &case.call, &map, &ShippedLevels);
            assert_eq!(
                (got.action_id.as_str(), got.level, got.elevated),
                (case.expected_id, case.expected_level, case.expect_elevated),
                "case `{}` failed: got {:?}",
                case.name,
                got
            );
            assert_eq!(
                got.fallback_hit.is_some(),
                case.expect_fallback,
                "case `{}` R3 fallback_hit mismatch: got {:?}",
                case.name,
                got.fallback_hit
            );
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn compound_step_takes_highest_level_and_counts_parts() {
        let m = shipped_matrix();
        let map = crate::matrix::command_map_fixtures::everyday_fixture_map(m);
        // `git fetch origin` is a 3 only where git can read the run's remotes: a run folder
        // that isn't on disk is a fetch to somewhere unknown (`fs.write.outside`, 101). So the
        // run here is a real repo whose origin is an https URL.
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let run = root.join("run-1");
        let home = root.join("home");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example/repo.git",
            ][..],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&run)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let ctx = MatchContext::for_run(&run)
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_project_root(&run)
            .with_scratch_root(root.join("scratch"))
            .with_home_dir(&home)
            .with_test_commands(vec![vec!["npm".into(), "test".into()]])
            .with_log_fallbacks(false)
            .with_fact_bool("branch.owned_by_run", true)
            .with_fact_bool("branch.is_default", false);

        // Compound bash command: git status (1) && npm test (30) && git fetch origin (3)
        let cls = classify_call_with_map(
            m,
            &ctx,
            &ToolCall::Bash {
                command: "git status && npm test && git fetch origin".into(),
            },
            &map,
            &ShippedLevels,
        );
        assert_eq!(cls.action_id, "test.run");
        assert_eq!(cls.level, 30);
        assert_eq!(cls.parts, 3);
        assert!(cls.traits.contains(&ActionTrait::Compound));

        // Multi-call step: Read(src/app.ts) (1) + Edit(src/app.ts) (25) + Read(.env) (101)
        let step = classify_step(
            m,
            &ctx,
            &[
                ToolCall::Read {
                    path: "src/app.ts".into(),
                },
                ToolCall::Edit {
                    path: "src/app.ts".into(),
                },
                ToolCall::Read {
                    path: ".env".into(),
                },
            ],
        );
        assert_eq!(step.action_id, "fs.read.secrets");
        assert_eq!(step.level, 101);
        assert_eq!(step.parts, 3);
    }

    /// A part keeps its option names and argument kinds, never the values; the shape key
    /// groups calls by command, subcommand, sorted options, argument kinds and action.
    #[test]
    fn a_shape_key_names_the_shape_never_the_values() {
        let m = shipped_matrix();
        let parts = |command: &str| {
            classify_call_with_map(
                m,
                &test_ctx(),
                &ToolCall::Bash {
                    command: command.into(),
                },
                CommandMap::builtin_ref(),
                &ShippedLevels,
            )
            .part_decisions
        };
        let a = parts("git log --oneline -n 5 /workspace/src/secret_name.rs | head -3");
        assert_eq!(a.len(), 2, "{a:?}");
        assert!(a[0].options.contains(&"--oneline".to_owned()), "{a:?}");
        assert!(!a[0].arg_kinds.is_empty(), "{a:?}");
        let key = shape_key("shell.run", &a);
        assert!(key.starts_with("git log "), "{key}");
        assert!(key.contains(" | head "), "{key}");
        for value in ["secret_name", "/workspace", "5", "3"] {
            assert!(!key.contains(value), "{value} in {key}");
        }
        // The same shape with other values, and options in another order, has the same key.
        let b = parts("git log -n 9 --oneline /workspace/lib/other.rs | head -7");
        assert_eq!(shape_key("shell.run", &b), key);
        assert!(key.contains("head -<n>"), "{key}");
        // Another option is another shape.
        let c = parts("git log --stat -n 5 /workspace/src/secret_name.rs | head -3");
        assert_ne!(shape_key("shell.run", &c), key);
        // A call with no shell parts is keyed by its action.
        assert_eq!(shape_key("fs.write", &[]), "fs.write");
    }

    /// A credential or a long hex string in a name position (program, subcommand, long option)
    /// is never part of a shape or its key. Tokens are built at run time.
    #[test]
    fn a_shape_never_names_a_credential_or_a_hash() {
        let m = shipped_matrix();
        let token = format!("{}{}", ["gh", "p_"].concat(), "Zq7".repeat(12));
        let lower = token.to_ascii_lowercase();
        let key_id = format!("{}{}", ["AK", "IA"].concat(), "QWERTYUIOPASDFGH");
        let hex = "0123456789abcdef".repeat(2) + "01234567";
        for (command, hidden) in [
            (format!("{token} --help"), token.clone()),
            (format!("git {lower}"), lower.clone()),
            (format!("git log --{key_id}"), key_id.clone()),
            (format!("git {hex}"), hex.clone()),
            (format!("{hex} run"), hex.clone()),
        ] {
            let cls = classify_call_with_map(
                m,
                &test_ctx(),
                &ToolCall::Bash {
                    command: command.clone(),
                },
                CommandMap::builtin_ref(),
                &ShippedLevels,
            );
            let parts = &cls.part_decisions;
            assert!(!parts.is_empty(), "{command}");
            let key = shape_key(&cls.action_id, parts);
            let shown = serde_json::to_string(parts).unwrap() + &key;
            assert!(!shown.contains(&hidden), "{command}: {shown}");
        }
    }

    #[test]
    fn r3_fallback_hit_contains_only_abstract_shape() {
        let m = shipped_matrix();
        let canary = "SECRET_CANARY_PATH_9911";
        let cls = classify_call(
            m,
            &test_ctx(),
            &ToolCall::Bash {
                command: format!("sudo ./{canary}/run.sh --token {canary}"),
            },
        );
        let hit = cls.fallback_hit.expect("expected R3 fallback hit");
        assert_eq!(hit.action_id, "shell.run.elevated");
        assert!(hit.elevated);
        let serialized = serde_json::to_string(&hit).expect("serialize hit");
        assert!(
            !serialized.contains(canary),
            "R3 fallback log must never contain concrete text: {serialized}"
        );
    }

    /// Git for Windows reads a drive or a backslash as a folder, not a host. The rule runs
    /// only on Windows; the string test runs everywhere.
    #[test]
    fn windows_drive_and_backslash_remotes_are_folders() {
        for r in [
            r"C:\other\repo",
            "C:/other/repo",
            "c:repo",
            r"\\host\share\repo",
            r"..\other",
            r"url.C:\x",
        ] {
            assert!(windows_local_remote(r), "{r}");
        }
        for r in [
            "origin",
            "https://github.com/acme/b.git",
            "git@github.com:acme/b.git",
            "host:repo",
            r"https://host/a\b",
        ] {
            assert!(!windows_local_remote(r), "{r}");
        }
    }

    #[test]
    fn an_escaped_letter_outside_ascii_is_one_letter() {
        for seg in [r"cat \é", r"cat \\é", "cat \\\u{1F600}x", r"cat a\é\"] {
            let toks = split_tokens_with_redirects(seg);
            assert!(toks.len() >= 2, "{seg}: {}", toks.len());
        }
        for seg in [r"cat \é <(x) > o", "cat \"\\é\" <(x)", r"cat \é"] {
            let _ = strip_process_substitutions(seg);
        }
        let toks = split_tokens_with_redirects(r"cat \é > out");
        assert_eq!(toks.last().map(|t| t.text.as_str()), Some("out"));
    }

    /// A `\` before a letter outside ASCII never splits that letter, in any shell shape, as
    /// written or in Windows' literal reading.
    #[test]
    fn escapes_before_letters_outside_ascii_never_crash_the_classifier() {
        let ctx = MatchContext::for_run("/workspace/worktrees/run-1")
            .with_inherited_env(crate::matrix::InheritedEnv::empty_known())
            .with_cwd("/workspace/worktrees/run-1");
        let words = ["\\é", "\\\u{1F600}", "a\\Ã\\b", "\\\\é"];
        let shapes = [
            "cat {}",
            "cat \"{}\"",
            "cat $\"{}\"",
            "cat $'{}'",
            "echo x > {}",
            "cat <(cat {}) > out",
            "f() {{ cat {}; }}; f",
            "cat {} | grep x",
            "x=$(cat {}) && echo $x",
        ];
        for word in words {
            for shape in shapes {
                let cmd = shape.replace("{}", word);
                for c in std::iter::once(cmd.clone())
                    .chain(tamma_core::win_path::literal_backslash_reading(&cmd))
                {
                    let call = ToolCall::Bash { command: c };
                    let _ = classify_call_with_map(
                        shipped_matrix(),
                        &ctx,
                        &call,
                        CommandMap::builtin_ref(),
                        &ShippedLevels,
                    );
                }
            }
        }
    }

    /// An `echo`'s `[…]` glob only changes what it prints, so it stays in the simple subset,
    /// under the same last-part rule as `*`. Anywhere else a bracket is still outside it.
    #[test]
    fn an_echo_bracket_glob_is_in_the_simple_subset() {
        for c in [
            "echo [lint]",
            "echo a [x]b c",
            "X=1 echo [a] ; ls",
            "ls && echo src/[ab]",
        ] {
            assert!(is_in_simple_subset(c), "{c}");
        }
        for c in [
            "cat [lint]",
            "echo a ; cat [x]",
            "echo a | cat [x]",
            "echo a && rm [x]",
            "echo a || rm [x]",
            "echo a\ncat [x]",
            "echo [a]/b",
            "echo a > [x]",
            "'echo' [x]",
            // An assignment that starts the next command is not an `echo`'s word.
            "echo a ; X=[x] cat",
            "echo a && X=[x] cat",
            "echo a || X=[x] cat",
            "echo a | X=[x] cat",
            "echo a\nX=[x] cat",
        ] {
            assert!(!is_in_simple_subset(c), "{c}");
        }
    }

    /// `>&` or `<&` duplicates a descriptor only with digits or a single `-` after it, and
    /// `>>&`/`>|&` never does: zsh appends both outputs to the file it names. Any other word is
    /// a file the part writes.
    #[test]
    fn a_duplication_is_digits_or_one_dash_and_never_after_append() {
        for (seg, file) in [
            ("echo pwn >&1-2", "1-2"),
            ("echo pwn >&2-", "2-"),
            ("echo pwn >&--", "--"),
            ("echo pwn >&-2", "-2"),
            ("echo pwn 2>&1-", "1-"),
            ("echo pwn 1>&2-x", "2-x"),
            ("echo pwn >>&2", "2"),
            ("echo pwn >>&-", "-"),
            ("echo pwn 1>>&2", "2"),
            ("echo pwn 2>>&-", "-"),
        ] {
            let parsed = super::parse_segment_redirects(seg);
            assert_eq!(parsed.output_targets, vec![file.to_owned()], "{seg}");
            assert_eq!(parsed.argv, vec!["echo", "pwn"], "{seg}");
        }
        for seg in [
            "echo pwn >&2",
            "echo pwn 2>&1",
            "echo pwn 2>&-",
            "echo pwn >&-",
        ] {
            let parsed = super::parse_segment_redirects(seg);
            assert!(parsed.output_targets.is_empty(), "{seg}");
            assert_eq!(parsed.argv, vec!["echo", "pwn"], "{seg}");
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/matcher_operands.rs"]
mod matcher_operands;

/// #1008: each check that stops at the walk deadline says which it was, and a check that fails
/// closed for a real reason with time left says nothing about time. A zero walk cap puts the
/// deadline in the past: no sleep, no load.
#[cfg(test)]
mod out_of_time_tests {
    use super::*;

    /// A repository with `README.md` in its index, and the context of a run in it.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        std::fs::write(root.join("README.md"), "hi\n").unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["add", "README.md"]);
        (tmp, root)
    }

    fn git(dir: &Path, args: &[&str]) {
        tamma_git::Git::system()
            .unwrap()
            .cmd(dir)
            .args(args.iter().copied())
            .run()
            .unwrap();
    }

    fn with_time(root: &Path) -> MatchContext {
        MatchContext::for_run(root)
            .with_cwd(root)
            .with_inherited_env(InheritedEnv::empty_known())
            .prepare_for_classification()
    }

    fn late(root: &Path) -> MatchContext {
        MatchContext::for_run(root)
            .with_cwd(root)
            .with_inherited_env(InheritedEnv::empty_known())
            .with_walk_cap(std::time::Duration::ZERO)
            .prepare_for_classification()
    }

    #[test]
    fn the_link_walk_past_its_deadline_says_so() {
        let (_tmp, root) = repo();
        // The walk looks at the clock every 256 entries.
        let dir = root.join("many");
        std::fs::create_dir(&dir).unwrap();
        for i in 0..300 {
            std::fs::write(dir.join(format!("f{i}")), "").unwrap();
        }
        let ctx = late(&root);
        walk_for_escaping_symlinks(
            crate::matrix::shipped_matrix(),
            &ctx,
            &[dir.to_string_lossy().into_owned()],
            false,
            &ShippedLevels,
        );
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::LinkWalk));
    }

    #[test]
    fn the_folder_walk_past_its_deadline_says_so() {
        let (_tmp, root) = repo();
        let ctx = late(&root);
        let outcome = walk_single_root_for_sensitive_files(
            crate::matrix::shipped_matrix(),
            &ctx,
            &root,
            root.clone(),
            false,
            false,
            &ShippedLevels,
        );
        assert_eq!(outcome, TreeWalkOutcome::OverBudget);
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::FolderWalk));
    }

    #[test]
    fn the_refs_read_past_its_deadline_says_so() {
        let (_tmp, root) = repo();
        let ctx = late(&root);
        let repo = resolve_git_repo_for_dir(&root, &ctx).unwrap();
        assert!(load_repo_packed_refs(&repo, &ctx).is_none());
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::GitRefsRead));
    }

    #[test]
    fn the_config_read_past_its_deadline_says_so() {
        let (_tmp, root) = repo();
        let ctx = late(&root);
        let repo = resolve_git_repo_for_dir(&root, &ctx).unwrap();
        assert!(load_repo_git_config_remotes(&repo, &ctx).failed_closed);
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::GitConfigRead));
    }

    // Inside each check's loop: a deadline that passes after a set number of checks of it
    // (`with_walk_deadline_after_checks`) picks which check stops, whatever the clock says.

    /// A deadline that passes after `checks` checks of it.
    fn after_checks(checks: usize) -> WalkDeadline {
        WalkDeadline {
            at: std::time::Instant::now() + std::time::Duration::from_secs(3600),
            checks_left: Some(Arc::new(std::sync::atomic::AtomicUsize::new(checks))),
        }
    }

    /// A run's context whose walk deadline passes after `checks` checks of it.
    fn tripping_after(root: &Path, checks: usize) -> MatchContext {
        MatchContext::for_run(root)
            .with_cwd(root)
            .with_inherited_env(InheritedEnv::empty_known())
            .with_walk_deadline_after_checks(checks)
            .prepare_for_classification()
    }

    /// How many checks of its walk deadline `ctx`'s classification made, of `given` (fewer
    /// than `given`).
    fn checks_made(ctx: &MatchContext, given: usize) -> usize {
        let state = ctx.eval_state.lock().unwrap();
        let left = state
            .walk_deadline
            .as_ref()
            .unwrap()
            .checks_left
            .as_ref()
            .unwrap();
        given - left.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn a_deadline_without_a_count_reads_the_clock() {
        assert!(!WalkDeadline::at(
            std::time::Instant::now() + std::time::Duration::from_secs(3600)
        )
        .passed());
        assert!(WalkDeadline::at(std::time::Instant::now()).passed());
        let counted = after_checks(2);
        assert!(!counted.passed() && !counted.passed());
        assert!(counted.passed() && counted.passed());
    }

    #[test]
    fn the_index_scan_says_time_ran_out_inside_its_entry_and_extension_loops() {
        let (_tmp, root) = repo();
        // `write-tree` adds the TREE extension after the entries.
        git(&root, &["write-tree"]);
        let index = root.join(".git/index");
        // Checks: on entry, at entry 0, then once per extension.
        assert_eq!(
            scan_git_index_for_sensitive_paths(&index, &after_checks(100)),
            IndexCheckOutcome::Clean
        );
        assert_eq!(
            scan_git_index_for_sensitive_paths(&index, &after_checks(1)),
            IndexCheckOutcome::TimedOut
        );
        assert_eq!(
            scan_git_index_for_sensitive_paths(&index, &after_checks(2)),
            IndexCheckOutcome::TimedOut
        );
    }

    #[test]
    fn the_config_read_says_time_ran_out_inside_its_line_loops() {
        let (_tmp, root) = repo();
        let config = root.join(".git/config");
        let read = |checks: usize| {
            let deadline = after_checks(checks);
            let mut includes = GitConfigIncludes::new(Vec::new(), None, &deadline);
            parse_git_config_into(
                &config,
                true,
                true,
                &mut BTreeMap::new(),
                &mut Vec::new(),
                &mut Vec::new(),
                &deadline,
                &mut includes,
            )
        };
        // Checks: on entry, at physical line 0, at logical line 0.
        assert_eq!(read(100), GitConfigRead::Clean);
        assert_eq!(read(1), GitConfigRead::TimedOut, "the physical-line loop");
        assert_eq!(read(2), GitConfigRead::TimedOut, "the logical-line loop");
    }

    #[test]
    fn the_refs_read_says_time_ran_out_inside_its_line_loop() {
        let (_tmp, root) = repo();
        git(
            &root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        git(&root, &["pack-refs", "--all"]);
        let ctx = tripping_after(&root, 1000);
        let repo = resolve_git_repo_for_dir(&root, &ctx).unwrap();
        assert!(load_repo_packed_refs(&repo, &ctx).is_some_and(|refs| !refs.is_empty()));
        assert_eq!(checks_made(&ctx, 1000), 2, "on entry and at line 0");

        let ctx = tripping_after(&root, 1);
        let repo = resolve_git_repo_for_dir(&root, &ctx).unwrap();
        assert!(load_repo_packed_refs(&repo, &ctx).is_none());
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::GitRefsRead));
    }

    #[test]
    fn the_folder_walk_says_time_ran_out_inside_its_loop_and_not_at_its_entry_cap() {
        let (_tmp, root) = repo();
        let dir = root.join("many");
        std::fs::create_dir(&dir).unwrap();
        // The walk looks at the clock every 64 entries.
        for i in 0..70 {
            std::fs::write(dir.join(format!("f{i}")), "").unwrap();
        }
        let walk = |ctx: &MatchContext| {
            walk_single_root_for_sensitive_files(
                crate::matrix::shipped_matrix(),
                ctx,
                &dir,
                dir.clone(),
                false,
                false,
                &ShippedLevels,
            )
        };
        let ctx = tripping_after(&root, 1000);
        assert_eq!(walk(&ctx), TreeWalkOutcome::Clean);
        assert_eq!(checks_made(&ctx, 1000), 2, "on entry and at entry 64");

        let ctx = tripping_after(&root, 1);
        assert_eq!(walk(&ctx), TreeWalkOutcome::OverBudget);
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::FolderWalk));

        // Stopped by the entry cap at entry 64, where the deadline would pass too: the cap is
        // why, not time.
        let ctx = MatchContext::for_run(&root)
            .with_cwd(&root)
            .with_tree_walk_entry_cap(63)
            .with_walk_deadline_after_checks(1)
            .prepare_for_classification();
        assert_eq!(walk(&ctx), TreeWalkOutcome::OverBudget);
        assert_eq!(ctx.out_of_time(), None);
    }

    #[test]
    fn the_link_walk_does_not_blame_time_once_it_found_an_escape() {
        let (_tmp, root) = repo();
        let outside = tempfile::tempdir().unwrap();
        let dir = root.join("many");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        // The escape is in the first folder the walk reads; the walk looks at the clock every
        // 256 entries, all of them in `sub`, read after it.
        let link = dir.join("out");
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(outside.path(), &link).unwrap();
        for i in 0..300 {
            std::fs::write(dir.join("sub").join(format!("f{i}")), "").unwrap();
        }
        let walk = |ctx: &MatchContext| {
            walk_for_escaping_symlinks(
                crate::matrix::shipped_matrix(),
                ctx,
                &[dir.to_string_lossy().into_owned()],
                false,
                &ShippedLevels,
            )
        };
        let with_time = tripping_after(&root, usize::MAX);
        let found = walk(&with_time).expect("the escape was not found");
        assert!(
            found.level > 1 && found.level < ALWAYS_HUMAN,
            "the escape stops the walk at once ({}); this test needs one it walks on past",
            found.level
        );
        assert_eq!(with_time.out_of_time(), None);

        // The deadline passes at entry 256, after the escape: the escape is why, not time.
        let late = tripping_after(&root, 0);
        assert_eq!(walk(&late).map(|c| c.level), Some(found.level));
        assert_eq!(late.out_of_time(), None);
    }

    #[test]
    fn the_remote_check_says_time_ran_out_inside_its_remote_loop() {
        let (_tmp, root) = repo();
        git(
            &root,
            &["remote", "add", "origin", "https://example.invalid/sample"],
        );
        let risk = |ctx: &MatchContext| {
            let repo = resolve_git_repo_for_dir(&root, ctx).unwrap();
            evaluate_configured_remote_url_risk(&repo, None, false, &[], ctx)
        };
        let ctx = tripping_after(&root, 1000);
        assert_eq!(risk(&ctx), RemoteUrlRisk::SafeNetwork);
        assert_eq!(ctx.out_of_time(), None);
        // The remote loop's check is the last one the call makes: stop only that one.
        let made = checks_made(&ctx, 1000);
        let ctx = tripping_after(&root, made - 1);
        assert_eq!(risk(&ctx), RemoteUrlRisk::InsideProjectOrLocal);
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::GitConfigRead));
    }

    #[test]
    fn the_global_config_read_says_time_ran_out() {
        let (_tmp, root) = repo();
        let global = root.join("global.gitconfig");
        std::fs::write(
            &global,
            "[url \"https://example.invalid/\"]\n\tinsteadOf = ex:\n",
        )
        .unwrap();
        // Only the global config is read: no system config, and a global one named here.
        let env = vec![
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
            ("GIT_CONFIG_GLOBAL".to_owned(), global.display().to_string()),
        ];
        let ctx = tripping_after(&root, 100);
        let repo = resolve_git_repo_for_dir(&root, &ctx).unwrap();
        assert!(!load_global_git_url_rules(&env, &repo, &ctx).failed_closed);
        assert_eq!(ctx.out_of_time(), None);
        let ctx = tripping_after(&root, 1);
        assert!(load_global_git_url_rules(&env, &repo, &ctx).failed_closed);
        assert_eq!(ctx.out_of_time(), Some(OutOfTime::GitConfigRead));
    }

    #[test]
    fn a_config_that_fails_closed_with_time_left_does_not_blame_time() {
        let (_tmp, root) = repo();
        let config = root.join(".git/config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[include]\n\tpath = other.config\n");
        std::fs::write(&config, text).unwrap();
        let ctx = with_time(&root);
        let repo = resolve_git_repo_for_dir(&root, &ctx).unwrap();
        assert!(
            load_repo_git_config_remotes(&repo, &ctx).failed_closed,
            "an [include] did not fail closed"
        );
        assert_eq!(ctx.out_of_time(), None);
    }

    #[test]
    fn an_index_holding_a_secret_with_time_left_does_not_blame_time() {
        let (_tmp, root) = repo();
        std::fs::write(root.join(".env"), "TOKEN=1\n").unwrap();
        git(&root, &["add", ".env"]);
        let ctx = with_time(&root);
        assert!(
            git_index_may_hold_secrets(&root, &ctx),
            "a tracked .env was not found"
        );
        assert_eq!(ctx.out_of_time(), None);
    }
}
