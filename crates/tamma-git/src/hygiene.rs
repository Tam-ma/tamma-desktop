//! Repository hygiene: which files in a checkout should not be in git.
//!
//! The scan matches **names only** with the shared list in `tamma-sensitive-paths`. It never
//! opens a file: Git lists the paths, and the only filesystem call is an `lstat` of `dir/.git`
//! to recognise a nested repository, which is skipped and never entered. Submodules (gitlinks)
//! are skipped too.
//!
//! Privacy by type: [`Findings`] carries paths and has no `Serialize`, so it can't end up in an
//! event, a log line, a Brain request or an IPC answer by accident. [`Report`] holds enums and
//! counts only, and is what everything outside this computer sees.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tamma_sensitive_paths::{classify, collapse_root, Category};

use crate::error::Result;
use crate::runner::{split_nul, Git};

/// Most paths kept per category in [`Findings`]. Counts stay exact.
pub const MAX_STORED_PATHS: usize = 1000;

/// Most pathspec bytes passed to one `git` call.
const ARGV_CHUNK_BYTES: usize = 16 * 1024;

/// What to scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Every tracked file plus every untracked file that isn't ignored.
    Full,
}

/// The `hygiene-check` step outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckOutcome {
    Clean,
    GapsFound,
    SecretStaged,
    SecretTracked,
    Failed,
}

impl CheckOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckOutcome::Clean => "clean",
            CheckOutcome::GapsFound => "gaps-found",
            CheckOutcome::SecretStaged => "secret-staged",
            CheckOutcome::SecretTracked => "secret-tracked",
            CheckOutcome::Failed => "failed",
        }
    }
}

/// Counts per category.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub secret: u64,
    pub generated: u64,
    pub local: u64,
}

impl Counts {
    fn add(&mut self, c: Category) {
        match c {
            Category::Secret => self.secret += 1,
            Category::Generated => self.generated += 1,
            Category::Local => self.local += 1,
        }
    }

    pub fn total(&self) -> u64 {
        self.secret + self.generated + self.local
    }
}

/// The shareable result: enums and counts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub outcome: CheckOutcome,
    pub counts: Counts,
    /// Secret files already tracked by git (they stay in history).
    pub tracked_secret: u64,
}

impl Report {
    pub fn failed() -> Report {
        Report {
            outcome: CheckOutcome::Failed,
            counts: Counts::default(),
            tracked_secret: 0,
        }
    }
}

/// One finding. Local only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Repository-relative path (`dir/` for a collapsed folder).
    pub path: String,
    pub category: Category,
    /// Tracked by git (otherwise untracked and not ignored).
    pub tracked: bool,
}

/// The paths behind a [`Report`]. Deliberately not `Serialize`: it never leaves this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Findings {
    pub items: Vec<Finding>,
    /// Nested repositories and submodules that were skipped.
    pub skipped_nested: u64,
}

#[derive(Default)]
struct Acc {
    counts: Counts,
    tracked_secret: u64,
    stored: Counts,
    seen_roots: HashSet<String>,
    findings: Findings,
}

impl Acc {
    fn add(&mut self, path: &str, tracked: bool) {
        let Some(category) = classify(Path::new(path)) else {
            return;
        };
        // A folder of build output or editor files counts once, however many files it holds.
        let path = match category {
            Category::Secret => path.to_owned(),
            _ => match collapse_root(path) {
                Some(root) => {
                    if !self.seen_roots.insert(root.clone()) {
                        return;
                    }
                    root
                }
                None => path.to_owned(),
            },
        };
        self.counts.add(category);
        if tracked && category == Category::Secret {
            self.tracked_secret += 1;
        }
        let stored = match category {
            Category::Secret => &mut self.stored.secret,
            Category::Generated => &mut self.stored.generated,
            Category::Local => &mut self.stored.local,
        };
        if (*stored as usize) < MAX_STORED_PATHS {
            *stored += 1;
            self.findings.items.push(Finding {
                path,
                category,
                tracked,
            });
        }
    }

    fn finish(self) -> (Report, Findings) {
        let outcome = if self.tracked_secret > 0 {
            CheckOutcome::SecretTracked
        } else if self.counts.total() > 0 {
            CheckOutcome::GapsFound
        } else {
            CheckOutcome::Clean
        };
        (
            Report {
                outcome,
                counts: self.counts,
                tracked_secret: self.tracked_secret,
            },
            self.findings,
        )
    }
}

/// A directory entry from `ls-files --others` that is its own repository.
fn is_nested_repo(repo: &Path, dir: &str) -> bool {
    std::fs::symlink_metadata(repo.join(dir).join(".git")).is_ok()
}

/// Scans `repo` (a working tree root) by name only.
pub fn scan(git: &Git, repo: &Path, scope: Scope) -> Result<(Report, Findings)> {
    match scope {
        Scope::Full => scan_full(git, repo),
    }
}

fn scan_full(git: &Git, repo: &Path) -> Result<(Report, Findings)> {
    let mut acc = Acc::default();

    // Tracked: `<mode> <oid> <stage>\t<path>`. Mode 160000 is a submodule.
    let tracked = git.cmd(repo).args(["ls-files", "-z", "-s"]).run()?.stdout;
    let mut seen = HashSet::new();
    for rec in split_nul(&tracked) {
        let Some(tab) = rec.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let (meta, path) = (&rec[..tab], &rec[tab + 1..]);
        let path = String::from_utf8_lossy(path).into_owned();
        if !seen.insert(path.clone()) {
            continue;
        }
        if meta.starts_with(b"160000 ") {
            acc.findings.skipped_nested += 1;
            continue;
        }
        acc.add(&path, true);
    }

    // Untracked and not ignored, with whole untracked folders collapsed to `dir/`.
    let others = git
        .cmd(repo)
        .args([
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
        ])
        .run()?
        .stdout;
    let mut expand = Vec::new();
    for rec in split_nul(&others) {
        let path = String::from_utf8_lossy(rec).into_owned();
        if path.ends_with('/') {
            if is_nested_repo(repo, &path) {
                acc.findings.skipped_nested += 1;
            } else if classify(Path::new(&path)).is_some() {
                acc.add(&path, false);
            } else {
                // A plain new folder: look inside it for secrets and build output.
                expand.push(path);
            }
        } else {
            acc.add(&path, false);
        }
    }
    if !expand.is_empty() {
        // Chunked so the command line stays well under Windows's 32 KB limit.
        let mut inner = Vec::new();
        let mut chunk: Vec<&str> = Vec::new();
        let mut bytes = 0;
        for (i, dir) in expand.iter().enumerate() {
            chunk.push(dir);
            bytes += dir.len() + 1;
            if bytes >= ARGV_CHUNK_BYTES || i + 1 == expand.len() {
                let out = git
                    .cmd(repo)
                    .args(["ls-files", "-z", "--others", "--exclude-standard", "--"])
                    .args(&chunk)
                    .run()?;
                inner.extend_from_slice(&out.stdout);
                chunk.clear();
                bytes = 0;
            }
        }
        for rec in split_nul(&inner) {
            let path = String::from_utf8_lossy(rec).into_owned();
            if path.ends_with('/') {
                // Git lists a nested repository as a folder and never enters it.
                acc.findings.skipped_nested += 1;
                continue;
            }
            acc.add(&path, false);
        }
    }
    Ok(acc.finish())
}
