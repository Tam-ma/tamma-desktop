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
pub use tamma_sensitive_paths::Category;
use tamma_sensitive_paths::{classify, collapse_root};

use crate::error::{GitError, Result};
use crate::runner::{split_nul, Git, GitCmd};

/// Every hygiene `git` call. Paths are literal: `routes/[id]/.env` must not match
/// `routes/i/.env` as a glob.
fn cmd<'a>(git: &'a Git, repo: &Path) -> GitCmd<'a> {
    git.cmd(repo).env("GIT_LITERAL_PATHSPECS", "1")
}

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
struct Acc<'a> {
    skip: Option<&'a dyn Fn(&str) -> bool>,
    counts: Counts,
    tracked_secret: u64,
    stored: Counts,
    seen_roots: HashSet<String>,
    findings: Findings,
}

impl Acc<'_> {
    fn add(&mut self, path: &str, tracked: bool) {
        let Some(category) = classify(Path::new(path)) else {
            return;
        };
        if self.skip.is_some_and(|skip| skip(path)) {
            return;
        }
        // A folder of build output or editor files counts once, however many files it holds.
        let path = match category {
            Category::Secret => path.to_owned(),
            _ => match collapse_root(path) {
                Some(root) => {
                    // "Keep tracked" on a folder is stored for the folder, not its files.
                    if self.skip.is_some_and(|skip| skip(&root)) {
                        return;
                    }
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
    scan_with(git, repo, scope, &|_| false)
}

/// [`scan`], leaving out paths the person chose to keep (`skip`).
pub fn scan_with(
    git: &Git,
    repo: &Path,
    scope: Scope,
    skip: &dyn Fn(&str) -> bool,
) -> Result<(Report, Findings)> {
    match scope {
        Scope::Full => scan_full(git, repo, skip),
    }
}

fn scan_full(git: &Git, repo: &Path, skip: &dyn Fn(&str) -> bool) -> Result<(Report, Findings)> {
    let mut acc = Acc {
        skip: Some(skip),
        ..Acc::default()
    };

    // Tracked: `<mode> <oid> <stage>\t<path>`. Mode 160000 is a submodule.
    let tracked = cmd(git, repo).args(["ls-files", "-z", "-s"]).run()?.stdout;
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
    let others = cmd(git, repo)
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
                let out = cmd(git, repo)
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

// ---- Proposals: the `.gitignore` block and the untrack list. ----

/// First line of Tamma's block in `.gitignore`.
pub const BLOCK_START: &str = "# Added by Tamma: keep these out of git";
/// Last line of Tamma's block in `.gitignore`.
pub const BLOCK_END: &str = "# End of Tamma section";
/// `.gitignore` files larger than this are left alone.
const MAX_GITIGNORE_BYTES: u64 = 1024 * 1024;

/// What a fix would change. Local only (no `Serialize`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proposal {
    /// Lines to add to the Tamma block in `.gitignore`.
    pub rules: Vec<String>,
    /// Tracked paths to remove from the index (the files stay on disk).
    pub untrack: Vec<String>,
}

impl Proposal {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.untrack.is_empty()
    }
}

/// A local digest of one path (for "Keep tracked" choices and secret records). Never sent.
pub fn path_digest(path: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(path.as_bytes()))
}

/// Builds the proposal for `findings`: every tracked finding is untracked, and every finding
/// git does not already ignore gets the shared rule that covers it, unless `.gitignore`
/// already has that exact line.
pub fn propose(git: &Git, repo: &Path, findings: &[Finding]) -> Result<Proposal> {
    let tracked: Vec<&Finding> = findings.iter().filter(|f| f.tracked).collect();
    // Tracked files can already be ignored (ignore rules don't apply to tracked files).
    let ignored: HashSet<String> = if tracked.is_empty() {
        HashSet::new()
    } else {
        let mut input = Vec::new();
        for f in &tracked {
            input.extend_from_slice(f.path.as_bytes());
            input.push(0);
        }
        let out = cmd(git, repo)
            // Only the repository's own rules count: a rule in the person's global excludes
            // file does not keep the file out of anyone else's clone.
            .args([
                "-c",
                "core.excludesFile=",
                "check-ignore",
                "--no-index",
                "-z",
                "--stdin",
            ])
            .stdin(input)
            .run_allow_fail()?;
        split_nul(&out.stdout)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect()
    };
    let existing: HashSet<String> = read_gitignore(repo)?
        .map(|b| {
            String::from_utf8_lossy(&b)
                .lines()
                .map(|l| l.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut rules: Vec<String> = Vec::new();
    for f in findings {
        if ignored.contains(&f.path) {
            continue;
        }
        for rule in tamma_sensitive_paths::gitignore_rules(&f.path) {
            if !existing.contains(&rule) && !rules.contains(&rule) {
                rules.push(rule);
            }
        }
    }
    let mut untrack: Vec<String> = tracked.iter().map(|f| f.path.clone()).collect();
    untrack.sort();
    untrack.dedup();
    Ok(Proposal { rules, untrack })
}

/// A local SHA-256 over what the fix touches: the sorted (path, blob id) pairs to untrack, the
/// rules, and the current `.gitignore`. It changes when any of them changes. Never sent.
pub fn fingerprint(git: &Git, repo: &Path, p: &Proposal) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut pairs: Vec<Vec<u8>> = Vec::new();
    for chunk in argv_chunks(&p.untrack) {
        let out = cmd(git, repo)
            .args(["ls-files", "-z", "-s", "--"])
            .args(chunk)
            .run()?;
        pairs.extend(split_nul(&out.stdout).map(<[u8]>::to_vec));
    }
    pairs.sort();
    for pair in pairs {
        h.update(&pair);
        h.update([0]);
    }
    for rule in &p.rules {
        h.update(rule.as_bytes());
        h.update([0]);
    }
    h.update(read_gitignore(repo)?.unwrap_or_default());
    Ok(hex::encode(h.finalize()))
}

/// Reads the root `.gitignore` (`None` when missing). Refuses a symlink or other non-file.
pub fn read_gitignore(repo: &Path) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    let path = repo.join(".gitignore");
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_file() {
        return Err(GitError::Conflict(
            "The repository's .gitignore is not a regular file.".into(),
        ));
    }
    if meta.len() > MAX_GITIGNORE_BYTES {
        return Err(GitError::Conflict(
            "The repository's .gitignore is too large to change.".into(),
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)?
        .take(MAX_GITIGNORE_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// `.gitignore` text with `rules` added to Tamma's block at the end. Only lines inside the
/// markers change; the person's lines, their order, CRLF/LF and the trailing newline stay.
pub fn with_rules(existing: &str, rules: &[String]) -> String {
    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let bare = |l: &str| l.trim_end_matches(['\r', '\n']).to_owned();
    let start = lines.iter().position(|l| bare(l) == BLOCK_START);
    let end = start.and_then(|s| {
        lines[s..]
            .iter()
            .position(|l| bare(l) == BLOCK_END)
            .map(|e| s + e)
    });
    if let (Some(start), Some(end)) = (start, end) {
        let mut inside: Vec<String> = lines[start + 1..end].iter().map(|l| bare(l)).collect();
        for r in rules {
            if !inside.contains(r) {
                inside.push(r.clone());
            }
        }
        let mut out: String = lines[..=start].concat();
        for l in inside {
            out.push_str(&l);
            out.push_str(eol);
        }
        out.push_str(&lines[end..].concat());
        return out;
    }
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(BLOCK_START);
    out.push_str(eol);
    for r in rules {
        out.push_str(r);
        out.push_str(eol);
    }
    out.push_str(BLOCK_END);
    out.push_str(eol);
    out
}

/// Applies a proposal: writes `.gitignore` atomically (refusing a symlink) and removes the
/// untrack list from the index with `git rm --cached` (working files stay). Never commits.
pub fn apply(git: &Git, repo: &Path, p: &Proposal) -> Result<()> {
    if !p.rules.is_empty() {
        let existing = read_gitignore(repo)?.unwrap_or_default();
        let text = with_rules(&String::from_utf8_lossy(&existing), &p.rules);
        let tmp = repo.join(format!(".gitignore.tamma-{}", uuid::Uuid::now_v7()));
        std::fs::write(&tmp, text.as_bytes())?;
        if let Err(e) = std::fs::rename(&tmp, repo.join(".gitignore")) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    for chunk in argv_chunks(&p.untrack) {
        cmd(git, repo)
            .args(["rm", "--cached", "-r", "-q", "--ignore-unmatch", "--"])
            .args(chunk)
            .run()?;
    }
    Ok(())
}

/// Splits paths into groups whose command line stays under [`ARGV_CHUNK_BYTES`].
fn argv_chunks(paths: &[String]) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (i, p) in paths.iter().enumerate() {
        if bytes > 0 && bytes + p.len() + 1 > ARGV_CHUNK_BYTES {
            out.push(&paths[start..i]);
            start = i;
            bytes = 0;
        }
        bytes += p.len() + 1;
    }
    if start < paths.len() {
        out.push(&paths[start..]);
    }
    out
}

// ---- The staged-secret guard: what a commit or a push would include. ----

/// Most commits a push-range check looks at. A longer range fails the check (closed).
pub const MAX_PUSH_COMMITS: usize = 5000;

/// One path a commit (or a pushed commit) records, with the blob it will hold. Local only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChangedPath {
    pub path: String,
    /// The new blob id (all zeros for a deletion).
    pub blob: String,
    pub deleted: bool,
}

/// The paths a commit would record, or a push would send. Deliberately not `Serialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeSet {
    pub entries: Vec<ChangedPath>,
}

impl ChangeSet {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// A local SHA-256 over the sorted (path, blob id) pairs. It changes when any staged file,
    /// its content or the set of files changes. Never sent.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut pairs: Vec<(&str, &str)> = self
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.blob.as_str()))
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        let mut h = Sha256::new();
        for (path, blob) in pairs {
            h.update(path.as_bytes());
            h.update([0]);
            h.update(blob.as_bytes());
            h.update([0]);
        }
        hex::encode(h.finalize())
    }

    /// The shared check over the paths this set adds or changes, by name only. Deletions never
    /// count: removing a secret from git is the fix. `on_secret` is the outcome a secret gives.
    pub fn check(&self, on_secret: CheckOutcome) -> (Report, Findings) {
        let mut acc = Acc::default();
        let mut seen = HashSet::new();
        for e in self.entries.iter().filter(|e| !e.deleted) {
            if seen.insert(e.path.as_str()) {
                acc.add(&e.path, true);
            }
        }
        let (mut report, findings) = acc.finish();
        report.tracked_secret = 0;
        report.outcome = if report.counts.secret > 0 {
            on_secret
        } else if report.counts.total() > 0 {
            CheckOutcome::GapsFound
        } else {
            CheckOutcome::Clean
        };
        (report, findings)
    }
}

/// Parses `--raw -z --no-abbrev` output (`:<modes> <old> <new> <status>\0<path>\0`, no renames).
fn parse_raw(out: &[u8], into: &mut Vec<ChangedPath>) -> Result<()> {
    let mut recs = split_nul(out);
    while let Some(meta) = recs.next() {
        if meta.is_empty() {
            continue;
        }
        let meta = String::from_utf8_lossy(meta);
        let Some(path) = recs.next() else {
            return Err(GitError::Conflict("unexpected git output".into()));
        };
        let fields: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let (Some(blob), Some(status)) = (fields.get(3), fields.get(4)) else {
            return Err(GitError::Conflict("unexpected git output".into()));
        };
        into.push(ChangedPath {
            path: String::from_utf8_lossy(path).into_owned(),
            blob: (*blob).to_owned(),
            deleted: status.starts_with('D'),
        });
    }
    Ok(())
}

/// What `git commit` would record now: the index against `HEAD` (or against nothing before the
/// first commit). Names and blob ids only; no file is opened.
pub fn staged(git: &Git, repo: &Path) -> Result<ChangeSet> {
    let out = cmd(git, repo)
        .args([
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--no-ext-diff",
            "--ignore-submodules=none",
        ])
        .run()?;
    let mut entries = Vec::new();
    parse_raw(&out.stdout, &mut entries)?;
    Ok(ChangeSet { entries })
}

/// What changed between two commits (`from = None`: everything in `to`).
pub fn committed(git: &Git, repo: &Path, from: Option<&str>, to: &str) -> Result<ChangeSet> {
    let mut c = cmd(git, repo).args([
        "diff-tree",
        "-r",
        "--raw",
        "-z",
        "--no-renames",
        "--no-abbrev",
        "--no-commit-id",
    ]);
    c = match from {
        Some(from) => c.args(["--end-of-options", from, to]),
        None => c.args(["--root", "--end-of-options", to]),
    };
    let out = c.run()?;
    let mut entries = Vec::new();
    parse_raw(&out.stdout, &mut entries)?;
    Ok(ChangeSet { entries })
}

/// Where a push of the current branch goes. Local only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushTarget {
    pub remote: String,
    /// The local branch (`main`).
    pub branch: String,
    /// The remote ref it updates (`refs/heads/main`).
    pub dest: String,
    /// The commit that is pushed.
    pub tip: String,
}

fn config_get(git: &Git, repo: &Path, key: &str) -> Result<Option<String>> {
    let out = cmd(git, repo)
        .args(["config", "--get", key])
        .run_allow_fail()?;
    Ok(out
        .success()
        .then(|| out.text().trim().to_owned())
        .filter(|s| !s.is_empty()))
}

fn safe_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c == ' ')
}

/// The current branch, its remote (`branch.<name>.remote`, else `origin`) and the remote
/// branch of the same name. A detached `HEAD` or a missing remote fails.
pub fn push_target(git: &Git, repo: &Path) -> Result<PushTarget> {
    let head = cmd(git, repo)
        .args(["symbolic-ref", "-q", "--short", "HEAD"])
        .run_allow_fail()?;
    let branch = head.text().trim().to_owned();
    if !head.success() || !safe_name(&branch) {
        return Err(GitError::Conflict("HEAD is not on a branch".into()));
    }
    let remote = match config_get(git, repo, &format!("branch.{branch}.remote"))? {
        Some(r) => r,
        None => {
            let remotes = cmd(git, repo).args(["remote"]).run()?.text();
            if !remotes.lines().any(|r| r.trim() == "origin") {
                return Err(GitError::NotFound("a remote to push to".into()));
            }
            "origin".to_owned()
        }
    };
    if remote == "." || !safe_name(&remote) {
        return Err(GitError::Conflict("the branch has no remote".into()));
    }
    // As `push.default=simple`: always the branch of the same name. A branch started from
    // `origin/main` tracks `main`, and following that would push a feature onto `main`.
    let dest = format!("refs/heads/{branch}");
    let tip = cmd(git, repo)
        .args(["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"])
        .run()?
        .text()
        .trim()
        .to_owned();
    Ok(PushTarget {
        remote,
        branch,
        dest,
        tip,
    })
}

/// Whether `target` updates the remote's default branch (its `HEAD`, else `main` / `master`).
pub fn pushes_default_branch(git: &Git, repo: &Path, target: &PushTarget) -> Result<bool> {
    let head = cmd(git, repo)
        .args([
            "symbolic-ref",
            "-q",
            &format!("refs/remotes/{}/HEAD", target.remote),
        ])
        .run_allow_fail()?;
    let name = target.dest.trim_start_matches("refs/heads/");
    if head.success() {
        let default = head.text().trim().to_owned();
        let default = default
            .strip_prefix(&format!("refs/remotes/{}/", target.remote))
            .unwrap_or(&default)
            .to_owned();
        return Ok(default == name);
    }
    Ok(matches!(name, "main" | "master"))
}

/// The paths added or changed by the commits a push of `target` would send: every commit
/// reachable from the tip that is on none of the remote's tracking branches (`rev-list`), and
/// each commit's own changes (`diff-tree`, every parent of a merge).
pub fn push_range(git: &Git, repo: &Path, target: &PushTarget) -> Result<ChangeSet> {
    let list = cmd(git, repo)
        .args([
            "rev-list",
            &format!("--max-count={}", MAX_PUSH_COMMITS + 1),
            &target.tip,
            "--not",
            &format!("--remotes={}", target.remote),
        ])
        .run()?
        .text();
    let commits: Vec<&str> = list
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if commits.len() > MAX_PUSH_COMMITS {
        return Err(GitError::Conflict("too many commits to check".into()));
    }
    if commits.is_empty() {
        return Ok(ChangeSet::default());
    }
    let mut input = commits.join("\n").into_bytes();
    input.push(b'\n');
    let out = cmd(git, repo)
        .args([
            "diff-tree",
            "--stdin",
            "-r",
            "-m",
            "--root",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--no-commit-id",
        ])
        .stdin(input)
        .run()?;
    let mut entries = Vec::new();
    parse_raw(&out.stdout, &mut entries)?;
    Ok(ChangeSet { entries })
}

/// `git commit` of the index with `message` (hooks run as usual). Returns the new `HEAD`.
pub fn commit_index(git: &Git, repo: &Path, message: &str) -> Result<String> {
    cmd(git, repo)
        .args(["commit", "-q", "--cleanup=strip", "-F", "-"])
        .stdin(message.as_bytes().to_vec())
        .run()?;
    head_commit(git, repo)?.ok_or_else(|| GitError::NotFound("the new commit".into()))
}

/// The commit `HEAD` points at (`None` before the first commit).
pub fn head_commit(git: &Git, repo: &Path) -> Result<Option<String>> {
    let out = cmd(git, repo)
        .args([
            "rev-parse",
            "-q",
            "--verify",
            "--end-of-options",
            "HEAD^{commit}",
        ])
        .run_allow_fail()?;
    Ok(out
        .success()
        .then(|| out.text().trim().to_owned())
        .filter(|s| !s.is_empty()))
}

/// Takes back the commit Tamma just made (`new`), if `HEAD` still points at it: the branch
/// returns to `old` and the index keeps the staged files, as `git reset --soft` would.
pub fn undo_commit(git: &Git, repo: &Path, new: &str, old: Option<&str>) -> Result<()> {
    let c = cmd(git, repo).args(["update-ref", "-m", "tamma: take back a blocked commit"]);
    match old {
        Some(old) => c.args(["HEAD", old, new]).run()?,
        None => c.args(["-d", "HEAD", new]).run()?,
    };
    Ok(())
}

/// Pushes exactly `target.tip` to `target.dest` on `target.remote`. Never forces.
pub fn push(git: &Git, repo: &Path, target: &PushTarget) -> Result<()> {
    cmd(git, repo)
        .args([
            "push",
            "--porcelain",
            &target.remote,
            &format!("{}:{}", target.tip, target.dest),
        ])
        .run()?;
    Ok(())
}
