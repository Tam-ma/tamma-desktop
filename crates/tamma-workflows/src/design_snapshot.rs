//! A disposable, disconnected copy of the project for the design turn.
//!
//! The design turn only reads the project, but no provider can be trusted to honour that on its
//! own. So the turn runs in a standalone copy of the base commit:
//!
//! * **How the copy is made.** Files are streamed straight out of the object database
//!   (`git ls-tree` + `git cat-file --batch`, in bounded batches) and written as stored. No
//!   archive, checkout filter, `export-ignore` or `export-subst` rule applies, so every tracked
//!   file arrives. Git LFS files arrive as their small pointer files and submodules are left out;
//!   [`DesignSnapshot::evidence_note`] tells the designer both. The copy then gets an empty
//!   `git init` of its own (global and system Git config ignored, hooks pointed at an empty
//!   folder) so Git commands run inside it stop there instead of finding an outer repository.
//!   Nothing is committed into it. There is no `gitdir:` link, shared common directory,
//!   alternates or remote back to the live repository.
//! * **What is checked.** Before the turn, and again as soon as it returns (before its reply is
//!   validated or stored), see [`LiveFingerprint`] and [`CopyFingerprint`]. Any difference fails
//!   the step. Because the check runs before the reply is committed, resuming the workflow runs
//!   the design turn again instead of accepting the reply.
//! * **Cleanup.** Each copy gets a unique folder, so a copy that could not be removed (a crash,
//!   a locked file) never blocks the next attempt. Copies are removed when the stage finishes
//!   (`Drop`), when the workflow is cancelled, and on startup.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tamma_git::runner::GitCmd;
use tamma_git::{Git, RepoIdentity, Workspace};

use crate::engine::WorkflowRow;
use crate::error::{Result, WorkflowError};
use crate::lifecycle::TurnIntegrity;

/// Files hashed per control-plane directory before the fingerprint gives up (and fails closed).
const MAX_HASHED_FILES: usize = 512;
/// Bytes of a submodule `.gitignore` read when deciding whether a folder is ignored.
const GITIGNORE_BYTES: u64 = 64 * 1024;
/// Files hashed under `.git/modules` (the Git folders of every submodule) before giving up.
const MAX_MODULE_FILES: usize = 20_000;
/// Bytes read per hashed control-plane file.
const MAX_HASHED_BYTES: u64 = 16 * 1024 * 1024;
/// Blob bytes fetched per `git cat-file --batch` call while building the copy.
const BATCH_BYTES: u64 = 32 * 1024 * 1024;
/// Untracked and ignored live files whose contents are hashed (beyond this their size,
/// modification and change times and file id are compared).
const LIVE_CONTENT_BUDGET: u64 = 64 * 1024 * 1024;
/// Largest single untracked or ignored live file whose contents are hashed.
const LIVE_CONTENT_MAX_FILE: u64 = 4 * 1024 * 1024;
/// Untracked and ignored live entries checked. A project with more than this outside build
/// folders cannot be checked completely, so the design step refuses to start (fails closed).
const LIVE_ENTRY_BUDGET: usize = 200_000;
/// Paths named in the designer's note about LFS pointers and submodules.
const NOTE_PATHS: usize = 20;

/// Ignored folders that tools rewrite constantly (build output and caches). Their presence is
/// compared but not their contents, so a background build or dev server does not stop the design
/// step. Dependency folders are listed separately in [`DEPENDENCY_DIRS`].
const BUILD_CACHE_DIRS: &[&str] = &[
    "target",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".cache",
    ".parcel-cache",
    ".vite",
    "coverage",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".gradle",
    ".dart_tool",
    "DerivedData",
];

/// Ignored dependency folders. Hashing every installed file would be too slow, and tools keep
/// caches inside them, but their code runs in later builds. So each one is summarised
/// ([`describe_dependencies`]): every top-level entry (including `.bin` and other dot-named
/// entries) with its kind and symlink target, the links in `.bin`, and each package's manifest.
/// Adding, removing or replacing a package, editing its manifest or install scripts, or
/// repointing a command link is caught; an edit to a package's code files is not.
const DEPENDENCY_DIRS: &[&str] = &["node_modules", ".venv", "venv", "Pods"];

/// Dot-named caches that tools rewrite inside dependency folders, left out of the summary.
const DEPENDENCY_CACHES: &[&str] = &[
    ".cache",
    ".vite",
    ".turbo",
    ".parcel-cache",
    ".modules.yaml",
];

/// Package manifests hashed inside a dependency folder's packages.
const PACKAGE_MANIFESTS: &[&str] = &["package.json", "pyvenv.cfg", "Manifest.lock"];

pub(crate) const UNAVAILABLE: &str = "UX_DESIGN.SNAPSHOT_UNAVAILABLE";
pub(crate) const SNAPSHOT_MODIFIED: &str = "UX_DESIGN.SNAPSHOT_MODIFIED";
pub(crate) const LIVE_REPO_MODIFIED: &str = "UX_DESIGN.LIVE_REPO_MODIFIED";

fn too_many_files() -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::Conflict,
        UNAVAILABLE,
        "The project folder has too many untracked or ignored files to check, so the design step cannot confirm it leaves the project unchanged. Remove or clean up unused files outside build folders, then resume.",
    )
}

pub(crate) fn unavailable() -> WorkflowError {
    WorkflowError::coded(
        tamma_core::ErrorCode::Conflict,
        UNAVAILABLE,
        "A temporary project snapshot could not be prepared for the design step.",
    )
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

/// A path in one comparable spelling on every platform: no Windows verbatim prefix (`\\?\`,
/// `\\?\UNC\`), forward slashes, no trailing slash. Both sides of every comparison go through
/// this, so `dunce`-simplified and `std::fs::canonicalize` spellings of one folder compare equal.
fn comparable(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let raw = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        raw.into_owned()
    };
    let mut out = raw.replace('\\', "/");
    while out.len() > 1 && out.ends_with('/') && !out.ends_with(":/") {
        out.pop();
    }
    out
}

/// True when `path` is `base` or inside it (whole components only).
fn is_within(path: &str, base: &str) -> bool {
    path == base
        || path
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/') || base.ends_with('/'))
}

/// A canonical absolute path in the spelling Git and the rest of Tamma use (no `\\?\`).
fn canonical(path: &Path) -> Option<PathBuf> {
    tamma_core::paths::canonicalize(path).ok()
}

/// The null device, used as the global Git config of commands run for the copy.
fn null_device() -> &'static str {
    if cfg!(windows) {
        "NUL"
    } else {
        "/dev/null"
    }
}

// ---------------------------------------------------------------------------------------------
// Hashing helpers
// ---------------------------------------------------------------------------------------------

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Hashes a file or folder tree (contents, kinds, symlink targets, Unix modes). `skip` gets the
/// `/`-joined path relative to `path` and leaves matching entries out. `None` when something
/// could not be read or there were too many files, which callers treat as a change.
fn hash_path(path: &Path, skip: &dyn Fn(&str) -> bool) -> Option<String> {
    hash_path_within(path, skip, MAX_HASHED_FILES)
}

fn hash_path_within(path: &Path, skip: &dyn Fn(&str) -> bool, max_files: usize) -> Option<String> {
    let mut hasher = Sha256::new();
    // Counts down; running out fails the hash.
    let mut files = usize::MAX - max_files;
    hash_into(path, "", &mut hasher, &mut files, skip)?;
    Some(hex::encode(hasher.finalize()))
}

fn hash_into(
    path: &Path,
    relative: &str,
    hasher: &mut Sha256,
    files: &mut usize,
    skip: &dyn Fn(&str) -> bool,
) -> Option<()> {
    hasher.update(relative.as_bytes());
    hasher.update([0]);
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            hasher.update(b"missing");
            return Some(());
        }
        Err(_) => return None,
    };
    let kind = metadata.file_type();
    if kind.is_symlink() {
        hasher.update(b"symlink");
        hasher.update(std::fs::read_link(path).ok()?.to_string_lossy().as_bytes());
    } else if kind.is_file() {
        *files = files.checked_add(1)?;
        hasher.update(b"file");
        hasher.update(metadata.len().to_le_bytes());
        hasher.update(unix_mode(&metadata).to_le_bytes());
        let mut bytes = Vec::new();
        open_regular(path)?
            .take(MAX_HASHED_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        hasher.update(bytes);
    } else if kind.is_dir() {
        hasher.update(b"directory");
        let mut entries = std::fs::read_dir(path)
            .ok()?
            .collect::<std::io::Result<Vec<_>>>()
            .ok()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            if !skip(&child) {
                hash_into(&entry.path(), &child, hasher, files, skip)?;
            }
        }
    }
    Some(())
}

fn no_skip(_: &str) -> bool {
    false
}

#[cfg(unix)]
fn unix_mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode()
}

#[cfg(not(unix))]
fn unix_mode(metadata: &std::fs::Metadata) -> u32 {
    u32::from(metadata.permissions().readonly())
}

/// Opens `path` for reading only when it is a regular file: a final symlink is not followed and
/// a named pipe or device is never waited on, even if the path is swapped after it was checked.
fn open_regular(path: &Path) -> Option<std::fs::File> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself rather than its target.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// Reads at most `cap` bytes of a regular file as text (see [`open_regular`]).
fn read_small_text(path: &Path, cap: u64) -> Option<String> {
    let mut bytes = Vec::new();
    open_regular(path)?.take(cap).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = open_regular(path).ok_or_else(|| std::io::Error::other("not a regular file"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn mtime_nanos(metadata: &std::fs::Metadata) -> u128 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or_default()
}

/// Splits NUL-separated Git output into lossy UTF-8 strings.
fn nul_separated(bytes: &[u8]) -> impl Iterator<Item = String> + '_ {
    bytes
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
}

// ---------------------------------------------------------------------------------------------
// The live repository
// ---------------------------------------------------------------------------------------------

/// Where the live repository keeps what the fingerprint covers.
#[derive(Debug, Clone)]
struct LiveRepo {
    toplevel: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    /// The hooks folder Git actually runs (follows `core.hooksPath`).
    hooks: PathBuf,
    /// Tamma's own worktrees for this and other workflows (left out of the fingerprint).
    managed_worktrees: Option<String>,
}

impl LiveRepo {
    fn discover(git: &Git, dir: &Path, managed_worktrees: Option<&Path>) -> Option<Self> {
        let identity = RepoIdentity::discover(git, dir).ok()?;
        let out = git
            .cmd(&identity.toplevel)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
                "--git-path",
                "hooks",
            ])
            .run()
            .ok()?
            .text();
        let mut lines = out.lines().map(|line| PathBuf::from(line.trim()));
        let (git_dir, common_dir, hooks) = (lines.next()?, lines.next()?, lines.next()?);
        Some(LiveRepo {
            toplevel: canonical(&identity.toplevel)?,
            git_dir: canonical(&git_dir).unwrap_or(git_dir),
            common_dir: canonical(&common_dir).unwrap_or(common_dir),
            hooks,
            managed_worktrees: managed_worktrees.map(comparable),
        })
    }
}

/// True for refs Tamma itself writes while other workflows run: managed workflow branches
/// (local and remote-tracking) and checkpoint refs. Leaving them out lets workflows on the same
/// project run side by side. Moving one cannot change what ships: pushes and merges use the
/// exact commit each workflow recorded and reviewed, not the branch tip.
fn tamma_managed_ref(name: &str) -> bool {
    let branch = tamma_git::worktrees::MANAGED_BRANCH_PREFIX;
    name.starts_with("refs/tamma/")
        || name
            .strip_prefix("refs/heads/")
            .is_some_and(|rest| rest.starts_with(branch))
        || name
            .strip_prefix("refs/remotes/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(_, rest)| rest.starts_with(branch))
}

/// Keeps the `git worktree list --porcelain` blocks that are not Tamma-managed worktrees.
fn foreign_worktrees(listing: &str, managed: Option<&str>) -> String {
    listing
        .split("\n\n")
        .filter(|block| {
            let path = block
                .lines()
                .find_map(|line| line.strip_prefix("worktree "))
                .map(|path| comparable(Path::new(path)));
            match (path, managed) {
                (Some(path), Some(managed)) => !is_within(&path, managed),
                _ => true,
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A snapshot of everything in the live repository a design turn must not change.
///
/// Git control plane (any change counts):
/// * `HEAD` (commit and symbolic ref);
/// * every ref except Tamma's own workflow branches and checkpoints (`refs/heads/tamma/…`,
///   the same under `refs/remotes/<remote>/`, and `refs/tamma/…`), so other workflows on the
///   same project can keep working;
/// * linked worktrees, except Tamma's own;
/// * `config`, `config.worktree`, the hooks folder (and the configured `core.hooksPath` when it
///   is elsewhere), `info/` and `objects/info/alternates` / `http-alternates`;
/// * the Git folders of every submodule (`.git/modules`, without objects, reflogs or index);
/// * every Git setting in effect for the project, from every scope and included file
///   (`git config --list --show-origin`), so a change to the person's own Git settings counts.
///
/// The control plane is compared first, without running any Git command that could start a
/// configured program. Only when it is unchanged are the working-tree commands run, and those
/// turn off file-system monitors, external diff tools and text conversion.
///
/// Working tree:
/// * the full `git diff HEAD` and `git diff --cached` (binary-safe, no external diff or
///   textconv), plus the short status of tracked files, so edits to files that were already
///   modified are caught;
/// * every untracked file and every ignored file: size, modification time and a content hash
///   (up to 4 MiB per file and 64 MiB in all); files past that limit add their change time and
///   file id, which ordinary tools cannot set back;
/// * every file in each checked-out submodule, the same way (Git is never run inside them);
/// * ignored folders are walked the same way, except known build caches ([`BUILD_CACHE_DIRS`])
///   whose presence alone is compared, and dependency folders ([`DEPENDENCY_DIRS`]) whose
///   top-level entries are compared.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveFingerprint {
    parts: BTreeMap<&'static str, String>,
    /// More entries than [`LIVE_ENTRY_BUDGET`]: the listing is incomplete.
    truncated: bool,
}

/// Git options for every working-tree command run against the live repository: never start a
/// file-system monitor, whatever the person's (or a changed) setting says. Filter drivers are
/// switched off separately ([`filters_off`]).
const SAFE_LIVE_GIT: [&str; 2] = ["-c", "core.fsmonitor=false"];

/// `-c` options that switch off every configured filter driver (Git LFS and any other clean,
/// smudge or process filter) for one command. Without them `git status` and `git diff` may run a
/// filter on a file whose timestamps changed, and a filter can change the repository itself
/// (Git LFS installs its hooks and settings the first time it runs). Files are then compared as
/// stored, with or without Git LFS installed.
fn filters_off(git: &Git, root: &Path) -> Option<Vec<String>> {
    let out = git
        .cmd(root)
        .args(SAFE_LIVE_GIT)
        .args(["config", "-z", "--name-only", "--get-regexp", r"^filter\."])
        .run_allow_fail()
        .ok()?;
    // Exit code 1 means no filter settings at all.
    if !matches!(out.code, Some(0 | 1)) {
        return None;
    }
    let mut drivers: Vec<String> = nul_separated(&out.stdout)
        .filter_map(|key| {
            let key = key.trim().to_owned();
            let rest = key.strip_prefix("filter.")?;
            let (driver, _) = rest.rsplit_once('.')?;
            (!driver.is_empty()).then(|| driver.to_owned())
        })
        .collect();
    drivers.sort();
    drivers.dedup();
    let mut args = Vec::new();
    for driver in drivers {
        for (setting, value) in [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ] {
            args.push("-c".to_owned());
            args.push(format!("filter.{driver}.{setting}={value}"));
        }
    }
    Some(args)
}

impl LiveFingerprint {
    /// The Git control plane: settings in every scope, hooks, `info/` and alternates. Reads
    /// files and runs only `git config --list`, which never starts a configured program.
    fn control_plane(git: &Git, repo: &LiveRepo) -> Option<BTreeMap<&'static str, String>> {
        let mut parts = BTreeMap::new();
        let settings = git
            .cmd(&repo.toplevel)
            .args(["config", "--list", "--show-origin", "-z"])
            .run_allow_fail()
            .ok()?;
        let config = [
            hash_path(&repo.common_dir.join("config"), &no_skip)?,
            hash_path(&repo.common_dir.join("config.worktree"), &no_skip)?,
            hash_path(&repo.git_dir.join("config.worktree"), &no_skip)?,
            digest(&settings.stdout),
        ];
        parts.insert("config", config.join(","));
        let mut hooks = vec![hash_path(&repo.common_dir.join("hooks"), &no_skip)?];
        if comparable(&repo.hooks) != comparable(&repo.common_dir.join("hooks")) {
            hooks.push(hash_path(&repo.hooks, &no_skip)?);
        }
        parts.insert("hooks", hooks.join(","));
        parts.insert("info", hash_path(&repo.common_dir.join("info"), &no_skip)?);
        let modules = repo.common_dir.join("modules");
        parts.insert(
            "modules",
            hash_path_within(
                &modules,
                &|relative| module_git_skip(&modules, relative),
                MAX_MODULE_FILES,
            )?,
        );
        let objects_info = repo.common_dir.join("objects").join("info");
        parts.insert(
            "alternates",
            [
                hash_path(&objects_info.join("alternates"), &no_skip)?,
                hash_path(&objects_info.join("http-alternates"), &no_skip)?,
            ]
            .join(","),
        );
        Some(parts)
    }

    /// `None` when Git or the file system could not answer, which callers treat as a change.
    fn capture(git: &Git, repo: &LiveRepo) -> Option<Self> {
        let mut parts = Self::control_plane(git, repo)?;
        Self::capture_working_tree(git, repo, &mut parts)
    }

    /// Adds `HEAD`, refs, worktrees and the working tree to `parts`. Run only after the control
    /// plane is known to be unchanged.
    fn capture_working_tree(
        git: &Git,
        repo: &LiveRepo,
        parts: &mut BTreeMap<&'static str, String>,
    ) -> Option<Self> {
        let root = &repo.toplevel;
        let filters = filters_off(git, root)?;
        let command = |args: &[&str]| git.cmd(root).args(SAFE_LIVE_GIT).args(&filters).args(args);
        let run = |args: &[&str]| command(args).run_allow_fail().ok();
        let run_ok = |args: &[&str]| command(args).run().ok().map(|out| out.stdout);

        let head = run(&["rev-parse", "--verify", "--quiet", "HEAD"])?.stdout;
        let symbolic = run(&["symbolic-ref", "--quiet", "HEAD"])?.stdout;
        parts.insert("head", digest(&[head, symbolic].concat()));

        let refs = run_ok(&["for-each-ref", "--format=%(objectname) %(refname)"])?;
        let refs: Vec<String> = String::from_utf8_lossy(&refs)
            .lines()
            .filter(|line| {
                line.split_once(' ')
                    .is_none_or(|(_, name)| !tamma_managed_ref(name))
            })
            .map(str::to_owned)
            .collect();
        parts.insert("refs", digest(refs.join("\n").as_bytes()));

        let worktrees = run_ok(&["worktree", "list", "--porcelain"])?;
        let worktrees = foreign_worktrees(
            &String::from_utf8_lossy(&worktrees),
            repo.managed_worktrees.as_deref(),
        );
        parts.insert("worktrees", digest(worktrees.as_bytes()));

        // Git does not look inside submodule checkouts (that would run Git with each
        // submodule's own settings). Their files and Git folders are hashed directly instead.
        let diff_args = [
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--binary",
            "--ignore-submodules=dirty",
        ];
        let diff = run(&[&["diff"][..], &diff_args[..], &["HEAD", "--"][..]].concat())?;
        let staged = run(&[&["diff", "--cached"][..], &diff_args[..], &["--"][..]].concat())?;
        let tracked = run_ok(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=no",
            "--ignore-submodules=dirty",
        ])?;
        parts.insert(
            "changes",
            digest(
                &[
                    diff.stdout,
                    diff.code.unwrap_or(-1).to_le_bytes().to_vec(),
                    staged.stdout,
                    tracked,
                ]
                .concat(),
            ),
        );

        let mut budget = LiveBudget {
            content: LIVE_CONTENT_BUDGET,
            entries: LIVE_ENTRY_BUDGET,
            truncated: false,
        };
        // Every index entry with its flags. `diff` and `status` trust files marked
        // assume-unchanged (lowercase tag) or skip-worktree (`S`), so those are hashed directly,
        // and setting or clearing a flag changes this listing. A skip-worktree file that is not
        // there (a sparse checkout) costs nothing, but creating it adds a line.
        let index = run_ok(&["ls-files", "-z", "-v", "--stage"])?;
        parts.insert("index", digest(&index));
        let mut flagged = Sha256::new();
        // Submodule checkouts: their files are hashed directly, like untracked files, because
        // Git is never run inside them (see `diff_args`).
        let mut submodules = Sha256::new();
        for entry in nul_separated(&index) {
            let Some((head, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut fields = head.split(' ');
            let tag = fields.next().unwrap_or_default();
            let mode = fields.next().unwrap_or_default();
            if mode == "160000" {
                let submodule = Shortcuts::IfIgnoredIn(path);
                describe_entry(root, path, submodule, &mut budget, &mut submodules);
            } else if (tag == "S" || tag.starts_with(|c: char| c.is_ascii_lowercase()))
                && std::fs::symlink_metadata(root.join(path)).is_ok()
            {
                describe_entry(root, path, Shortcuts::Always, &mut budget, &mut flagged);
            }
        }
        parts.insert("submodules", hex::encode(submodules.finalize()));
        parts.insert("flagged", hex::encode(flagged.finalize()));
        let untracked = run_ok(&["ls-files", "-z", "--others", "--exclude-standard"])?;
        let mut listing = Sha256::new();
        for path in nul_separated(&untracked) {
            describe_entry(root, &path, Shortcuts::Always, &mut budget, &mut listing);
        }
        parts.insert("untracked", hex::encode(listing.finalize()));
        let ignored = run_ok(&[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])?;
        let mut listing = Sha256::new();
        for path in nul_separated(&ignored) {
            describe_entry(root, &path, Shortcuts::Always, &mut budget, &mut listing);
        }
        parts.insert("ignored", hex::encode(listing.finalize()));
        Some(LiveFingerprint {
            parts: std::mem::take(parts),
            truncated: budget.truncated,
        })
    }

    /// Names of the control-plane parts that differ from `parts`.
    fn changed_control_plane(
        &self,
        parts: Option<&BTreeMap<&'static str, String>>,
    ) -> Vec<&'static str> {
        match parts {
            None => vec!["unreadable"],
            Some(parts) => parts
                .iter()
                .filter(|(key, value)| self.parts.get(*key) != Some(value))
                .map(|(key, _)| *key)
                .collect(),
        }
    }

    /// Names of the parts that differ (for the run history, not shown as the message).
    fn changed(&self, other: Option<&Self>) -> Vec<&'static str> {
        match other {
            None => vec!["unreadable"],
            Some(other) => self
                .parts
                .iter()
                .filter(|(key, value)| other.parts.get(*key) != Some(value))
                .map(|(key, _)| *key)
                .collect(),
        }
    }
}

struct LiveBudget {
    content: u64,
    entries: usize,
    truncated: bool,
}

/// When build caches and dependency folders may be summarised instead of hashed in full.
#[derive(Clone, Copy)]
enum Shortcuts<'a> {
    /// Ignored listings from Git: every folder given is already known to be ignored.
    Always,
    /// Inside the submodule checked out at this path, where Git is not run: only folders that
    /// the submodule's own `.gitignore` files ignore by name. Those files are hashed in the same
    /// walk, so adding an ignore rule is itself a change. Anything else is hashed in full, so
    /// tracked files in a folder named like a build cache are still checked.
    IfIgnoredIn(&'a str),
}

impl Shortcuts<'_> {
    fn allow(self, root: &Path, folder: &str) -> bool {
        match self {
            Shortcuts::Always => true,
            Shortcuts::IfIgnoredIn(submodule) => ignored_by_name(root, submodule, folder),
        }
    }
}

/// Whether a `.gitignore` in the submodule at `submodule`, in `folder`'s parent or any folder
/// between them, ignores `folder` with a plain name or path rule (`node_modules`,
/// `/node_modules/`, `**/dist`, `web/dist/`). Negations and wildcards are not interpreted, so
/// anything unusual is hashed in full.
fn ignored_by_name(root: &Path, submodule: &str, folder: &str) -> bool {
    let Some(inside) = folder
        .strip_prefix(submodule)
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return false;
    };
    let parts: Vec<&str> = inside.split('/').collect();
    let name = parts[parts.len() - 1];
    (0..parts.len()).any(|depth| {
        let base = std::iter::once(submodule)
            .chain(parts[..depth].iter().copied())
            .collect::<Vec<_>>()
            .join("/");
        // `folder` relative to this `.gitignore`.
        let wanted = parts[depth..].join("/");
        // Only a regular file, read up to 64 KiB: a linked or special `.gitignore` gives no
        // rules, so the folder is hashed in full.
        let Some(rules) = read_small_text(&root.join(&base).join(".gitignore"), GITIGNORE_BYTES)
        else {
            return false;
        };
        rules.lines().any(|rule| {
            let rule = rule.trim();
            if rule.is_empty() || rule.starts_with('#') || rule.starts_with('!') {
                return false;
            }
            let rule = rule.strip_suffix('/').unwrap_or(rule);
            let rule = rule.strip_prefix("**/").unwrap_or(rule);
            match rule.strip_prefix('/') {
                // Anchored to this `.gitignore`'s folder.
                Some(path) => path == wanted,
                // A path with a `/` is also relative to this folder.
                None if rule.contains('/') => rule == wanted,
                // A bare name matches at any depth.
                None => rule == name,
            }
        })
    })
}

/// Hashes one line per file under `relative` (a file or, for ignored listings, a folder).
fn describe_entry(
    root: &Path,
    relative: &str,
    shortcuts: Shortcuts<'_>,
    budget: &mut LiveBudget,
    out: &mut Sha256,
) {
    if budget.entries == 0 {
        budget.truncated = true;
        return;
    }
    budget.entries -= 1;
    let trimmed = relative.trim_end_matches('/');
    let path = root.join(trimmed);
    let mut line = |text: String| out.update(text.as_bytes());
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        line(format!("{trimmed}\tmissing\n"));
        return;
    };
    let kind = metadata.file_type();
    if kind.is_dir() {
        let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
        let summarise = (BUILD_CACHE_DIRS.contains(&name) || DEPENDENCY_DIRS.contains(&name))
            && shortcuts.allow(root, trimmed);
        if summarise && BUILD_CACHE_DIRS.contains(&name) {
            line(format!("{trimmed}/\tbuild cache\n"));
            return;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            line(format!("{trimmed}/\tunreadable\n"));
            return;
        };
        if summarise && DEPENDENCY_DIRS.contains(&name) {
            line(format!(
                "{trimmed}/\tdependencies {}\n",
                describe_dependencies(root, &path, budget)
            ));
            return;
        }
        line(format!("{trimmed}/\n"));
        let mut names: Vec<String> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            describe_entry(root, &format!("{trimmed}/{name}"), shortcuts, budget, out);
        }
        return;
    }
    if kind.is_symlink() {
        let target = std::fs::read_link(&path).unwrap_or_default();
        line(format!("{trimmed}\tsymlink {}\n", target.to_string_lossy()));
        return;
    }
    let len = metadata.len();
    // Regular files only (a named pipe or device is never opened), within the content budget.
    let content = bounded_summary(&path, &metadata, budget);
    line(format!(
        "{trimmed}\t{len}\t{}\t{:o}\t{content}\n",
        mtime_nanos(&metadata),
        unix_mode(&metadata)
    ));
}

/// One line per entry of a dependency folder, two levels deep for scoped (`@org/pkg`) and
/// command (`.bin`, `bin`) folders: name, kind, symlink target and a hash of the package
/// manifest when there is one. Every line counts against the entry budget and every hashed file
/// against the content budget; links are never followed.
fn describe_dependencies(root: &Path, folder: &Path, budget: &mut LiveBudget) -> String {
    fn entries(folder: &Path) -> Vec<String> {
        let mut found: Vec<String> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !DEPENDENCY_CACHES.contains(&name.as_str()))
            .collect();
        found.sort();
        found
    }
    fn describe(
        repo: Option<&str>,
        path: &Path,
        name: &str,
        budget: &mut LiveBudget,
    ) -> Option<String> {
        if budget.entries == 0 {
            budget.truncated = true;
            return None;
        }
        budget.entries -= 1;
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return Some(format!("{name}:missing"));
        };
        let kind = metadata.file_type();
        let mut text = format!("{name}:{}", kind_letter(kind));
        // A linked package (pnpm links every top-level package into `.pnpm`) is followed only
        // when it resolves inside the project, so its manifest is still checked.
        let package = if kind.is_dir() {
            Some(path.to_owned())
        } else if kind.is_symlink() {
            let target = std::fs::read_link(path).unwrap_or_default();
            text.push_str(&format!(" ->{}", target.to_string_lossy()));
            canonical(path).filter(|resolved| {
                repo.is_some_and(|repo| is_within(&comparable(resolved), repo)) && resolved.is_dir()
            })
        } else {
            None
        };
        if let Some(package) = package {
            for manifest in PACKAGE_MANIFESTS {
                let manifest_path = package.join(manifest);
                if let Ok(metadata) = std::fs::symlink_metadata(&manifest_path) {
                    let summary = bounded_summary(&manifest_path, &metadata, budget);
                    text.push_str(&format!(" {manifest}={summary}"));
                }
            }
        } else if !kind.is_symlink() {
            text.push_str(&format!(" {}", bounded_summary(path, &metadata, budget)));
        }
        Some(text)
    }
    let repo = canonical(root).map(|root| comparable(&root));
    let repo = repo.as_deref();
    let mut lines = Vec::new();
    for name in entries(folder) {
        let path = folder.join(&name);
        let Some(line) = describe(repo, &path, &name, budget) else {
            break;
        };
        lines.push(line);
        let nested = name.starts_with('@') || name == ".bin" || name == "bin";
        let is_dir = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir());
        if nested && is_dir {
            for child in entries(&path) {
                let child_name = format!("{name}/{child}");
                let Some(line) = describe(repo, &path.join(&child), &child_name, budget) else {
                    break;
                };
                lines.push(line);
            }
        }
    }
    lines.join("\t")
}

/// Summarises one entry without following links: a symlink's target, a regular file's content
/// hash (within [`LIVE_CONTENT_MAX_FILE`] and the remaining content budget, read through a
/// size-capped reader), or otherwise its size and change stamps.
fn bounded_summary(path: &Path, metadata: &std::fs::Metadata, budget: &mut LiveBudget) -> String {
    let kind = metadata.file_type();
    if kind.is_symlink() {
        let target = std::fs::read_link(path).unwrap_or_default();
        return format!("->{}", target.to_string_lossy());
    }
    if !kind.is_file() {
        return "special".into();
    }
    let len = metadata.len();
    if len <= LIVE_CONTENT_MAX_FILE && len <= budget.content {
        budget.content -= len;
        let hashed = open_regular(path).and_then(|file| {
            let mut hasher = Sha256::new();
            std::io::copy(&mut file.take(LIVE_CONTENT_MAX_FILE), &mut hasher).ok()?;
            Some(hex::encode(hasher.finalize()))
        });
        if let Some(hash) = hashed {
            return hash;
        }
    }
    format!("{len} {} {}", mtime_nanos(metadata), change_stamp(metadata))
}

fn kind_letter(kind: std::fs::FileType) -> char {
    if kind.is_dir() {
        'd'
    } else if kind.is_symlink() {
        'l'
    } else {
        'f'
    }
}

/// The change time and file id of a file whose contents are not hashed. Unlike the
/// modification time, ordinary tools cannot set the change time back after a write.
#[cfg(unix)]
fn change_stamp(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!(
        "{}.{} {}:{}",
        metadata.ctime(),
        metadata.ctime_nsec(),
        metadata.dev(),
        metadata.ino()
    )
}

/// Windows has no change time that ordinary tools leave alone, so the creation time is used
/// (a replaced file gets a new one).
#[cfg(not(unix))]
fn change_stamp(metadata: &std::fs::Metadata) -> String {
    metadata
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// The copy
// ---------------------------------------------------------------------------------------------

/// What one copied path must still be after the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Expected {
    File {
        len: u64,
        sha256: String,
        exec: bool,
    },
    Symlink(String),
}

/// The copy's working tree as written, plus a hash of its `.git` control files (everything but
/// the index, object store and reflogs, which read-only Git commands may touch).
#[derive(Debug, Clone)]
struct CopyFingerprint {
    files: BTreeMap<String, Expected>,
    git: String,
}

/// Leaves out what Git rewrites during read-only use in every submodule's Git folder under
/// `.git/modules` (nested ones included): object storage except `objects/info`, reflogs and the
/// index. Settings, hooks, `info/`, `HEAD` and refs stay in. Those names are skipped only
/// directly inside a Git folder (one with a `HEAD` file), so a submodule named `logs` or
/// `objects` is still hashed.
fn module_git_skip(modules: &Path, relative: &str) -> bool {
    let segments: Vec<&str> = relative.split('/').collect();
    segments.iter().enumerate().any(|(i, segment)| {
        let skipped = match *segment {
            "logs" => true,
            "index" | "index.lock" => i + 1 == segments.len(),
            "objects" => segments.get(i + 1).is_some_and(|next| *next != "info"),
            _ => false,
        };
        skipped && modules.join(segments[..i].join("/")).join("HEAD").is_file()
    })
}

fn copy_git_skip(relative: &str) -> bool {
    matches!(relative, "index" | "index.lock" | "logs")
        || relative.starts_with("logs/")
        || (relative.starts_with("objects")
            && !matches!(
                relative,
                "objects"
                    | "objects/info"
                    | "objects/info/alternates"
                    | "objects/info/http-alternates"
            ))
}

fn hash_copy_git(root: &Path) -> Option<String> {
    hash_path(&root.join(".git"), &copy_git_skip)
}

impl CopyFingerprint {
    /// Returns true when the copy still matches.
    fn matches(&self, root: &Path) -> bool {
        if !root.join(".git").is_dir() || hash_copy_git(root).as_deref() != Some(&self.git) {
            return false;
        }
        let mut seen = BTreeSet::new();
        walk_copy(root, root, &self.files, &mut seen) && seen.len() == self.files.len()
    }
}

/// Visits every path in the copy except its top-level `.git`. False on the first extra,
/// missing or changed entry.
fn walk_copy(
    root: &Path,
    dir: &Path,
    expected: &BTreeMap<String, Expected>,
    seen: &mut BTreeSet<String>,
) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let path = entry.path();
        if dir == root && entry.file_name() == ".git" {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            return false;
        };
        let kind = metadata.file_type();
        if kind.is_dir() {
            if !walk_copy(root, &path, expected, seen) {
                return false;
            }
            continue;
        }
        let Some(key) = relative_key(root, &path) else {
            return false;
        };
        let actual_matches = match expected.get(&key) {
            None => false,
            Some(Expected::Symlink(target)) => {
                kind.is_symlink()
                    && std::fs::read_link(&path)
                        .is_ok_and(|actual| actual.to_string_lossy() == target.as_str())
            }
            Some(Expected::File { len, sha256, exec }) => {
                kind.is_file()
                    && metadata.len() == *len
                    && is_executable(&metadata) == *exec
                    && hash_file(&path).is_ok_and(|actual| actual == *sha256)
            }
        };
        if !actual_matches {
            return false;
        }
        seen.insert(key);
    }
    true
}

fn relative_key(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    Some(
        relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    unix_mode(metadata) & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &std::fs::Metadata) -> bool {
    false
}

/// One entry of `git ls-tree -r -l -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeEntry {
    mode: String,
    kind: String,
    oid: String,
    size: u64,
    path: String,
}

fn parse_ls_tree(bytes: &[u8]) -> Vec<TreeEntry> {
    nul_separated(bytes)
        .filter_map(|record| {
            let (meta, path) = record.split_once('\t')?;
            let mut fields = meta.split_whitespace();
            Some(TreeEntry {
                mode: fields.next()?.to_owned(),
                kind: fields.next()?.to_owned(),
                oid: fields.next()?.to_owned(),
                size: fields.next()?.parse().unwrap_or(0),
                path: path.to_owned(),
            })
        })
        .collect()
}

/// Joins a tree path under `root`, refusing anything that could land outside it or inside the
/// copy's own `.git` (Git itself refuses such trees, so these never come from a sound repo).
fn safe_join(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.eq_ignore_ascii_case(".git")
            || part.contains('\\')
            || (cfg!(windows) && part.contains(':'))
        {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

/// True when every existing folder between `root` and `path` is a real folder, not a symlink
/// (or a file). Folders that do not exist yet are fine: they are created as real folders.
fn ancestors_are_folders(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut current = root.to_path_buf();
    let mut parts: Vec<_> = relative.components().collect();
    parts.pop();
    for part in parts {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    true
}

/// Splits `git cat-file --batch` output into `(oid, contents)` pairs.
fn parse_batch(mut bytes: &[u8]) -> Option<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let newline = bytes.iter().position(|b| *b == b'\n')?;
        let header = std::str::from_utf8(&bytes[..newline]).ok()?;
        let mut fields = header.split(' ');
        let oid = fields.next()?.to_owned();
        let _kind = fields.next()?;
        let size: usize = fields.next()?.parse().ok()?;
        let start = newline + 1;
        let end = start.checked_add(size)?;
        if bytes.len() < end + 1 || bytes[end] != b'\n' {
            return None;
        }
        out.push((oid, bytes[start..end].to_vec()));
        bytes = &bytes[end + 1..];
    }
    Some(out)
}

fn is_lfs_pointer(contents: &[u8]) -> bool {
    contents.starts_with(b"version https://git-lfs.github.com/spec/v1")
}

/// Paths in the copy the designer should know about.
#[derive(Debug, Default)]
struct CopyNotes {
    lfs_pointers: Vec<String>,
    submodules: Vec<String>,
    skipped: Vec<String>,
}

/// Writes the base commit's files into `root`, straight from the object database.
fn write_tree(
    git: &Git,
    live: &Path,
    oid: &str,
    root: &Path,
) -> Option<(BTreeMap<String, Expected>, CopyNotes)> {
    let listing = git
        .cmd(live)
        .args([
            "ls-tree",
            "-r",
            "-l",
            "-z",
            "--full-tree",
            "--end-of-options",
            oid,
        ])
        .run()
        .ok()?
        .stdout;
    let mut files = BTreeMap::new();
    let mut notes = CopyNotes::default();
    let mut blobs: Vec<TreeEntry> = Vec::new();
    let mut symlinks: Vec<(TreeEntry, Vec<u8>)> = Vec::new();
    for entry in parse_ls_tree(&listing) {
        match entry.kind.as_str() {
            "commit" => notes.submodules.push(entry.path),
            "blob" => blobs.push(entry),
            _ => notes.skipped.push(entry.path),
        }
    }
    let mut start = 0;
    while start < blobs.len() {
        let mut end = start;
        let mut bytes = 0u64;
        while end < blobs.len() && (end == start || bytes + blobs[end].size <= BATCH_BYTES) {
            bytes += blobs[end].size;
            end += 1;
        }
        let batch = &blobs[start..end];
        let input: String = batch.iter().map(|e| format!("{}\n", e.oid)).collect();
        let output = git
            .cmd(live)
            .args(["cat-file", "--batch"])
            .stdin(input.into_bytes())
            .run()
            .ok()?
            .stdout;
        let contents = parse_batch(&output)?;
        if contents.len() != batch.len() {
            return None;
        }
        for (entry, (oid, contents)) in batch.iter().zip(contents) {
            if oid != entry.oid {
                return None;
            }
            if entry.mode == "120000" {
                // Symlinks are created after every file and folder, so no write can pass
                // through one (for example `A -> /elsewhere` and `a/x` on a case-insensitive
                // file system).
                symlinks.push((entry.clone(), contents));
                continue;
            }
            match write_entry(root, entry, &contents)? {
                Some(expected) => {
                    if is_lfs_pointer(&contents) {
                        notes.lfs_pointers.push(entry.path.clone());
                    }
                    files.insert(entry.path.clone(), expected);
                }
                None => notes.skipped.push(entry.path.clone()),
            }
        }
        start = end;
    }
    for (entry, contents) in symlinks {
        match write_entry(root, &entry, &contents)? {
            Some(expected) => {
                files.insert(entry.path.clone(), expected);
            }
            None => notes.skipped.push(entry.path.clone()),
        }
    }
    Some((files, notes))
}

/// `Some(None)` when the entry was skipped on purpose (an unsafe path, or a symlink this
/// platform cannot create); `None` when writing failed.
fn write_entry(root: &Path, entry: &TreeEntry, contents: &[u8]) -> Option<Option<Expected>> {
    let Some(path) = safe_join(root, &entry.path) else {
        return Some(None);
    };
    if !ancestors_are_folders(root, &path) {
        return Some(None);
    }
    std::fs::create_dir_all(path.parent()?).ok()?;
    if entry.mode == "120000" {
        let target = String::from_utf8_lossy(contents).into_owned();
        return Some(create_symlink(&target, &path).then_some(Expected::Symlink(target)));
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        // Two tree paths that differ only in case on a case-insensitive file system.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Some(None),
        Err(_) => return None,
    };
    std::io::Write::write_all(&mut file, contents).ok()?;
    let exec = entry.mode == "100755" && set_executable(&path);
    Some(Some(Expected::File {
        len: contents.len() as u64,
        sha256: digest(contents),
        exec,
    }))
}

#[cfg(unix)]
fn create_symlink(target: &str, path: &Path) -> bool {
    std::os::unix::fs::symlink(target, path).is_ok()
}

#[cfg(not(unix))]
fn create_symlink(_target: &str, _path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn set_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).is_ok()
}

#[cfg(not(unix))]
fn set_executable(_: &Path) -> bool {
    false
}

/// Runs Git for the copy without the user's global or system config.
fn isolated<'a>(git: &'a Git, dir: &Path) -> GitCmd<'a> {
    git.cmd(dir)
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

/// True when nothing about the copy links it to the live repository: its own `.git` folder,
/// no `commondir`, no alternates, and [`paths_disconnected`].
fn is_disconnected(
    copy: &Path,
    discovered_common_dir: &Path,
    discovered_toplevel: &Path,
    config: &str,
    live: &[&Path],
) -> bool {
    let git_folder = copy.join(".git");
    git_folder.is_dir()
        && !git_folder.join("commondir").exists()
        && !git_folder
            .join("objects")
            .join("info")
            .join("alternates")
            .exists()
        && paths_disconnected(
            copy,
            discovered_common_dir,
            discovered_toplevel,
            config,
            live,
        )
}

/// The path half of [`is_disconnected`], comparing every spelling through [`comparable`]:
/// Git inside the copy must report the copy's own `.git` and top level, its config must have no
/// remote and name no live path, and the copy and the live repository must not contain each
/// other. `discovered_*` is what `git rev-parse` reports inside the copy.
fn paths_disconnected(
    copy: &Path,
    discovered_common_dir: &Path,
    discovered_toplevel: &Path,
    config: &str,
    live: &[&Path],
) -> bool {
    let copy_root = comparable(copy);
    let git_dir = format!("{copy_root}/.git");
    let config = config.replace("\\\\", "/").replace('\\', "/");
    comparable(discovered_common_dir) == git_dir
        && comparable(discovered_toplevel) == copy_root
        && !config.contains("[remote")
        && live.iter().all(|live| {
            let live = comparable(live);
            !config.contains(&live)
                && !is_within(&copy_root, &live)
                && !is_within(&live, &copy_root)
        })
}

// ---------------------------------------------------------------------------------------------
// Folders and cleanup
// ---------------------------------------------------------------------------------------------

/// Makes a tree removable: clears read-only flags (Windows) and restores owner write and
/// search permission on folders (Unix).
fn make_removable(path: &Path) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode();
        let wanted = if metadata.is_dir() { 0o700 } else { 0o600 };
        if mode & wanted != wanted {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | wanted));
        }
    }
    #[cfg(windows)]
    clear_readonly(path, &metadata);
    if metadata.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                make_removable(&entry.path());
            }
        }
    }
}

/// Clears the Windows read-only attribute, which stops `remove_dir_all` from deleting a file.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly(path: &Path, metadata: &std::fs::Metadata) {
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(path, permissions);
    }
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let remove = || {
        if metadata.file_type().is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    };
    remove().or_else(|_| {
        make_removable(path);
        remove()
    })
}

fn snapshot_root(workflows_dir: &Path) -> PathBuf {
    workflows_dir.join("design-snapshots")
}

/// Folder-name prefix shared by every snapshot of one workflow.
fn workflow_prefix(workflow_id: &str) -> String {
    let safe: String = workflow_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.")
}

fn unique_name(workflow_id: &str) -> String {
    format!(
        "{}{}",
        workflow_prefix(workflow_id),
        uuid::Uuid::new_v4().simple()
    )
}

/// Removes every snapshot of one workflow. Best effort.
pub(crate) fn remove_for_workflow(workflows_dir: &Path, workflow_id: &str) {
    let prefix = workflow_prefix(workflow_id);
    if let Ok(entries) = std::fs::read_dir(snapshot_root(workflows_dir)) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = remove_path(&entry.path());
            }
        }
    }
}

/// Removes every snapshot left behind by an earlier process. Called on startup, before any
/// workflow is driven, so no live turn can be using one. Best effort.
pub(crate) fn sweep(workflows_dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(snapshot_root(workflows_dir)) {
        for entry in entries.flatten() {
            let _ = remove_path(&entry.path());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The snapshot
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct DesignSnapshot {
    git: Git,
    path: PathBuf,
    live: LiveRepo,
    before_live: LiveFingerprint,
    before_copy: CopyFingerprint,
    note: Option<String>,
}

impl DesignSnapshot {
    pub(crate) fn acquire(
        wf: &WorkflowRow,
        workspace: &Arc<Workspace>,
        workflows_dir: &Path,
    ) -> Result<Arc<Self>> {
        let repo = wf.params["repo_path"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(unavailable)?;
        let git = workspace.git().clone();
        let live =
            LiveRepo::discover(&git, &repo, Some(workspace.root())).ok_or_else(unavailable)?;
        let base_ref = wf.params["base_ref"].as_str().unwrap_or("HEAD");
        let base = git
            .resolve_commit(&live.toplevel, base_ref)
            .map_err(|_| unavailable())?;
        let before_live = LiveFingerprint::capture(&git, &live).ok_or_else(unavailable)?;
        if before_live.truncated {
            return Err(too_many_files());
        }

        let root = snapshot_root(workflows_dir);
        std::fs::create_dir_all(&root).map_err(|_| unavailable())?;
        let root = canonical(&root).ok_or_else(unavailable)?;
        let path = root.join(unique_name(&wf.workflow_id));
        // From here on, `Partial` removes the folder if a step fails.
        let partial = Partial(Some(path.clone()));
        std::fs::create_dir(&path).map_err(|_| unavailable())?;
        let (files, notes) =
            write_tree(&git, &live.toplevel, &base.oid, &path).ok_or_else(unavailable)?;

        isolated(&git, &path)
            .args(["init", "--quiet", "--template="])
            .run()
            .map_err(|_| unavailable())?;
        let no_hooks = path.join(".git").join("hooks-disabled");
        isolated(&git, &path)
            .args(["config", "core.hooksPath"])
            .arg(&no_hooks)
            .run()
            .map_err(|_| unavailable())?;
        let discovered = isolated(&git, &path)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
                "--show-toplevel",
            ])
            .run()
            .map_err(|_| unavailable())?
            .text();
        let mut discovered = discovered.lines().map(|line| PathBuf::from(line.trim()));
        let (common, top) = (
            discovered.next().ok_or_else(unavailable)?,
            discovered.next().ok_or_else(unavailable)?,
        );
        let config = std::fs::read_to_string(path.join(".git").join("config")).unwrap_or_default();
        let live_paths = [
            live.toplevel.as_path(),
            live.common_dir.as_path(),
            live.git_dir.as_path(),
        ];
        if !is_disconnected(&path, &common, &top, &config, &live_paths) {
            return Err(unavailable());
        }
        let before_copy = CopyFingerprint {
            files,
            git: hash_copy_git(&path).ok_or_else(unavailable)?,
        };
        partial.keep();
        Ok(Arc::new(DesignSnapshot {
            git,
            path,
            live,
            before_live,
            before_copy,
            note: evidence_note(&notes),
        }))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Plain-English facts about the copy the designer needs (LFS pointers, missing
    /// submodules), if any.
    pub(crate) fn evidence_note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    fn modified(code: &'static str, changed: &[&str]) -> WorkflowError {
        let message = if code == LIVE_REPO_MODIFIED {
            "The project folder changed while the design step was running, so its design brief was not used. Check for changes you did not make (files, branches, tags or Git settings), then resume to run the design step again."
        } else {
            "The design step changed its temporary project snapshot, so its design brief was not used. The snapshot was discarded; resume to run the design step again."
        };
        WorkflowError::coded(tamma_core::ErrorCode::Conflict, code, message)
            .with_data(serde_json::json!({ "code": code, "changed": changed }))
    }

    /// Fails when the live repository or the copy differs from how it was before the turn.
    fn check(&self) -> Result<()> {
        // Settings, hooks and `info/` first: if the turn changed them, stop before running any
        // working-tree Git command that might pick up the change.
        let control = LiveFingerprint::control_plane(&self.git, &self.live);
        let changed = self.before_live.changed_control_plane(control.as_ref());
        if !changed.is_empty() {
            return Err(Self::modified(LIVE_REPO_MODIFIED, &changed));
        }
        let live = control.and_then(|mut parts| {
            LiveFingerprint::capture_working_tree(&self.git, &self.live, &mut parts)
        });
        if live.as_ref() != Some(&self.before_live) {
            let changed = self.before_live.changed(live.as_ref());
            return Err(Self::modified(LIVE_REPO_MODIFIED, &changed));
        }
        if !self.before_copy.matches(&self.path) {
            return Err(Self::modified(SNAPSHOT_MODIFIED, &["copy"]));
        }
        Ok(())
    }
}

fn evidence_note(notes: &CopyNotes) -> Option<String> {
    let list = |paths: &[String]| {
        let mut shown: Vec<&str> = paths.iter().take(NOTE_PATHS).map(String::as_str).collect();
        let more = paths.len().saturating_sub(NOTE_PATHS);
        if more > 0 {
            shown.push("…");
        }
        let names = serde_json::to_string(&shown).unwrap_or_default();
        crate::ux_design::escape_delimited(&names)
    };
    let mut lines = Vec::new();
    if !notes.lfs_pointers.is_empty() {
        lines.push(format!(
            "These project files are stored with Git LFS. The project copy has only their small pointer files, not their contents: {}.",
            list(&notes.lfs_pointers)
        ));
    }
    if !notes.submodules.is_empty() {
        lines.push(format!(
            "These Git submodules are not included in the project copy: {}.",
            list(&notes.submodules)
        ));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

impl TurnIntegrity for DesignSnapshot {
    fn verify(&self) -> Result<()> {
        self.check()
    }
}

impl Drop for DesignSnapshot {
    fn drop(&mut self) {
        let _ = remove_path(&self.path);
    }
}

/// A folder to remove unless the snapshot was completed.
struct Partial(Option<PathBuf>);

impl Partial {
    fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = remove_path(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_prefix_cannot_match_another_workflow() {
        assert_eq!(workflow_prefix("wf-1"), "wf-1.");
        assert!(!unique_name("wf-10").starts_with(&workflow_prefix("wf-1")));
        assert_eq!(workflow_prefix("../x"), "___x.");
    }

    #[test]
    fn remove_for_workflow_leaves_other_workflows() {
        let dir = tempfile::tempdir().unwrap();
        let root = snapshot_root(dir.path());
        std::fs::create_dir_all(root.join(unique_name("wf-1"))).unwrap();
        let other = root.join(unique_name("wf-10"));
        std::fs::create_dir_all(&other).unwrap();
        remove_for_workflow(dir.path(), "wf-1");
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().flatten().collect();
        assert_eq!(left.len(), 1);
        assert!(other.exists());
        sweep(dir.path());
        assert!(!other.exists());
    }

    #[test]
    fn windows_path_spellings_compare_equal() {
        // `std::fs::canonicalize` on Windows returns the verbatim form; `dunce` and Git do not.
        assert_eq!(
            comparable(Path::new(r"\\?\C:\work\tamma\design-snapshots\wf.1")),
            comparable(Path::new(r"C:\work\tamma\design-snapshots\wf.1"))
        );
        assert_eq!(
            comparable(Path::new(r"C:/work/tamma/design-snapshots/wf.1/")),
            "C:/work/tamma/design-snapshots/wf.1"
        );
        assert_eq!(
            comparable(Path::new(r"\\?\UNC\server\share\repo")),
            comparable(Path::new(r"\\server\share\repo"))
        );
        assert_eq!(comparable(Path::new("C:/")), "C:/");
        assert!(is_within("C:/work/repo/src", "C:/work/repo"));
        assert!(is_within("C:/work/repo", "C:/work/repo"));
        assert!(!is_within("C:/work/repo-2", "C:/work/repo"));
        assert!(is_within("C:/anything", "C:/"));
    }

    #[test]
    fn disconnection_check_accepts_mixed_windows_spellings() {
        // The copy is named through `std::fs::canonicalize` (`\\?\C:\…`) while Git reports
        // `C:/…` and `dunce` gives `C:\…`: all three are the same folder.
        let copy = Path::new(r"\\?\C:\work\tamma\design-snapshots\wf.1");
        let live = [Path::new(r"C:\work\code\shop")];
        assert!(paths_disconnected(
            copy,
            Path::new("C:/work/tamma/design-snapshots/wf.1/.git"),
            Path::new(r"C:\work\tamma\design-snapshots\wf.1"),
            "[core]\n\thooksPath = C:\\\\work\\\\tamma\\\\design-snapshots\\\\wf.1\\\\.git\\\\hooks-disabled\n",
            &live,
        ));
        // Git reporting the live repository's own folders is never accepted.
        assert!(!paths_disconnected(
            copy,
            Path::new("C:/work/code/shop/.git"),
            Path::new("C:/work/tamma/design-snapshots/wf.1"),
            "",
            &live,
        ));
        // A live path in the config, even with Windows escaping, is refused.
        assert!(!paths_disconnected(
            copy,
            Path::new("C:/work/tamma/design-snapshots/wf.1/.git"),
            Path::new("C:/work/tamma/design-snapshots/wf.1"),
            "[core]\n\thooksPath = C:\\\\work\\\\code\\\\shop\\\\.git\\\\hooks\n",
            &live,
        ));
        // A copy inside the live repository (or the reverse) is refused.
        assert!(!paths_disconnected(
            Path::new(r"\\?\C:\work\code\shop\tmp\copy"),
            Path::new("C:/work/code/shop/tmp/copy/.git"),
            Path::new("C:/work/code/shop/tmp/copy"),
            "",
            &live,
        ));
    }

    #[test]
    fn disconnection_check_refuses_links_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let copy = canonical(dir.path()).unwrap().join("copy");
        std::fs::create_dir_all(copy.join(".git/objects/info")).unwrap();
        let live = Path::new("/elsewhere/live");
        let ok = |config: &str, live: &[&Path]| {
            is_disconnected(&copy, &copy.join(".git"), &copy, config, live)
        };
        assert!(ok("[core]\n", &[live]));
        assert!(!ok("[remote \"origin\"]\n", &[live]));
        assert!(!ok(
            "[core]\n\thooksPath = /elsewhere/live/.git/hooks\n",
            &[live]
        ));
        assert!(!is_disconnected(
            &copy,
            Path::new("/elsewhere/live/.git"),
            &copy,
            "",
            &[live]
        ));
        assert!(!ok("", &[&copy.join("..")]));
        std::fs::write(copy.join(".git/commondir"), "../live/.git").unwrap();
        assert!(!ok("", &[live]));
        std::fs::remove_file(copy.join(".git/commondir")).unwrap();
        std::fs::write(copy.join(".git/objects/info/alternates"), "/elsewhere").unwrap();
        assert!(!ok("", &[live]));
    }

    #[test]
    fn tamma_refs_and_worktrees_are_left_out_of_the_live_fingerprint() {
        assert!(tamma_managed_ref("refs/heads/tamma/wf/wf-1"));
        assert!(tamma_managed_ref("refs/heads/tamma/wf-1"));
        assert!(tamma_managed_ref("refs/remotes/origin/tamma/wf/wf-1"));
        assert!(tamma_managed_ref("refs/tamma/cp/1/before"));
        assert!(!tamma_managed_ref("refs/heads/main"));
        assert!(!tamma_managed_ref("refs/heads/tamma-escape"));
        assert!(!tamma_managed_ref("refs/tags/tamma/wf/x"));
        let listing = "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\nworktree /home/t/worktrees/wt-1\nHEAD def\nbranch refs/heads/tamma/wf/1\n\nworktree /tmp/escape\nHEAD abc\ndetached\n";
        let kept = foreign_worktrees(listing, Some("/home/t/worktrees"));
        assert!(kept.contains("/repo"));
        assert!(kept.contains("/tmp/escape"));
        assert!(!kept.contains("wt-1"));
    }

    #[test]
    fn tree_listing_and_batches_parse() {
        let listing = b"100644 blob aaaa    12\tsrc/a b.css\x00160000 commit bbbb       -\tvendor/ui\x00120000 blob cccc       6\tlink\0";
        let entries = parse_ls_tree(listing);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].path, "src/a b.css");
        assert_eq!(entries[0].size, 12);
        assert_eq!(entries[1].kind, "commit");
        let batch = b"aaaa blob 3\nabc\ncccc blob 0\n\n";
        let parsed = parse_batch(batch).unwrap();
        assert_eq!(
            parsed,
            vec![
                ("aaaa".into(), b"abc".to_vec()),
                ("cccc".into(), Vec::new())
            ]
        );
        assert!(parse_batch(b"aaaa missing\n").is_none());
        assert!(parse_batch(b"aaaa blob 5\nab\n").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn writes_never_pass_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("copy");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("A")).unwrap();
        let entry = |path: &str, mode: &str| TreeEntry {
            mode: mode.into(),
            kind: "blob".into(),
            oid: "x".into(),
            size: 1,
            path: path.into(),
        };
        // A file (or symlink) whose folder is a symlink is skipped, not written through it.
        assert_eq!(
            write_entry(&root, &entry("A/x.css", "100644"), b"x"),
            Some(None)
        );
        assert_eq!(
            write_entry(&root, &entry("A/b/l", "120000"), b"/etc"),
            Some(None)
        );
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
        // An ordinary nested file is written.
        assert!(matches!(
            write_entry(&root, &entry("src/a.css", "100644"), b"x"),
            Some(Some(Expected::File { .. }))
        ));
        // A symlink can never replace something already written.
        assert_eq!(
            write_entry(&root, &entry("src/a.css", "120000"), b"/etc"),
            Some(None)
        );
    }

    #[test]
    fn tree_paths_cannot_leave_the_copy() {
        let root = Path::new("/copy");
        assert!(safe_join(root, "src/a.css").is_some());
        for bad in [
            "../x",
            "a/../../x",
            ".git/hooks/pre-commit",
            "a/.GIT/config",
            "",
            "a//b",
            r"a\..\b",
        ] {
            assert!(safe_join(root, bad).is_none(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_live_walk_never_follows_links_or_opens_special_files() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", root.join("node_modules/pkg/package.json"))
            .unwrap();
        std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
        std::os::unix::fs::symlink("/dev/zero", root.join("node_modules/.bin/tool")).unwrap();
        let fifo = root.join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        std::fs::write(root.join("big.bin"), vec![0u8; 64]).unwrap();

        let (done, finished) = std::sync::mpsc::channel();
        let root_owned = root.to_owned();
        std::thread::spawn(move || {
            let mut budget = LiveBudget {
                content: 16,
                entries: LIVE_ENTRY_BUDGET,
                truncated: false,
            };
            let mut out = Sha256::new();
            for entry in ["node_modules/", "pipe", "big.bin"] {
                describe_entry(&root_owned, entry, Shortcuts::Always, &mut budget, &mut out);
            }
            done.send(budget.content).unwrap();
        });
        let content_left = finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the walk blocked on a link or special file");
        // `big.bin` is past the content budget, so it was described, not read.
        assert_eq!(content_left, 16);
        let summary = describe_dependencies(
            root,
            &root.join("node_modules"),
            &mut LiveBudget {
                content: LIVE_CONTENT_BUDGET,
                entries: LIVE_ENTRY_BUDGET,
                truncated: false,
            },
        );
        assert!(summary.contains("package.json=->/dev/zero"), "{summary}");
        assert!(summary.contains(".bin/tool:l ->/dev/zero"), "{summary}");
    }

    #[cfg(unix)]
    #[test]
    fn linked_or_special_gitignore_files_are_never_read() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("rules"), "node_modules\n").unwrap();
        std::fs::create_dir_all(root.join("linked")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("rules"), root.join("linked/.gitignore"))
            .unwrap();
        std::fs::create_dir_all(root.join("piped")).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(root.join("piped/.gitignore"))
            .status()
            .unwrap();
        assert!(made.success());

        let (done, finished) = std::sync::mpsc::channel();
        let root_owned = root.to_owned();
        std::thread::spawn(move || {
            let linked = ignored_by_name(&root_owned, "linked", "linked/node_modules");
            let piped = ignored_by_name(&root_owned, "piped", "piped/node_modules");
            done.send((linked, piped)).unwrap();
        });
        let (linked, piped) = finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("reading a .gitignore blocked");
        // Neither gives rules, so both folders would be hashed in full.
        assert!(!linked);
        assert!(!piped);
        assert!(read_small_text(&root.join("linked/.gitignore"), 64).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn linked_packages_are_followed_only_inside_the_project() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let store = root.join("node_modules/.pnpm/pkg@1.0.0/node_modules/pkg");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("package.json"), r#"{"name":"pkg"}"#).unwrap();
        std::os::unix::fs::symlink(
            ".pnpm/pkg@1.0.0/node_modules/pkg",
            root.join("node_modules/pkg"),
        )
        .unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("package.json"), r#"{"name":"ext"}"#).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("node_modules/ext")).unwrap();

        let summarise = || {
            describe_dependencies(
                root,
                &root.join("node_modules"),
                &mut LiveBudget {
                    content: LIVE_CONTENT_BUDGET,
                    entries: LIVE_ENTRY_BUDGET,
                    truncated: false,
                },
            )
        };
        let before = summarise();
        let pkg = before
            .split('\t')
            .find(|line| line.starts_with("pkg:"))
            .unwrap();
        assert!(pkg.contains("package.json="), "{pkg}");
        let ext = before
            .split('\t')
            .find(|line| line.starts_with("ext:"))
            .unwrap();
        assert!(!ext.contains("package.json="), "{ext}");

        std::fs::write(
            store.join("package.json"),
            r#"{"name":"pkg","scripts":{"postinstall":"x"}}"#,
        )
        .unwrap();
        assert_ne!(
            summarise(),
            before,
            "a linked package's manifest edit is caught"
        );
    }

    #[test]
    fn submodule_folders_are_summarised_only_when_the_submodule_ignores_them() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let sub = "packages/ui";
        std::fs::create_dir_all(root.join(sub).join("web")).unwrap();
        std::fs::write(
            root.join(sub).join(".gitignore"),
            "# deps\nnode_modules\n/target/\n**/.cache\nweb/dist/\n!keep\n*.log\n",
        )
        .unwrap();
        std::fs::write(root.join(sub).join("web/.gitignore"), "/out/\n").unwrap();
        for ignored in [
            "packages/ui/node_modules",
            "packages/ui/web/node_modules",
            "packages/ui/target",
            "packages/ui/web/.cache",
            "packages/ui/web/dist",
            "packages/ui/web/out",
        ] {
            assert!(ignored_by_name(root, sub, ignored), "{ignored}");
        }
        for hashed in [
            // Not ignored, or ignored only by a rule anchored elsewhere.
            "packages/ui/dist",
            "packages/ui/web/target",
            "packages/ui/out",
            "packages/ui/build",
            // Outside the submodule.
            "packages/other/node_modules",
        ] {
            assert!(!ignored_by_name(root, sub, hashed), "{hashed}");
        }
    }

    #[test]
    fn submodule_git_folders_keep_settings_hooks_and_refs_in_the_fingerprint() {
        let modules = tempfile::tempdir().unwrap();
        for git_dir in ["packages/ui", "packages/ui/modules/nested", "logs"] {
            std::fs::create_dir_all(modules.path().join(git_dir)).unwrap();
            std::fs::write(modules.path().join(git_dir).join("HEAD"), "ref: x\n").unwrap();
        }
        let modules = modules.path();
        for kept in [
            "packages/ui/config",
            "packages/ui/hooks/pre-commit",
            "packages/ui/info/attributes",
            "packages/ui/HEAD",
            "packages/ui/refs/heads/main",
            "packages/ui/objects/info/alternates",
            "packages/ui/modules/nested/config",
            "indexes/config",
            // A submodule named `logs` is still hashed; only its own reflogs are not.
            "logs/config",
            "logs/hooks/pre-commit",
        ] {
            assert!(!module_git_skip(modules, kept), "{kept}");
        }
        for skipped in [
            "packages/ui/index",
            "packages/ui/logs/HEAD",
            "packages/ui/objects/pack/pack-1.pack",
            "packages/ui/objects/ab/cdef",
            "packages/ui/modules/nested/index",
            "packages/ui/modules/nested/objects/12/34",
            "logs/logs/HEAD",
        ] {
            assert!(module_git_skip(modules, skipped), "{skipped}");
        }
    }

    #[test]
    fn copy_git_fingerprint_ignores_only_the_index_objects_and_logs() {
        for skipped in [
            "index",
            "logs",
            "logs/HEAD",
            "objects/ab/cdef",
            "objects/pack",
        ] {
            assert!(copy_git_skip(skipped), "{skipped}");
        }
        for kept in [
            "HEAD",
            "config",
            "refs/heads/x",
            "hooks/pre-commit",
            "objects",
            "objects/info/alternates",
        ] {
            assert!(!copy_git_skip(kept), "{kept}");
        }
    }

    #[test]
    fn removal_handles_read_only_entries() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        let file = tree.join("sub/locked.txt");
        std::fs::write(&file, "x").unwrap();
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&file, permissions).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(tree.join("sub"), std::fs::Permissions::from_mode(0o500))
                .unwrap();
        }
        remove_path(&tree).unwrap();
        assert!(!tree.exists());
    }

    #[test]
    fn evidence_note_names_lfs_pointers_and_submodules_plainly() {
        assert_eq!(evidence_note(&CopyNotes::default()), None);
        let note = evidence_note(&CopyNotes {
            lfs_pointers: vec!["art/<hero>.png".into()],
            submodules: vec!["packages/ui".into()],
            skipped: Vec::new(),
        })
        .unwrap();
        assert!(note.contains("Git LFS"));
        assert!(note.contains("pointer files"));
        assert!(note.contains("packages/ui"));
        assert!(note.contains("submodules are not included"));
        assert!(!note.contains("<hero>"));
    }
}
