//! Bounded test-output reports and full-output persistence inside the run folder.
//!
//! Raw tail-only truncation drops early failing test names and assertion lines whenever a test
//! suite prints more than 8 KB (for example, `node --test` printing dozens of passing tests
//! after an early failure). This module:
//!
//! 1. Writes the full, untruncated output to a git-ignored scratch folder inside the run's
//!    worktree (`.run-output/<name>`, ignored via `.run-output/.gitignore` containing `*`) so
//!    the agent can inspect it directly with read/search/shell tools inside its own run scope
//!    without touching Tamma's protected state root (`evidence/`) or polluting git status.
//! 2. Builds a bounded report (at most [`MAX_REPORT_BYTES`] bytes) that preserves:
//!    - The full-output relative file path (strictly local, no host path),
//!    - A parsed failure summary (failed test names + first assertion/error line for Node
//!      `node --test` spec & TAP, Vitest, Jest, `cargo test`, `pytest`, `go test`, plus a safe
//!      fallback for unrecognized formats),
//!    - The head of the output, and
//!    - The tail of the output.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::path::Path;

/// Maximum total size of a formatted test/lint report kept for prompts and documents (bytes).
pub const MAX_REPORT_BYTES: usize = 8 * 1024;
/// Subdirectory inside the run worktree holding full untruncated outputs (self-ignored by git).
/// Intentionally does not contain the word "tamma" so shell searches on it never trip
/// governance-command heuristics.
pub const RUN_OUTPUT_DIR: &str = ".run-output";

const MAX_SUMMARY_BYTES: usize = 3 * 1024;
const MAX_HEAD_BYTES: usize = 2 * 1024;
const MAX_NAME_BYTES: usize = 200;
const MAX_DETAIL_BYTES: usize = 240;
const MAX_FALLBACK_LINES: usize = 10;

/// One parsed failing test and its first assertion or error line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureItem {
    pub test_name: String,
    pub detail: Option<String>,
}

/// Sanitizes a stage/run identifier into a plain file-name stem (`[a-z0-9_-]`).
fn safe_stem(name: &str) -> String {
    let out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "last".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

/// Returns a unique relative file name (inside `.run-output/`) for a run step's test output,
/// so retries and coding vs debug `verify` steps never overwrite earlier report links.
pub fn test_output_filename(run_id: &str, stage: &str, step_seq: u32) -> String {
    format!(
        "{}-{}-s{step_seq}-test-output.txt",
        safe_stem(run_id),
        safe_stem(stage)
    )
}

/// Returns a unique relative file name (inside `.run-output/`) for a run step's lint output.
pub fn lint_output_filename(run_id: &str, stage: &str, step_seq: u32) -> String {
    format!(
        "{}-{}-s{step_seq}-lint-output.txt",
        safe_stem(run_id),
        safe_stem(stage)
    )
}

/// Returns `true` when `.run-output` (or any file under it, such as `.run-output/.gitignore`) is
/// tracked in Git's index, or when Git status cannot be verified safely (fail closed).
fn is_tracked_in_git(root: &Path, git: Option<&tamma_git::Git>) -> bool {
    let discovered;
    let git = match git {
        Some(g) => Some(g),
        None => {
            discovered = tamma_git::Git::system().ok();
            discovered.as_ref()
        }
    };
    let Some(g) = git else {
        // Fail closed when the git binary is unavailable.
        return true;
    };
    let inside = g
        .cmd(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .run_allow_fail();
    match inside {
        Ok(out) if out.success() && out.text().trim() == "true" => {}
        Ok(out) if !out.success() => {
            // Only skip the index check when git explicitly confirms this path is not a
            // repository AND `.git` is confirmed absent (`NotFound`). Any other metadata or
            // permission error fails closed.
            let stderr = out.stderr.to_ascii_lowercase();
            let not_a_repo = stderr.contains("not a git repository");
            if not_a_repo
                && matches!(
                    std::fs::symlink_metadata(root.join(".git")),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                )
            {
                return false;
            }
            return true;
        }
        // Unexpected output or spawn error: fail closed.
        _ => return true,
    }
    match g
        .cmd(root)
        .args(["ls-files", "-z", "--", RUN_OUTPUT_DIR])
        .run_allow_fail()
    {
        Ok(out) if out.success() => !out.stdout.is_empty(),
        // Fail closed inside a git worktree if `ls-files` cannot answer.
        _ => true,
    }
}

/// Writes `full_output` into `<root>/.run-output/<filename>`, ensuring `<root>/.run-output/.gitignore`
/// contains `*` so git status, diff, checkpoints, and repo hygiene stay completely clean.
///
/// Safety guarantees:
/// - Refuses to write if any path under `.run-output` is tracked in Git, or if Git cannot verify
///   index state (fail closed, so raw logs can never be staged into checkpoints or commits).
/// - On Unix, opens `root` and `.run-output` as directory fds (`O_DIRECTORY | O_NOFOLLOW |
///   O_CLOEXEC`) and performs `mkdirat`, `openat` (`O_CREAT | O_EXCL | O_NOFOLLOW`, mode `0o600`),
///   `renameat`, and `unlinkat` strictly relative to the held directory fd (zero path re-traversal
///   and zero TOCTOU directory-swap window).
/// - Never truncates an existing file in place: writes to an exclusively created temp file and
///   atomically renames it into place, so a pre-planted hard link or symlink target inode outside
///   the worktree can never be modified.
///
/// Returns the relative path (`.run-output/<filename>`) on success, or `None` if `root` is
/// unavailable, tracked in Git, or unsafe.
pub fn save_full_output(
    root: &Path,
    git: Option<&tamma_git::Git>,
    filename: &str,
    full_output: &str,
) -> Option<String> {
    if full_output.trim().is_empty() || !valid_filename(filename) {
        return None;
    }
    let root_meta = std::fs::symlink_metadata(root).ok()?;
    if !root_meta.file_type().is_dir() || root_meta.file_type().is_symlink() {
        return None;
    }
    let canonical_root = tamma_core::paths::canonicalize(root).ok()?;
    if is_tracked_in_git(&canonical_root, git) {
        return None;
    }
    #[cfg(unix)]
    {
        save_full_output_unix(&canonical_root, filename, full_output.as_bytes()).ok()?;
    }
    #[cfg(not(unix))]
    {
        save_full_output_non_unix(&canonical_root, filename, full_output.as_bytes()).ok()?;
    }
    Some(format!("{RUN_OUTPUT_DIR}/{filename}"))
}

fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(unix)]
fn save_full_output_unix(
    canonical_root: &Path,
    filename: &str,
    full_bytes: &[u8],
) -> std::io::Result<()> {
    use rustix::fs::{self as rfs, Mode, OFlags};
    use rustix::io::Errno;

    let root_fd = rfs::open(
        canonical_root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;

    match rfs::mkdirat(
        &root_fd,
        RUN_OUTPUT_DIR,
        Mode::RUSR | Mode::WUSR | Mode::XUSR,
    ) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(e) => return Err(std::io::Error::from(e)),
    }

    let out_fd = rfs::openat(
        &root_fd,
        RUN_OUTPUT_DIR,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)?;

    // Self-ignore the entire `.run-output` directory (including `.gitignore` itself) strictly
    // relative to `out_fd`.
    write_atomic_fd(&out_fd, ".gitignore", b"*\n")?;
    write_atomic_fd(&out_fd, filename, full_bytes)?;
    Ok(())
}

#[cfg(unix)]
fn write_atomic_fd(
    out_fd: &std::os::fd::OwnedFd,
    filename: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags};

    if let Ok(st) = rfs::statat(out_fd, filename, AtFlags::SYMLINK_NOFOLLOW) {
        if FileType::from_raw_mode(st.st_mode) == FileType::Directory {
            return Err(std::io::Error::other(
                "refusing to overwrite directory in .run-output",
            ));
        }
    }

    let tmp_name = format!(".tmp-{}", uuid::Uuid::new_v4().simple());
    let tmp_fd = rfs::openat(
        out_fd,
        tmp_name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(std::io::Error::from)?;

    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::from(tmp_fd);
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = rfs::unlinkat(out_fd, tmp_name.as_str(), AtFlags::empty());
        return Err(e);
    }

    if let Err(e) = rfs::renameat(out_fd, tmp_name.as_str(), out_fd, filename) {
        let _ = rfs::unlinkat(out_fd, tmp_name.as_str(), AtFlags::empty());
        return Err(std::io::Error::from(e));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_real_output_dir(canonical_root: &Path) -> Option<std::path::PathBuf> {
    let expected = canonical_root.join(RUN_OUTPUT_DIR);
    let meta = std::fs::symlink_metadata(&expected).ok()?;
    if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    let canonical = tamma_core::paths::canonicalize(&expected).ok()?;
    (canonical == expected).then_some(canonical)
}

#[cfg(not(unix))]
fn save_full_output_non_unix(
    canonical_root: &Path,
    filename: &str,
    full_bytes: &[u8],
) -> std::io::Result<()> {
    let dir_path = canonical_root.join(RUN_OUTPUT_DIR);
    let dir = match std::fs::symlink_metadata(&dir_path) {
        Ok(_) => verify_real_output_dir(canonical_root)
            .ok_or_else(|| std::io::Error::other("unsafe .run-output directory"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&dir_path)?;
            verify_real_output_dir(canonical_root)
                .ok_or_else(|| std::io::Error::other("unsafe .run-output directory"))?
        }
        Err(e) => return Err(e),
    };
    write_atomic_non_unix(canonical_root, &dir, ".gitignore", b"*\n")?;
    write_atomic_non_unix(canonical_root, &dir, filename, full_bytes)?;
    Ok(())
}

#[cfg(not(unix))]
fn write_atomic_non_unix(
    canonical_root: &Path,
    dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    let target = dir.join(filename);
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if meta.file_type().is_dir() {
            return Err(std::io::Error::other(
                "refusing to overwrite directory in .run-output",
            ));
        }
    }
    let tmp_name = format!(".tmp-{}", uuid::Uuid::new_v4().simple());
    let tmp_path = dir.join(&tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if verify_real_output_dir(canonical_root).as_deref() != Some(dir) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(std::io::Error::other(".run-output directory changed"));
    }
    // On Windows, `rename` may not overwrite an existing file; unlinking the directory entry
    // leaves any hard-linked target inode untouched before renaming the fresh temp file into place.
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if !meta.file_type().is_dir() {
            let _ = std::fs::remove_file(&target);
        }
    }
    if let Err(e) = std::fs::rename(&tmp_path, &target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Persists the full output inside the run folder (when safe and untracked) and returns the
/// bounded report.
pub fn build_and_save(
    root: &Path,
    git: Option<&tamma_git::Git>,
    filename: &str,
    full_output: &str,
) -> String {
    if full_output.trim().is_empty() {
        return String::new();
    }
    let rel_path = save_full_output(root, git, filename, full_output);
    format_report(full_output, rel_path.as_deref())
}

/// Builds a bounded report (<= [`MAX_REPORT_BYTES`] bytes) from `full_output`.
///
/// ANSI escape sequences are stripped from all formatted excerpts (inline, head, parsed failure
/// summary, and tail). When `full_output` fits within [`MAX_REPORT_BYTES`] (including the
/// file-path note when given), returns it untruncated. Otherwise preserves:
/// - the full-output file path (when provided),
/// - parsed failing test names and first assertion/error line (or error excerpts fallback),
/// - the head of the output, and
/// - the tail of the output.
pub fn format_report(full_output: &str, full_output_path: Option<&str>) -> String {
    let cleaned = strip_ansi(full_output);
    let text = cleaned.as_ref();
    if text.trim().is_empty() {
        return String::new();
    }
    let inline_header = full_output_path
        .map(|p| format!("Full output saved to: {p}\n\n"))
        .unwrap_or_default();
    if inline_header.len() + text.len() <= MAX_REPORT_BYTES {
        return format!("{inline_header}{text}");
    }

    let header = match full_output_path {
        Some(path) => format!(
            "Full output ({} bytes, truncated here) saved to: {path}\nRead `{path}` to inspect the complete output.\n",
            full_output.len()
        ),
        None => format!(
            "Test output ({} bytes, truncated here).\n",
            full_output.len()
        ),
    };

    let summary = build_summary_section(text, full_output_path);
    let head_banner = "\n## Output head\n";
    let tail_banner = "\n\n## Output tail\n";
    let fixed_len = header.len() + summary.len() + head_banner.len() + tail_banner.len();
    let remaining = MAX_REPORT_BYTES.saturating_sub(fixed_len);
    let head_budget = MAX_HEAD_BYTES.min(remaining / 2);
    let head_slice = take_head_lines(text, head_budget);
    let tail_budget = remaining.saturating_sub(head_slice.len());
    let tail_slice = take_tail_lines(text, tail_budget);

    let mut out = String::with_capacity(
        MAX_REPORT_BYTES.min(fixed_len + head_slice.len() + tail_slice.len()),
    );
    out.push_str(&header);
    out.push_str(&summary);
    out.push_str(head_banner);
    out.push_str(head_slice);
    out.push_str(tail_banner);
    out.push_str(tail_slice);
    if out.len() > MAX_REPORT_BYTES {
        let cut = floor_char_boundary(&out, MAX_REPORT_BYTES);
        out.truncate(cut);
    }
    out
}

fn build_summary_section(full_output: &str, full_output_path: Option<&str>) -> String {
    let failures = parse_failures(full_output);
    if !failures.is_empty() {
        let mut s = format!("\n## Failed tests ({})\n", failures.len());
        let overflow_note_reserve = 96 + full_output_path.map_or(0, |p| p.len() + 10);
        let mut shown = 0usize;
        for item in &failures {
            let name = clamp_inline(&item.test_name, MAX_NAME_BYTES);
            let line = match &item.detail {
                Some(d) if !d.trim().is_empty() => {
                    format!("- {name}: {}\n", clamp_inline(d, MAX_DETAIL_BYTES))
                }
                _ => format!("- {name}\n"),
            };
            let is_last = shown + 1 == failures.len();
            let reserve = if is_last { 0 } else { overflow_note_reserve };
            if s.len() + line.len() + reserve > MAX_SUMMARY_BYTES {
                break;
            }
            s.push_str(&line);
            shown += 1;
        }
        let omitted = failures.len().saturating_sub(shown);
        if omitted > 0 {
            match full_output_path {
                Some(path) => s.push_str(&format!("... and {omitted} more (see `{path}`)\n")),
                None => s.push_str(&format!("... and {omitted} more\n")),
            }
        }
        return s;
    }

    let excerpts = fallback_error_lines(full_output);
    if !excerpts.is_empty() {
        let mut s = String::from("\n## Error excerpts\n");
        let cap = MAX_SUMMARY_BYTES / 2;
        for line in excerpts {
            let entry = format!("- {}\n", clamp_inline(&line, MAX_DETAIL_BYTES));
            if s.len() + entry.len() > cap {
                break;
            }
            s.push_str(&entry);
        }
        return s;
    }
    String::new()
}

/// Parses failed test names and their first assertion/error line across common test runners:
/// Node (`node --test` spec & TAP), `cargo test`, Vitest, Jest, `pytest`, and `go test`.
pub fn parse_failures(text: &str) -> Vec<FailureItem> {
    let lines: Vec<Cow<'_, str>> = text.lines().map(strip_ansi).collect();
    let refs: Vec<&str> = lines.iter().map(Cow::as_ref).collect();

    // Try specific runners in order of unambiguous markers.
    let cargo = parse_cargo(&refs);
    if !cargo.is_empty() {
        return cargo;
    }
    let go = parse_go(&refs);
    if !go.is_empty() {
        return go;
    }
    let pytest = parse_pytest(&refs);
    if !pytest.is_empty() {
        return pytest;
    }
    let vitest_jest = parse_vitest_jest(&refs);
    if !vitest_jest.is_empty() {
        return vitest_jest;
    }
    let node = parse_node(&refs);
    if !node.is_empty() {
        return node;
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Cargo / libtest parser

fn parse_cargo(lines: &[&str]) -> Vec<FailureItem> {
    let mut details: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut push = |name: String, detail: Option<String>| {
        if !details.contains_key(&name) {
            order.push(name.clone());
            details.insert(name, detail);
        } else if let Some(d) = detail {
            if details.get(&name).is_some_and(Option::is_none) {
                details.insert(name, Some(d));
            }
        }
    };

    // 1. Parse `---- <name> stdout ----` / `---- <name> stderr ----` blocks.
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if let Some(name) = trimmed
            .strip_prefix("---- ")
            .and_then(|r| {
                r.strip_suffix(" stdout ----")
                    .or_else(|| r.strip_suffix(" stderr ----"))
            })
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            let start = i + 1;
            let mut end = start;
            while end < lines.len() {
                let t = lines[end].trim();
                if t.starts_with("---- ") || t == "failures:" || t.starts_with("test result:") {
                    break;
                }
                end += 1;
            }
            let detail = extract_cargo_detail(&lines[start..end]);
            push(name.to_owned(), detail);
            i = end;
            continue;
        }
        i += 1;
    }

    // 2. Parse `test <name> ... FAILED` lines.
    for l in lines {
        let t = l.trim();
        if let Some(name) = t
            .strip_prefix("test ")
            .and_then(|r| r.strip_suffix(" ... FAILED"))
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            push(name.to_owned(), None);
        }
    }

    // 3. Parse the trailing `failures:` list if any tests weren't seen above.
    if let Some(at) = lines.iter().rposition(|l| l.trim() == "failures:") {
        for l in &lines[at + 1..] {
            let t = l.trim();
            if t.starts_with("test result:") {
                break;
            }
            if !t.is_empty() && !t.contains(char::is_whitespace) && !t.starts_with("----") {
                push(t.to_owned(), None);
            }
        }
    }

    order
        .into_iter()
        .map(|name| {
            let detail = details.remove(&name).flatten();
            FailureItem {
                test_name: name,
                detail,
            }
        })
        .collect()
}

fn extract_cargo_detail(block: &[&str]) -> Option<String> {
    for (idx, line) in block.iter().enumerate() {
        let t = line.trim();
        if let Some(pos) = t.find("panicked at ") {
            let rest = &t[pos..];
            // Rust 1.73+ prints `panicked at src/foo.rs:42:9:` followed by the assertion message
            // on the next non-empty line.
            if rest.ends_with(':') {
                if let Some(msg) = block[idx + 1..]
                    .iter()
                    .map(|l| l.trim())
                    .find(|l| !l.is_empty() && !l.starts_with("note: run with `RUST_BACKTRACE"))
                {
                    return Some(format!("{rest} {msg}"));
                }
            }
            return Some(rest.to_owned());
        }
    }
    block
        .iter()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with("note: run with `RUST_BACKTRACE"))
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Go test parser

fn parse_go(lines: &[&str]) -> Vec<FailureItem> {
    let mut raw_failures: Vec<(String, Option<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("--- FAIL: ") else {
            continue;
        };
        let name = rest
            .rsplit_once(" (")
            .map_or(rest, |(n, _)| n)
            .trim()
            .to_owned();
        if name.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let fail_indent = line.len() - t.len();
        // 1. Check indented lines immediately after `--- FAIL:`.
        let mut detail = None;
        for after in &lines[idx + 1..] {
            if after.trim().is_empty() {
                continue;
            }
            let ind = after.len() - after.trim_start().len();
            let at = after.trim();
            if ind <= fail_indent
                || at.starts_with("--- ")
                || at.starts_with("=== ")
                || at == "FAIL"
                || at.starts_with("FAIL\t")
            {
                break;
            }
            detail = Some(at.to_owned());
            break;
        }
        // 2. If none after, look back to the matching `=== RUN   <name>` (for `go test -v`,
        // including subtests where `--- FAIL: Parent` precedes `    --- FAIL: Parent/Sub`).
        if detail.is_none() {
            let run_marker = format!("=== RUN   {name}");
            let search_floor = idx.saturating_sub(500);
            for j in (search_floor..idx).rev() {
                if lines[j].trim() == run_marker {
                    for between in &lines[j + 1..idx] {
                        let b = between.trim();
                        if b.is_empty() {
                            continue;
                        }
                        if b.starts_with("=== ") || b.starts_with("--- ") {
                            break;
                        }
                        detail = Some(b.to_owned());
                        break;
                    }
                    break;
                }
            }
        }
        raw_failures.push((name, detail));
    }

    if raw_failures.is_empty() {
        return Vec::new();
    }

    // Drop parent tests when a subtest (`Parent/Sub`) is present and parent has no own detail.
    // Index all parent prefixes in a single O(F * depth) pass instead of scanning O(F^2).
    let mut parents_with_subtests: HashSet<String> = HashSet::new();
    for (name, _) in &raw_failures {
        for (i, b) in name.bytes().enumerate() {
            if b == b'/' {
                parents_with_subtests.insert(name[..i].to_owned());
            }
        }
    }
    raw_failures
        .into_iter()
        .filter(|(name, detail)| detail.is_some() || !parents_with_subtests.contains(name.as_str()))
        .map(|(test_name, detail)| FailureItem { test_name, detail })
        .collect()
}

// ---------------------------------------------------------------------------
// pytest parser

fn parse_pytest(lines: &[&str]) -> Vec<FailureItem> {
    // Capture `E   ...` first error line per section heading `___ test_name ___`.
    let mut section_details: BTreeMap<String, String> = BTreeMap::new();
    let mut current_section: Option<String> = None;
    for line in lines {
        let t = line.trim();
        if t.starts_with("___") && t.ends_with("___") {
            let inner = t.trim_matches('_').trim();
            if !inner.is_empty() && !inner.contains("___") {
                current_section = Some(inner.to_owned());
                continue;
            }
        }
        if t.starts_with("===") && t.ends_with("===") {
            current_section = None;
            continue;
        }
        if let Some(sec) = &current_section {
            if !section_details.contains_key(sec) {
                if let Some(rest) = t.strip_prefix("E   ") {
                    let msg = rest.trim();
                    if !msg.is_empty() {
                        section_details.insert(sec.clone(), msg.to_owned());
                    }
                }
            }
        }
    }

    let mut out: Vec<FailureItem> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut record = |name: String, detail: Option<String>| {
        if let Some(&pos) = index.get(&name) {
            if out[pos].detail.is_none() && detail.is_some() {
                out[pos].detail = detail;
            }
        } else {
            index.insert(name.clone(), out.len());
            out.push(FailureItem {
                test_name: name,
                detail,
            });
        }
    };

    for line in lines {
        let t = line.trim();
        if let Some(rest) = t
            .strip_prefix("FAILED ")
            .or_else(|| t.strip_prefix("ERROR "))
        {
            let (node, msg) = match rest.split_once(" - ") {
                Some((n, m)) => (
                    n.trim(),
                    Some(m.trim().to_owned()).filter(|s| !s.is_empty()),
                ),
                None => (rest.trim(), None),
            };
            if node.contains("::") {
                let leaf = node.rsplit("::").next().unwrap_or(node);
                let detail = msg.or_else(|| section_details.get(leaf).cloned());
                record(node.to_owned(), detail);
            }
        } else if let Some(prefix) = t
            .strip_suffix(" FAILED")
            .or_else(|| t.strip_suffix(" ERROR"))
        {
            let node = prefix.trim();
            if node.contains("::") && !node.contains(' ') {
                let leaf = node.rsplit("::").next().unwrap_or(node);
                let detail = section_details.get(leaf).cloned();
                record(node.to_owned(), detail);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Vitest / Jest parser

fn parse_vitest_jest(lines: &[&str]) -> Vec<FailureItem> {
    let mut detailed: Vec<FailureItem> = Vec::new();
    let mut detailed_index: HashMap<String, usize> = HashMap::new();
    let mut short_entries: Vec<(String, Option<String>)> = Vec::new();

    {
        let mut record_detailed = |name: String, detail: Option<String>| {
            if let Some(&pos) = detailed_index.get(&name) {
                if detailed[pos].detail.is_none() && detail.is_some() {
                    detailed[pos].detail = detail;
                }
            } else {
                detailed_index.insert(name.clone(), detailed.len());
                detailed.push(FailureItem {
                    test_name: name,
                    detail,
                });
            }
        };

        for (idx, line) in lines.iter().enumerate() {
            let t = line.trim();
            // Jest failure block: `● Suite › test name` (never the non-test `● Console` heading).
            if let Some(rest) = t.strip_prefix("● ") {
                let name = rest.trim();
                if !name.is_empty() && !name.eq_ignore_ascii_case("console") {
                    let detail = first_error_after(lines, idx + 1, |l| {
                        l.starts_with("● ")
                            || l.starts_with("FAIL ")
                            || l.starts_with("PASS ")
                            || l.starts_with("Test Suites:")
                            || l.starts_with("Tests:")
                    });
                    record_detailed(name.to_owned(), detail);
                }
                continue;
            }
            // Vitest failure block: `FAIL  src/foo.test.ts > suite > test name`
            if let Some(rest) = t.strip_prefix("FAIL ") {
                let name = rest.trim();
                if name.contains(" > ") {
                    let detail = first_error_after(lines, idx + 1, |l| {
                        l.starts_with("FAIL ")
                            || l.starts_with("PASS ")
                            || l.starts_with("Test Files ")
                            || l.starts_with("Tests ")
                            || is_divider_line(l)
                    });
                    record_detailed(name.to_owned(), detail);
                }
                continue;
            }
            // Vitest/Jest inline/summary failure line: `× ... 12ms` or `✕ ... (12 ms)`.
            if let Some(rest) = t.strip_prefix("× ").or_else(|| t.strip_prefix("✕ ")) {
                let trimmed = strip_trailing_duration(rest.trim());
                if !trimmed.is_empty()
                    && (trimmed.contains(" > ") || has_vitest_jest_summary(lines))
                {
                    let detail = first_error_after(lines, idx + 1, |l| {
                        l.starts_with("× ")
                            || l.starts_with("✕ ")
                            || l.starts_with("✓ ")
                            || l.starts_with("✔ ")
                            || l.starts_with("FAIL ")
                            || l.starts_with("PASS ")
                            || l.starts_with("Tests")
                            || l.starts_with("Test Files")
                            || l.starts_with("Test Suites")
                            || is_divider_line(l)
                    });
                    short_entries.push((trimmed.to_owned(), detail));
                }
            }
        }
    }

    // Index every qualified entry and its ` > ` / ` › ` suffixes once for O(1) short-to-qualified
    // deduplication (no O(D * S) scan).
    let index_suffixes = |map: &mut HashMap<String, usize>, name: &str, pos: usize| {
        map.entry(name.to_owned()).or_insert(pos);
        for sep in [" > ", " › "] {
            let mut rest = name;
            while let Some((_, tail)) = rest.split_once(sep) {
                map.entry(tail.to_owned()).or_insert(pos);
                rest = tail;
            }
        }
    };
    let mut suffix_index: HashMap<String, usize> = HashMap::new();
    for (pos, item) in detailed.iter().enumerate() {
        index_suffixes(&mut suffix_index, &item.test_name, pos);
    }

    for (short_name, short_detail) in short_entries {
        if let Some(&pos) = suffix_index
            .get(&short_name)
            .or_else(|| detailed_index.get(&short_name))
        {
            if detailed[pos].detail.is_none() && short_detail.is_some() {
                detailed[pos].detail = short_detail;
            }
        } else {
            let pos = detailed.len();
            detailed_index.insert(short_name.clone(), pos);
            index_suffixes(&mut suffix_index, &short_name, pos);
            detailed.push(FailureItem {
                test_name: short_name,
                detail: short_detail,
            });
        }
    }
    detailed
}

fn has_vitest_jest_summary(lines: &[&str]) -> bool {
    lines.iter().any(|l| {
        let t = l.trim_start();
        t.starts_with("Tests:")
            || t.starts_with("Test Suites:")
            || t.starts_with("Test Files ")
            || (t.starts_with("Tests ") && (t.contains(" failed") || t.contains(" passed")))
    })
}

fn is_divider_line(t: &str) -> bool {
    !t.is_empty()
        && t.chars()
            .all(|c| matches!(c, '⎯' | '─' | '━' | '-' | '=' | ' '))
        && t.chars().any(|c| !c.is_whitespace())
}

fn first_error_after(lines: &[&str], start: usize, stop: impl Fn(&str) -> bool) -> Option<String> {
    for line in lines.iter().skip(start).take(12) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if stop(t) {
            break;
        }
        if is_divider_line(t) {
            continue;
        }
        // Vitest v2/v3 prints `→ expected ...` under `× ...`.
        let cleaned = t.strip_prefix("→ ").unwrap_or(t).trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Node (`node --test`) spec + TAP parser

fn parse_node(lines: &[&str]) -> Vec<FailureItem> {
    let summary_start = find_node_summary_start(lines);
    let mut out: Vec<FailureItem> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut record = |name: String, detail: Option<String>| {
        if let Some(&pos) = index.get(&name) {
            if out[pos].detail.is_none() && detail.is_some() {
                out[pos].detail = detail;
            }
        } else {
            index.insert(name.clone(), out.len());
            out.push(FailureItem {
                test_name: name,
                detail,
            });
        }
    };

    // 1. Scan test result lines above the summary block (or whole output if no summary block).
    // Track suite headers by `(indent, name)` so a leaf test sharing its suite's name at a deeper
    // indent is never misclassified as a suite.
    let scan_end = summary_start.unwrap_or(lines.len());
    // (indent, is_fail, is_tap, name, line_idx)
    let mut results: Vec<(usize, bool, bool, String, usize)> = Vec::new();
    let mut suite_headers: HashSet<(usize, String)> = HashSet::new();
    let mut suite_names: HashSet<String> = HashSet::new();
    for (idx, line) in lines[..scan_end].iter().enumerate() {
        let indent = line.len() - line.trim_start().len();
        let t = line.trim();
        if let Some(suite_name) = t.strip_prefix("▶ ") {
            let s = suite_name.trim();
            if !s.is_empty() {
                suite_headers.insert((indent, s.to_owned()));
                suite_names.insert(s.to_owned());
            }
            continue;
        }
        let parsed = if let Some(rest) = t.strip_prefix("✖ ") {
            Some((true, false, strip_trailing_duration(rest)))
        } else if let Some(rest) = t.strip_prefix("✔ ").or_else(|| t.strip_prefix("﹣ ")) {
            Some((false, false, strip_trailing_duration(rest)))
        } else if let Some(rest) = t.strip_prefix("not ok ") {
            rest.split_once(" - ").map(|(_, n)| (true, true, n))
        } else if let Some(rest) = t.strip_prefix("ok ") {
            rest.split_once(" - ").map(|(_, n)| (false, true, n))
        } else {
            None
        };
        if let Some((failed, is_tap, raw_name)) = parsed {
            let lower = raw_name.to_ascii_lowercase();
            let directive = lower.contains("# skip") || lower.contains("# todo");
            let name = raw_name.split(" # ").next().unwrap_or(raw_name).trim();
            results.push((indent, failed && !directive, is_tap, name.to_owned(), idx));
        }
    }

    let mut leaf_failures: HashSet<String> = HashSet::new();
    for (k, (indent, failed, is_tap, name, line_idx)) in results.iter().enumerate() {
        let is_suite = (k > 0 && results[k - 1].0 > *indent)
            || suite_headers.contains(&(*indent, name.clone()));
        if is_suite && !name.is_empty() {
            suite_names.insert(name.clone());
            continue;
        }
        if !*failed || name.is_empty() {
            continue;
        }
        if *is_tap {
            let (tap_is_suite, detail) = extract_tap_yaml(lines, *line_idx, *indent);
            if tap_is_suite {
                suite_names.insert(name.clone());
                continue;
            }
            leaf_failures.insert(name.clone());
            record(name.clone(), detail);
        } else {
            let detail = extract_node_spec_detail(lines, *line_idx, *indent, scan_end, true);
            leaf_failures.insert(name.clone());
            record(name.clone(), detail);
        }
    }

    // 2. Also scan Node 18/20/22's `ℹ failing tests:` / `✖ failing tests:` recap section after the
    // summary block: keep any already-known leaf failure (even if a suite shares its name) so its
    // assertion detail is attached, and exclude suite-only names.
    if let Some(start) = summary_start {
        let mut in_recap = false;
        for (idx, line) in lines.iter().enumerate().skip(start) {
            let t = line.trim();
            if t == "ℹ failing tests:" || t == "✖ failing tests:" {
                in_recap = true;
                continue;
            }
            if !in_recap {
                continue;
            }
            if let Some(rest) = t.strip_prefix("✖ ") {
                let indent = line.len() - line.trim_start().len();
                let name = strip_trailing_duration(rest).trim();
                if !name.is_empty() && (leaf_failures.contains(name) || !suite_names.contains(name))
                {
                    let detail = extract_node_spec_detail(lines, idx, indent, lines.len(), false);
                    record(name.to_owned(), detail);
                }
            }
        }
    }

    out
}

fn find_node_summary_start(lines: &[&str]) -> Option<usize> {
    let is_summary = |line: &str| {
        const LABELS: &[&str] = &[
            "tests",
            "suites",
            "pass",
            "fail",
            "cancelled",
            "skipped",
            "todo",
            "duration_ms",
        ];
        let t = line.trim();
        let Some(rest) = t.strip_prefix("ℹ ").or_else(|| t.strip_prefix("# ")) else {
            return false;
        };
        let Some((label, _)) = rest.split_once(' ') else {
            return false;
        };
        LABELS.contains(&label)
    };
    let end = lines.iter().rposition(|l| is_summary(l))?;
    let mut start = end;
    while start > 0 && is_summary(lines[start - 1]) {
        start -= 1;
    }
    Some(start)
}

fn extract_node_spec_detail(
    lines: &[&str],
    fail_idx: usize,
    fail_indent: usize,
    limit: usize,
    require_deeper_indent: bool,
) -> Option<String> {
    let mut fallback: Option<String> = None;
    for line in &lines[(fail_idx + 1).min(limit)..limit] {
        let t = line.trim();
        if t.is_empty() {
            if fallback.is_some() {
                break;
            }
            continue;
        }
        let ind = line.len() - line.trim_start().len();
        if (require_deeper_indent && ind <= fail_indent)
            || t.starts_with("✔ ")
            || t.starts_with("✖ ")
            || t.starts_with("▶ ")
            || t.starts_with("﹣ ")
            || t.starts_with("ℹ ")
            || t.starts_with("test at ")
        {
            break;
        }
        // Skip opening brace of error object dump or pure stack frames if we can find a real message.
        if t == "{" || t == "}" || t == "stack: |-" {
            continue;
        }
        if t.starts_with("at ") {
            if fallback.is_none() {
                fallback = Some(t.to_owned());
            }
            continue;
        }
        return Some(t.to_owned());
    }
    fallback
}

/// Parses a TAP YAML diagnostic block (`---` ... `...`) right after a `not ok` line.
/// Returns `(is_suite, detail)`.
fn extract_tap_yaml(lines: &[&str], fail_idx: usize, fail_indent: usize) -> (bool, Option<String>) {
    let mut i = fail_idx + 1;
    while i < lines.len() && lines[i].trim().is_empty() {
        i += 1;
    }
    if i >= lines.len() {
        return (false, None);
    }
    let start_indent = lines[i].len() - lines[i].trim_start().len();
    if lines[i].trim() != "---" || start_indent <= fail_indent {
        return (false, None);
    }
    i += 1;
    let mut is_suite = false;
    let mut error_name: Option<String> = None;
    let mut error_msg: Option<String> = None;
    let mut code: Option<String> = None;
    let mut failure_type: Option<String> = None;

    while i < lines.len() {
        let t = lines[i].trim();
        if t == "..." {
            break;
        }
        if let Some(v) = t.strip_prefix("type:") {
            if unquote_yaml(v) == "suite" {
                is_suite = true;
            }
        } else if let Some(v) = t.strip_prefix("failureType:") {
            let val = unquote_yaml(v);
            if val == "subtestsFailed" {
                is_suite = true;
            }
            failure_type = Some(val.to_owned());
        } else if let Some(v) = t.strip_prefix("name:") {
            let val = unquote_yaml(v);
            if !val.is_empty() {
                error_name = Some(val.to_owned());
            }
        } else if let Some(v) = t.strip_prefix("code:") {
            let val = unquote_yaml(v);
            if !val.is_empty() {
                code = Some(val.to_owned());
            }
        } else if let Some(v) = t.strip_prefix("error:") {
            let raw = v.trim();
            if matches!(raw, "|-" | "|" | ">-" | ">") {
                let block_indent = lines[i].len() - lines[i].trim_start().len();
                let mut j = i + 1;
                while j < lines.len() {
                    let lt = lines[j].trim();
                    let li = lines[j].len() - lines[j].trim_start().len();
                    if !lt.is_empty() && li <= block_indent {
                        break;
                    }
                    if !lt.is_empty() {
                        error_msg = Some(lt.to_owned());
                        break;
                    }
                    j += 1;
                }
            } else {
                let val = unquote_yaml(raw);
                if !val.is_empty() {
                    error_msg = Some(val.to_owned());
                }
            }
        }
        i += 1;
    }

    let detail = match (error_name, error_msg) {
        (Some(n), Some(m)) if !m.starts_with(&n) => Some(format!("{n}: {m}")),
        (_, Some(m)) => Some(m),
        (Some(n), None) => Some(n),
        (None, None) => code.or(failure_type),
    };
    (is_suite, detail)
}

fn unquote_yaml(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| t.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(t)
}

// ---------------------------------------------------------------------------
// Safe fallback for unrecognized runners or build/compile failures

fn fallback_error_lines(text: &str) -> Vec<String> {
    const SIGNALS: &[&str] = &[
        "AssertionError",
        "TypeError:",
        "ReferenceError:",
        "SyntaxError:",
        "Error:",
        "error[E",
        "error TS",
        "Cannot find module",
        "ModuleNotFoundError",
        "ImportError",
        "panicked at ",
        "Traceback",
        "[build failed]",
        "COMPILATION ERROR",
        "FAILED",
        "FAIL ",
    ];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in text.lines() {
        let clean = strip_ansi(raw);
        let t = clean.trim();
        if t.is_empty() {
            continue;
        }
        if SIGNALS.iter().any(|sig| t.contains(sig)) && seen.insert(t.to_owned()) {
            out.push(t.to_owned());
            if out.len() >= MAX_FALLBACK_LINES {
                break;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// String / UTF-8 / ANSI helpers

fn strip_trailing_duration(s: &str) -> &str {
    let t = s.trim();
    if let Some((name, dur)) = t.rsplit_once(" (") {
        if dur.ends_with(')')
            && (dur.contains("ms")
                || dur.contains("s)")
                || dur.chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            return name.trim();
        }
    }
    // Vitest v2/v3 suffix like ` 12ms` without parens.
    if let Some((name, dur)) = t.rsplit_once(' ') {
        if dur.ends_with("ms")
            && dur[..dur.len() - 2]
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.')
        {
            return name.trim();
        }
    }
    t
}

pub(crate) fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().contains(&0x1b) {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            match bytes.get(i + 1).copied() {
                Some(b'[') => {
                    // CSI sequence: ESC [ ... final byte 0x40..=0x7E
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                Some(b']') => {
                    // OSC sequence: ESC ] ... BEL or ESC \
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                // 3-byte / nF charset sequences: ESC [0x20..=0x2F]+ [0x30..=0x7E] (e.g. ESC ( B, ESC ) 0)
                Some(b) if (0x20..=0x2f).contains(&b) => {
                    i += 2;
                    while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x30..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    continue;
                }
                // Single-char 2-byte ESC sequences: ESC [@-_] / Fe / Fp / Fs (0x30..=0x7E)
                Some(b) if (0x30..=0x7e).contains(&b) => {
                    i += 2;
                    continue;
                }
                _ => {
                    // Trailing lone ESC byte.
                    i += 1;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut i = max_bytes.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, min_bytes: usize) -> usize {
    let mut i = min_bytes.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

fn clamp_inline(s: &str, max_bytes: usize) -> String {
    let single: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.len() <= max_bytes {
        return single;
    }
    let cut = floor_char_boundary(&single, max_bytes.saturating_sub(3));
    format!("{}...", &single[..cut])
}

fn take_head_lines(s: &str, max_bytes: usize) -> &str {
    if max_bytes == 0 {
        return "";
    }
    if s.len() <= max_bytes {
        return s;
    }
    let cut = floor_char_boundary(s, max_bytes);
    let slice = &s[..cut];
    if let Some(nl) = slice.rfind('\n') {
        if nl >= max_bytes / 2 {
            return &slice[..nl];
        }
    }
    slice
}

fn take_tail_lines(s: &str, max_bytes: usize) -> &str {
    if max_bytes == 0 {
        return "";
    }
    if s.len() <= max_bytes {
        return s;
    }
    let start = ceil_char_boundary(s, s.len().saturating_sub(max_bytes));
    let slice = &s[start..];
    if let Some(nl) = slice.find('\n') {
        let after = &slice[nl + 1..];
        if after.len() >= max_bytes / 2 {
            return after;
        }
    }
    slice
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn pad_passing_node_spec(count: usize) -> String {
        let mut s = String::new();
        for i in 0..count {
            s.push_str(&format!(
                "  ✔ passing_currency_conversion_case_{i:04}_with_detailed_description (0.42ms)\n"
            ));
        }
        s
    }

    #[test]
    fn large_node_spec_output_preserves_early_failures_head_tail_and_path() {
        let mut raw = String::from(
            "HEAD_MARKER: node --test test/currency.test.js\n▶ currency formatting\n  ✔ formats positive USD (1.02ms)\n",
        );
        raw.push_str(
            "  ✖ ac1_formats_negative_eur (2.45ms)\n    AssertionError [ERR_ASSERTION]: Expected '-€12.34' but received '€-12.34'\n        at TestContext.<anonymous> (file:///repo/test/currency.test.js:42:10)\n",
        );
        raw.push_str(
            "  ✖ ac2_rejects_unknown_currency (0.91ms)\n    AssertionError [ERR_ASSERTION]: Missing expected rejection for code XYZ\n        at TestContext.<anonymous> (file:///repo/test/currency.test.js:68:10)\n",
        );
        raw.push_str("✖ currency formatting (4.50ms)\n▶ bulk passing suite\n");
        raw.push_str(&pad_passing_node_spec(500));
        raw.push_str(
            "✔ bulk passing suite (210.00ms)\nℹ tests 503\nℹ suites 2\nℹ pass 501\nℹ fail 2\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\nℹ duration_ms 215.10\n",
        );
        assert!(
            raw.len() > 32 * 1024,
            "test fixture must exceed 32 KB (got {})",
            raw.len()
        );

        let report = format_report(&raw, Some(".run-output/red-test-output.txt"));
        assert!(
            report.len() <= MAX_REPORT_BYTES,
            "report len {}",
            report.len()
        );
        assert!(report.contains(".run-output/red-test-output.txt"));
        assert!(report.contains("## Failed tests (2)"), "{report}");
        assert!(
            report.contains("ac1_formats_negative_eur: AssertionError [ERR_ASSERTION]: Expected '-€12.34' but received '€-12.34'"),
            "{report}"
        );
        assert!(
            report.contains("ac2_rejects_unknown_currency: AssertionError [ERR_ASSERTION]: Missing expected rejection for code XYZ"),
            "{report}"
        );
        // Suite summary line must not be double-counted as a failed leaf test.
        assert!(!report.contains("- currency formatting"), "{report}");
        assert!(report.contains("HEAD_MARKER: node --test"), "{report}");
        assert!(report.contains("ℹ fail 2"), "{report}");
    }

    #[test]
    fn large_node_tap_output_parses_yaml_error_and_skips_suites() {
        let mut raw = String::from("TAP version 13\n# Subtest: currency\n");
        raw.push_str(
            "    not ok 1 - ac1_negative_eur\n      ---\n      duration_ms: 2.1\n      type: 'test'\n      name: 'AssertionError'\n      error: |-\n        Expected '-€12.34' to equal '€-12.34'\n      ...\n",
        );
        raw.push_str(
            "    ok 2 - positive_usd\nnot ok 1 - currency\n  ---\n  failureType: 'subtestsFailed'\n  ...\n",
        );
        for i in 0..600 {
            raw.push_str(&format!(
                "ok {} - passing_tap_case_{i:04}_padding_text_to_push_past_32kb\n",
                i + 2
            ));
        }
        raw.push_str("1..601\n# tests 602\n# pass 601\n# fail 1\n");
        assert!(raw.len() > 32 * 1024);

        let report = format_report(&raw, Some(".run-output/red-test-output.txt"));
        assert!(report.len() <= MAX_REPORT_BYTES);
        assert!(report.contains("## Failed tests (1)"), "{report}");
        assert!(
            report.contains(
                "ac1_negative_eur: AssertionError: Expected '-€12.34' to equal '€-12.34'"
            ),
            "{report}"
        );
        assert!(report.contains("TAP version 13"), "{report}");
        assert!(report.contains("# fail 1"), "{report}");
    }

    #[test]
    fn large_cargo_test_output_preserves_panics_head_and_tail() {
        let mut raw = String::from("HEAD_CARGO: running 600 tests\n");
        raw.push_str("test currency::ac1_negative_eur ... FAILED\n");
        raw.push_str("test currency::ac2_unknown_code ... FAILED\n");
        for i in 0..550 {
            raw.push_str(&format!(
                "test currency::passing_case_{i:04}_verbose_name_padding ... ok\n"
            ));
        }
        raw.push_str("\nfailures:\n\n");
        raw.push_str(
            "---- currency::ac1_negative_eur stdout ----\nthread 'currency::ac1_negative_eur' panicked at src/currency.rs:42:9:\nassertion `left == right` failed\n  left: \"€-12.34\"\n right: \"-€12.34\"\n\n",
        );
        raw.push_str(
            "---- currency::ac2_unknown_code stdout ----\nthread 'currency::ac2_unknown_code' panicked at src/currency.rs:88:5:\ncalled `Option::unwrap()` on a `None` value\n\n",
        );
        // Push the failure stdout blocks far away from the tail with large diagnostic noise.
        for i in 0..250 {
            raw.push_str(&format!(
                "verbose post-run diagnostic output line {i:04} with extra padding text\n"
            ));
        }
        raw.push_str(
            "failures:\n    currency::ac1_negative_eur\n    currency::ac2_unknown_code\n\ntest result: FAILED. 550 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n",
        );
        assert!(raw.len() > 32 * 1024);

        let report = format_report(&raw, Some(".run-output/red-test-output.txt"));
        assert!(report.len() <= MAX_REPORT_BYTES);
        assert!(report.contains("## Failed tests (2)"), "{report}");
        assert!(
            report.contains("currency::ac1_negative_eur: panicked at src/currency.rs:42:9: assertion `left == right` failed"),
            "{report}"
        );
        assert!(
            report.contains("currency::ac2_unknown_code: panicked at src/currency.rs:88:5: called `Option::unwrap()` on a `None` value"),
            "{report}"
        );
        assert!(report.contains("HEAD_CARGO: running 600 tests"), "{report}");
        assert!(
            report.contains("test result: FAILED. 550 passed; 2 failed"),
            "{report}"
        );
    }

    #[test]
    fn large_vitest_and_jest_outputs_preserve_failures_and_assertions() {
        // Vitest (with ANSI escapes)
        let mut vitest = String::from("HEAD_VITEST: RUN v2.1.0\n");
        vitest.push_str(
            "\x1b[31m FAIL \x1b[0m src/currency.test.ts > currency > ac1_negative_eur\n\x1b[31mAssertionError\x1b[0m: expected '€-12.34' to be '-€12.34'\n⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯\n",
        );
        for i in 0..550 {
            vitest.push_str(&format!(
                " ✓ src/currency.test.ts > currency > passing_case_{i:04}_verbose_padding (1ms)\n"
            ));
        }
        vitest.push_str(" Test Files  1 failed (1)\n      Tests  1 failed | 550 passed (551)\n");
        assert!(vitest.len() > 32 * 1024);

        let v_report = format_report(&vitest, Some(".run-output/red-test-output.txt"));
        assert!(v_report.len() <= MAX_REPORT_BYTES);
        assert!(v_report.contains("## Failed tests (1)"), "{v_report}");
        assert!(
            v_report.contains(
                "src/currency.test.ts > currency > ac1_negative_eur: AssertionError: expected '€-12.34' to be '-€12.34'"
            ),
            "{v_report}"
        );
        assert!(v_report.contains("HEAD_VITEST"), "{v_report}");
        assert!(v_report.contains("1 failed | 550 passed"), "{v_report}");

        // Jest
        let mut jest = String::from("HEAD_JEST: FAIL src/currency.test.ts\n");
        jest.push_str(
            "  ● currency › ac2_rejects_bad_code\n\n    expect(received).toThrow(expected)\n\n    Expected substring: \"UNKNOWN\"\n",
        );
        for i in 0..550 {
            jest.push_str(&format!(
                "  ✓ currency › passing_jest_case_{i:04}_verbose_padding (2 ms)\n"
            ));
        }
        jest.push_str("Tests:       1 failed, 550 passed, 551 total\n");
        assert!(jest.len() > 32 * 1024);

        let j_report = format_report(&jest, Some(".run-output/red-test-output.txt"));
        assert!(j_report.len() <= MAX_REPORT_BYTES);
        assert!(j_report.contains("## Failed tests (1)"), "{j_report}");
        assert!(
            j_report
                .contains("currency › ac2_rejects_bad_code: expect(received).toThrow(expected)"),
            "{j_report}"
        );
        assert!(j_report.contains("HEAD_JEST"), "{j_report}");
        assert!(
            j_report.contains("1 failed, 550 passed, 551 total"),
            "{j_report}"
        );
    }

    #[test]
    fn pytest_and_go_test_outputs_are_parsed() {
        let pytest = "==== test session starts ====\n\
            __________________________ test_ac1_eur __________________________\n\
            >   assert fmt(-12.34) == '-€12.34'\n\
            E   AssertionError: assert '€-12.34' == '-€12.34'\n\
            =========================== short test summary info ============================\n\
            FAILED tests/test_currency.py::test_ac1_eur - AssertionError: assert '€-12.34' == '-€12.34'\n\
            ==== 1 failed, 10 passed in 0.12s ====\n";
        let pf = parse_failures(pytest);
        assert_eq!(pf.len(), 1);
        assert_eq!(pf[0].test_name, "tests/test_currency.py::test_ac1_eur");
        assert_eq!(
            pf[0].detail.as_deref(),
            Some("AssertionError: assert '€-12.34' == '-€12.34'")
        );

        let go = "=== RUN   TestCurrency\n\
            === RUN   TestCurrency/ac1_eur\n\
                currency_test.go:42: expected -€12.34, got €-12.34\n\
            --- FAIL: TestCurrency (0.01s)\n\
                --- FAIL: TestCurrency/ac1_eur (0.00s)\n\
            FAIL\tgithub.com/example/cur\t0.012s\n";
        let gf = parse_failures(go);
        assert_eq!(gf.len(), 1);
        assert_eq!(gf[0].test_name, "TestCurrency/ac1_eur");
        assert_eq!(
            gf[0].detail.as_deref(),
            Some("currency_test.go:42: expected -€12.34, got €-12.34")
        );
    }

    #[test]
    fn unrecognized_format_falls_back_safely_with_head_tail_and_errors() {
        let mut raw = String::from("CUSTOM_RUNNER_HEAD start\nError: currency table corrupt\n");
        for i in 0..800 {
            raw.push_str(&format!(
                "plain log line {i:04} with multi-byte utf8 €€€ padding content\n"
            ));
        }
        raw.push_str("CUSTOM_RUNNER_TAIL exit 1\n");
        assert!(raw.len() > 32 * 1024);

        let report = format_report(&raw, Some(".run-output/red-test-output.txt"));
        assert!(report.len() <= MAX_REPORT_BYTES);
        assert!(report.contains("## Error excerpts"), "{report}");
        assert!(report.contains("Error: currency table corrupt"), "{report}");
        assert!(report.contains("CUSTOM_RUNNER_HEAD"), "{report}");
        assert!(report.contains("CUSTOM_RUNNER_TAIL"), "{report}");
    }

    #[test]
    fn save_full_output_is_git_clean_and_refuses_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let git = tamma_git::Git::system().unwrap();
        git.cmd(root).args(["init", "-q"]).run().unwrap();
        git.cmd(root)
            .args(["config", "user.email", "test@example.invalid"])
            .run()
            .unwrap();
        git.cmd(root)
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        std::fs::write(root.join("README.md"), "hi\n").unwrap();
        git.cmd(root).args(["add", "README.md"]).run().unwrap();
        git.cmd(root)
            .args(["commit", "-q", "-m", "init"])
            .run()
            .unwrap();

        let big = "line\n".repeat(10_000);
        let fname = test_output_filename("cod-run1", "red", 2);
        let rel = save_full_output(root, Some(&git), &fname, &big).unwrap();
        assert_eq!(rel, format!(".run-output/{fname}"));
        assert_eq!(std::fs::read_to_string(root.join(&rel)).unwrap(), big);

        // Unique filenames across retries and coding vs debug runs.
        assert_ne!(
            test_output_filename("cod-run1", "red", 2),
            test_output_filename("cod-run1", "red", 3)
        );
        assert_ne!(
            test_output_filename("cod-run1", "verify", 5),
            test_output_filename("dbg-run2", "verify", 5)
        );

        // Git status and ls-files must remain completely clean.
        let status = git
            .cmd(root)
            .args([
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--no-renames",
            ])
            .run()
            .unwrap();
        assert!(
            status.stdout.is_empty(),
            "git status polluted: {:?}",
            String::from_utf8_lossy(&status.stdout)
        );
        let others = git
            .cmd(root)
            .args(["ls-files", "-z", "--others", "--exclude-standard"])
            .run()
            .unwrap();
        assert!(
            others.stdout.is_empty(),
            "git ls-files polluted: {:?}",
            String::from_utf8_lossy(&others.stdout)
        );

        // Pre-planted hard link at `.run-output/<file>` and `.run-output/.gitignore` must NEVER
        // be modified in place: atomic create_new + rename replaces the directory entry on a new
        // inode while leaving the linked outside file intact.
        let outside_dir = tempfile::tempdir().unwrap();
        let hard_target = outside_dir.path().join("outside-hard.txt");
        let hard_gi_target = outside_dir.path().join("outside-gitignore.txt");
        std::fs::write(&hard_target, "do-not-clobber").unwrap();
        std::fs::write(&hard_gi_target, "do-not-clobber-gi").unwrap();
        let planted_file = root.join(RUN_OUTPUT_DIR).join("hardlinked.txt");
        let planted_gi = root.join(RUN_OUTPUT_DIR).join(".gitignore");
        let _ = std::fs::remove_file(&planted_gi);
        std::fs::hard_link(&hard_target, &planted_file).unwrap();
        std::fs::hard_link(&hard_gi_target, &planted_gi).unwrap();

        let replaced = save_full_output(root, Some(&git), "hardlinked.txt", "new-test-log")
            .expect("atomic rename should replace pre-planted hard link cleanly");
        assert_eq!(replaced, ".run-output/hardlinked.txt");
        assert_eq!(
            std::fs::read_to_string(&hard_target).unwrap(),
            "do-not-clobber",
            "hard-linked target outside worktree must not be modified in place"
        );
        assert_eq!(
            std::fs::read_to_string(&hard_gi_target).unwrap(),
            "do-not-clobber-gi",
            "hard-linked .gitignore target outside worktree must not be modified in place"
        );
        assert_eq!(
            std::fs::read_to_string(&planted_file).unwrap(),
            "new-test-log"
        );
        assert_eq!(std::fs::read_to_string(&planted_gi).unwrap(), "*\n");

        // Pre-planted symlink at `.run-output/<file>` never writes through to its target, and
        // a symlinked `.run-output` directory itself is refused outright.
        #[cfg(unix)]
        {
            let sym_target = outside_dir.path().join("outside-sym.txt");
            std::fs::write(&sym_target, "secret").unwrap();
            let link = root.join(RUN_OUTPUT_DIR).join("symlinked.txt");
            std::os::unix::fs::symlink(&sym_target, &link).unwrap();
            let _ = save_full_output(root, Some(&git), "symlinked.txt", "overwrite");
            assert_eq!(std::fs::read_to_string(&sym_target).unwrap(), "secret");

            let sym_root = tempfile::tempdir().unwrap();
            let real_outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(real_outside.path(), sym_root.path().join(RUN_OUTPUT_DIR))
                .unwrap();
            assert_eq!(
                save_full_output(sym_root.path(), None, "red-test-output.txt", "payload"),
                None
            );
            assert!(std::fs::read_dir(real_outside.path())
                .unwrap()
                .next()
                .is_none());
        }
    }

    #[test]
    fn tracked_run_output_in_git_refuses_persistence_and_falls_back_in_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let git = tamma_git::Git::system().unwrap();
        git.cmd(root).args(["init", "-q"]).run().unwrap();
        git.cmd(root)
            .args(["config", "user.email", "test@example.invalid"])
            .run()
            .unwrap();
        git.cmd(root)
            .args(["config", "user.name", "Test"])
            .run()
            .unwrap();
        let dir = root.join(RUN_OUTPUT_DIR);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(".gitignore"), "# tracked by repo\n").unwrap();
        git.cmd(root)
            .args(["add", "-f", ".run-output/.gitignore"])
            .run()
            .unwrap();
        git.cmd(root)
            .args(["commit", "-q", "-m", "track run-output gitignore"])
            .run()
            .unwrap();

        let big = format!(
            "HEAD\n  ✖ ac1_fails (1ms)\n    AssertionError: boom\n{}ℹ tests 501\nℹ pass 500\nℹ fail 1\n",
            pad_passing_node_spec(500)
        );
        let fname = test_output_filename("cod-1", "red", 2);
        assert_eq!(save_full_output(root, Some(&git), &fname, &big), None);
        assert_eq!(
            std::fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "# tracked by repo\n"
        );
        assert!(!dir.join(&fname).exists());
        let status = git
            .cmd(root)
            .args(["status", "--porcelain=v1"])
            .run()
            .unwrap();
        assert!(status.stdout.is_empty());

        // `build_and_save` still returns a valid in-memory bounded report without a file path.
        let report = build_and_save(root, Some(&git), &fname, &big);
        assert!(report.len() <= MAX_REPORT_BYTES);
        assert!(!report.contains(".run-output/"));
        assert!(
            report.contains("ac1_fails: AssertionError: boom"),
            "{report}"
        );
    }

    #[test]
    fn vitest_deduplicates_short_and_qualified_and_jest_skips_console_heading() {
        let vitest = "\x1b[32mHEAD_COLOR\x1b[0m\n\
             ❯ src/currency.test.ts (2 tests | 1 failed) 12ms\n\
               ✓ formats USD 2ms\n\
               × ac1_negative_eur 5ms\n\
                 → expected '€-12.34' to be '-€12.34'\n\
             FAIL  src/currency.test.ts > currency > ac1_negative_eur\n\
            AssertionError: expected '€-12.34' to be '-€12.34'\n\
             Test Files  1 failed (1)\n\
                  Tests  1 failed | 1 passed (2)\n";
        let vf = parse_failures(vitest);
        assert_eq!(
            vf.len(),
            1,
            "Vitest must not double-count × and FAIL: {vf:?}"
        );
        assert_eq!(
            vf[0].test_name,
            "src/currency.test.ts > currency > ac1_negative_eur"
        );
        assert_eq!(
            vf[0].detail.as_deref(),
            Some("AssertionError: expected '€-12.34' to be '-€12.34'")
        );

        let jest = "FAIL src/currency.test.ts\n\
              ● Console\n\n\
                console.log\n\
                  debug currency value\n\n\
              ✕ ac2_rejects_bad_code (2 ms)\n\
              ● currency › ac2_rejects_bad_code\n\n\
                expect(received).toThrow(expected)\n\n\
            Tests:       1 failed, 3 passed, 4 total\n";
        let jf = parse_failures(jest);
        assert_eq!(
            jf.len(),
            1,
            "Jest must skip `● Console` and dedup `✕`: {jf:?}"
        );
        assert_eq!(jf[0].test_name, "currency › ac2_rejects_bad_code");
        assert_eq!(
            jf[0].detail.as_deref(),
            Some("expect(received).toThrow(expected)")
        );

        // ANSI escapes are stripped from head, summary, AND tail in `format_report`.
        let mut colored = String::from("\x1b[36mHEAD_ANSI\x1b[0m\n");
        colored.push_str(
            "\x1b[31m FAIL \x1b[0m src/c.test.ts > s > ac1\n\x1b[31mAssertionError\x1b[0m: bad\n",
        );
        for i in 0..500 {
            colored.push_str(&format!(
                "\x1b[32m ✓ \x1b[0m case_{i:04}_padding_text_long_line\n"
            ));
        }
        colored.push_str("\x1b[33mTAIL_ANSI\x1b[0m Tests  1 failed | 500 passed (501)\n");
        let report = format_report(&colored, Some(".run-output/cod-1-red-s2-test-output.txt"));
        assert!(
            !report.contains('\x1b'),
            "ANSI leaked into report:\n{report}"
        );
        assert!(report.contains("HEAD_ANSI"), "{report}");
        assert!(report.contains("TAIL_ANSI"), "{report}");
        assert!(
            report.contains("src/c.test.ts > s > ac1: AssertionError: bad"),
            "{report}"
        );
    }

    #[test]
    fn node_recap_section_fills_in_assertion_lines_and_overflow_is_bounded() {
        // Node 20/22 style: inline `✖` has no error body; assertion appears under `ℹ failing tests:`.
        let mut raw = String::from("HEAD_NODE22\n▶ suite\n");
        for i in 0..80 {
            raw.push_str(&format!("  ✖ ac{i}_failing_case (1.0ms)\n"));
        }
        raw.push_str("✖ suite (90.0ms)\n");
        raw.push_str(&pad_passing_node_spec(400));
        raw.push_str(
            "ℹ tests 480\nℹ suites 1\nℹ pass 400\nℹ fail 80\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\nℹ duration_ms 300.0\n\nℹ failing tests:\n\n",
        );
        for i in 0..80 {
            raw.push_str(&format!(
                "test at test/c.test.js:{i}:1\n✖ ac{i}_failing_case (1.0ms)\n  AssertionError [ERR_ASSERTION]: expected case {i} to match\n\n"
            ));
        }
        assert!(raw.len() > 32 * 1024);

        let report = format_report(&raw, Some(".run-output/red-test-output.txt"));
        assert!(report.len() <= MAX_REPORT_BYTES, "len {}", report.len());
        assert!(report.contains("## Failed tests (80)"), "{report}");
        assert!(
            report.contains(
                "ac0_failing_case: AssertionError [ERR_ASSERTION]: expected case 0 to match"
            ),
            "{report}"
        );
        assert!(report.contains("... and "), "{report}");
        assert!(report.contains("HEAD_NODE22"), "{report}");

        // Single giant multi-byte UTF-8 line never panics and stays within MAX_REPORT_BYTES.
        let giant_utf8 = "€".repeat(15_000);
        let utf8_report = format_report(&giant_utf8, Some(".run-output/red-test-output.txt"));
        assert!(utf8_report.len() <= MAX_REPORT_BYTES);
        assert!(utf8_report.contains(".run-output/red-test-output.txt"));
    }

    #[test]
    fn broken_git_fails_closed_node_leaf_sharing_suite_name_full_run_id_and_esc_sequences() {
        // Broken `.git` file causes `git rev-parse` to fail: must fail closed and refuse disk write.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join(".git"), "gitdir: /nonexistent/broken/path\n").unwrap();
        let git = tamma_git::Git::system().unwrap();
        assert_eq!(
            save_full_output(root, Some(&git), "cod-1-red-s1-test-output.txt", "boom"),
            None
        );
        assert!(!root.join(RUN_OUTPUT_DIR).exists());

        // Node leaf test sharing its enclosing suite's exact name survives and gets recap detail.
        let same_name = "▶ parse\n  ✖ parse (1.2ms)\n✖ parse (1.5ms)\n\
            ℹ tests 1\nℹ suites 1\nℹ pass 0\nℹ fail 1\n\n\
            ℹ failing tests:\n\ntest at test/p.test.js:2:1\n✖ parse (1.2ms)\n  AssertionError: expected 1\n";
        let failures = parse_failures(same_name);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].test_name, "parse");
        assert_eq!(
            failures[0].detail.as_deref(),
            Some("AssertionError: expected 1")
        );

        // Full 40-character run_id (`cod-` + 36-char UUID) is preserved without truncation.
        let full_run_id = "cod-01234567-89ab-cdef-0123-456789abcdef";
        assert_eq!(full_run_id.len(), 40);
        let fname = test_output_filename(full_run_id, "red", 2);
        assert!(fname.starts_with(full_run_id), "{fname}");
        assert!(valid_filename(&fname), "{fname}");

        // 3-byte charset escapes (`ESC ( B`, `ESC ) 0`) and 2-byte escapes (`ESC M`, `ESC 7`) are stripped.
        let escaped = "\x1b(BHEAD\x1b)0 \x1bMmiddle\x1b7 TAIL\x1b[31mred\x1b[0m";
        let cleaned = strip_ansi(escaped);
        assert_eq!(cleaned, "HEAD middle TAILred");
        assert!(!cleaned.contains('\x1b'));

        // Inline qualified `× suite > leaf` followed by inline `× leaf` deduplicates cleanly.
        let inline_vitest = " × src/a.test.ts > suite > ac1_leaf 5ms\n\
               → expected 1 to be 2\n\
             × ac1_leaf 5ms\n\
            Tests  1 failed | 2 passed (3)\n";
        let vf = parse_failures(inline_vitest);
        assert_eq!(
            vf.len(),
            1,
            "inline × suite > leaf + × leaf must dedup: {vf:?}"
        );
        assert_eq!(vf[0].test_name, "src/a.test.ts > suite > ac1_leaf");
        assert_eq!(vf[0].detail.as_deref(), Some("expected 1 to be 2"));
    }
}
