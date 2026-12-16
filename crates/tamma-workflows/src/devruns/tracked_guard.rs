//! Deterministic guard for pre-existing tracked test files and tracked test helpers.
//!
//! Enforces four invariants across `RED`, `GREEN`, `SESSION`, and `RED_REVIEW`:
//! 1. Tracked tests and tracked test helpers imported by tests are always compared against the
//!    run's `base` commit in git (never against RED's working tree), so RED itself cannot silently
//!    weaken an existing test.
//! 2. Judgement is test-level: new tests appended to a tracked file that did not exist at `base`
//!    are treated as new tests (not pre-existing tests), while edits to existing tests, shared
//!    scaffolding, or tracked test helpers go through the citation + anti-weakening gate.
//! 3. Any edit to an existing test or tracked helper requires a per-target citation to a
//!    requirement/AC in the accepted requirements whose own text relates to what the test checks,
//!    and must introduce no weakening (literal truthy assertions with or without messages,
//!    self-comparisons, always-true comparisons, truthiness-only replacements of value assertions,
//!    swallowed assertions in `try`/`catch`, skip/todo options in any form, or dropped assertions).
//! 4. Guarded-test diffs are never truncated silently before `red_review`: diffs exceeding
//!    `max_diff_bytes` are refused before review.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use super::store::Facts;
use super::trusted;

/// One existing test file or helper file whose pre-existing content differs from `base`.
#[derive(Debug, Clone)]
pub(crate) struct TrackedFileChange {
    pub path: String,
    pub base_text: String,
    pub now_text: Option<String>,
    pub removed_tests: Vec<String>,
    /// `(test_name, base_block, now_block)` for each pre-existing test whose body changed.
    pub changed_tests: Vec<(String, String, String)>,
    pub shared_changed: bool,
    pub base_shared: String,
    pub now_shared: String,
    pub is_helper_or_unparsed: bool,
}

impl TrackedFileChange {
    pub(crate) fn is_existing_modified(&self) -> bool {
        self.now_text.is_none()
            || !self.removed_tests.is_empty()
            || !self.changed_tests.is_empty()
            || self.shared_changed
    }

    pub(crate) fn summary(&self) -> String {
        if self.now_text.is_none() {
            return format!("`{}` (deleted)", self.path);
        }
        let mut parts = Vec::new();
        if !self.removed_tests.is_empty() {
            parts.push(format!("removed: {}", self.removed_tests.join(", ")));
        }
        if !self.changed_tests.is_empty() {
            let names: Vec<&str> = self
                .changed_tests
                .iter()
                .map(|(n, _, _)| n.as_str())
                .collect();
            parts.push(format!("edited test(s): {}", names.join(", ")));
        }
        if self.shared_changed {
            if self.is_helper_or_unparsed {
                parts.push("tracked test helper modified".into());
            } else {
                parts.push("shared test setup/helpers modified".into());
            }
        }
        if parts.is_empty() {
            format!("`{}`", self.path)
        } else {
            format!("`{}` ({})", self.path, parts.join("; "))
        }
    }
}

#[derive(Debug, Clone, Default)]
struct FilePartition {
    shared: Vec<String>,
    tests: Vec<(String, String)>,
}

/// Reads all paths present in git at `base`.
fn ls_tree_base(git: &tamma_git::Git, root: &Path, base: &str) -> BTreeSet<String> {
    let Ok(out) = git
        .cmd(root)
        .args(["ls-tree", "-r", "--name-only", "-z", base])
        .run()
    else {
        return BTreeSet::new();
    };
    if out.code != Some(0) {
        return BTreeSet::new();
    }
    out.stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::str::from_utf8(s).ok().map(str::to_owned))
        .collect()
}

pub(crate) fn git_show_bytes(
    git: &tamma_git::Git,
    root: &Path,
    base: &str,
    path: &str,
) -> Option<Vec<u8>> {
    git.cmd(root)
        .args(["show", &format!("{base}:{path}")])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))
        .map(|o| o.stdout)
}

/// Restores `paths` directly from `git show <base>:<path>` (never following symlinks or leaving
/// `root`). Returns the list of paths successfully restored.
pub(crate) fn restore_paths_from_base(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base: &str,
    paths: &[String],
) -> Vec<String> {
    let Some(git) = git else {
        return Vec::new();
    };
    let mut restored = Vec::new();
    for path in paths {
        let Some(bytes) = git_show_bytes(git, root, base, path) else {
            continue;
        };
        let Some(target) = trusted::contained_file(root, path) else {
            continue;
        };
        if trusted::is_symlink(&target) {
            let _ = std::fs::remove_file(&target);
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Some(target) = trusted::contained_file(root, path) else {
            continue;
        };
        if !trusted::is_symlink(&target) && std::fs::write(&target, &bytes).is_ok() {
            restored.push(path.clone());
        }
    }
    restored
}

/// Returns `(base_tracked_test_and_helper_files, expanded_guarded_files)`:
/// - `base_tracked_test_and_helper_files`: pre-existing tracked test files (present at `base`)
///   PLUS pre-existing tracked test-helper files imported (directly or transitively, up to depth 4)
///   by any guarded test file (e.g. `support/compare.js`).
/// - `expanded_guarded_files`: `guarded` union any discovered tracked test helpers so they are
///   hashed, snapshotted, restored on refusal, and included in `red_review` diffs.
pub(crate) fn base_tracked_test_and_helper_files(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base: &str,
    guarded: &[String],
) -> (Vec<String>, Vec<String>) {
    let Some(git) = git else {
        return (Vec::new(), guarded.to_vec());
    };
    let in_base = ls_tree_base(git, root, base);
    if in_base.is_empty() {
        return (Vec::new(), guarded.to_vec());
    }

    let mut tracked: BTreeSet<String> = guarded
        .iter()
        .filter(|p| in_base.contains(*p))
        .cloned()
        .collect();
    let mut expanded: BTreeSet<String> = guarded.iter().cloned().collect();

    // BFS up to depth 4 from every guarded test file to find imported base-tracked test helpers.
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, usize)> = guarded.iter().map(|p| (p.clone(), 0)).collect();
    while let Some((path, depth)) = queue.pop_front() {
        if depth >= 4 || !visited.insert(path.clone()) {
            continue;
        }
        let text = trusted::contained_file(root, &path)
            .filter(|full| !trusted::is_symlink(full))
            .and_then(|full| std::fs::read_to_string(&full).ok())
            .or_else(|| {
                git_show_bytes(git, root, base, &path)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
            });
        let Some(text) = text else {
            continue;
        };
        for spec in extract_local_imports(&text) {
            for candidate in resolve_import_candidates(&path, &spec, &in_base) {
                if tracked.contains(&candidate) {
                    continue;
                }
                let Some(base_bytes) = git_show_bytes(git, root, base, &candidate) else {
                    continue;
                };
                let base_content = String::from_utf8_lossy(&base_bytes);
                if is_tracked_test_helper(&candidate, &base_content) {
                    tracked.insert(candidate.clone());
                    expanded.insert(candidate.clone());
                    queue.push_back((candidate, depth + 1));
                }
            }
        }
    }

    (
        tracked.into_iter().collect(),
        expanded.into_iter().collect(),
    )
}

fn is_tracked_test_helper(path: &str, base_content: &str) -> bool {
    const HELPER_COMPONENTS: &[&str] = &[
        "support",
        "helper",
        "helpers",
        "test_helper",
        "test-helper",
        "test_helpers",
        "test-helpers",
        "test_util",
        "test-util",
        "test_utils",
        "test-utils",
        "testutils",
        "fixture",
        "fixtures",
        "testing",
        "mock",
        "mocks",
        "fake",
        "fakes",
        "stub",
        "stubs",
        "harness",
        "matcher",
        "matchers",
        "spec_helper",
        "conftest",
    ];
    let components: Vec<String> = path
        .split('/')
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            lower
                .rsplit_once('.')
                .map_or(lower.clone(), |(stem, _)| stem.to_owned())
        })
        .collect();
    if components
        .iter()
        .any(|c| HELPER_COMPONENTS.contains(&c.as_str()))
    {
        return true;
    }

    let lower = base_content.to_ascii_lowercase();
    let imports_test_framework = [
        "node:assert",
        "node:test",
        "require('assert')",
        "require(\"assert\")",
        "require('node:assert",
        "require(\"node:assert",
        "from 'assert'",
        "from \"assert\"",
        "from 'node:assert",
        "from \"node:assert",
        "from 'vitest'",
        "from \"vitest\"",
        "from 'chai'",
        "from \"chai\"",
        "from '@jest/",
        "from \"@jest/",
        "import pytest",
        "import unittest",
        "from unittest",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if imports_test_framework {
        return true;
    }

    let first = path.split('/').next().unwrap_or("");
    let in_prod_root = matches!(first, "src" | "lib" | "app" | "pkg" | "cmd" | "internal");
    !in_prod_root && count_assertions(base_content) > 0
}

fn extract_local_imports(text: &str) -> Vec<String> {
    let mut specs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        // JS/TS: require('...'), import ... from '...', import '...', export ... from '...',
        // Ruby: require_relative '...', Rust: include!("...")
        for marker in [
            "require(",
            "require_relative ",
            "require_relative(",
            " from ",
            "import ",
            "import(",
            "include!(",
        ] {
            let mut search = trimmed;
            while let Some(idx) = search.find(marker) {
                let after = search[idx + marker.len()..].trim_start();
                if let Some(q) = after.chars().next().filter(|&c| c == '\'' || c == '"') {
                    let rest = &after[q.len_utf8()..];
                    if let Some(end) = rest.find(q) {
                        let raw = &rest[..end];
                        if !raw.is_empty() {
                            specs.push(raw.to_owned());
                        }
                    }
                }
                search = &search[idx + marker.len()..];
            }
        }
        // Python: `from support.compare import ...` or `from .compare import ...`
        if let Some(rest) = trimmed.strip_prefix("from ") {
            if let Some((module, _)) = rest.split_once(" import ") {
                let module = module.trim();
                if !module.is_empty() && !module.contains(' ') {
                    specs.push(format!("py:{module}"));
                }
            }
        }
    }
    specs
}

fn normalize_rel_path(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn resolve_import_candidates(
    importer: &str,
    spec: &str,
    in_base: &BTreeSet<String>,
) -> Vec<String> {
    const EXTS: &[&str] = &[
        "",
        ".js",
        ".mjs",
        ".cjs",
        ".ts",
        ".mts",
        ".cts",
        ".jsx",
        ".tsx",
        ".py",
        ".rb",
        ".rs",
        ".go",
        "/index.js",
        "/index.mjs",
        "/index.cjs",
        "/index.ts",
    ];
    let dir = importer.rsplit_once('/').map_or("", |(d, _)| d);
    let mut base_targets = Vec::new();
    if let Some(py_mod) = spec.strip_prefix("py:") {
        let leading_dots = py_mod.chars().take_while(|&c| c == '.').count();
        let tail = py_mod[leading_dots..].replace('.', "/");
        if leading_dots > 0 {
            let mut rel = String::new();
            for _ in 1..leading_dots {
                rel.push_str("../");
            }
            rel.push_str(&tail);
            if let Some(norm) = normalize_rel_path(dir, &rel) {
                base_targets.push(norm);
            }
        } else if !tail.is_empty() {
            base_targets.push(tail);
        }
    } else if spec.starts_with("./") || spec.starts_with("../") {
        if let Some(norm) = normalize_rel_path(dir, spec) {
            base_targets.push(norm);
        }
    } else if !spec.starts_with('/') && !spec.contains(':') {
        // Ruby `require_relative 'support/compare'` or bare relative path.
        if let Some(norm) = normalize_rel_path(dir, spec) {
            base_targets.push(norm);
        }
    }

    let mut resolved = Vec::new();
    for target in base_targets {
        for ext in EXTS {
            let cand = format!("{target}{ext}");
            if in_base.contains(&cand) {
                resolved.push(cand);
                break;
            }
        }
        // Python package `__init__.py`
        let init_py = format!("{target}/__init__.py");
        if in_base.contains(&init_py) && !resolved.contains(&init_py) {
            resolved.push(init_py);
        }
    }
    resolved
}

/// Builds a unified diff covering EVERY guarded test file (pre-existing tracked files FIRST,
/// then newly written untracked red test files) so `red_review` sees the complete change.
pub(crate) fn guarded_test_diff(
    git: &tamma_git::Git,
    root: &Path,
    base: &str,
    files: &[String],
    tracked_first: &[String],
) -> String {
    let mut ordered: Vec<&str> = Vec::with_capacity(files.len());
    let tracked_set: BTreeSet<&str> = tracked_first.iter().map(String::as_str).collect();
    for p in files {
        if tracked_set.contains(p.as_str()) {
            ordered.push(p.as_str());
        }
    }
    for p in files {
        if !tracked_set.contains(p.as_str()) {
            ordered.push(p.as_str());
        }
    }

    let mut args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff", base, "--"];
    args.extend(ordered.iter().copied());
    let mut out = git
        .cmd(root)
        .args(args)
        .run()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    for path in ordered {
        let tracked = git
            .cmd(root)
            .args(["ls-files", "--error-unmatch", "--", path])
            .run()
            .is_ok_and(|o| o.code == Some(0));
        if tracked {
            continue;
        }
        let Some(full) = trusted::contained_file(root, path) else {
            continue;
        };
        if trusted::is_symlink(&full) {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(&full) else {
            continue;
        };
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        let lines: Vec<&str> = body.lines().collect();
        out.push_str(&format!(
            "diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
            lines.len()
        ));
        for line in lines {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub(crate) fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn is_comment_line(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.starts_with("//")
        || (trimmed.starts_with('#') && !trimmed.starts_with("#["))
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
}

fn compact_code_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_whitespace() {
            continue;
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn normalize_ws_lower(s: &str) -> String {
    s.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Counts net brace delta (`{` minus `}`) and whether any `{` was seen on `line`, skipping
/// quoted string literals and `//` line comments.
fn scan_braces(line: &str) -> (i32, bool) {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut delta = 0i32;
    let mut saw_open = false;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            break;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            i += 1;
            continue;
        }
        if ch == '{' {
            delta += 1;
            saw_open = true;
        } else if ch == '}' {
            delta -= 1;
        }
        i += 1;
    }
    (delta, saw_open)
}

fn leading_indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn is_test_attribute_line(trimmed: &str) -> bool {
    trimmed.starts_with("#[") || trimmed.starts_with("@pytest") || trimmed.starts_with("@unittest")
}

/// Partitions a test file into shared (non-test) lines and named test blocks.
fn partition_test_file(text: &str) -> FilePartition {
    let lines: Vec<&str> = text.lines().collect();
    let mut shared: Vec<String> = Vec::new();
    let mut tests: Vec<(String, String)> = Vec::new();
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let decl_name = if !is_comment_line(trimmed) {
            trusted::declared_tests(line).names.into_iter().next()
        } else {
            None
        };
        let Some(raw_name) = decl_name else {
            if !trimmed.is_empty() {
                shared.push(trimmed.to_owned());
            }
            i += 1;
            continue;
        };

        // Attach immediately preceding test attributes (`#[test]`, `@pytest...`) to this test.
        let mut block_lines: Vec<&str> = Vec::new();
        let mut attr_lines: Vec<String> = Vec::new();
        while shared
            .last()
            .is_some_and(|l| is_test_attribute_line(l.as_str()))
        {
            if let Some(a) = shared.pop() {
                attr_lines.push(a);
            }
        }
        attr_lines.reverse();

        let header_indent = leading_indent(line);
        let (mut depth, mut opened) = scan_braces(line);
        block_lines.push(line);

        let is_python_def = trimmed.starts_with("def ") && trimmed.ends_with(':');
        let is_ruby_do = !opened && (trimmed.ends_with(" do") || trimmed.contains(" do |"));

        i += 1;
        if opened {
            while depth > 0 && i < lines.len() {
                let l = lines[i];
                let (d, _) = scan_braces(l);
                depth += d;
                block_lines.push(l);
                i += 1;
            }
        } else if is_python_def {
            while i < lines.len() {
                let l = lines[i];
                let t = l.trim();
                if t.is_empty() {
                    block_lines.push(l);
                    i += 1;
                    continue;
                }
                if leading_indent(l) <= header_indent && !t.starts_with('#') {
                    break;
                }
                block_lines.push(l);
                i += 1;
            }
        } else if is_ruby_do {
            while i < lines.len() {
                let l = lines[i];
                let t = l.trim();
                block_lines.push(l);
                i += 1;
                if t == "end" && leading_indent(l) <= header_indent {
                    break;
                }
            }
        } else if !trimmed.ends_with(';') && !trimmed.ends_with(");") {
            // Multi-line header whose `{` appears on the following line(s).
            let mut look = i;
            let mut found_brace = false;
            while look < lines.len() && look < i + 5 {
                let (d, saw) = scan_braces(lines[look]);
                if saw {
                    found_brace = true;
                    depth += d;
                    opened = true;
                    break;
                }
                if !lines[look].trim().is_empty()
                    && !trusted::declared_tests(lines[look]).names.is_empty()
                {
                    break;
                }
                look += 1;
            }
            if found_brace && opened {
                for l in &lines[i..=look] {
                    block_lines.push(l);
                }
                i = look + 1;
                while depth > 0 && i < lines.len() {
                    let l = lines[i];
                    let (d, _) = scan_braces(l);
                    depth += d;
                    block_lines.push(l);
                    i += 1;
                }
            }
        }

        let count = name_counts.entry(raw_name.clone()).or_insert(0);
        *count += 1;
        let unique_name = if *count == 1 {
            raw_name
        } else {
            format!("{raw_name}#{}", *count)
        };
        let mut full = String::new();
        for a in attr_lines {
            full.push_str(&a);
            full.push('\n');
        }
        full.push_str(&block_lines.join("\n"));
        tests.push((unique_name, full));
    }

    FilePartition { shared, tests }
}

fn normalize_block(block: &str) -> String {
    block
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn is_pure_import_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("import ")
        || t.starts_with("use ")
        || (t.starts_with("from ") && t.contains(" import "))
        || t.starts_with("require_relative ")
        || ((t.starts_with("const ") || t.starts_with("let ") || t.starts_with("var "))
            && t.contains("= require("))
}

fn import_bound_idents(line: &str) -> Vec<String> {
    let t = line.trim();
    let head = if let Some(rest) = t.strip_prefix("const ") {
        rest.split('=').next().unwrap_or("")
    } else if let Some(rest) = t.strip_prefix("let ") {
        rest.split('=').next().unwrap_or("")
    } else if let Some(rest) = t.strip_prefix("var ") {
        rest.split('=').next().unwrap_or("")
    } else if let Some(rest) = t.strip_prefix("import ") {
        rest.split(" from ").next().unwrap_or("")
    } else if let Some((_, after)) = t.split_once(" import ") {
        after
    } else {
        ""
    };
    head.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '$')
        .filter(|s| !s.is_empty() && !matches!(*s, "as" | "type" | "default"))
        .map(str::to_owned)
        .collect()
}

/// True when `now_shared` preserves every line of `base_shared` verbatim in order, and any extra
/// lines added are pure import statements whose bindings do not shadow identifiers in `base_shared`.
fn shared_lines_only_added_safe_imports(base_shared: &[String], now_shared: &[String]) -> bool {
    if base_shared == now_shared {
        return true;
    }
    let mut bi = 0usize;
    let mut added = Vec::new();
    for line in now_shared {
        if bi < base_shared.len() && line == &base_shared[bi] {
            bi += 1;
        } else {
            added.push(line.as_str());
        }
    }
    if bi != base_shared.len() {
        return false;
    }
    let base_joined = base_shared.join("\n");
    for line in added {
        if !is_pure_import_line(line) {
            return false;
        }
        for ident in import_bound_idents(line) {
            if base_joined.contains(&ident) {
                return false;
            }
        }
    }
    true
}

/// Diffs a single pre-existing tracked file against its `base` commit text at test granularity.
pub(crate) fn diff_tracked_file_against_base(
    path: &str,
    base_bytes: &[u8],
    now_bytes: Option<&[u8]>,
) -> TrackedFileChange {
    let base_norm = if !trusted::is_test_path(path) && path.ends_with(".rs") {
        normalize_lf(&trusted::test_part(path, &normalize_lf(base_bytes)))
    } else {
        normalize_lf(base_bytes)
    };
    let base_text = String::from_utf8_lossy(&base_norm).into_owned();
    let Some(now_bytes) = now_bytes else {
        return TrackedFileChange {
            path: path.to_owned(),
            base_text,
            now_text: None,
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: true,
            base_shared: String::new(),
            now_shared: String::new(),
            is_helper_or_unparsed: true,
        };
    };
    let now_norm = if !trusted::is_test_path(path) && path.ends_with(".rs") {
        normalize_lf(&trusted::test_part(path, &normalize_lf(now_bytes)))
    } else {
        normalize_lf(now_bytes)
    };
    let now_text = String::from_utf8_lossy(&now_norm).into_owned();
    if base_norm == now_norm {
        return TrackedFileChange {
            path: path.to_owned(),
            base_text,
            now_text: Some(now_text),
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: false,
            base_shared: String::new(),
            now_shared: String::new(),
            is_helper_or_unparsed: false,
        };
    }

    let base_part = partition_test_file(&base_text);
    let now_part = partition_test_file(&now_text);

    // Helper files or unrecognized test formats have no declared tests at base: any diff counts.
    if base_part.tests.is_empty() {
        return TrackedFileChange {
            path: path.to_owned(),
            base_shared: base_text.clone(),
            now_shared: now_text.clone(),
            base_text,
            now_text: Some(now_text),
            removed_tests: Vec::new(),
            changed_tests: Vec::new(),
            shared_changed: true,
            is_helper_or_unparsed: true,
        };
    }

    let now_map: BTreeMap<&str, &str> = now_part
        .tests
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut removed_tests = Vec::new();
    let mut changed_tests = Vec::new();
    for (name, base_body) in &base_part.tests {
        match now_map.get(name.as_str()) {
            None => removed_tests.push(name.clone()),
            Some(now_body) => {
                if normalize_block(base_body) != normalize_block(now_body) {
                    changed_tests.push((name.clone(), base_body.clone(), (*now_body).to_owned()));
                }
            }
        }
    }
    let shared_changed = !shared_lines_only_added_safe_imports(&base_part.shared, &now_part.shared);
    TrackedFileChange {
        path: path.to_owned(),
        base_text,
        now_text: Some(now_text),
        removed_tests,
        changed_tests,
        shared_changed,
        base_shared: base_part.shared.join("\n"),
        now_shared: now_part.shared.join("\n"),
        is_helper_or_unparsed: false,
    }
}

/// Finds all base-tracked test files or tracked test helpers whose pre-existing tests, shared
/// scaffolding, or helper code differ from `base`. Purely appending a new test to a tracked file
/// is NOT reported here.
pub(crate) fn find_base_tracked_edits(
    git: Option<&tamma_git::Git>,
    root: &Path,
    base: &str,
    tracked_paths: &[String],
) -> Vec<TrackedFileChange> {
    let Some(git) = git else {
        return Vec::new();
    };
    let mut edits = Vec::new();
    for path in tracked_paths {
        let Some(base_bytes) = git_show_bytes(git, root, base, path) else {
            continue;
        };
        let now_bytes = trusted::contained_file(root, path)
            .filter(|full| !trusted::is_symlink(full))
            .and_then(|full| std::fs::read(&full).ok());
        let diff = diff_tracked_file_against_base(path, &base_bytes, now_bytes.as_deref());
        if diff.is_existing_modified() {
            edits.push(diff);
        }
    }
    edits
}

// ---------------------------------------------------------------------------
// Comprehensive weakening detection
// ---------------------------------------------------------------------------

/// Splits top-level comma-separated arguments inside `(...)` starting right after `(`.
fn extract_call_args(after_open_paren: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = after_open_paren.chars().collect();
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(q) = quote {
            cur.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                cur.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            cur.push(ch);
            i += 1;
            continue;
        }
        match ch {
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' if depth == 0 => {
                if !cur.trim().is_empty() || !args.is_empty() {
                    args.push(cur.trim().to_owned());
                }
                return Some(args);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                args.push(cur.trim().to_owned());
                cur.clear();
            }
            _ => cur.push(ch),
        }
        i += 1;
    }
    None
}

fn is_truthy_literal_expr(expr: &str) -> bool {
    let c = compact_code_lower(expr);
    if matches!(c.as_str(), "true" | "1" | "!false" | "!0" | "!!true") {
        return true;
    }
    // Non-empty quoted string literal (`'ok'`, `"yes"`, `` `hi` ``)
    if c.len() >= 3 {
        let bytes = c.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if matches!(first, b'\'' | b'"' | b'`') && first == last {
            let inner = &c[1..c.len() - 1];
            if !inner.contains(first as char) {
                return true;
            }
        }
    }
    false
}

fn is_always_true_comparison(expr: &str) -> bool {
    let c = compact_code_lower(expr);
    for needle in [
        ".length>=0",
        ".len()>=0",
        ".size>=0",
        ".count>=0",
        ".length>-1",
        ".len()>-1",
        ".size>-1",
        ".count>-1",
        "||true",
        "true||",
    ] {
        if c.contains(needle) {
            return true;
        }
    }
    if (c.contains("0<=") || c.contains("-1<"))
        && (c.contains(".length") || c.contains(".len()") || c.contains(".size"))
    {
        return true;
    }
    let norm = normalize_ws_lower(expr);
    if norm.contains(" or true") || norm.starts_with("true or ") {
        return true;
    }
    false
}

fn is_self_comparison_expr(expr: &str) -> bool {
    for op in ["===", "==", ">=", "<="] {
        if let Some((lhs, rhs)) = expr.split_once(op) {
            let l = compact_code_lower(lhs);
            let r = compact_code_lower(rhs);
            if !l.is_empty() && l == r {
                return true;
            }
        }
    }
    false
}

fn is_weak_boolean_predicate(expr: &str) -> bool {
    let c = compact_code_lower(expr);
    if is_truthy_literal_expr(expr)
        || is_always_true_comparison(expr)
        || is_self_comparison_expr(expr)
    {
        return true;
    }
    if c.starts_with("typeof") || c.contains("!=null") || c.contains("!==null") {
        return true;
    }
    if c.contains("!=undefined") || c.contains("!==undefined") {
        return true;
    }
    let norm = normalize_ws_lower(expr);
    norm.contains(" is not none")
}

fn has_real_comparison_predicate(expr: &str) -> bool {
    if is_weak_boolean_predicate(expr) {
        return false;
    }
    let c = compact_code_lower(expr);
    [
        "===",
        "==",
        "!==",
        "!=",
        "<=",
        ">=",
        "<",
        ">",
        ".includes(",
        ".contains(",
        ".startswith(",
        ".endswith(",
        ".test(",
        ".match(",
    ]
    .iter()
    .any(|op| c.contains(op))
        || normalize_ws_lower(expr).contains(" in ")
}

fn count_self_comparisons(text: &str) -> usize {
    const BINARY_ASSERTS: &[&str] = &[
        "assert.equal(",
        "assert.strictequal(",
        "assert.deepequal(",
        "assert.deepstrictequal(",
        "assert_eq!(",
        "assertequal(",
        "require.equal(",
    ];
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        for pat in BINARY_ASSERTS {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if args.len() >= 2 {
                        let a = compact_code_lower(&args[0]);
                        let b = compact_code_lower(&args[1]);
                        if !a.is_empty() && a == b {
                            count += 1;
                        }
                    }
                }
                off = start;
            }
        }
        // `expect(A).toBe(B)` / `.toEqual(B)` / `.toStrictEqual(B)`
        let mut off = 0usize;
        while let Some(rel) = lower[off..].find("expect(") {
            let start = off + rel + "expect(".len();
            if let Some(exp_args) = extract_call_args(&trimmed[start..]) {
                if let Some(lhs) = exp_args.first() {
                    for matcher in [".tobe(", ".toequal(", ".tostrictequal("] {
                        if let Some(mpos) = lower[start..].find(matcher) {
                            let mstart = start + mpos + matcher.len();
                            if let Some(margs) = extract_call_args(&trimmed[mstart..]) {
                                if let Some(rhs) = margs.first() {
                                    let a = compact_code_lower(lhs);
                                    let b = compact_code_lower(rhs);
                                    if !a.is_empty() && a == b {
                                        count += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            off = start;
        }
        // `assert.ok(x === x)`, `assert(x == x)`, `assert!(x == x)`, Python `assert x == x`
        for pat in ["assert.ok(", "assert(", "assert!("] {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if let Some(expr) = args.first() {
                        if is_self_comparison_expr(expr) {
                            count += 1;
                        }
                    }
                }
                off = start;
            }
        }
        if let Some(rest) = lower.strip_prefix("assert ") {
            let expr = rest.split(',').next().unwrap_or(rest);
            if is_self_comparison_expr(expr) {
                count += 1;
            }
        }
    }
    count
}

fn count_vacuous_patterns(text: &str) -> BTreeMap<&'static str, usize> {
    const LITERAL_MARKERS: &[(&str, &str)] = &[
        ("expect(true).tobe(true)", "expect(true).toBe(true)"),
        ("expect(true).toequal(true)", "expect(true).toEqual(true)"),
        ("expect(true).tobetruthy()", "expect(true).toBeTruthy()"),
        ("expect(1).tobe(1)", "expect(1).toBe(1)"),
        ("test.skip(", "test.skip(...)"),
        ("it.skip(", "it.skip(...)"),
        ("describe.skip(", "describe.skip(...)"),
        ("test.todo(", "test.todo(...)"),
        ("it.todo(", "it.todo(...)"),
        ("describe.todo(", "describe.todo(...)"),
        ("test.only(", "test.only(...)"),
        ("it.only(", "it.only(...)"),
        ("describe.only(", "describe.only(...)"),
        ("xit(", "xit(...)"),
        ("xtest(", "xtest(...)"),
        ("#[ignore", "#[ignore]"),
        ("@pytest.mark.skip", "@pytest.mark.skip"),
        ("pytest.skip(", "pytest.skip(...)"),
        ("unittest.skip", "unittest.skip"),
        ("t.skip(", "t.Skip(...)"),
        ("ctx.skip(", "ctx.skip(...)"),
        ("context.skip(", "context.skip(...)"),
        ("this.skip(", "this.skip(...)"),
        ("skip:true", "{ skip: true }"),
        ("skip:'", "{ skip: '...' }"),
        ("skip:\"", "{ skip: \"...\" }"),
        ("skip:`", "{ skip: `...` }"),
        ("todo:true", "{ todo: true }"),
        ("todo:'", "{ todo: '...' }"),
        ("todo:\"", "{ todo: \"...\" }"),
        ("todo:`", "{ todo: `...` }"),
        ("only:true", "{ only: true }"),
    ];
    let mut counts = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let compact = compact_code_lower(trimmed);
        for &(needle, label) in LITERAL_MARKERS {
            let n = compact.matches(needle).count();
            if n > 0 {
                *counts.entry(label).or_insert(0) += n;
            }
        }
        // Boolean assertion calls with literal truthy or always-true argument (with or without msg).
        let lower = trimmed.to_ascii_lowercase();
        for (pat, truthy_label) in [
            ("assert.ok(", "assert.ok(true)"),
            ("assert(", "assert(true)"),
            ("assert!(", "assert!(true)"),
            ("asserttrue(", "assertTrue(true)"),
        ] {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if let Some(first) = args.first() {
                        if is_truthy_literal_expr(first) {
                            *counts.entry(truthy_label).or_insert(0) += 1;
                        } else if is_always_true_comparison(first) {
                            *counts.entry("always-true comparison").or_insert(0) += 1;
                        }
                    }
                }
                off = start;
            }
        }
        // Python `assert True` / `assert x >= 0`
        if let Some(rest) = lower.strip_prefix("assert ") {
            let first = rest.split(',').next().unwrap_or(rest).trim();
            if is_truthy_literal_expr(first) {
                *counts.entry("assert True").or_insert(0) += 1;
            } else if is_always_true_comparison(first) {
                *counts.entry("always-true comparison").or_insert(0) += 1;
            }
        }
    }
    let self_cmp = count_self_comparisons(text);
    if self_cmp > 0 {
        counts.insert("self-comparison assertion", self_cmp);
    }
    counts
}

/// Counts `try`/`catch`, Python `try`/`except`, and `.catch(` handlers that swallow exceptions
/// without rethrowing.
fn count_swallowing_try_catch(text: &str) -> usize {
    let mut count = 0usize;
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let compact = compact_code_lower(trimmed);
        // `.catch(...)` handler
        if compact.contains(".catch(") && !compact.contains("throw") {
            count += 1;
        }
        // `catch (...)` / `catch {` / Python `except`
        let is_catch = compact.contains("}catch")
            || compact.starts_with("catch(")
            || compact.starts_with("catch{")
            || trimmed.starts_with("except:")
            || trimmed.starts_with("except ");
        if is_catch {
            let window = lines[idx..(idx + 4).min(lines.len())].join(" ");
            let wlower = window.to_ascii_lowercase();
            let rethrows = wlower.contains("throw ")
                || wlower.contains("throw;")
                || wlower.contains("raise ")
                || wlower.contains("raise\n")
                || wlower.trim_end().ends_with("raise");
            if !rethrows {
                count += 1;
            }
        }
    }
    count
}

fn count_early_returns_before_assertions(text: &str) -> usize {
    let lines: Vec<&str> = text.lines().collect();
    let Some(last_assert) = lines
        .iter()
        .rposition(|l| line_assertion_count(l.trim()) > 0)
    else {
        return 0;
    };
    lines[..last_assert]
        .iter()
        .filter(|l| {
            let t = l.trim();
            !is_comment_line(t)
                && (t == "return;"
                    || t == "return"
                    || t.starts_with("return ")
                    || t.contains(" return;"))
        })
        .count()
}

pub(crate) fn line_assertion_count(trimmed: &str) -> usize {
    if is_comment_line(trimmed) {
        return 0;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut count = 0usize;
    for pat in [
        "assert.",
        "assert(",
        "assert!(",
        "assert_eq!(",
        "assert_ne!(",
        "assert_matches!(",
        "assertequal(",
        "assertnotequal(",
        "asserttrue(",
        "assertfalse(",
        "assertraises(",
        "assertthrows(",
        "expect(",
        ".should(",
        ".should.",
        "t.error",
        "t.fatal",
        "require.",
    ] {
        count += lower.matches(pat).count();
    }
    if lower.starts_with("assert ") {
        count += 1;
    }
    count
}

pub(crate) fn count_assertions(text: &str) -> usize {
    text.lines().map(|l| line_assertion_count(l.trim())).sum()
}

/// Counts specific value/equality/pattern/error assertions (excluding truthiness-only checks like
/// `assert.ok(ics())`, `expect(x).toBeTruthy()`, `assert.ok(x != null)`, etc.).
fn count_specific_assertions(text: &str) -> usize {
    const SPECIFIC_PATS: &[&str] = &[
        "assert.equal(",
        "assert.strictequal(",
        "assert.deepequal(",
        "assert.deepstrictequal(",
        "assert.notequal(",
        "assert.notstrictequal(",
        "assert.match(",
        "assert.doesnotmatch(",
        "assert.throws(",
        "assert.rejects(",
        "assert.doesnotthrow(",
        "assert.doesnotreject(",
        "assert_eq!(",
        "assert_ne!(",
        "assert_matches!(",
        "assertequal(",
        "assertnotequal(",
        "assertin(",
        "assertraises(",
        "assertthrows(",
        ".tobe(",
        ".toequal(",
        ".tostrictequal(",
        ".tocontain(",
        ".tomatch(",
        ".tothrow(",
        ".tohavelength(",
        ".tohavebeencalledwith(",
        ".should.equal",
        ".should.eql",
        "require.equal(",
        "require.error(",
        "t.error",
        "t.fatal",
    ];
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        for pat in SPECIFIC_PATS {
            count += lower.matches(pat).count();
        }
        // Boolean assertions only count as specific if their argument has a genuine comparison.
        for pat in ["assert.ok(", "assert(", "assert!(", "asserttrue("] {
            let mut off = 0usize;
            while let Some(rel) = lower[off..].find(pat) {
                let start = off + rel + pat.len();
                if let Some(args) = extract_call_args(&trimmed[start..]) {
                    if let Some(first) = args.first() {
                        if has_real_comparison_predicate(first) {
                            count += 1;
                        }
                    }
                }
                off = start;
            }
        }
        if let Some(rest) = lower.strip_prefix("assert ") {
            let first = rest.split(',').next().unwrap_or(rest).trim();
            if has_real_comparison_predicate(first) {
                count += 1;
            }
        }
    }
    count
}

/// Checks whether `now_text` weakens `base_text` via any vacuous assertion, self-comparison,
/// always-true check, truthiness-only replacement, swallowed `try`/`catch`, skip/todo option,
/// early return, or dropped assertion count.
pub(crate) fn detect_test_weakening(base_text: &str, now_text: &str) -> Option<String> {
    let before_vac = count_vacuous_patterns(base_text);
    let after_vac = count_vacuous_patterns(now_text);
    for (label, count) in after_vac {
        if count > before_vac.get(label).copied().unwrap_or(0) {
            return Some(format!("weakening with `{label}` is forbidden"));
        }
    }
    let before_swallow = count_swallowing_try_catch(base_text);
    let after_swallow = count_swallowing_try_catch(now_text);
    if after_swallow > before_swallow {
        return Some("swallowing assertions in try/catch is forbidden".into());
    }
    let before_ret = count_early_returns_before_assertions(base_text);
    let after_ret = count_early_returns_before_assertions(now_text);
    if after_ret > before_ret {
        return Some("adding an early return before assertions is forbidden".into());
    }
    let before_total = count_assertions(base_text);
    let after_total = count_assertions(now_text);
    if after_total < before_total {
        return Some(format!(
            "assertion count dropped from {before_total} to {after_total}"
        ));
    }
    let before_spec = count_specific_assertions(base_text);
    let after_spec = count_specific_assertions(now_text);
    if after_spec < before_spec {
        return Some(format!(
            "specific value assertion(s) weakened ({before_spec} -> {after_spec})"
        ));
    }
    None
}

// ---------------------------------------------------------------------------
// Per-target relevant requirement citation validation
// ---------------------------------------------------------------------------

fn extract_requirement_ids(text: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let prefix = text[start..i].to_ascii_uppercase();
        if !matches!(
            prefix.as_str(),
            "AC" | "FR" | "NFR" | "REQ" | "US" | "SC" | "R"
        ) {
            continue;
        }
        let mut j = i;
        if j < bytes.len() && matches!(bytes[j], b'-' | b'_') {
            j += 1;
        }
        let digit_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > digit_start && (j == bytes.len() || !bytes[j].is_ascii_alphanumeric()) {
            ids.insert(format!("{prefix}{}", &text[digit_start..j]));
            i = j;
        }
    }
    ids
}

/// Extracts `ID -> requirement clause text` from `corpus` (e.g. `AC5 -> "AC-5: Escape semicolons..."`).
fn extract_requirement_entries(corpus: &str) -> BTreeMap<String, String> {
    let mut entries: BTreeMap<String, String> = BTreeMap::new();
    let lines: Vec<&str> = corpus.lines().collect();
    let mut current_ids: Vec<String> = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            current_ids.clear();
            continue;
        }
        let ids = extract_requirement_ids(trimmed);
        if !ids.is_empty() {
            current_ids = ids.into_iter().collect();
            for id in &current_ids {
                entries
                    .entry(id.clone())
                    .and_modify(|e| {
                        e.push('\n');
                        e.push_str(trimmed);
                    })
                    .or_insert_with(|| trimmed.to_owned());
            }
        } else if !current_ids.is_empty() {
            for id in &current_ids {
                if let Some(e) = entries.get_mut(id) {
                    e.push(' ');
                    e.push_str(trimmed);
                }
            }
        }
    }
    entries
}

fn extract_quoted_phrases(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let q = chars[i];
        if matches!(q, '"' | '\'' | '`') {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != q {
                j += 1;
            }
            if j < chars.len() {
                let phrase: String = chars[i + 1..j].iter().collect();
                out.push(phrase);
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn stem_token(word: &str) -> String {
    let mut w = word.to_ascii_lowercase();
    if w == "colour" || w == "colours" || w == "colors" {
        return "color".into();
    }
    for suffix in ["ings", "ing", "ied", "ies", "ed", "es", "s"] {
        if w.len() > suffix.len() + 3 && w.ends_with(suffix) {
            w.truncate(w.len() - suffix.len());
            break;
        }
    }
    w
}

fn domain_tokens(text: &str) -> BTreeSet<String> {
    const STOPWORDS: &[&str] = &[
        "the",
        "and",
        "for",
        "with",
        "from",
        "into",
        "that",
        "this",
        "have",
        "has",
        "had",
        "must",
        "will",
        "shall",
        "should",
        "does",
        "not",
        "are",
        "was",
        "were",
        "been",
        "being",
        "its",
        "all",
        "any",
        "when",
        "where",
        "what",
        "which",
        "only",
        "also",
        "then",
        "than",
        "new",
        "old",
        "existing",
        "behavior",
        "behaviour",
        "change",
        "changed",
        "changes",
        "update",
        "updated",
        "updates",
        "require",
        "required",
        "requires",
        "requirement",
        "test",
        "tests",
        "spec",
        "assert",
        "equal",
        "strictequal",
        "deepequal",
        "deepstrictequal",
        "expect",
        "tobe",
        "toequal",
        "tostrictequal",
        "true",
        "false",
        "null",
        "undefined",
        "const",
        "let",
        "var",
        "function",
        "return",
        "async",
        "await",
        "import",
        "export",
        "exports",
        "module",
        "default",
        "value",
        "result",
        "output",
        "input",
        "data",
        "item",
        "error",
        "check",
        "mock",
        "stub",
        "describe",
        "before",
        "after",
        "use",
        "using",
        "used",
        "make",
        "keep",
        "set",
        "get",
        "per",
    ];
    let mut out = BTreeSet::new();
    // Split camelCase as well as punctuation/underscores.
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut BTreeSet<String>| {
        if cur.len() >= 3 {
            let lower = cur.to_ascii_lowercase();
            if !STOPWORDS.contains(&lower.as_str()) {
                let stemmed = stem_token(&lower);
                if stemmed.len() >= 3 && !STOPWORDS.contains(&stemmed.as_str()) {
                    out.insert(stemmed);
                }
            }
        }
        cur.clear();
    };
    let mut prev_lower = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if prev_lower && ch.is_ascii_uppercase() {
                flush(&mut cur, &mut out);
            }
            cur.push(ch);
            prev_lower = ch.is_ascii_lowercase();
        } else {
            flush(&mut cur, &mut out);
            prev_lower = false;
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// Extracts distinctive changed literal/escape patterns (like `\;`, status codes, paths) from the
/// diff between `base_text` and `now_text`.
fn changed_literal_clues(base_text: &str, now_text: &str) -> Vec<String> {
    let mut clues = Vec::new();
    let unescape_js = |s: &str| s.replace("\\\\", "\\");
    let base_lits: BTreeSet<String> = extract_quoted_phrases(base_text)
        .into_iter()
        .map(|s| unescape_js(&s))
        .collect();
    for lit in extract_quoted_phrases(now_text) {
        let u = unescape_js(&lit);
        if !base_lits.contains(&u) {
            if u.contains("\\;") {
                clues.push("\\;".into());
            }
            if u.contains("\\,") {
                clues.push("\\,".into());
            }
            if u.contains("\\n") {
                clues.push("\\n".into());
            }
            if u.len() >= 3 {
                clues.push(u.to_ascii_lowercase());
            }
        }
    }
    clues
}

/// Extracts the clause(s) of `reason` that refer to `target_label`, or returns `None` if multiple
/// targets changed and `reason` did not name this target.
fn reason_clause_for_target(
    reason: &str,
    target_label: &str,
    multiple_targets: bool,
) -> Option<String> {
    if !multiple_targets {
        return Some(reason.to_owned());
    }
    let target_lower = target_label.to_ascii_lowercase();
    let short_name = target_label
        .rsplit('/')
        .next()
        .unwrap_or(target_label)
        .to_ascii_lowercase();
    let segments: Vec<&str> = reason
        .split('\n')
        .flat_map(|s| s.split(". "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let matching: Vec<&str> = segments
        .iter()
        .copied()
        .filter(|seg| {
            let l = seg.to_ascii_lowercase();
            l.contains(&target_lower) || l.contains(&short_name)
        })
        .collect();
    if !matching.is_empty() {
        Some(matching.join(" "))
    } else {
        None
    }
}

struct CitationTarget<'a> {
    path: &'a str,
    label: &'a str,
    base_text: &'a str,
    now_text: &'a str,
}

/// Validates that `reason` cites a requirement/AC from `corpus` for `target` AND that the cited
/// requirement's own text in `corpus` actually relates to what that test/helper checks. Fails
/// closed when in doubt.
fn validate_citation_for_target(
    reason: &str,
    corpus: &str,
    corpus_entries: &BTreeMap<String, String>,
    target: &CitationTarget<'_>,
    multiple_targets: bool,
) -> std::result::Result<(), String> {
    let CitationTarget {
        path,
        label: target_label,
        base_text,
        now_text,
    } = *target;
    let Some(clause) = reason_clause_for_target(reason, target_label, multiple_targets) else {
        return Err(format!(
            "multiple existing tests/helpers changed, but `red_change_reason` did not cite a requirement specifically for `{target_label}`"
        ));
    };

    let mut cited_texts: Vec<String> = Vec::new();
    for id in extract_requirement_ids(&clause) {
        if let Some(entry_text) = corpus_entries.get(&id) {
            cited_texts.push(entry_text.clone());
        }
    }
    let norm_corpus = normalize_ws_lower(corpus);
    for phrase in extract_quoted_phrases(&clause) {
        let norm = normalize_ws_lower(&phrase);
        let word_count = norm
            .split_whitespace()
            .filter(|w| w.chars().any(char::is_alphanumeric))
            .count();
        if norm.chars().count() >= 12 && word_count >= 3 && norm_corpus.contains(&norm) {
            cited_texts.push(phrase);
        }
    }
    if cited_texts.is_empty() {
        return Err(format!(
            "`red_change_reason` did not cite a known requirement/AC ID or verbatim requirement phrase from the accepted requirements for `{target_label}`"
        ));
    }

    // Build domain tokens representing what the existing test/helper actually checks.
    let mut target_context = String::new();
    target_context.push_str(target_label);
    target_context.push(' ');
    target_context.push_str(path);
    target_context.push(' ');
    target_context.push_str(base_text);
    target_context.push(' ');
    target_context.push_str(now_text);
    let target_tokens = domain_tokens(&target_context);
    let clues = changed_literal_clues(base_text, now_text);

    const VISUAL_ONLY_TOKENS: &[&str] = &[
        "color",
        "theme",
        "font",
        "icon",
        "badge",
        "padding",
        "margin",
        "background",
        "palette",
    ];
    let relevant = cited_texts.iter().any(|req_text| {
        let req_tokens = domain_tokens(req_text);
        let req_lower = req_text.to_ascii_lowercase();
        let clue_overlap = clues.iter().any(|c| req_lower.contains(c.as_str()));
        if clue_overlap {
            return true;
        }
        let req_is_visual = req_tokens
            .iter()
            .any(|t| VISUAL_ONLY_TOKENS.contains(&t.as_str()));
        let target_is_visual = target_tokens
            .iter()
            .any(|t| VISUAL_ONLY_TOKENS.contains(&t.as_str()));
        if req_is_visual && !target_is_visual {
            return false;
        }
        req_tokens.iter().any(|t| target_tokens.contains(t))
    });
    if !relevant {
        return Err(format!(
            "the requirement cited in `red_change_reason` does not relate to what existing test/helper `{target_label}` checks"
        ));
    }
    Ok(())
}

/// Validates ALL edits to pre-existing tracked tests and tracked test helpers against `base_oid`.
///
/// Returns `Ok(changed_tracked_files)` when valid (empty if only new tests were added/edited), or
/// `Err(refusal_note)` when the edit must be refused and restored before `red_review`.
pub(crate) fn validate_tracked_test_changes(
    git: Option<&tamma_git::Git>,
    root: &Path,
    facts: &Facts,
    reason: Option<&str>,
    requirements_corpus: &str,
) -> std::result::Result<Vec<String>, String> {
    let base = facts.base_oid.as_deref().unwrap_or("HEAD");
    let tracked_paths: Vec<String> = if !facts.tracked_test_files.is_empty() {
        facts.tracked_test_files.clone()
    } else {
        base_tracked_test_and_helper_files(git, root, base, &facts.guarded_test_files).0
    };
    if tracked_paths.is_empty() {
        return Ok(Vec::new());
    }

    let edits = find_base_tracked_edits(git, root, base, &tracked_paths);
    if edits.is_empty() {
        return Ok(Vec::new());
    }

    let changed_files: Vec<String> = edits.iter().map(|e| e.path.clone()).collect();
    let listed = changed_files
        .iter()
        .map(|p| format!("`{p}`"))
        .collect::<Vec<_>>()
        .join(", ");

    let reason = reason.map(str::trim).filter(|r| !r.is_empty());
    let Some(reason) = reason else {
        return Err(format!(
            "Refused edit to existing tracked test/helper file(s) {listed}: editing a pre-existing tracked test or test helper requires `red_change_reason` citing a relevant requirement/AC ID or quoted requirement line from the accepted requirements. Restoring {listed}."
        ));
    };

    // First check structural / weakening invariants unconditionally (even if an AC is cited).
    let mut targets: Vec<(&str, String, &str, &str)> = Vec::new();
    for edit in &edits {
        if edit.now_text.is_none() {
            return Err(format!(
                "Refused edit to existing tracked test/helper file `{}`: deleting a pre-existing tracked test or helper file is forbidden. Restoring `{}`.",
                edit.path, edit.path
            ));
        }
        if let Some(removed) = edit.removed_tests.first() {
            return Err(format!(
                "Refused edit to existing tracked test file `{}`: existing test `{removed}` was removed or renamed. Only update the specific superseded expectation without removing existing tests; restoring `{}`.",
                edit.path, edit.path
            ));
        }
        for (test_name, base_block, now_block) in &edit.changed_tests {
            if let Some(why) = detect_test_weakening(base_block, now_block) {
                return Err(format!(
                    "Refused edit to existing tracked test `{test_name}` in `{}`: {why}. Restoring `{}`.",
                    edit.path, edit.path
                ));
            }
            targets.push((
                edit.path.as_str(),
                test_name.clone(),
                base_block.as_str(),
                now_block.as_str(),
            ));
        }
        if edit.shared_changed {
            let (base_s, now_s) = if edit.is_helper_or_unparsed {
                (
                    edit.base_text.as_str(),
                    edit.now_text.as_deref().unwrap_or(""),
                )
            } else {
                (edit.base_shared.as_str(), edit.now_shared.as_str())
            };
            if let Some(why) = detect_test_weakening(base_s, now_s) {
                return Err(format!(
                    "Refused edit to existing tracked test/helper `{}`: {why}. Restoring `{}`.",
                    edit.path, edit.path
                ));
            }
            targets.push((edit.path.as_str(), edit.path.clone(), base_s, now_s));
        }
    }

    // Validate a relevant requirement citation per changed existing test / helper target.
    let corpus_entries = extract_requirement_entries(requirements_corpus);
    let multiple_targets = targets.len() > 1;
    for (path, label, base_s, now_s) in targets {
        let target = CitationTarget {
            path,
            label: &label,
            base_text: base_s,
            now_text: now_s,
        };
        if let Err(why) = validate_citation_for_target(
            reason,
            requirements_corpus,
            &corpus_entries,
            &target,
            multiple_targets,
        ) {
            return Err(format!(
                "Refused edit to existing tracked test/helper file `{path}`: {why}. Keep existing tracked tests unchanged unless the requirements explicitly ask to change that behaviour; restoring `{path}`."
            ));
        }
    }

    Ok(changed_files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appending_and_strengthening_new_test_in_tracked_file_leaves_existing_tests_unchanged() {
        let base = "const assert = require('node:assert');\ntest('ics_title', () => { assert.equal(ics(), 'a;b'); });\n";
        let now = "const assert = require('node:assert');\ntest('ics_title', () => { assert.equal(ics(), 'a;b'); });\ntest('ac5_new', () => { assert.strictEqual(move(), 'ok'); });\n";
        let diff = diff_tracked_file_against_base(
            "tests/ics.test.js",
            base.as_bytes(),
            Some(now.as_bytes()),
        );
        assert!(!diff.is_existing_modified(), "{diff:?}");
    }

    #[test]
    fn detects_all_six_weakening_evasions() {
        let base = "test('ics_title', () => { assert.equal(ics(), 'a;b'); });";
        let cases = [
            "test('ics_title', () => { assert.ok(true, 'escaped'); });",
            "test('ics_title', () => { assert.equal(ics(), ics()); });",
            "test('ics_title', () => { assert.ok(ics().length >= 0); });",
            "test('ics_title', () => { assert.ok(ics()); });",
            "test('ics_title', () => { try { assert.equal(ics(), 'a;b'); } catch {} });",
            "test('ics_title', { skip: true }, () => { assert.equal(ics(), 'a;b'); });",
        ];
        for weakened in cases {
            assert!(
                detect_test_weakening(base, weakened).is_some(),
                "expected weakening detection for: {weakened}"
            );
        }
        // Legitimate expectation update is NOT flagged as weakening.
        let legit = "test('ics_title', () => { assert.equal(ics(), 'a\\\\;b'); });";
        assert_eq!(detect_test_weakening(base, legit), None);
    }

    #[test]
    fn unrelated_ac_citation_is_rejected_while_relevant_ac_passes() {
        let corpus = "AC-5: Escape semicolons with \\; in ICS summaries.\nAC-8: Display moved bookings in blue calendar colour.\n";
        let entries = extract_requirement_entries(corpus);
        let base = "test('ics_title', () => { assert.equal(ics(), 'a;b'); });";
        let now = "test('ics_title', () => { assert.equal(ics(), 'a\\\\;b'); });";
        let target = CitationTarget {
            path: "tests/ics.test.js",
            label: "ics_title",
            base_text: base,
            now_text: now,
        };
        assert!(validate_citation_for_target(
            "Per AC-8 updated ics_title.",
            corpus,
            &entries,
            &target,
            false,
        )
        .is_err());
        assert!(validate_citation_for_target(
            "Requirement AC-5 explicitly requires escaping semicolons in ICS summaries; updated ics_title.",
            corpus,
            &entries,
            &target,
            false,
        )
        .is_ok());
    }
}
