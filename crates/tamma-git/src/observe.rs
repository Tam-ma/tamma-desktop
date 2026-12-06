//! What changed in a checkout between two moments, read from the repository itself.
//!
//! [`RepoSnapshot::capture`] reads a checkout's state: its changed files with a size and
//! modification-time fingerprint (one `git status`), every ref (`git for-each-ref`), the length
//! of the `HEAD` and stash reflogs, `FETCH_HEAD`'s size and time, and the linked worktrees.
//! [`RepoSnapshot::changes_since`] compares two snapshots and names what happened: files created,
//! modified, deleted, renamed or restored; commits (sha, parents, branch, subject line); branch
//! create, delete and switch; merge, rebase, reset, tag, stash; fetch, pull and push; worktree
//! add and remove. Nothing here parses a command: a change made by any program is seen the same
//! way. Never content: no diffs, no file contents, no reflog author names or emails, and remote
//! refs are named by remote and branch, never by URL.
//!
//! The checkout belongs to an agent, so its own git settings are untrusted: every git command a
//! snapshot runs goes through [`guarded`] (no file-system monitor, filter driver, signature
//! program, replace refs or maintenance), and `git status` skips submodules.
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

/// One changed path as `git status` reports it, with a fingerprint of the file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Dirty {
    /// The two-letter status (`??` for untracked, `.M`, `D.`, `R.`, …).
    code: String,
    /// The original path of a rename.
    from: Option<String>,
    /// `(size, modified ns)` of the file, `None` when it is gone.
    print: Option<(u64, u128)>,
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
    head_log: usize,
    stash_log: usize,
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
        subject: String,
        /// `commit`, `amend`, `merge`, `cherry-pick`, `revert`, `rebase` or `pull`.
        via: &'static str,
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
        count: usize,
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

fn git_path(git: &Git, root: &Path, what: &str) -> Option<PathBuf> {
    let out = git
        .cmd(root)
        .args(["rev-parse", "--path-format=absolute", what])
        .timeout(READ_TIMEOUT)
        .run_allow_fail()
        .ok()?;
    (out.success() && !out.text().is_empty()).then(|| PathBuf::from(out.text()))
}

fn lines_in(path: &Path) -> usize {
    std::fs::read(path)
        .map(|b| b.iter().filter(|c| **c == b'\n').count())
        .unwrap_or(0)
}

fn fingerprint(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), ns))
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

impl RepoSnapshot {
    /// Reads the checkout at `root`. `None` when `root` is not inside a git checkout or git
    /// cannot read it.
    pub fn capture(git: &Git, root: &Path) -> Option<RepoSnapshot> {
        let git_dir = git_path(git, root, "--git-dir")?;
        let common_dir = git_path(git, root, "--git-common-dir").unwrap_or_else(|| git_dir.clone());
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
        // Read again on every capture: the agent may have added a filter since the last one.
        let git = &guarded(git, root)?;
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
        let refs_out = git
            .cmd(root)
            .args(["for-each-ref", "--format=%(objectname) %(refname)"])
            .timeout(READ_TIMEOUT)
            .run_allow_fail()
            .ok()?;
        let refs = String::from_utf8_lossy(&refs_out.stdout)
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(oid, name)| (name.to_owned(), oid.to_owned()))
            .collect();
        let fetch_head = std::fs::metadata(common_dir.join("FETCH_HEAD"))
            .ok()
            .and_then(|m| Some((m.len(), m.modified().ok()?)));
        let worktrees = std::fs::read_dir(common_dir.join("worktrees"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| std::fs::read_to_string(e.path().join("gitdir")).ok())
            .map(|p| {
                let p = p.trim();
                p.strip_suffix("/.git")
                    .or_else(|| p.strip_suffix("\\.git"))
                    .unwrap_or(p)
                    .to_owned()
            })
            .collect();
        Some(RepoSnapshot {
            root: root.to_path_buf(),
            head_log: lines_in(&git_dir.join("logs/HEAD")),
            stash_log: lines_in(&common_dir.join("logs/refs/stash")),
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
    fn reflog_ops(&self, since: usize) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(self.git_dir.join("logs/HEAD")).unwrap_or_default();
        text.lines()
            .skip(since)
            .filter_map(|line| {
                let (head, message) = line.split_once('\t')?;
                let new = head.split(' ').nth(1)?.to_owned();
                let op = message.split(':').next().unwrap_or_default();
                Some((op.trim().to_owned(), new))
            })
            .collect()
    }

    fn new_commits(
        &self,
        git: &Git,
        tip: &str,
        before: &[&String],
    ) -> Vec<(String, Vec<String>, String)> {
        let Some(git) = guarded(git, &self.root) else {
            return Vec::new();
        };
        let mut cmd = git
            .cmd(&self.root)
            .args(["log", "-z", "--format=%H%x1f%P%x1f%s"])
            .arg(format!("--max-count={MAX_COMMITS}"))
            .arg("--end-of-options")
            .arg(tip);
        for old in before {
            cmd = cmd.arg(format!("^{old}"));
        }
        let Ok(out) = cmd.timeout(READ_TIMEOUT).run_allow_fail() else {
            return Vec::new();
        };
        let mut commits: Vec<_> = split_nul(&out.stdout)
            .filter_map(|raw| {
                let rec = String::from_utf8_lossy(raw);
                let mut parts = rec.trim_start_matches('\n').splitn(3, '\u{1f}');
                let sha = parts.next()?.to_owned();
                let parents = parts
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                let subject = tamma_core::act_events::clip(
                    parts.next().unwrap_or_default(),
                    tamma_core::act_events::MAX_NAME_CHARS,
                );
                Some((sha, parents, subject))
            })
            .collect();
        commits.reverse();
        commits
    }

    /// What happened between `before` and this snapshot.
    pub fn changes_since(&self, before: &RepoSnapshot, git: &Git) -> Vec<RepoChange> {
        let mut out = Vec::new();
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
            for (sha, parents, subject) in self.new_commits(git, sha, &old_tips) {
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
                    subject,
                    via,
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
            out.push(RepoChange::Stashed {
                op,
                count: self.stash_log,
            });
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
        out
    }
}
