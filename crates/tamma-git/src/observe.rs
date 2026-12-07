//! What changed in a checkout between two moments, read from the repository itself.
//!
//! [`RepoSnapshot::capture`] reads a checkout's state: its changed files with a size and
//! modification-time fingerprint (one `git status`), every ref (`git for-each-ref`), the length
//! of the `HEAD` and stash reflogs, `FETCH_HEAD`'s size and time, and the linked worktrees.
//! [`RepoSnapshot::changes_since`] compares two snapshots and names what happened: files created,
//! modified, deleted, renamed or restored; commits (sha, parents, branch); branch
//! create, delete and switch; merge, rebase, reset, tag, stash; fetch, pull and push; worktree
//! add and remove. Nothing here parses a command: a change made by any program is seen the same
//! way. Never content: no diffs, no file contents, no reflog author names or emails, and remote
//! refs are named by remote and branch, never by URL.
//!
//! The checkout belongs to an agent, so it is untrusted:
//! - its git folders must be the checkout's own: `.git` is a real folder, or a linked worktree's
//!   `.git` file whose worktree registration points back at it; no link anywhere on that path.
//!   Every command is then pinned to those folders (`--git-dir`, `--work-tree`);
//! - every git command goes through [`guarded`] (no file-system monitor, filter driver,
//!   signature program, replace refs or maintenance), and `git status` skips submodules;
//! - git metadata files are read with a size bound, never through a link, and their text is
//!   never recorded (a linked worktree's path is taken only when it points back);
//! - commit messages are never read.
//!
//! What a snapshot cannot see is documented in `docs/spec/ACT-EVENTS.md` ("Git: what can't be
//! detected").

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::repo_guard;
use crate::runner::{split_nul, Git};

/// Bound on each git read a snapshot makes.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Largest `git status` output read (a checkout with more changed files is marked truncated).
const MAX_STATUS_BYTES: usize = 8 * 1024 * 1024;
/// Most new commits listed per moved branch.
const MAX_COMMITS: usize = 50;
/// Largest `for-each-ref` output read; a checkout with more refs isn't read at all (a partial
/// ref list would look like deleted branches).
const MAX_REFS_BYTES: usize = 4 * 1024 * 1024;
/// Most of a reflog read after the previous read (its tail).
const MAX_REFLOG_BYTES: u64 = 1024 * 1024;
/// Largest git metadata file read whole (`gitdir`, a worktree's `.git` file, the stash log).
const MAX_META_BYTES: u64 = 64 * 1024;

/// One changed path as `git status` reports it, with a fingerprint of the file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Dirty {
    /// The two-letter status (`??` for untracked, `.M`, `D.`, `R.`, …).
    code: String,
    /// The original path of a rename.
    from: Option<String>,
    /// The file's fingerprint, `None` when it is gone.
    print: Option<Print>,
}

/// A checkout's state at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoSnapshot {
    root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    /// `HEAD`'s commit (`None` before the first commit).
    pub head: Option<String>,
    /// The branch `HEAD` is on (`None` when detached).
    pub branch: Option<String>,
    /// Every ref: full name to object id.
    refs: BTreeMap<String, String>,
    dirty: BTreeMap<String, Dirty>,
    /// The status output was larger than read.
    pub truncated: bool,
    /// Byte lengths of the `HEAD` and stash reflogs.
    head_log: u64,
    stash_log: u64,
    fetch_head: Option<(u64, SystemTime)>,
    worktrees: BTreeSet<String>,
}

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileKind {
    Created,
    Modified,
    Deleted,
    Renamed,
    /// Back to its committed state (a checkout, restore or stash took the change away).
    Restored,
}

impl FileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FileKind::Created => "created",
            FileKind::Modified => "modified",
            FileKind::Deleted => "deleted",
            FileKind::Renamed => "renamed",
            FileKind::Restored => "restored",
        }
    }
}

/// One changed file, by path relative to the checkout.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileChange {
    pub path: String,
    pub kind: FileKind,
    /// The original path of a rename.
    pub from: Option<String>,
}

/// One remote-tracking branch that moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    pub remote: String,
    pub branch: String,
    /// Before (`None`: new).
    pub from: Option<String>,
    /// After (`None`: deleted).
    pub to: Option<String>,
}

/// One thing that happened in the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoChange {
    Files(Vec<FileChange>),
    Committed {
        sha: String,
        parents: Vec<String>,
        branch: Option<String>,
        /// `commit`, `amend`, `merge`, `cherry-pick`, `revert`, `rebase` or `pull`.
        via: &'static str,
        /// More new commits on this branch than [`MAX_COMMITS`]: this, the first (oldest)
        /// listed, has older new commits before it that aren't listed.
        truncated: bool,
    },
    BranchCreated {
        branch: String,
        sha: String,
    },
    BranchDeleted {
        branch: String,
        sha: String,
    },
    BranchSwitched {
        from: Option<String>,
        to: Option<String>,
        sha: Option<String>,
    },
    Merged {
        branch: Option<String>,
        from: Option<String>,
        to: String,
        fast_forward: bool,
    },
    Rebased {
        branch: Option<String>,
        from: Option<String>,
        to: String,
    },
    Reset {
        branch: Option<String>,
        from: Option<String>,
        to: String,
    },
    Tagged {
        tag: String,
        sha: Option<String>,
        deleted: bool,
    },
    Stashed {
        /// `push` or `drop` (a pop is a drop plus the files it brings back).
        op: &'static str,
        /// Entries left (`None` when the stash log is too large to count).
        count: Option<usize>,
    },
    Fetched {
        refs: Vec<RemoteRef>,
    },
    Pulled {
        branch: Option<String>,
        from: Option<String>,
        to: Option<String>,
    },
    Pushed {
        remote: String,
        branch: String,
        sha: Option<String>,
        deleted: bool,
    },
    WorktreeAdded {
        path: String,
    },
    WorktreeRemoved {
        path: String,
    },
}

/// `git` with the guarded defaults for a checkout an agent controls: [`repo_guard::for_checks`]
/// (every filter driver off, no fsmonitor, no replace refs, no maintenance) and no signature
/// verification program. `None` when the checkout can't be read safely (for example, grafts).
fn guarded(git: &Git, root: &Path) -> Option<Git> {
    Some(
        repo_guard::for_checks(git, root, false)
            .ok()?
            .with_defaults(["-c", "log.showSignature=false"]),
    )
}

/// [`guarded`] git pinned to the checkout's own folders, after checking they are its own
/// ([`own_git_dirs`]). `None` when they aren't.
fn pinned(git: &Git, root: &Path, git_dir: &Path, common_dir: &Path) -> Option<Git> {
    let top = top_of(root)?;
    if !own_git_dirs(&top, git_dir, common_dir) {
        return None;
    }
    let mut dir_arg = std::ffi::OsString::from("--git-dir=");
    dir_arg.push(git_dir);
    let mut tree_arg = std::ffi::OsString::from("--work-tree=");
    tree_arg.push(&top);
    Some(guarded(git, root)?.with_defaults([dir_arg, tree_arg]))
}

fn git_path(git: &Git, root: &Path, what: &str) -> Option<PathBuf> {
    let out = git
        .cmd(root)
        .args(["rev-parse", "--path-format=absolute", what])
        .timeout(READ_TIMEOUT)
        .run_allow_fail()
        .ok()?;
    (out.success() && !out.text().is_empty()).then(|| PathBuf::from(out.text()))
}

/// A regular file's length, never through a link (a link counts as absent).
fn file_len(path: &Path) -> u64 {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map_or(0, |m| m.len())
}

/// `path` opened for reading, never through a link, and only when the opened handle is a regular
/// file: the checks are made on what was opened, so a swap after them changes nothing.
fn open_no_follow(path: &Path) -> Option<(std::fs::File, u64)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // No link, and no blocking on a FIFO put where a file was.
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself, which then isn't a regular file.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then_some((file, meta.len()))
}

/// A small regular file's text, never through a link and never past [`MAX_META_BYTES`].
fn read_meta(path: &Path) -> Option<String> {
    use std::io::Read;
    let (file, len) = open_no_follow(path)?;
    if len > MAX_META_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_META_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAX_META_BYTES).then_some(text)
}

/// Whether `path` is a real folder (not a link to one).
fn real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (
        tamma_core::paths::canonicalize(a),
        tamma_core::paths::canonicalize(b),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The checkout's top folder: `root` or the nearest folder above it with a `.git` entry.
fn top_of(root: &Path) -> Option<PathBuf> {
    root.ancestors()
        .find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())
        .map(Path::to_path_buf)
}

/// Whether `git_dir` and `common_dir` are the checkout's own: `top/.git` is a real folder that
/// is both, or `top/.git` is a small file and `git_dir` is a worktree registration
/// (`<common_dir>/worktrees/<name>`) whose `gitdir` points back at that file. No link on the way.
fn own_git_dirs(top: &Path, git_dir: &Path, common_dir: &Path) -> bool {
    let dot = top.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot) else {
        return false;
    };
    if meta.is_dir() {
        return same_path(&dot, git_dir) && same_path(&dot, common_dir);
    }
    if !meta.is_file() || meta.len() > MAX_META_BYTES {
        return false;
    }
    let registered = git_dir
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n == "worktrees"));
    let Some(worktrees) = registered else {
        return false;
    };
    real_dir(common_dir)
        && real_dir(worktrees)
        && real_dir(git_dir)
        && worktrees.parent().is_some_and(|c| same_path(c, common_dir))
        && read_meta(&git_dir.join("gitdir"))
            .is_some_and(|back| same_path(Path::new(back.trim()), &dot))
}

/// The linked worktrees registered in `common_dir`: each one's folder, taken only when its
/// registration points at a `.git` file that points back at the registration. Anything else
/// (a link, a large or unrelated file) is skipped and none of its text is read out.
fn linked_worktrees(common_dir: &Path) -> BTreeSet<String> {
    let dir = common_dir.join("worktrees");
    if !real_dir(&dir) {
        return BTreeSet::new();
    }
    std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| real_dir(&e.path()))
        .filter_map(|e| {
            let registration = e.path();
            let gitdir = read_meta(&registration.join("gitdir"))?;
            let dot = PathBuf::from(gitdir.trim());
            let back = read_meta(&dot)?;
            let points = back.trim().strip_prefix("gitdir:")?.trim().to_owned();
            if !same_path(Path::new(&points), &registration) {
                return None;
            }
            Some(dot.parent()?.to_string_lossy().into_owned())
        })
        .collect()
}

/// The newline-terminated lines of a file's bytes from `since` on, at most the last
/// [`MAX_REFLOG_BYTES`]; never through a link.
fn tail_lines(path: &Path, since: u64) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};
    let Some((mut f, len)) = open_no_follow(path) else {
        return Vec::new();
    };
    // A shorter log than before was rewritten: read its tail.
    let start = if since > len { 0 } else { since }.max(len.saturating_sub(MAX_REFLOG_BYTES));
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err() || f.take(len - start).read_to_end(&mut buf).is_err()
    {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    // Started inside a line (the tail cut): its first part isn't a whole entry.
    if start != since && start > 0 {
        lines.drain(..1.min(lines.len()));
    }
    lines
}

/// A file's size and modification time and, on unix, its change time and file id: a program
/// can set a file's modification time back, but not its change time, so an edit that keeps the
/// size and the modification time still changes the print. (Windows has no such time.)
type Print = (u64, u128, i128, u64);

fn fingerprint(path: &Path) -> Option<Print> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    let (changed, id) = {
        use std::os::unix::fs::MetadataExt;
        (
            i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
            meta.ino(),
        )
    };
    #[cfg(not(unix))]
    let (changed, id) = (0, 0);
    Some((meta.len(), ns, changed, id))
}

fn parse_status(
    bytes: &[u8],
    root: &Path,
) -> (Option<String>, Option<String>, BTreeMap<String, Dirty>) {
    let mut head = None;
    let mut branch = None;
    let mut dirty = BTreeMap::new();
    let mut entries = split_nul(bytes);
    while let Some(raw) = entries.next() {
        let line = String::from_utf8_lossy(raw);
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            head = (oid != "(initial)").then(|| oid.to_owned());
            continue;
        }
        if let Some(name) = line.strip_prefix("# branch.head ") {
            branch = (name != "(detached)").then(|| name.to_owned());
            continue;
        }
        let (code, path, from) = match line.chars().next() {
            Some('?') => ("??".to_owned(), line[2..].to_owned(), None),
            // `1 XY sub mH mI mW hH hI path`
            Some('1') => match line.splitn(9, ' ').collect::<Vec<_>>().as_slice() {
                [_, xy, _, _, _, _, _, _, path] => ((*xy).to_owned(), (*path).to_owned(), None),
                _ => continue,
            },
            // `2 XY sub mH mI mW hH hI Xscore path` then the original path as its own entry.
            Some('2') => match line.splitn(10, ' ').collect::<Vec<_>>().as_slice() {
                [_, xy, _, _, _, _, _, _, _, path] => {
                    let from = entries
                        .next()
                        .map(|o| String::from_utf8_lossy(o).into_owned());
                    ((*xy).to_owned(), (*path).to_owned(), from)
                }
                _ => continue,
            },
            // `u XY sub m1 m2 m3 mW h1 h2 h3 path`
            Some('u') => match line.splitn(11, ' ').collect::<Vec<_>>().as_slice() {
                [_, xy, _, _, _, _, _, _, _, _, path] => {
                    ((*xy).to_owned(), (*path).to_owned(), None)
                }
                _ => continue,
            },
            _ => continue,
        };
        let print = fingerprint(&root.join(&path));
        dirty.insert(path, Dirty { code, from, print });
    }
    (head, branch, dirty)
}

/// Whether `root` is inside a git checkout: it, or a folder above it, has a `.git` entry. A
/// checkout found this way may still be one [`RepoSnapshot::capture`] refuses or can't read.
pub fn in_checkout(root: &Path) -> bool {
    top_of(root).is_some()
}

impl RepoSnapshot {
    /// Reads the checkout at `root`. `None` when `root` is not inside a git checkout
    /// ([`in_checkout`]) or git cannot read it.
    pub fn capture(git: &Git, root: &Path) -> Option<RepoSnapshot> {
        let top = top_of(root)?;
        let git_dir = git_path(git, &top, "--git-dir")?;
        let common_dir = git_path(git, &top, "--git-common-dir")?;
        Self::capture_with(git, root, git_dir, common_dir)
    }

    /// Reads the checkout again, reusing the folders found by [`Self::capture`].
    pub fn recapture(&self, git: &Git) -> Option<RepoSnapshot> {
        Self::capture_with(
            git,
            &self.root,
            self.git_dir.clone(),
            self.common_dir.clone(),
        )
    }

    fn capture_with(
        git: &Git,
        root: &Path,
        git_dir: PathBuf,
        common_dir: PathBuf,
    ) -> Option<RepoSnapshot> {
        // Checked again on every capture: the agent may have replaced `.git` or added a filter.
        let git = &pinned(git, root, &git_dir, &common_dir)?;
        let (status, truncated) = git
            .cmd(root)
            .args([
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=all",
            ])
            .timeout(READ_TIMEOUT)
            .run_allow_fail_bounded(MAX_STATUS_BYTES)
            .ok()?;
        if !status.success() {
            return None;
        }
        let (head, branch, dirty) = parse_status(&status.stdout, root);
        let (refs_out, refs_cut) = git
            .cmd(root)
            .args(["for-each-ref", "--format=%(objectname) %(refname)"])
            .timeout(READ_TIMEOUT)
            .run_allow_fail_bounded(MAX_REFS_BYTES)
            .ok()?;
        if refs_cut || !refs_out.success() {
            return None;
        }
        let refs = String::from_utf8_lossy(&refs_out.stdout)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(oid, name)| (name.to_owned(), oid.to_owned()))
            .collect();
        let fetch_head = std::fs::symlink_metadata(common_dir.join("FETCH_HEAD"))
            .ok()
            .filter(std::fs::Metadata::is_file)
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        let worktrees = linked_worktrees(&common_dir);
        Some(RepoSnapshot {
            root: root.to_path_buf(),
            head_log: file_len(&git_dir.join("logs/HEAD")),
            stash_log: file_len(&common_dir.join("logs/refs/stash")),
            git_dir,
            common_dir,
            head,
            branch,
            refs,
            dirty,
            truncated,
            fetch_head,
            worktrees,
        })
    }

    /// The checkout this snapshot read.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The `HEAD` reflog operations (`commit`, `reset`, `rebase`, …) after `since` lines, with
    /// the commit each one landed on. Names and emails in the reflog are never read out.
    fn reflog_ops(&self, since: u64) -> Vec<(String, String)> {
        tail_lines(&self.git_dir.join("logs/HEAD"), since)
            .iter()
            .filter_map(|line| {
                let (head, message) = line.split_once('\t')?;
                let new = head.split(' ').nth(1)?.to_owned();
                let op = message.split(':').next().unwrap_or_default();
                Some((op.trim().to_owned(), new))
            })
            .collect()
    }

    /// The commits reachable from `tip` and from none of `before`, oldest first, at most
    /// [`MAX_COMMITS`]; the flag says more exist. The revisions go to git on stdin, so any number
    /// of refs fits. Commit messages are never read.
    fn new_commits(
        &self,
        git: &Git,
        tip: &str,
        before: &[&String],
    ) -> (Vec<(String, Vec<String>)>, bool) {
        let mut revs = format!("{tip}\n");
        for old in before {
            revs.push('^');
            revs.push_str(old);
            revs.push('\n');
        }
        let out = git
            .cmd(&self.root)
            .args(["log", "-z", "--format=%H%x1f%P", "--stdin"])
            .arg(format!("--max-count={}", MAX_COMMITS + 1))
            .stdin(revs.into_bytes())
            .timeout(READ_TIMEOUT)
            .run_allow_fail();
        let Ok(out) = out
            .map_err(|_| ())
            .and_then(|o| if o.success() { Ok(o) } else { Err(()) })
        else {
            return (Vec::new(), false);
        };
        let mut commits: Vec<_> = split_nul(&out.stdout)
            .filter_map(|raw| {
                let rec = String::from_utf8_lossy(raw);
                let (sha, parents) = rec.trim_start_matches('\n').split_once('\u{1f}')?;
                let parents = parents.split_whitespace().map(str::to_owned).collect();
                Some((sha.to_owned(), parents))
            })
            .collect();
        let more = commits.len() > MAX_COMMITS;
        commits.truncate(MAX_COMMITS);
        commits.reverse();
        (commits, more)
    }

    /// What happened between `before` and this snapshot. `None` when the checkout's git folders
    /// are no longer its own (replaced since this snapshot was read), so nothing can be compared.
    pub fn changes_since(&self, before: &RepoSnapshot, git: &Git) -> Option<Vec<RepoChange>> {
        let mut out = Vec::new();
        let git = &pinned(git, &self.root, &self.git_dir, &self.common_dir)?;
        let ops = self.reflog_ops(before.head_log.min(self.head_log));
        let op_of = |sha: &str| {
            ops.iter()
                .rev()
                .find(|(_, new)| new == sha)
                .map(|(op, _)| op.as_str())
        };
        let saw = |prefix: &str| ops.iter().any(|(op, _)| op.starts_with(prefix));

        // Branches: created, deleted, moved (commits, merges, rebases, resets).
        let heads = |s: &RepoSnapshot| -> BTreeMap<String, String> {
            s.refs
                .iter()
                .filter_map(|(k, v)| Some((k.strip_prefix("refs/heads/")?.to_owned(), v.clone())))
                .collect()
        };
        let (old_heads, new_heads) = (heads(before), heads(self));
        let old_tips: Vec<&String> = before.refs.values().collect();
        let mut committed = false;
        for (branch, sha) in &new_heads {
            match old_heads.get(branch) {
                None => out.push(RepoChange::BranchCreated {
                    branch: branch.clone(),
                    sha: sha.clone(),
                }),
                Some(old) if old == sha => continue,
                Some(_) => {}
            }
            let from = old_heads.get(branch).cloned();
            let (commits, more) = self.new_commits(git, sha, &old_tips);
            for (i, (sha, parents)) in commits.into_iter().enumerate() {
                committed = true;
                let via = match op_of(&sha) {
                    Some(op) if op.starts_with("commit (amend)") => "amend",
                    Some(op) if op.starts_with("commit (merge)") || op.starts_with("merge") => {
                        "merge"
                    }
                    Some(op) if op.starts_with("cherry-pick") => "cherry-pick",
                    Some(op) if op.starts_with("revert") => "revert",
                    Some(op) if op.starts_with("rebase") => "rebase",
                    Some(op) if op.starts_with("pull") => "pull",
                    _ if parents.len() > 1 => "merge",
                    _ => "commit",
                };
                out.push(RepoChange::Committed {
                    sha,
                    parents,
                    branch: Some(branch.clone()),
                    via,
                    truncated: more && i == 0,
                });
            }
            let Some(old) = from else { continue };
            let current = self.branch.as_deref() == Some(branch.as_str());
            let descends = git.is_ancestor(&self.root, &old, sha).unwrap_or(false);
            let to = sha.clone();
            let branch = Some(branch.clone());
            if current && saw("rebase") {
                out.push(RepoChange::Rebased {
                    branch,
                    from: Some(old),
                    to,
                });
            } else if current && saw("pull") {
                out.push(RepoChange::Pulled {
                    branch,
                    from: Some(old),
                    to: Some(to),
                });
            } else if current && saw("merge") {
                let fast_forward =
                    !ops.iter().any(|(op, _)| op.starts_with("commit (merge)")) && descends;
                out.push(RepoChange::Merged {
                    branch,
                    from: Some(old),
                    to,
                    fast_forward,
                });
            } else if !descends && current && saw("commit (amend)") {
                // An amend replaces the tip: named by its `amend` commit.
            } else if !descends || current && saw("reset") {
                // A tip that moved off its history, or a reset recorded in the reflog.
                out.push(RepoChange::Reset {
                    branch,
                    from: Some(old),
                    to,
                });
            }
        }
        for (branch, sha) in &old_heads {
            if !new_heads.contains_key(branch) {
                out.push(RepoChange::BranchDeleted {
                    branch: branch.clone(),
                    sha: sha.clone(),
                });
            }
        }
        // Detached HEAD moves are seen through the reflog only.
        if self.branch.is_none() && before.branch.is_none() && self.head != before.head {
            if let Some(to) = self.head.clone() {
                if saw("reset") {
                    out.push(RepoChange::Reset {
                        branch: None,
                        from: before.head.clone(),
                        to,
                    });
                } else if saw("rebase") {
                    out.push(RepoChange::Rebased {
                        branch: None,
                        from: before.head.clone(),
                        to,
                    });
                }
            }
        }
        if self.branch != before.branch {
            out.push(RepoChange::BranchSwitched {
                from: before.branch.clone(),
                to: self.branch.clone(),
                sha: self.head.clone(),
            });
        }

        // Tags.
        let tags = |s: &RepoSnapshot| -> BTreeMap<String, String> {
            s.refs
                .iter()
                .filter_map(|(k, v)| Some((k.strip_prefix("refs/tags/")?.to_owned(), v.clone())))
                .collect()
        };
        let (old_tags, new_tags) = (tags(before), tags(self));
        for (tag, sha) in &new_tags {
            if old_tags.get(tag) != Some(sha) {
                out.push(RepoChange::Tagged {
                    tag: tag.clone(),
                    sha: Some(sha.clone()),
                    deleted: false,
                });
            }
        }
        for tag in old_tags.keys().filter(|t| !new_tags.contains_key(*t)) {
            out.push(RepoChange::Tagged {
                tag: tag.clone(),
                sha: None,
                deleted: true,
            });
        }

        // Stash.
        if self.stash_log != before.stash_log
            || self.refs.get("refs/stash") != before.refs.get("refs/stash")
        {
            let op = if self.stash_log > before.stash_log {
                "push"
            } else {
                "drop"
            };
            let count = read_meta(&self.common_dir.join("logs/refs/stash"))
                .map(|t| t.lines().count())
                .or((self.stash_log == 0).then_some(0));
            out.push(RepoChange::Stashed { op, count });
        }

        // Remotes: a fetch rewrites FETCH_HEAD; a push moves a tracking ref without it.
        let remotes = |s: &RepoSnapshot| -> BTreeMap<String, String> {
            s.refs
                .iter()
                .filter(|(k, _)| !k.ends_with("/HEAD"))
                .filter_map(|(k, v)| Some((k.strip_prefix("refs/remotes/")?.to_owned(), v.clone())))
                .collect()
        };
        let (old_remotes, new_remotes) = (remotes(before), remotes(self));
        let keys: BTreeSet<&String> = old_remotes.keys().chain(new_remotes.keys()).collect();
        let moved: Vec<RemoteRef> = keys
            .into_iter()
            .filter(|k| old_remotes.get(*k) != new_remotes.get(*k))
            .filter_map(|k| {
                let (remote, branch) = k.split_once('/')?;
                Some(RemoteRef {
                    remote: remote.to_owned(),
                    branch: branch.to_owned(),
                    from: old_remotes.get(k).cloned(),
                    to: new_remotes.get(k).cloned(),
                })
            })
            .collect();
        let fetched = self.fetch_head != before.fetch_head && self.fetch_head.is_some();
        if fetched {
            out.push(RepoChange::Fetched { refs: moved });
            if saw("pull") && !out.iter().any(|c| matches!(c, RepoChange::Pulled { .. })) {
                out.push(RepoChange::Pulled {
                    branch: self.branch.clone(),
                    from: before.head.clone(),
                    to: self.head.clone(),
                });
            }
        } else {
            for r in moved {
                out.push(RepoChange::Pushed {
                    deleted: r.to.is_none(),
                    remote: r.remote,
                    branch: r.branch,
                    sha: r.to,
                });
            }
        }

        // Worktrees.
        for path in self.worktrees.difference(&before.worktrees) {
            out.push(RepoChange::WorktreeAdded { path: path.clone() });
        }
        for path in before.worktrees.difference(&self.worktrees) {
            out.push(RepoChange::WorktreeRemoved { path: path.clone() });
        }

        // Files.
        let mut files = Vec::new();
        for (path, now) in &self.dirty {
            let kind = match before.dirty.get(path) {
                Some(was) if was == now => continue,
                _ if now.code.contains('D') || now.print.is_none() => FileKind::Deleted,
                _ if now.from.is_some() => FileKind::Renamed,
                None if now.code == "??" || now.code.contains('A') => FileKind::Created,
                _ => FileKind::Modified,
            };
            files.push(FileChange {
                path: path.clone(),
                kind,
                from: now.from.clone(),
            });
        }
        for (path, was) in &before.dirty {
            if self.dirty.contains_key(path) {
                continue;
            }
            // Committed changes are named by the commit; a gone untracked file was deleted.
            let kind = if was.code == "??" {
                if fingerprint(&self.root.join(path)).is_some() {
                    continue;
                }
                FileKind::Deleted
            } else if committed {
                continue;
            } else {
                FileKind::Restored
            };
            files.push(FileChange {
                path: path.clone(),
                kind,
                from: None,
            });
        }
        if !files.is_empty() {
            files.sort();
            out.push(RepoChange::Files(files));
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_read_only_from_a_regular_file_within_its_bound() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gitdir");
        std::fs::write(&file, "ok\n").unwrap();
        assert_eq!(read_meta(&file).as_deref(), Some("ok\n"));

        let big = dir.path().join("big");
        std::fs::write(&big, vec![b'a'; MAX_META_BYTES as usize + 1]).unwrap();
        assert_eq!(read_meta(&big), None, "over the bound");

        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(read_meta(&link), None, "never through a link");
            assert!(tail_lines(&link, 0).is_empty(), "never through a link");

            // A FIFO where a file was neither blocks nor reads.
            let fifo = dir.path().join("fifo");
            nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
            assert_eq!(read_meta(&fifo), None);
            assert!(tail_lines(&fifo, 0).is_empty());
        }
        assert_eq!(read_meta(dir.path()), None, "a folder is not a file");
    }
}
