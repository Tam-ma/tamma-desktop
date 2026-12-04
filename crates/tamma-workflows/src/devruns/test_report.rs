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
use std::collections::{BTreeMap, HashSet};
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

/// Sanitizes a stage/label name into a plain file-name stem (`[a-z0-9_-]`).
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
        trimmed.chars().take(48).collect()
    }
}

/// Returns the relative file path (inside the run folder) for a stage's test output.
pub fn test_output_filename(stage: &str) -> String {
    format!("{}-test-output.txt", safe_stem(stage))
}

/// Returns the relative file path (inside the run folder) for a stage's lint output.
pub fn lint_output_filename(stage: &str) -> String {
    format!("{}-lint-output.txt", safe_stem(stage))
}

/// Writes `full_output` into `<root>/.run-output/<filename>`, ensuring `<root>/.run-output/.gitignore`
/// contains `*` so git status, diff, checkpoints, and repo hygiene stay completely clean.
///
/// Refuses symlinks at every component under `root`. Returns the relative path
/// (`.run-output/<filename>`) on success, or `None` if `root` is unavailable or unsafe.
pub fn save_full_output(root: &Path, filename: &str, full_output: &str) -> Option<String> {
    if full_output.trim().is_empty() || !valid_filename(filename) {
        return None;
    }
    let root_meta = std::fs::symlink_metadata(root).ok()?;
    if !root_meta.file_type().is_dir() {
        return None;
    }
    let dir = root.join(RUN_OUTPUT_DIR);
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&dir).ok()?;
            // Re-verify it is a real directory after creation.
            let m = std::fs::symlink_metadata(&dir).ok()?;
            if !m.file_type().is_dir() {
                return None;
            }
        }
        _ => return None,
    }
    // Self-ignore the entire `.run-output` directory (including `.gitignore` itself).
    write_no_follow(&dir.join(".gitignore"), b"*\n").ok()?;
    write_no_follow(&dir.join(filename), full_output.as_bytes()).ok()?;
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

fn write_no_follow(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(std::io::Error::other("refusing to write through non-file"));
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use nix::fcntl::OFlag;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(OFlag::O_NOFOLLOW.bits());
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

/// Persists the full output inside the run folder and returns the bounded report.
pub fn build_and_save(root: &Path, filename: &str, full_output: &str) -> String {
    if full_output.trim().is_empty() {
        return String::new();
    }
    let rel_path = save_full_output(root, filename, full_output);
    format_report(full_output, rel_path.as_deref())
}

/// Builds a bounded report (<= [`MAX_REPORT_BYTES`] bytes) from `full_output`.
///
/// When `full_output` fits within [`MAX_REPORT_BYTES`] (including the file-path note when given),
/// returns it untruncated. Otherwise preserves:
/// - the full-output file path (when provided),
/// - parsed failing test names and first assertion/error line (or error excerpts fallback),
/// - the head of the output, and
/// - the tail of the output.
pub fn format_report(full_output: &str, full_output_path: Option<&str>) -> String {
    if full_output.trim().is_empty() {
        return String::new();
    }
    let inline_header = full_output_path
        .map(|p| format!("Full output saved to: {p}\n\n"))
        .unwrap_or_default();
    if inline_header.len() + full_output.len() <= MAX_REPORT_BYTES {
        return format!("{inline_header}{full_output}");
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

    let summary = build_summary_section(full_output, full_output_path);
    let head_banner = "\n## Output head\n";
    let tail_banner = "\n\n## Output tail\n";
    let fixed_len = header.len() + summary.len() + head_banner.len() + tail_banner.len();
    let remaining = MAX_REPORT_BYTES.saturating_sub(fixed_len);
    let head_budget = MAX_HEAD_BYTES.min(remaining / 2);
    let head_slice = take_head_lines(full_output, head_budget);
    let tail_budget = remaining.saturating_sub(head_slice.len());
    let tail_slice = take_tail_lines(full_output, tail_budget);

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
    let all_names: Vec<String> = raw_failures.iter().map(|(n, _)| n.clone()).collect();
    raw_failures
        .into_iter()
        .filter(|(name, detail)| {
            if detail.is_some() {
                return true;
            }
            let prefix = format!("{name}/");
            !all_names.iter().any(|other| other.starts_with(&prefix))
        })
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

    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        // Jest failure block: `● Suite › test name`
        if let Some(rest) = t.strip_prefix("● ") {
            let name = rest.trim();
            if !name.is_empty() {
                let detail = first_error_after(lines, idx + 1, |l| {
                    l.starts_with("● ")
                        || l.starts_with("FAIL ")
                        || l.starts_with("PASS ")
                        || l.starts_with("Test Suites:")
                        || l.starts_with("Tests:")
                });
                record(name.to_owned(), detail);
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
                record(name.to_owned(), detail);
            }
            continue;
        }
        // Vitest v2/v3 verbose / summary line: `× src/foo.test.ts > suite > test 12ms`
        if let Some(rest) = t.strip_prefix("× ").or_else(|| t.strip_prefix("✕ ")) {
            let trimmed = strip_trailing_duration(rest.trim());
            if !trimmed.is_empty() && (trimmed.contains(" > ") || has_vitest_jest_summary(lines)) {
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
                record(trimmed.to_owned(), detail);
            }
        }
    }
    out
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
    let scan_end = summary_start.unwrap_or(lines.len());
    // (indent, is_fail, is_tap, name, line_idx)
    let mut results: Vec<(usize, bool, bool, String, usize)> = Vec::new();
    for (idx, line) in lines[..scan_end].iter().enumerate() {
        let indent = line.len() - line.trim_start().len();
        let t = line.trim();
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

    for (k, (indent, failed, is_tap, name, line_idx)) in results.iter().enumerate() {
        let is_suite = k > 0 && results[k - 1].0 > *indent;
        if !*failed || is_suite || name.is_empty() {
            continue;
        }
        if *is_tap {
            let (tap_is_suite, detail) = extract_tap_yaml(lines, *line_idx, *indent);
            if tap_is_suite {
                continue;
            }
            record(name.clone(), detail);
        } else {
            let detail = extract_node_spec_detail(lines, *line_idx, *indent, scan_end, true);
            record(name.clone(), detail);
        }
    }

    // 2. Also scan Node 20/22's `ℹ failing tests:` recap section after the summary block.
    if let Some(start) = summary_start {
        let mut in_recap = false;
        for (idx, line) in lines.iter().enumerate().skip(start) {
            let t = line.trim();
            if t == "ℹ failing tests:" {
                in_recap = true;
                continue;
            }
            if !in_recap {
                continue;
            }
            if let Some(rest) = t.strip_prefix("✖ ") {
                let indent = line.len() - line.trim_start().len();
                let name = strip_trailing_duration(rest).trim();
                if !name.is_empty() {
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

fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().contains(&0x1b) {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if bytes.get(i + 1) == Some(&b'[') {
                // CSI sequence: ESC [ ... final byte 0x40..=0x7E
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                continue;
            } else if bytes.get(i + 1) == Some(&b']') {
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
        let rel = save_full_output(root, &test_output_filename("red"), &big).unwrap();
        assert_eq!(rel, ".run-output/red-test-output.txt");
        assert_eq!(std::fs::read_to_string(root.join(&rel)).unwrap(), big);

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

        // Symlink inside `.run-output` is refused.
        #[cfg(unix)]
        {
            let target = tmp.path().join("outside.txt");
            std::fs::write(&target, "secret").unwrap();
            let link = root.join(RUN_OUTPUT_DIR).join("green-test-output.txt");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(
                save_full_output(root, "green-test-output.txt", "overwrite"),
                None
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "secret");
        }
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
}
