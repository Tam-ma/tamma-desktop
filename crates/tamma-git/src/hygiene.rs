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
use crate::runner::{split_nul, Git, GitCmd, HookEnv};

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

/// Returns `true` if any directory prefix of `rel_path` in `repo` is a symlink (or escapes via
/// `..`). `git check-ignore` exits 128 (`pathspec '...' is beyond a symbolic link`) if asked
/// about a path traversing a symlinked directory, so those paths are skipped before invoking it.
fn has_symlinked_dir_prefix(repo: &Path, rel_path: &str) -> bool {
    let mut parts = rel_path.split('/').peekable();
    let mut current = repo.to_path_buf();
    while let Some(part) = parts.next() {
        // Only components followed by `/` are traversed as directories by `git check-ignore`.
        // This covers both parent directories (`logs/old.log` -> `logs`) and collapsed directory
        // findings with a trailing slash (`logs/` -> `logs`).
        if parts.peek().is_none() {
            break;
        }
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return true;
        }
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(meta) if meta.is_dir() => {}
            // Not a symlink (missing, or a regular file): no deeper symlink directory exists.
            Ok(_) | Err(_) => return false,
        }
    }
    false
}

/// Returns `true` only when `git check-ignore -v` attributed a match to a shared repository
/// `.gitignore` inside the worktree (never `.git/info/exclude` or an external excludes file).
fn is_repo_gitignore_source(source: &str) -> bool {
    if source.is_empty()
        || source.starts_with('/')
        || source.starts_with('\\')
        || Path::new(source).is_absolute()
    {
        return false;
    }
    if source.as_bytes().get(1) == Some(&b':') && source.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    let mut components = source.split(['/', '\\']);
    let Some(first) = components.next() else {
        return false;
    };
    if first.is_empty() || first == ".git" || first == ".." {
        return false;
    }
    let mut last = first;
    for comp in components {
        if comp.is_empty() || comp == ".git" || comp == ".." {
            return false;
        }
        last = comp;
    }
    last == ".gitignore"
}

/// Parses `git check-ignore --no-index -v -z --stdin` output (`<source>\0<linenum>\0<pattern>\0<pathname>\0`)
/// and returns only paths ignored by a non-negated rule in a shared repo `.gitignore`.
fn parse_check_ignore_verbose(stdout: &[u8]) -> HashSet<String> {
    let mut ignored = HashSet::new();
    let trimmed = stdout.strip_suffix(&[0]).unwrap_or(stdout);
    if trimmed.is_empty() {
        return ignored;
    }
    let mut fields = trimmed.split(|b| *b == 0);
    while let (Some(source), Some(_linenum), Some(pattern), Some(pathname)) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        let source = String::from_utf8_lossy(source);
        let pattern = String::from_utf8_lossy(pattern);
        if pattern.starts_with('!') || !is_repo_gitignore_source(&source) {
            continue;
        }
        let path = String::from_utf8_lossy(pathname);
        let normalized = path
            .strip_prefix("./")
            .filter(|rest| rest.starts_with(':'))
            .unwrap_or(&path)
            .to_owned();
        ignored.insert(normalized);
    }
    ignored
}

/// Builds the proposal for `findings`: every tracked finding is untracked, and every finding
/// git does not already ignore gets the shared rule that covers it, unless `.gitignore`
/// already has that exact line.
pub fn propose(git: &Git, repo: &Path, findings: &[Finding]) -> Result<Proposal> {
    let tracked: Vec<&Finding> = findings.iter().filter(|f| f.tracked).collect();
    // Tracked files can already be ignored (ignore rules don't apply to tracked files).
    // Skip any path whose parent directory is a symlink in the checkout so `git check-ignore`
    // never aborts the whole batch with exit 128 ("is beyond a symbolic link").
    let check_ignore_candidates: Vec<&Finding> = tracked
        .iter()
        .copied()
        .filter(|f| !has_symlinked_dir_prefix(repo, &f.path))
        .collect();
    let ignored: HashSet<String> = if check_ignore_candidates.is_empty() {
        HashSet::new()
    } else {
        // `git check-ignore` rejects `GIT_LITERAL_PATHSPECS=1` with exit 128 ("pathspec magic
        // not supported by this command: 'literal'"). Clear it for this call and neutralize any
        // leading `:` (pathspec magic) with `./`.
        let mut input = Vec::new();
        for f in &check_ignore_candidates {
            if f.path.starts_with(':') {
                input.extend_from_slice(b"./");
            }
            input.extend_from_slice(f.path.as_bytes());
            input.push(0);
        }
        let out = git
            .cmd(repo)
            .env("GIT_LITERAL_PATHSPECS", "0")
            // Only the repository's own shared `.gitignore` rules count: global excludes and
            // local `.git/info/exclude` do not keep the file out of anyone else's clone.
            .args([
                "-c",
                "core.excludesFile=",
                "check-ignore",
                "--no-index",
                "-v",
                "-z",
                "--stdin",
            ])
            .stdin(input)
            .run_allow_fail()?;
        match out.code {
            Some(0) => parse_check_ignore_verbose(&out.stdout),
            // Exit code 1: none of the provided paths are ignored.
            Some(1) => HashSet::new(),
            _ => {
                return Err(GitError::Command {
                    command: "check-ignore".into(),
                    code: out.code,
                    stderr: out.stderr,
                });
            }
        }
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
pub(crate) fn argv_chunks(paths: &[String]) -> Vec<&[String]> {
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

/// Longest a commit or a push that runs the project's hooks may take.
pub const HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Most of a failed commit's or push's output kept for the agent that asked for it.
pub const MAX_RUN_OUTPUT: usize = 8 * 1024;

/// One path a commit (or a pushed commit) records, with the mode and blob it will hold. Local
/// only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChangedPath {
    pub path: String,
    /// The new mode (`100644`, `100755`, `120000`, `160000`; `000000` for a deletion).
    pub mode: String,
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

    /// A local SHA-256 over the sorted (path, mode, blob id) triples. It changes when any
    /// staged file, its content, its mode (an executable bit, a link) or the set of files
    /// changes. Never sent.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut rows: Vec<(&str, &str, &str)> = self
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.mode.as_str(), e.blob.as_str()))
            .collect();
        rows.sort_unstable();
        rows.dedup();
        let mut h = Sha256::new();
        for (path, mode, blob) in rows {
            for part in [path, mode, blob] {
                h.update(part.as_bytes());
                h.update([0]);
            }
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

/// Parses `--raw -z --no-abbrev` output (`:<old mode> <new mode> <old> <new> <status>\0<path>\0`,
/// no renames).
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
        let (Some(mode), Some(blob), Some(status)) = (fields.get(1), fields.get(3), fields.get(4))
        else {
            return Err(GitError::Conflict("unexpected git output".into()));
        };
        into.push(ChangedPath {
            path: String::from_utf8_lossy(path).into_owned(),
            mode: (*mode).to_owned(),
            blob: (*blob).to_owned(),
            deleted: status.starts_with('D'),
        });
    }
    Ok(())
}

/// Seeds a fresh temporary index file at `tmp_index` from `HEAD` (or empty before the first
/// commit) so path staging can be previewed and checked without modifying the checkout's own
/// `.git/index`.
pub fn seed_temp_index(git: &Git, repo: &Path, tmp_index: &Path) -> Result<()> {
    let head = head_commit(git, repo)?;
    seed_temp_index_at(git, repo, head.as_deref(), tmp_index)
}

#[cfg(unix)]
fn same_unix_file_identity(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev()
        && a.ino() == b.ino()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

#[cfg(not(unix))]
fn same_unix_file_identity(_a: &std::fs::Metadata, _b: &std::fs::Metadata) -> bool {
    true
}

fn same_index_snapshot(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let (Ok(am), Ok(bm)) = (a.modified(), b.modified()) else {
        return false;
    };
    am == bm && same_unix_file_identity(a, b)
}

/// Copies a Git index file from `src` to `dst` while preserving `src`'s exact modified time.
///
/// Git's racily-clean detection compares each working-tree file's mtime against the index file's
/// own mtime; a copy stamped with a newer mtime (as `std::fs::copy` produces on Linux) makes a
/// same-size edit written in the same timestamp tick look unchanged, silently omitting it from
/// `git add`. Retries briefly if `src` changes mid-copy, and fails closed if `src` keeps changing
/// or if the timestamp cannot be read or applied.
///
/// Returns `Ok(None)` when `src` does not exist, or `Ok(Some(modified))` with the preserved mtime.
pub(crate) fn copy_index_preserving_mtime(
    src: &Path,
    dst: &Path,
) -> Result<Option<std::time::SystemTime>> {
    use std::io::{Read, Write};

    for attempt in 0..5 {
        let meta_before = match std::fs::metadata(src) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let modified = meta_before.modified()?;
        let mut src_file = match std::fs::File::open(src) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta_open = src_file.metadata()?;
        if !same_index_snapshot(&meta_before, &meta_open) {
            if attempt < 4 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            return Err(GitError::Conflict("git index changed while copying".into()));
        }
        let mut bytes = Vec::with_capacity(meta_open.len().min(64 * 1024 * 1024) as usize);
        src_file.read_to_end(&mut bytes)?;
        drop(src_file);

        let meta_after = match std::fs::metadata(src) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !same_index_snapshot(&meta_before, &meta_after)
            || bytes.len() as u64 != meta_before.len()
        {
            if attempt < 4 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            return Err(GitError::Conflict("git index changed while copying".into()));
        }

        let mut dst_file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dst)?;
        dst_file.write_all(&bytes)?;
        dst_file.flush()?;
        dst_file.set_times(
            std::fs::FileTimes::new()
                .set_modified(modified)
                .set_accessed(modified),
        )?;
        return Ok(Some(modified));
    }
    Err(GitError::Conflict("git index changed while copying".into()))
}

/// Seeds a fresh temporary index file at `tmp_index` from `commit` (or empty when `None`).
///
/// Starts from a timestamp-preserving copy of the checkout's real index whenever it exists so
/// tracked file timestamps, racily-clean detection, and sparse-checkout `skip-worktree` flags
/// are preserved. Resets the temporary index to `commit` only if it does not already match
/// `commit`.
pub fn seed_temp_index_at(
    git: &Git,
    repo: &Path,
    commit: Option<&str>,
    tmp_index: &Path,
) -> Result<()> {
    let real_index = real_index_path(git, repo)?;
    let copied = copy_index_preserving_mtime(&real_index, tmp_index)?.is_some();
    if copied {
        let head = head_commit(git, repo)?;
        if head.as_deref() == commit && staged_in(git, repo, Some(tmp_index))?.is_empty() {
            return Ok(());
        }
    }
    let mut c = cmd(git, repo)
        .index_file(tmp_index)
        .args(["read-tree", "--reset"]);
    c = match commit {
        Some(h) => c.arg("--end-of-options").arg(h),
        None => c.arg("--empty"),
    };
    c.run()?;
    Ok(())
}

/// Returns every requested path (sorted, deduplicated) that still differs between `tree` and the
/// working tree, using a minimal temporary index populated ONLY with the tree entries matching
/// `raw_paths` (`ls-tree -r -z` -> `update-index -z --index-info` -> `update-index -q --refresh`),
/// so stale stat caches cannot hide an uncommitted edit, deletion, or non-ignored untracked file
/// while unrelated tracked files in the repository are never read or passed through filters.
pub fn paths_differing_from_tree(
    git: &Git,
    repo: &Path,
    tree: &str,
    raw_paths: &[String],
    work_dir: &Path,
) -> Result<Vec<String>> {
    if raw_paths.is_empty() {
        return Ok(Vec::new());
    }
    let paths = crate::nested::validate_checkout_paths(repo, raw_paths)?;
    let verify_index = work_dir.join(format!("verify-index-{}", uuid::Uuid::now_v7()));

    // Collect only the tree entries covered by `paths` (including subdirectories when a folder is
    // named) so `update-index --refresh` never reads or filters unrelated tracked files.
    let mut index_info = Vec::new();
    for chunk in argv_chunks(&paths) {
        let listed = cmd(git, repo)
            .args(["ls-tree", "-r", "-z", "--end-of-options", tree, "--"])
            .args(chunk)
            .run()?;
        for rec in split_nul(&listed.stdout) {
            if rec.is_empty() {
                continue;
            }
            let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
                return Err(GitError::Conflict(
                    "unexpected git ls-tree record while verifying paths".into(),
                ));
            };
            let meta = &rec[..tab];
            let path = &rec[tab + 1..];
            let mut parts = meta.splitn(3, |&b| b == b' ');
            let (Some(mode), Some(_kind), Some(oid)) = (parts.next(), parts.next(), parts.next())
            else {
                return Err(GitError::Conflict(
                    "malformed git ls-tree header while verifying paths".into(),
                ));
            };
            index_info.extend_from_slice(mode);
            index_info.push(b' ');
            index_info.extend_from_slice(oid);
            index_info.push(b'\t');
            index_info.extend_from_slice(path);
            index_info.push(0);
        }
    }

    let mut differing = Vec::new();
    if index_info.is_empty() {
        cmd(git, repo)
            .index_file(&verify_index)
            .args(["read-tree", "--empty"])
            .run()?;
    } else {
        cmd(git, repo)
            .index_file(&verify_index)
            .args(["update-index", "-z", "--index-info"])
            .stdin(index_info)
            .run()?;
        // Populate stat info ONLY for the named entries whose working-tree content matches `tree`.
        // Exit 1 only means one or more entries differ from the working tree.
        let refresh = cmd(git, repo)
            .index_file(&verify_index)
            .args(["update-index", "-q", "--refresh"])
            .run_allow_fail()?;
        if !matches!(refresh.code, Some(0 | 1)) {
            return Err(GitError::Command {
                command: "update-index".into(),
                code: refresh.code,
                stderr: refresh.stderr,
            });
        }
        let mut entries = Vec::new();
        for chunk in argv_chunks(&paths) {
            let diff = cmd(git, repo)
                .index_file(&verify_index)
                .args([
                    "diff-files",
                    "--raw",
                    "-z",
                    "--no-renames",
                    "--no-abbrev",
                    "--",
                ])
                .args(chunk)
                .run()?;
            parse_raw(&diff.stdout, &mut entries)?;
        }
        differing.extend(entries.into_iter().map(|e| e.path));
    }

    for chunk in argv_chunks(&paths) {
        let others = cmd(git, repo)
            .index_file(&verify_index)
            .args(["ls-files", "--others", "--exclude-standard", "-z", "--"])
            .args(chunk)
            .run()?;
        for raw in split_nul(&others.stdout) {
            if !raw.is_empty() {
                differing.push(String::from_utf8_lossy(raw).into_owned());
            }
        }
    }
    differing.sort();
    differing.dedup();
    Ok(differing)
}

/// Returns every requested path that still differs between what is staged in `index` and the
/// working tree, without relying on `index`'s own stat cache.
pub fn paths_differing_from_index(
    git: &Git,
    repo: &Path,
    index: &Path,
    raw_paths: &[String],
    work_dir: &Path,
) -> Result<Vec<String>> {
    if raw_paths.is_empty() {
        return Ok(Vec::new());
    }
    let tree = cmd(git, repo)
        .index_file(index)
        .arg("write-tree")
        .run()?
        .text();
    paths_differing_from_tree(git, repo, &tree, raw_paths, work_dir)
}

fn real_index_path(git: &Git, repo: &Path) -> Result<std::path::PathBuf> {
    let path = cmd(git, repo)
        .args(["rev-parse", "--path-format=absolute", "--git-path", "index"])
        .run()?
        .text();
    if path.is_empty() {
        return Err(GitError::Conflict(
            "could not resolve git index path".into(),
        ));
    }
    Ok(std::path::PathBuf::from(path))
}

/// Removes a held `<index>.lock` file if not disarmed on atomic rename.
struct IndexLockGuard {
    lock_path: std::path::PathBuf,
    disarmed: bool,
}

impl Drop for IndexLockGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        #[cfg(windows)]
        if let Ok(m) = std::fs::metadata(&self.lock_path) {
            let mut p = m.permissions();
            if p.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                let _ = std::fs::set_permissions(&self.lock_path, p);
            }
        }
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// Updates only the entries in `committed` in the checkout's real index under a single held
/// `<index>.lock`, after a commit created from a temporary index has already advanced `HEAD`.
///
/// Both the check for concurrent external staging (`diff-index --cached <before>`) and the
/// selective entry update (`update-index -z --index-info`) operate on a private copy of the
/// locked index before atomically renaming `<index>.lock` into place, eliminating any race
/// window between check and write. Any path whose real-index entry already differs from `before`
/// (e.g., concurrently staged by a person, or already synced before a crash) is left untouched.
pub fn sync_index_paths(
    git: &Git,
    repo: &Path,
    before: Option<&str>,
    committed: &ChangeSet,
    work_dir: &Path,
) -> Result<()> {
    use std::io::Write;

    if committed.entries.is_empty() {
        return Ok(());
    }
    let real_index = real_index_path(git, repo)?;
    let mut lock_os = real_index.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = std::path::PathBuf::from(lock_os);

    // Acquire Git's own `index.lock` atomically (`O_CREAT | O_EXCL`), retrying briefly on
    // transient contention with another Git client.
    let mut lock_file = None;
    for attempt in 0..5 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(f) => {
                lock_file = Some(f);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 4 => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut lock_file = lock_file.ok_or_else(|| {
        GitError::Conflict("could not acquire git index.lock for index sync".into())
    })?;
    let mut guard = IndexLockGuard {
        lock_path: lock_path.clone(),
        disarmed: false,
    };

    // Snapshot the locked real index into a private temp file inside `work_dir` while preserving
    // its exact mtime so `diff-index` and `update-index` see the exact locked bytes and timestamps
    // without colliding with our `index.lock`.
    let work_index = work_dir.join("sync-index");
    let real_mtime = copy_index_preserving_mtime(&real_index, &work_index)?;
    let had_real_index = real_mtime.is_some();
    if !had_real_index {
        cmd(git, repo)
            .index_file(&work_index)
            .args(["read-tree", "--empty"])
            .run()?;
    }

    let base = match before {
        Some(b) => b.to_owned(),
        None => empty_tree(git, repo)?,
    };
    let diff_out = cmd(git, repo)
        .index_file(&work_index)
        .args([
            "diff-index",
            "--cached",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--end-of-options",
            &base,
        ])
        .run()?;
    let mut external = Vec::new();
    parse_raw(&diff_out.stdout, &mut external)?;
    let externally_staged: HashSet<&str> = external.iter().map(|e| e.path.as_str()).collect();

    // Apply deletions before additions/updates so directory/file transitions never collide.
    let mut payload = Vec::new();
    for pass_deleted in [true, false] {
        for entry in &committed.entries {
            if entry.deleted != pass_deleted {
                continue;
            }
            if externally_staged.contains(entry.path.as_str()) {
                continue;
            }
            if entry.deleted {
                payload.extend_from_slice(b"0 ");
                payload.extend_from_slice(entry.blob.as_bytes());
            } else {
                payload.extend_from_slice(entry.mode.as_bytes());
                payload.push(b' ');
                payload.extend_from_slice(entry.blob.as_bytes());
            }
            payload.push(b'\t');
            payload.extend_from_slice(entry.path.as_bytes());
            payload.push(0);
        }
    }
    if payload.is_empty() {
        drop(lock_file);
        return Ok(());
    }

    cmd(git, repo)
        .index_file(&work_index)
        .args(["update-index", "-z", "--index-info"])
        .stdin(payload)
        .run()?;

    let updated_bytes = std::fs::read(&work_index)?;
    lock_file.write_all(&updated_bytes)?;
    lock_file.sync_all()?;
    if let Some(modified) = real_mtime {
        // Keep the real index's previous mtime so any untouched racily-clean entry in the
        // working tree remains racily clean (synced entries have cleared stat cache).
        lock_file.set_times(
            std::fs::FileTimes::new()
                .set_modified(modified)
                .set_accessed(modified),
        )?;
    }
    drop(lock_file);
    let renamed = std::fs::rename(&lock_path, &real_index);
    tamma_core::act_own::record(tamma_core::act_own::OwnAct::state_written(
        &real_index,
        updated_bytes.len(),
        renamed.is_ok(),
    ));
    renamed?;
    guard.disarmed = true;
    Ok(())
}

/// What `git commit` would record now: the index against `HEAD` (or against nothing before the
/// first commit). Names, modes and blob ids only; no file is opened.
pub fn staged(git: &Git, repo: &Path) -> Result<ChangeSet> {
    staged_in(git, repo, None)
}

/// [`staged`] for another index file (`None`: the checkout's own).
pub fn staged_in(git: &Git, repo: &Path, index: Option<&Path>) -> Result<ChangeSet> {
    let mut c = cmd(git, repo);
    if let Some(index) = index {
        c = c.index_file(index);
    }
    let out = c
        .args([
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--no-ext-diff",
            "--no-relative",
        ])
        .run()?;
    let mut entries = Vec::new();
    parse_raw(&out.stdout, &mut entries)?;
    Ok(ChangeSet { entries })
}

/// Everything a commit made from the agent's shell could record: what is staged, every change
/// to a tracked file, and every untracked file that isn't ignored (what `git add -A` would
/// stage). Wider than [`staged`] on purpose: the check runs before a shell command that may
/// stage more first. Names only; no file is opened.
pub fn commit_candidates(git: &Git, repo: &Path) -> Result<ChangeSet> {
    let mut set = staged(git, repo)?;
    let out = cmd(git, repo)
        .args([
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--no-ext-diff",
            "--no-relative",
        ])
        .run()?;
    parse_raw(&out.stdout, &mut set.entries)?;
    let out = cmd(git, repo)
        .args(["ls-files", "-z", "--others", "--exclude-standard"])
        .run()?;
    for path in split_nul(&out.stdout).filter(|p| !p.is_empty()) {
        set.entries.push(ChangedPath {
            path: String::from_utf8_lossy(path).into_owned(),
            mode: "100644".into(),
            blob: String::new(),
            deleted: false,
        });
    }
    Ok(set)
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
    // Without `from`, against the empty tree: `--root` alone would compare a merge commit
    // with nothing, and a tree with nothing to compare it to.
    let empty;
    let from = match from {
        Some(from) => from,
        None => {
            empty = empty_tree(git, repo)?;
            empty.as_str()
        }
    };
    c = c.args(["--end-of-options", from, to]);
    let out = c.run()?;
    let mut entries = Vec::new();
    parse_raw(&out.stdout, &mut entries)?;
    Ok(ChangeSet { entries })
}

/// The empty tree's id in this repository's hash.
fn empty_tree(git: &Git, repo: &Path) -> Result<String> {
    let oid = cmd(git, repo)
        .args(["hash-object", "-t", "tree", "--stdin"])
        .stdin(Vec::new())
        .run()?
        .text();
    if !is_oid(&oid) {
        return Err(GitError::Conflict("unexpected git output".into()));
    }
    Ok(oid)
}

/// The commits in `from..to` (everything reachable from `to` when `from` is `None`), newest
/// first. More than [`MAX_PUSH_COMMITS`] fails.
pub fn commits_between(
    git: &Git,
    repo: &Path,
    from: Option<&str>,
    to: &str,
) -> Result<Vec<String>> {
    let mut input = format!("{to}\n");
    if let Some(from) = from {
        input.push_str(&format!("^{from}\n"));
    }
    let list = cmd(git, repo)
        .args([
            "rev-list",
            &format!("--max-count={}", MAX_PUSH_COMMITS + 1),
            "--stdin",
        ])
        .stdin(input.into_bytes())
        .run()?
        .text();
    let commits: Vec<String> = list
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if commits.len() > MAX_PUSH_COMMITS {
        return Err(GitError::Conflict("too many commits to check".into()));
    }
    Ok(commits)
}

/// The first parent of `commit` (`None` for a root commit).
pub fn first_parent(git: &Git, repo: &Path, commit: &str) -> Result<Option<String>> {
    let out = cmd(git, repo)
        .args([
            "rev-parse",
            "-q",
            "--verify",
            "--end-of-options",
            &format!("{commit}^1"),
        ])
        .run_allow_fail()?;
    Ok(out
        .success()
        .then(|| out.text().trim().to_owned())
        .filter(|s| !s.is_empty()))
}

fn config_get(git: &Git, repo: &Path, key: &str) -> Result<Option<String>> {
    config_setting(git, repo, key, &[])
}

fn config_setting(git: &Git, repo: &Path, key: &str, options: &[&str]) -> Result<Option<String>> {
    let out = cmd(git, repo)
        .args(["config", "--get"])
        .args(options.iter().copied())
        .args([key])
        .run_allow_fail()?;
    match out.code {
        Some(0) => Ok(Some(out.text().trim().to_owned())),
        Some(1) => Ok(None),
        _ => Err(GitError::Conflict("the settings could not be read".into())),
    }
}

fn safe_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c == ' ')
}

/// A remote's name as `git remote` lists it: no glob characters (`--remotes=<name>` would
/// expand them), no URL or path.
fn safe_remote(s: &str) -> bool {
    safe_name(s)
        && s != "."
        && !s.contains("..")
        && !s
            .chars()
            .any(|c| matches!(c, '*' | '?' | '[' | '\\' | ':' | '/'))
}

fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The branch `HEAD` is on. A detached `HEAD` (or a name Tamma won't pass on) fails.
pub fn current_branch(git: &Git, repo: &Path) -> Result<String> {
    let head = cmd(git, repo)
        .args(["symbolic-ref", "-q", "--short", "HEAD"])
        .run_allow_fail()?;
    let branch = head.text().trim().to_owned();
    if !head.success() || !safe_name(&branch) {
        return Err(GitError::Conflict("HEAD is not on a branch".into()));
    }
    Ok(branch)
}

/// Where a push of the current branch goes, as the remote itself reports it. Local only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushTarget {
    /// A remote `git remote` lists.
    pub remote: String,
    /// Its push URL: the only one it has (a remote with more fails).
    pub url: String,
    /// The local branch (`main`).
    pub branch: String,
    /// The remote ref it updates (`refs/heads/main`).
    pub dest: String,
    /// The commit that is pushed.
    pub tip: String,
    /// The remote's default branch, from the remote's own `HEAD` (`None`: it didn't say).
    pub default_branch: Option<String>,
    /// What the remote has now at `dest` and at its default branch, as it reported them.
    pub remote_tips: Vec<String>,
}

impl PushTarget {
    /// Whether the push lands on the remote's default branch. A remote that doesn't say which
    /// branch is its default counts as yes.
    pub fn is_default(&self) -> bool {
        self.default_branch
            .as_deref()
            .is_none_or(|d| d == self.branch)
    }

    /// What an approval of this push covers besides the commits: the remote, its URL, the
    /// destination and whether it is the default branch. Local only.
    pub fn identity(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}",
            self.remote,
            self.url,
            self.dest,
            self.is_default()
        )
    }
}

/// Resolve one named remote's effective push URL before asking the remote about its refs.
fn remote_push_url(git: &Git, repo: &Path, remote: &str) -> Result<String> {
    if !safe_remote(remote) {
        return Err(GitError::Conflict("the branch has no remote".into()));
    }
    let remotes = cmd(git, repo).args(["remote"]).run()?.text();
    if !remotes.lines().any(|r| r.trim() == remote) {
        return Err(GitError::NotFound("a remote to push to".into()));
    }
    push_url(git, repo, remote)
}

/// `remote`'s one push URL (`get-url --push --all`). None, more than one, a `<helper>::`
/// URL (a program) or one that starts with a dash fails.
pub fn push_url(git: &Git, repo: &Path, remote: &str) -> Result<String> {
    let urls = cmd(git, repo)
        .args(["remote", "get-url", "--push", "--all", "--", remote])
        .run()?
        .text();
    let urls: Vec<&str> = urls
        .lines()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .collect();
    let [url] = urls.as_slice() else {
        return Err(GitError::Conflict(
            "the remote has no push URL, or more than one".into(),
        ));
    };
    let url = (*url).to_owned();
    // A remote helper (`<transport>::<address>`) is a program; a leading dash is an option.
    let before_slash = url.split('/').next().unwrap_or_default();
    if url.starts_with('-') || before_slash.contains("::") {
        return Err(GitError::Conflict(
            "the remote's push URL is not usable".into(),
        ));
    }
    // `url.<base>.insteadOf` / `pushInsteadOf`, in any scope, would rewrite the URL again when
    // it is given to `ls-remote` and to `push`, and differently for each: the check could see
    // one repository and the push reach another. Only a URL no rule rewrites is used.
    let rules = config_values(git, repo, r"^url\..*\.(insteadof|pushinsteadof)$")?;
    if rules.iter().any(|base| url.starts_with(base.as_str())) {
        return Err(GitError::Conflict(
            "the remote's push URL is rewritten by url settings".into(),
        ));
    }
    // A `git://` URL starts `core.gitProxy` when one is set in any scope (a list setting `-c`
    // can't empty).
    if url.to_ascii_lowercase().starts_with("git://")
        && !config_values(git, repo, r"^core\.gitproxy$")?.is_empty()
    {
        return Err(GitError::Conflict(
            "a git:// push URL would start a proxy program".into(),
        ));
    }
    Ok(url)
}

/// Read the destination and default-branch tips from the remote itself.
fn ask_remote(
    git: &Git,
    repo: &Path,
    url: &str,
    dest: &str,
    empty_hooks: &Path,
) -> Result<(Option<String>, Vec<String>)> {
    let upload_pack = if is_local_url(url) {
        local_pack(git, empty_hooks, "upload-pack")
    } else {
        "git-upload-pack".to_owned()
    };
    let listed = cmd(git, repo)
        .args([
            "ls-remote",
            "--symref",
            &format!("--upload-pack={upload_pack}"),
            "--",
            url,
            "HEAD",
            dest,
        ])
        .timeout(std::time::Duration::from_secs(60))
        .run()?
        .text();
    let mut default_branch = None;
    let mut remote_tips = Vec::new();
    for line in listed.lines() {
        let Some((left, name)) = line.split_once('\t') else {
            continue;
        };
        if let Some(target) = left.strip_prefix("ref: ") {
            if name == "HEAD" {
                default_branch = target.trim().strip_prefix("refs/heads/").map(str::to_owned);
            }
        } else if (name == "HEAD" || name == dest) && is_oid(left.trim()) {
            remote_tips.push(left.trim().to_owned());
        }
    }
    remote_tips.sort_unstable();
    remote_tips.dedup();
    Ok((default_branch, remote_tips))
}

/// The current branch, its remote (`branch.<name>.remote`, else `origin`, and only a remote
/// `git remote` lists), that remote's one push URL and the branch of the same name there. The
/// push URL itself is asked which branch is its default and what it holds now (`ls-remote`):
/// no local tracking ref is trusted, since anything in the checkout can write one, and a fetch
/// URL may be another repository. A detached `HEAD`, an unknown remote, a remote with more than
/// one push URL, a `<helper>::` URL or a remote that can't be reached fails.
pub fn push_target(git: &Git, repo: &Path, empty_hooks: &Path) -> Result<PushTarget> {
    let branch = current_branch(git, repo)?;
    let remote = config_get(git, repo, &format!("branch.{branch}.remote"))?
        .unwrap_or_else(|| "origin".into());
    let url = remote_push_url(git, repo, &remote)?;
    // As `push.default=simple`: always the branch of the same name. A branch started from
    // `origin/main` tracks `main`, and following that would push a feature onto `main`.
    let dest = format!("refs/heads/{branch}");
    let tip = cmd(git, repo)
        .args(["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"])
        .run()?
        .text()
        .trim()
        .to_owned();
    let (default_branch, remote_tips) = ask_remote(git, repo, &url, &dest, empty_hooks)?;
    Ok(PushTarget {
        remote,
        url,
        branch,
        dest,
        tip,
        default_branch,
        remote_tips,
    })
}

/// Where a push from the agent's shell goes: `remote` (a remote `git remote` lists; `None`:
/// as [`push_target`] picks it), `src` (a branch, `HEAD` or a commit id; `None`: `HEAD`) and
/// `dest` (`refs/heads/…`; `None`: the branch of the same name). The remote's one push URL is
/// asked what it holds, as in [`push_target`], with the same limits. A name Tamma won't pass
/// on, or a commit id `src` with no `dest`, fails.
pub fn push_target_for(
    git: &Git,
    repo: &Path,
    remote: Option<&str>,
    src: Option<&str>,
    dest: Option<&str>,
    empty_hooks: &Path,
) -> Result<PushTarget> {
    let implicit_refspec = src.is_none();
    let src = src.unwrap_or("HEAD");
    if !safe_name(src) || dest.is_some_and(|d| !safe_name(d) || !d.starts_with("refs/")) {
        return Err(GitError::Conflict("a push Tamma can't check".into()));
    }
    let branch = if src == "HEAD" {
        current_branch(git, repo)?
    } else {
        src.strip_prefix("refs/heads/").unwrap_or(src).to_owned()
    };
    let unsupported = || GitError::Conflict("a push Tamma can't check".into());
    let remote = match remote {
        Some(r) => r.to_owned(),
        None => {
            if config_get(git, repo, "remote.pushDefault")?.is_some()
                || config_get(git, repo, &format!("branch.{branch}.pushRemote"))?.is_some()
            {
                return Err(unsupported());
            }
            config_get(git, repo, &format!("branch.{branch}.remote"))?
                .unwrap_or_else(|| "origin".into())
        }
    };
    // Explicit refspecs override push.default and the remote's implicit refspecs. Mirror,
    // followed tags and recursion can still widen an explicit push.
    let enabled = |key| {
        config_setting(git, repo, key, &["--type=bool"])
            .map(|setting| setting.is_some_and(|v| v != "false"))
    };
    if (implicit_refspec
        && (config_get(git, repo, "push.default")?.is_some_and(|v| v != "simple")
            || config_get(git, repo, &format!("remote.{remote}.push"))?.is_some()))
        || enabled("push.followTags")?
        || enabled(&format!("remote.{remote}.mirror"))?
        || config_get(git, repo, "push.recurseSubmodules")?.is_some_and(|value| {
            !matches!(
                value.to_ascii_lowercase().as_str(),
                "no" | "false" | "off" | "0"
            )
        })
    {
        return Err(unsupported());
    }
    let url = remote_push_url(git, repo, &remote)?;
    let dest = match dest {
        Some(d) => d.to_owned(),
        None if is_oid(src) => {
            return Err(GitError::Conflict("a push Tamma can't check".into()));
        }
        None => format!("refs/heads/{branch}"),
    };
    let tip = cmd(git, repo)
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{src}^{{commit}}"),
        ])
        .run()?
        .text()
        .trim()
        .to_owned();
    let (default_branch, remote_tips) = ask_remote(git, repo, &url, &dest, empty_hooks)?;
    Ok(PushTarget {
        remote,
        url,
        branch: dest.strip_prefix("refs/heads/").unwrap_or(&dest).to_owned(),
        dest,
        tip,
        default_branch,
        remote_tips,
    })
}

/// The values of every setting, in any scope, whose key matches `pattern` (git's extended
/// regular expression over the lower-case key). A setting with no value counts as empty.
fn config_values(git: &Git, repo: &Path, pattern: &str) -> Result<Vec<String>> {
    let out = cmd(git, repo)
        .args(["config", "-z", "--get-regexp", pattern])
        .run_allow_fail()?;
    // Exit code 1: none set.
    if !matches!(out.code, Some(0 | 1)) {
        return Err(GitError::Conflict("the settings could not be read".into()));
    }
    Ok(split_nul(&out.stdout)
        .filter(|r| !r.is_empty())
        .map(|r| {
            let r = String::from_utf8_lossy(r);
            r.split_once('\n')
                .map(|(_, v)| v.to_owned())
                .unwrap_or_default()
        })
        .collect())
}

/// What a push would send: its commits and the paths they add or change. Local only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushRange {
    /// The commits, newest first.
    pub commits: Vec<String>,
    pub changes: ChangeSet,
}

impl PushRange {
    /// A local SHA-256 over the sorted commit ids.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut commits = self.commits.clone();
        commits.sort_unstable();
        let mut h = Sha256::new();
        for c in commits {
            h.update(c.as_bytes());
            h.update([0]);
        }
        hex::encode(h.finalize())
    }
}

/// The commits a push of `target` would send and each commit's own changes (`diff-tree`,
/// every parent of a merge): every commit reachable from the tip that is not on the remote's
/// destination branch or its default branch, as the remote reported them. Other remote
/// branches don't count, and nor does any local tracking ref.
pub fn push_range(git: &Git, repo: &Path, target: &PushTarget) -> Result<PushRange> {
    let mut input = format!("{}\n", target.tip);
    for oid in &target.remote_tips {
        input.push_str(&format!("^{oid}\n"));
    }
    let list = cmd(git, repo)
        .args([
            "rev-list",
            &format!("--max-count={}", MAX_PUSH_COMMITS + 1),
            "--ignore-missing",
            "--stdin",
        ])
        .stdin(input.into_bytes())
        .run()?
        .text();
    let commits: Vec<String> = list
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if commits.len() > MAX_PUSH_COMMITS {
        return Err(GitError::Conflict("too many commits to check".into()));
    }
    if commits.is_empty() {
        return Ok(PushRange::default());
    }
    let changes = changes_of(git, repo, &commits)?;
    Ok(PushRange { commits, changes })
}

/// The paths each of `commits` adds or changes (`diff-tree`, every parent of a merge).
pub fn changes_of(git: &Git, repo: &Path, commits: &[String]) -> Result<ChangeSet> {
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

/// Whether a commit or a push runs the project's hooks.
#[derive(Debug, Clone, Copy)]
pub enum Hooks<'a> {
    /// As the person's own `git commit` would, with only an allowlisted environment
    /// ([`HookEnv`]: no Tamma or agent variables, and the SSH agent only for a push) and
    /// [`HOOK_TIMEOUT`].
    Run,
    /// None run: `core.hooksPath` points at `empty_dir` (an empty folder Tamma owns) and
    /// `--no-verify` is passed.
    Off { empty_dir: &'a Path },
}

/// How a commit or a push ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ran<T> {
    Done(T),
    /// It failed (a hook said no, or git did): its output, cut to [`MAX_RUN_OUTPUT`], for the
    /// agent that asked. Never logged, stored or sent anywhere else.
    Failed(String),
}

fn with_hooks<'a>(git: &'a Git, repo: &Path, hooks: Hooks<'_>, env: HookEnv) -> GitCmd<'a> {
    match hooks {
        Hooks::Run => cmd(git, repo)
            .hook_env(env)
            .timeout(HOOK_TIMEOUT)
            .keep_stderr(MAX_RUN_OUTPUT),
        Hooks::Off { empty_dir } => cmd(git, repo).arg("-c").arg({
            let mut v = std::ffi::OsString::from("core.hooksPath=");
            v.push(empty_dir.as_os_str());
            v
        }),
    }
}

fn run_output(out: &crate::runner::GitOutput) -> String {
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&out.stderr);
    }
    if text.len() > MAX_RUN_OUTPUT {
        let mut cut = MAX_RUN_OUTPUT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

/// `git commit` of the index with `message`. Returns the new `HEAD`.
pub fn commit_index(
    git: &Git,
    repo: &Path,
    message: &str,
    hooks: Hooks<'_>,
) -> Result<Ran<String>> {
    commit_index_in_as(git, repo, None, message, hooks, false)
}

/// `git commit` of a private temporary index (`GIT_INDEX_FILE = index`) with `message`,
/// without touching the checkout's real `.git/index`. Returns the new `HEAD`.
pub fn commit_in_index(
    git: &Git,
    repo: &Path,
    index: &Path,
    message: &str,
    hooks: Hooks<'_>,
) -> Result<Ran<String>> {
    commit_index_in_as(git, repo, Some(index), message, hooks, false)
}

/// [`commit_index`], as Tamma's fixed checkpoint identity when `checkpoint_identity` is set
/// (a commit Tamma makes on its own, such as a delegated thread's merge back).
pub fn commit_index_as(
    git: &Git,
    repo: &Path,
    message: &str,
    hooks: Hooks<'_>,
    checkpoint_identity: bool,
) -> Result<Ran<String>> {
    commit_index_in_as(git, repo, None, message, hooks, checkpoint_identity)
}

fn commit_index_in_as(
    git: &Git,
    repo: &Path,
    index: Option<&Path>,
    message: &str,
    hooks: Hooks<'_>,
    checkpoint_identity: bool,
) -> Result<Ran<String>> {
    let mut c = with_hooks(git, repo, hooks, HookEnv::Commit);
    if let Some(index) = index {
        c = c.index_file(index);
    }
    if checkpoint_identity {
        c = c.checkpoint_identity();
    }
    let mut c = c.args(["commit", "-q", "--cleanup=strip"]);
    if matches!(hooks, Hooks::Off { .. }) {
        c = c.arg("--no-verify");
    }
    let out = c
        .args(["-F", "-"])
        .stdin(message.as_bytes().to_vec())
        .run_allow_fail()?;
    if !out.success() {
        return Ok(Ran::Failed(run_output(&out)));
    }
    Ok(Ran::Done(head_commit(git, repo)?.ok_or_else(|| {
        GitError::NotFound("the new commit".into())
    })?))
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

/// Takes back commits on `branch` (`refs/heads/<branch>`, never `HEAD`), if it still points
/// at `new`: it returns to `old` and the index keeps what is staged, as `git reset --soft`
/// would. No hook runs.
pub fn undo_commit(
    git: &Git,
    repo: &Path,
    branch: &str,
    new: &str,
    old: Option<&str>,
    empty_hooks: &Path,
) -> Result<()> {
    if !safe_name(branch) {
        return Err(GitError::Conflict("HEAD is not on a branch".into()));
    }
    let name = format!("refs/heads/{branch}");
    let c = with_hooks(
        git,
        repo,
        Hooks::Off {
            empty_dir: empty_hooks,
        },
        HookEnv::Commit,
    )
    .args(["update-ref", "-m", "tamma: take back a blocked commit"]);
    match old {
        Some(old) => c.args([name.as_str(), old, new]).run()?,
        None => c.args(["-d", name.as_str(), new]).run()?,
    };
    Ok(())
}

/// Pushes exactly `target.tip` to `target.dest` at `target.url` (the push URL checked, not
/// whatever the remote's settings say by then). Never forces, never pushes submodules or tags
/// along with it. After it, the remote's tracking branch shows the push when the remote keeps
/// the usual ones; that update runs no hook (`empty_hooks`, as [`Hooks::Off`]).
///
/// A remote that is a folder on this computer runs its `receive-pack` here, in that
/// repository: it runs with that repository's hooks, automatic maintenance, file-system
/// monitor and alternate-refs command switched off, and never updates a checked-out branch.
pub fn push(
    git: &Git,
    repo: &Path,
    target: &PushTarget,
    hooks: Hooks<'_>,
    empty_hooks: &Path,
) -> Result<Ran<()>> {
    let receive_pack = if is_local_url(&target.url) {
        local_pack(git, empty_hooks, "receive-pack")
    } else {
        "git-receive-pack".to_owned()
    };
    let mut c = with_hooks(git, repo, hooks, HookEnv::Push).args([
        "push",
        "--porcelain",
        "--recurse-submodules=no",
        "--no-follow-tags",
        &format!("--receive-pack={receive_pack}"),
    ]);
    if matches!(hooks, Hooks::Off { .. }) {
        c = c.arg("--no-verify");
    }
    let out = c
        .args([
            "--",
            target.url.as_str(),
            &format!("{}:{}", target.tip, target.dest),
        ])
        .run_allow_fail()?;
    if !out.success() {
        return Ok(Ran::Failed(run_output(&out)));
    }
    let usual = format!("+refs/heads/*:refs/remotes/{}/*", target.remote);
    let fetch = cmd(git, repo)
        .args([
            "config",
            "--get-all",
            &format!("remote.{}.fetch", target.remote),
        ])
        .run_allow_fail()?
        .text();
    if fetch.lines().any(|l| l.trim() == usual) {
        // `update-ref` runs the `reference-transaction` hook: never here.
        let off = Hooks::Off {
            empty_dir: empty_hooks,
        };
        let _ = with_hooks(git, repo, off, HookEnv::Commit)
            .args([
                "update-ref",
                "-m",
                "tamma: pushed",
                &format!("refs/remotes/{}/{}", target.remote, target.branch),
                &target.tip,
            ])
            .run();
    }
    Ok(Ran::Done(()))
}

/// Whether git would reach `url` as a folder on this computer (`file://`, or a path: no
/// `scheme://` and no `host:` before the first `/`).
fn is_local_url(url: &str) -> bool {
    if url.starts_with(r"\\?\") || url.starts_with("//?/") {
        return true;
    }
    if let Some((scheme, _)) = url.split_once("://") {
        let mut bytes = scheme.bytes();
        if bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
            && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
        {
            return scheme.eq_ignore_ascii_case("file");
        }
    }
    // `C:\…` / `C:/…` is a Windows path, not `host:path`.
    let drive = cfg!(windows)
        && matches!(url.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    drive || !url.split('/').next().unwrap_or_default().contains(':')
}

/// Options for the pack service in a local remote. Git runs it with the shell,
/// and the service cannot rely on inheriting the caller's Git config overrides.
fn local_pack(git: &Git, empty_hooks: &Path, service: &str) -> String {
    fn quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
    let bin = git.binary().to_string_lossy().replace('\\', "/");
    let hooks = empty_hooks.to_string_lossy().replace('\\', "/");
    let mut cmd = format!("{} --no-replace-objects", quote(&bin));
    for opt in [
        format!("core.hooksPath={hooks}"),
        "core.fsmonitor=false".into(),
        "core.alternateRefsCommand=".into(),
        "core.useReplaceRefs=false".into(),
        "gc.auto=0".into(),
        "maintenance.auto=false".into(),
    ] {
        cmd.push_str(" -c ");
        cmd.push_str(&quote(&opt));
    }
    if service == "receive-pack" {
        cmd.push_str(" -c 'receive.autogc=false' -c 'receive.denyCurrentBranch=refuse'");
    }
    cmd.push(' ');
    cmd.push_str(service);
    cmd
}

// ---- The same guard where Tamma itself commits, merges or pushes. ----

/// The stable code of a commit, merge or push the guard stopped.
pub const BLOCKED_SECRET_CODE: &str = "REPO.BLOCKED_SECRET";

/// Where the guard ran when it stopped something: the contract's step and the counts. Never a
/// name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Blocked {
    /// `hygiene-check` (a commit or a merge) or `push`.
    pub step_id: &'static str,
    pub counts: Counts,
}

impl Blocked {
    /// What a stopped site records: the code, the step, `blocked-secret` and the counts, in the
    /// contract's words.
    pub fn data(&self) -> serde_json::Value {
        serde_json::json!({
            "code": BLOCKED_SECRET_CODE,
            "step_id": self.step_id,
            "outcome": "blocked-secret",
            "counts": self.counts,
        })
    }
}

/// What a guarded site is about to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guarded {
    /// Record a commit (a commit, `commit-tree`, or a merge that makes one).
    Commit,
    /// Send commits to a remote.
    Push,
}

/// The shared check where Tamma commits, merges or pushes `set`: a secret it adds or changes
/// fails with [`GitError::SecretBlocked`] (deletions never count). Otherwise the counts.
pub fn guard(set: &ChangeSet, what: Guarded) -> Result<Report> {
    let (report, _) = set.check(CheckOutcome::SecretStaged);
    if report.counts.secret > 0 {
        return Err(GitError::SecretBlocked(Blocked {
            step_id: match what {
                Guarded::Commit => "hygiene-check",
                Guarded::Push => "push",
            },
            counts: report.counts,
        }));
    }
    Ok(report)
}

/// What `git add -A` and a commit would record, by name only and before anything is staged:
/// what is staged now, tracked files changed in the checkout, and untracked files that aren't
/// ignored. No file is opened or hashed. Deletions are left out (they never count).
pub fn pending(git: &Git, repo: &Path) -> Result<ChangeSet> {
    let mut set = staged(git, repo)?;
    set.entries.retain(|e| !e.deleted);
    let mut names = Vec::new();
    for args in [
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=d",
            "--no-ext-diff",
        ][..],
        &["ls-files", "-z", "--others", "--exclude-standard"][..],
    ] {
        let out = cmd(git, repo).args(args).run()?;
        names.extend(
            split_nul(&out.stdout)
                .filter(|n| !n.is_empty())
                .map(|n| String::from_utf8_lossy(n).into_owned()),
        );
    }
    set.entries
        .extend(names.into_iter().map(|path| ChangedPath {
            path,
            mode: String::new(),
            blob: String::new(),
            deleted: false,
        }));
    Ok(set)
}

/// The paths every commit in `from..to` adds or changes, commit by commit: a secret committed
/// and deleted again still counts. More than [`MAX_PUSH_COMMITS`] commits fails.
pub fn range_changes(git: &Git, repo: &Path, from: Option<&str>, to: &str) -> Result<ChangeSet> {
    let commits = commits_between(git, repo, from, to)?;
    changes_of(git, repo, &commits)
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn local_transport_requires_git_path_syntax() {
        for path in ["/tmp/a://b.git", "./origin.git", "file:///tmp/repo.git"] {
            assert!(is_local_url(path), "{path}");
        }
        assert!(is_local_url(r"\\?\C:\test repo\remote.git"));
        assert!(is_local_url("//?/C:/test repo/remote.git"));
        for url in [
            "https://example.invalid/repo",
            "git+ssh://host/repo",
            "host:repo",
        ] {
            assert!(!is_local_url(url), "{url}");
        }
    }

    #[test]
    fn local_upload_pack_carries_its_own_config_overrides() -> super::Result<()> {
        let git = Git::system()?;
        let cmd = local_pack(&git, Path::new("empty hooks"), "upload-pack");
        for arg in [
            "--no-replace-objects",
            "core.hooksPath=empty hooks",
            "core.fsmonitor=false",
            "core.alternateRefsCommand=",
            "core.useReplaceRefs=false",
            "gc.auto=0",
            "maintenance.auto=false",
        ] {
            assert!(cmd.contains(arg), "{arg}");
        }
        assert!(cmd.ends_with(" upload-pack"));
        Ok(())
    }

    #[test]
    fn propose_respects_directory_and_nested_ignore_rules_without_proposing_broader_rules() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = Git::system().unwrap_or_else(|err| panic!("system Git unavailable: {err}"));
        git.cmd(repo).args(["init", "-q"]).run().unwrap();

        std::fs::create_dir_all(repo.join("logs")).unwrap();
        std::fs::write(repo.join("logs/old.log"), "tracked").unwrap();
        git.cmd(repo)
            .args(["add", "-f", "logs/old.log"])
            .run()
            .unwrap();
        std::fs::write(repo.join(".gitignore"), "logs/\n").unwrap();

        // `logs/old.log` alone is covered by the integration test
        // `ignoring_a_directory_does_not_propose_ignoring_logs_throughout_the_repository`.
        // An unignored sibling still proposes the rule while the ignored path does not.
        std::fs::write(repo.join("other.log"), "tracked").unwrap();
        git.cmd(repo)
            .args(["add", "-f", "other.log"])
            .run()
            .unwrap();
        let mixed = propose(
            &git,
            repo,
            &[
                Finding {
                    path: "logs/old.log".into(),
                    category: Category::Local,
                    tracked: true,
                },
                Finding {
                    path: "other.log".into(),
                    category: Category::Local,
                    tracked: true,
                },
            ],
        )
        .unwrap();
        assert_eq!(mixed.untrack, ["logs/old.log", "other.log"]);
        assert_eq!(mixed.rules, ["*.log"]);

        // Paths starting with `:` must not trigger git pathspec magic errors.
        std::fs::write(repo.join(".gitignore"), "logs/\n*.log\n").unwrap();
        let colon_path = ":!weird.log";
        let colon_proposal = propose(
            &git,
            repo,
            &[Finding {
                path: colon_path.into(),
                category: Category::Local,
                tracked: true,
            }],
        )
        .unwrap();
        assert_eq!(colon_proposal.untrack, [colon_path]);
        assert_eq!(colon_proposal.rules, Vec::<String>::new());
    }

    #[test]
    fn propose_ignores_local_info_exclude_and_negated_rules_while_respecting_repo_gitignores() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = Git::system().unwrap_or_else(|err| panic!("system Git unavailable: {err}"));
        git.cmd(repo).args(["init", "-q"]).run().unwrap();

        // File listed ONLY in `.git/info/exclude` must still propose its shared `.gitignore` rule.
        std::fs::write(repo.join(".git/info/exclude"), "local-only.log\n").unwrap();
        std::fs::write(repo.join("local-only.log"), "tracked").unwrap();
        git.cmd(repo)
            .args(["add", "-f", "local-only.log"])
            .run()
            .unwrap();

        let local_exclude = propose(
            &git,
            repo,
            &[Finding {
                path: "local-only.log".into(),
                category: Category::Local,
                tracked: true,
            }],
        )
        .unwrap();
        assert_eq!(local_exclude.untrack, ["local-only.log"]);
        assert_eq!(local_exclude.rules, ["*.log"]);

        // Root `.gitignore` (`logs/`) and nested `.gitignore` (`nested/.gitignore` with `*.log`)
        // suppress proposing `*.log`, whereas a negated `!app/keep.log` rule is NOT treated as
        // ignored and still proposes `*.log`.
        std::fs::create_dir_all(repo.join("logs")).unwrap();
        std::fs::create_dir_all(repo.join("nested")).unwrap();
        std::fs::create_dir_all(repo.join("app")).unwrap();
        std::fs::write(repo.join("logs/old.log"), "tracked").unwrap();
        std::fs::write(repo.join("nested/sub.log"), "tracked").unwrap();
        std::fs::write(repo.join("app/keep.log"), "tracked").unwrap();
        std::fs::write(repo.join("nested/.gitignore"), "*.log\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "logs/\napp/*.log\n!app/keep.log\n").unwrap();
        git.cmd(repo)
            .args([
                "add",
                "-f",
                "logs/old.log",
                "nested/sub.log",
                "app/keep.log",
            ])
            .run()
            .unwrap();

        let ignored_only = propose(
            &git,
            repo,
            &[
                Finding {
                    path: "logs/old.log".into(),
                    category: Category::Local,
                    tracked: true,
                },
                Finding {
                    path: "nested/sub.log".into(),
                    category: Category::Local,
                    tracked: true,
                },
            ],
        )
        .unwrap();
        assert_eq!(ignored_only.untrack, ["logs/old.log", "nested/sub.log"]);
        assert_eq!(ignored_only.rules, Vec::<String>::new());

        let negated = propose(
            &git,
            repo,
            &[Finding {
                path: "app/keep.log".into(),
                category: Category::Local,
                tracked: true,
            }],
        )
        .unwrap();
        assert_eq!(negated.untrack, ["app/keep.log"]);
        assert_eq!(negated.rules, ["*.log"]);

        // Direct parser checks for worktree absolute excludes, external paths, and escaped `!`.
        let verbose = concat!(
            ".gitignore\01\0logs/\0logs/old.log\0",
            "nested/.gitignore\01\0*.log\0nested/sub.log\0",
            ".git/info/exclude\01\0local.log\0local.log\0",
            "/tmp/repo/.git/info/exclude\02\0wt.log\0wt.log\0",
            "/home/dev/.gitignore\01\0global.log\0global.log\0",
            ".gitignore\03\0!app/keep.log\0app/keep.log\0",
            ".gitignore\04\0\\!bang.log\0!bang.log\0",
            ".gitignore\05\0*.log\0./:!weird.log\0",
        );
        let parsed = parse_check_ignore_verbose(verbose.as_bytes());
        assert!(parsed.contains("logs/old.log"));
        assert!(parsed.contains("nested/sub.log"));
        assert!(parsed.contains("!bang.log"));
        assert!(parsed.contains(":!weird.log"));
        assert!(!parsed.contains("local.log"));
        assert!(!parsed.contains("wt.log"));
        assert!(!parsed.contains("global.log"));
        assert!(!parsed.contains("app/keep.log"));
    }

    #[cfg(unix)]
    #[test]
    fn propose_skips_symlinked_parent_dirs_without_aborting_check_ignore() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let external = dir.path().join("external");
        std::fs::create_dir_all(repo.join("logs")).unwrap();
        std::fs::create_dir_all(repo.join("ignored_dir")).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let git = Git::system().unwrap_or_else(|err| panic!("system Git unavailable: {err}"));
        git.cmd(&repo).args(["init", "-q"]).run().unwrap();

        std::fs::write(repo.join("logs/old.log"), "tracked").unwrap();
        std::fs::write(repo.join("other.log"), "tracked").unwrap();
        std::fs::write(repo.join("ignored_dir/.env"), "SECRET=1").unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored_dir/\n").unwrap();
        git.cmd(&repo)
            .args(["add", "-f", "logs/old.log", "other.log", "ignored_dir/.env"])
            .run()
            .unwrap();

        // Replace `logs` directory in the checkout with a symlink while `logs/old.log` stays in
        // the index.
        std::fs::remove_dir_all(repo.join("logs")).unwrap();
        std::os::unix::fs::symlink(&external, repo.join("logs")).unwrap();

        let proposal = propose(
            &git,
            &repo,
            &[
                Finding {
                    path: "logs/old.log".into(),
                    category: Category::Local,
                    tracked: true,
                },
                Finding {
                    path: "other.log".into(),
                    category: Category::Local,
                    tracked: true,
                },
                Finding {
                    path: "ignored_dir/.env".into(),
                    category: Category::Secret,
                    tracked: true,
                },
            ],
        )
        .unwrap();
        assert_eq!(
            proposal.untrack,
            ["ignored_dir/.env", "logs/old.log", "other.log"]
        );
        // `other.log` (and skipped `logs/old.log`) proposes `*.log`, while unrelated
        // `ignored_dir/.env` in the same batch is still recognized as ignored by `ignored_dir/`.
        assert_eq!(proposal.rules, ["*.log"]);

        // Collapsed directory finding with trailing slash over a symlink also does not abort.
        let dir_proposal = propose(
            &git,
            &repo,
            &[Finding {
                path: "logs/".into(),
                category: Category::Local,
                tracked: true,
            }],
        )
        .unwrap();
        assert_eq!(dir_proposal.untrack, ["logs/"]);
    }

    #[test]
    fn seed_temp_index_and_sync_preserve_mtime_for_racy_same_size_edits() {
        use std::time::{Duration, UNIX_EPOCH};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&work).unwrap();

        let git = Git::system().unwrap_or_else(|err| panic!("system Git unavailable: {err}"));
        git.cmd(&repo)
            .args(["init", "-q", "-b", "main"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.email", "tamma-test@example.com"])
            .run()
            .unwrap();
        git.cmd(&repo)
            .args(["config", "user.name", "Tamma Test"])
            .run()
            .unwrap();
        // Compare mtime + size only (ignoring ctime) so stamping `keep.txt` back to `t0`
        // deterministically reproduces the exact same-second racy-clean skip on macOS and Linux.
        git.cmd(&repo)
            .args(["config", "core.trustctime", "false"])
            .run()
            .unwrap();

        std::fs::write(repo.join("keep.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("other.txt"), "o1\n").unwrap();
        git.cmd(&repo).args(["add", "-A"]).run().unwrap();
        git.cmd(&repo)
            .args(["commit", "-q", "-m", "seed"])
            .run()
            .unwrap();
        let before = head_commit(&git, &repo).unwrap().unwrap();

        // Stamp both files and `.git/index` to a fixed past second `t0` so the test is completely
        // independent of OS timestamp granularity and wall-clock timing.
        let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let stamp = |p: &Path, t: std::time::SystemTime| {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(t).set_accessed(t))
                .unwrap();
        };
        let real_index = real_index_path(&git, &repo).unwrap();
        stamp(&repo.join("keep.txt"), t0);
        stamp(&repo.join("other.txt"), t0);
        git.cmd(&repo)
            .args(["update-index", "--refresh"])
            .run()
            .unwrap();
        stamp(&real_index, t0);

        // Same-size edits stamped back to `t0` (racily clean against `real_index` at `t0`).
        std::fs::write(repo.join("keep.txt"), "v2\n").unwrap();
        std::fs::write(repo.join("other.txt"), "o2\n").unwrap();
        stamp(&repo.join("keep.txt"), t0);
        stamp(&repo.join("other.txt"), t0);

        // Control: a copy whose mtime is newer than `t0` (what `std::fs::copy` does on Linux)
        // causes `git add` to skip the same-size racy edit on every platform, including macOS.
        let stale_copy = work.join("stale-copy");
        std::fs::copy(&real_index, &stale_copy).unwrap();
        stamp(&stale_copy, t0 + Duration::from_secs(60));
        crate::nested::stage_paths(&git, &repo, Some(&stale_copy), &["keep.txt".into()]).unwrap();
        assert!(
            staged_in(&git, &repo, Some(&stale_copy))
                .unwrap()
                .entries
                .is_empty(),
            "control: newer index mtime must reproduce the racy skip on macOS and Linux"
        );
        // Stat-cache-free verification still detects that `keep.txt` differs from `stale_copy`
        // and from `before`.
        assert_eq!(
            paths_differing_from_index(&git, &repo, &stale_copy, &["keep.txt".into()], &work)
                .unwrap(),
            vec!["keep.txt".to_owned()],
            "paths_differing_from_index must catch an uncommitted racy same-size edit"
        );
        assert_eq!(
            paths_differing_from_tree(&git, &repo, &before, &["keep.txt".into()], &work).unwrap(),
            vec!["keep.txt".to_owned()],
            "paths_differing_from_tree must catch an uncommitted racy same-size edit"
        );

        // Fixed path: `seed_temp_index` preserves `t0`, so `stage_paths` stages `keep.txt`.
        let tmp_index = work.join("tmp-index");
        seed_temp_index(&git, &repo, &tmp_index).unwrap();
        assert_eq!(
            std::fs::metadata(&tmp_index).unwrap().modified().unwrap(),
            t0
        );
        crate::nested::stage_paths(&git, &repo, Some(&tmp_index), &["keep.txt".into()]).unwrap();
        assert!(
            paths_differing_from_index(&git, &repo, &tmp_index, &["keep.txt".into()], &work)
                .unwrap()
                .is_empty(),
            "paths_differing_from_index must be empty once keep.txt is staged"
        );
        let staged = staged_in(&git, &repo, Some(&tmp_index)).unwrap();
        assert_eq!(staged.entries.len(), 1, "{staged:?}");
        assert_eq!(staged.entries[0].path, "keep.txt");

        let empty_hooks = work.join("empty-hooks");
        std::fs::create_dir_all(&empty_hooks).unwrap();
        let after = match commit_in_index(
            &git,
            &repo,
            &tmp_index,
            "racy edit",
            Hooks::Off {
                empty_dir: &empty_hooks,
            },
        )
        .unwrap()
        {
            Ran::Done(oid) => oid,
            Ran::Failed(msg) => panic!("commit failed: {msg}"),
        };
        assert!(
            paths_differing_from_tree(&git, &repo, &after, &["keep.txt".into()], &work)
                .unwrap()
                .is_empty(),
            "paths_differing_from_tree must be empty once keep.txt is committed"
        );
        assert_eq!(
            git.cmd(&repo)
                .args(["show", &format!("{after}:keep.txt")])
                .run()
                .unwrap()
                .text(),
            "v2"
        );

        // Sync `keep.txt` into the real index and prove untouched racy `other.txt` stays visible.
        let recorded = committed(&git, &repo, Some(&before), &after).unwrap();
        sync_index_paths(&git, &repo, Some(&before), &recorded, &work).unwrap();
        assert_eq!(
            std::fs::metadata(&real_index).unwrap().modified().unwrap(),
            t0
        );
        let unstaged = git
            .cmd(&repo)
            .args(["diff", "--name-only"])
            .run()
            .unwrap()
            .text();
        assert_eq!(unstaged, "other.txt");
    }

    #[cfg(unix)]
    #[test]
    fn paths_differing_from_tree_handles_folders_and_does_not_read_unrelated_tracked_files() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("repo");
        let work = root.join("work");
        let hits = work.join("filter.hits");
        let filter_script = work.join("counter-filter.sh");
        let global_cfg = work.join("global.gitconfig");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            &filter_script,
            format!("#!/bin/sh\necho hit >> '{}'\ncat\n", hits.display()),
        )
        .unwrap();
        std::fs::set_permissions(&filter_script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            &global_cfg,
            format!(
                "[filter \"counter\"]\n\tclean = {}\n",
                filter_script.display()
            ),
        )
        .unwrap();
        let git = Git::system()
            .unwrap()
            .with_env("GIT_CONFIG_NOSYSTEM", "1")
            .with_env("GIT_CONFIG_GLOBAL", &global_cfg);

        let run = |args: &[&str]| {
            git.cmd(&repo)
                .checkpoint_identity()
                .args(args)
                .run()
                .unwrap()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitattributes"), "*.counted filter=counter\n").unwrap();
        std::fs::write(repo.join("unrelated.counted"), "payload\n").unwrap();
        std::fs::write(repo.join("keep.txt"), "same\n").unwrap();
        std::fs::write(repo.join("sub/clean.txt"), "clean\n").unwrap();
        std::fs::write(repo.join("sub/dirty.txt"), "v1\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "init"]);
        assert!(
            hits.exists(),
            "sanity: global clean filter must run when staging unrelated.counted"
        );
        std::fs::remove_file(&hits).unwrap();

        let head_tree = run(&["rev-parse", "HEAD^{tree}"]).text();
        std::fs::write(repo.join("sub/dirty.txt"), "v2\n").unwrap();
        std::fs::write(repo.join("sub/new.txt"), "untracked\n").unwrap();

        // Check `keep.txt` and folder `sub`: finds only `sub/dirty.txt` and `sub/new.txt`,
        // omits unchanged `keep.txt` and `sub/clean.txt`, and NEVER invokes `unrelated.counted`'s
        // clean filter.
        let diff = paths_differing_from_tree(
            &git,
            &repo,
            &head_tree,
            &["keep.txt".into(), "sub".into()],
            &work,
        )
        .unwrap();
        assert_eq!(diff, vec!["sub/dirty.txt", "sub/new.txt"]);
        assert!(
            !hits.exists(),
            "unrelated tracked file must not be read or filtered"
        );
    }
}
