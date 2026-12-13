//! Runtime evidence that an asked exact string is produced exactly: the done gate
//! `exact_strings` reads only this, never the test code.
//!
//! Each string the person asked the program to show or produce ([`crate::asked::exact_to_show`])
//! is looked for, byte for byte, in the lines the change added to files outside test paths,
//! prose documents left out (a README or SPEC example is not what the program shows). In
//! the completion check's own checkout of the checked commit (never the run's worktree), the
//! confirmed test command then runs once per point of that literal, each run with one point
//! changed: its first character, its last character, and one inner space or symbol. The
//! string is shown exact only when every one of those runs fails where the unchanged commit
//! passed: some test notices each change. A literal written more than once is tried at the
//! next place only when the first did not prove it, up to [`MAX_OCCURRENCES`] places.
//!
//! A string the program builds at run time has no literal in its code (a comment that names
//! it is not one): formula text a delete rewrites ("=SUM(A1:A4)"), a total it formats. Then
//! the literal in the lines the change added to its tests is changed instead, the same way:
//! every change failing a test that passed shows a test compares what the program produced
//! with the string, character for character. Only an expected value counts
//! ([`crate::expected_literal::expected_places`]): a string literal in the expected position
//! of an assertion, with neither its actual side nor anything else in the same test or
//! outside every test writing it (an input the test feeds in, an `expected` constant, a stub
//! that returns it), in a test file outside fixture, mock, data and helper directories. A
//! comment never holds it, in the code or the tests. Code that holds the literal is always
//! what is changed: a string
//! written in the code is never proven through its tests.
//!
//! The runs are made once. A later check (the landed commit) reuses a string's verdict only
//! when the whole change has the same diff and the test command is the same: a repair that
//! edits any file runs the string again.
//!
//! The runs change only regular files of the checkout: a path with anything but plain names,
//! a symlink, or a file that resolves outside the checkout is never read or written.

use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::devruns::trusted;
use crate::ports::CommandOutcome;

/// The most places of one literal that are tried.
pub(crate) const MAX_OCCURRENCES: usize = 3;
/// The most failing tests' names one mutation run's event carries.
pub(crate) const MAX_NAMES: usize = 20;

/// The point of a literal one run changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Point {
    First,
    Last,
    Inner,
}

impl Point {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Last => "last",
            Self::Inner => "inner",
        }
    }
}

/// What the runs showed about one string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    /// Every change of the literal, at one of its places, made a passing test fail.
    Proven,
    /// Some change left every test passing, at each place tried.
    NotProven,
    /// Neither the added code outside test paths nor the change's added test lines hold the
    /// literal as written.
    NotFound,
    /// Added test lines assert the literal as an expected value, but the same test or its
    /// enclosing file setup also holds the literal as input/data, so mutating it could not
    /// prove the program produced it.
    InputAlsoHolds,
    /// The tests did not pass on the unchanged commit, so no change can show anything.
    BaselineFailed,
}

/// One run with one point of the literal changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MutationRun {
    pub path: String,
    /// Which place of the literal, from 1.
    pub occurrence: usize,
    pub point: Point,
    /// The tests that failed with the change (none: no test noticed it), project-relative
    /// and redacted ([`test_name`]).
    pub failed: Vec<String>,
    /// The run failed where the unchanged commit passed.
    pub caught: bool,
    pub duration_ms: u64,
}

/// What the runs showed about one asked string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Proof {
    pub exact: String,
    /// Where the string comes from (`ASK-3`, `AC-2`).
    pub origin: String,
    pub verdict: Verdict,
    /// How many places of the literal the added code holds.
    pub occurrences: usize,
    /// More places than [`MAX_OCCURRENCES`]: the rest were not tried.
    pub cap_hit: bool,
    pub runs: Vec<MutationRun>,
    /// The SHA-256 of the test command and the whole diff of the change: the verdict holds
    /// while these are the same ([`change_key`]).
    #[serde(default)]
    pub change: String,
    /// Taken from an earlier check of the same change: no run was made for it.
    #[serde(default)]
    pub reused: bool,
    /// The places tried are in the change's added test lines: the code builds the string at
    /// run time, so no literal of it is in the code.
    #[serde(default)]
    pub in_tests: bool,
}

/// What the unchanged commit's run of the test command showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Baseline {
    pub passed: bool,
    /// Its runner's summary was read: the run's test counts are known.
    pub counted: bool,
}

/// The commit a check proves its strings on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checked<'a> {
    /// `git diff -U0` of the change.
    pub diff: &'a str,
    /// The confirmed test command.
    pub test: &'a [String],
    /// The completion check's own checkout of the commit.
    pub dir: &'a Path,
    pub baseline: Baseline,
}

/// The key an earlier verdict is reused by: the SHA-256 of the test command and the whole
/// diff of the change.
fn change_key(test: &[String], diff: &str) -> String {
    let mut h = Sha256::new();
    for arg in test {
        h.update(arg.as_bytes());
        h.update([0]);
    }
    h.update([0xff]);
    h.update(diff.as_bytes());
    hex::encode(h.finalize())
}

/// Prove the requested strings in order, reusing prior verdicts for the same change.
/// Each batch contains independent mutations. Only a failed attempt at one occurrence
/// can schedule the next occurrence of that string.
pub(crate) fn prove(
    given: &[(String, String)],
    checked: &Checked<'_>,
    prior: &[Proof],
    mut run: impl FnMut(&[Mutation<'_>]) -> Result<Vec<MutationRun>, String>,
) -> Result<Vec<Proof>, String> {
    let Checked {
        diff,
        test,
        dir,
        baseline,
    } = *checked;
    let added = added_lines(diff);
    let (code, tests): (Vec<_>, Vec<_>) = added.into_iter().partition(|a| !a.test);
    let change = change_key(test, diff);
    let mut out = Vec::new();
    let mut pending = Vec::new();
    for (exact, origin) in given {
        let in_code = places(dir, &code, exact);
        let in_tests = in_code.is_empty();
        let places = if in_tests {
            places(dir, &tests, exact)
        } else {
            in_code
        };
        let mut proof = Proof {
            exact: exact.clone(),
            origin: origin.clone(),
            verdict: Verdict::NotFound,
            occurrences: places.len(),
            cap_hit: places.len() > MAX_OCCURRENCES,
            runs: Vec::new(),
            change: change.clone(),
            reused: false,
            in_tests: in_tests && !places.is_empty(),
        };
        if places.is_empty() {
            if in_tests {
                let tainted = tainted_input_places(dir, &tests, exact);
                if !tainted.is_empty() {
                    proof.verdict = Verdict::InputAlsoHolds;
                    proof.occurrences = tainted.len();
                    proof.cap_hit = tainted.len() > MAX_OCCURRENCES;
                    proof.in_tests = true;
                }
            }
            out.push(proof);
            continue;
        }
        if !baseline.passed {
            proof.verdict = Verdict::BaselineFailed;
            out.push(proof);
            continue;
        }
        // Proven or not before, on the same change and test command: the same runs would
        // show the same.
        if let Some(earlier) = prior.iter().find(|p| {
            p.exact == proof.exact
                && p.origin == proof.origin
                && matches!(p.verdict, Verdict::Proven | Verdict::NotProven)
                && p.occurrences == proof.occurrences
                && p.change == proof.change
                && p.in_tests == proof.in_tests
        }) {
            out.push(Proof {
                reused: true,
                ..earlier.clone()
            });
            continue;
        }
        proof.verdict = Verdict::NotProven;
        let pts = points(exact);
        if !pts.is_empty() {
            pending.push((out.len(), places, pts));
        }
        out.push(proof);
    }

    for n in 0..MAX_OCCURRENCES {
        pending.retain(|(i, places, _)| out[*i].verdict != Verdict::Proven && n < places.len());
        if pending.is_empty() {
            break;
        }
        let mut mutations = Vec::new();
        for (i, places, pts) in &pending {
            let (path, offset) = &places[n];
            for &(point, at, c) in pts {
                mutations.push(Mutation {
                    path,
                    occurrence: n + 1,
                    point,
                    offset: *offset,
                    exact: &given[*i].0,
                    at,
                    c,
                    baseline,
                });
            }
        }
        // The runner returns one result per mutation in request order, regardless of
        // finish order. Keep the same grouping for evidence and event emission.
        let mut runs = run(&mutations)?.into_iter();
        if runs.len() != mutations.len() {
            return Err("Could not account for every exact string mutation.".into());
        }
        for (i, _, pts) in &pending {
            let proof = &mut out[*i];
            let start = proof.runs.len();
            proof.runs.extend(runs.by_ref().take(pts.len()));
            if proof.runs[start..].iter().all(|r| r.caught) {
                proof.verdict = Verdict::Proven;
            }
        }
    }
    Ok(out)
}

/// One independent change, with offsets measured on the unchanged checkout.
pub(crate) struct Mutation<'a> {
    path: &'a str,
    occurrence: usize,
    point: Point,
    offset: usize,
    exact: &'a str,
    at: usize,
    c: char,
    baseline: Baseline,
}

impl Mutation<'_> {
    pub(crate) fn run(
        &self,
        dir: &Path,
        run: impl FnOnce() -> CommandOutcome,
        restored: impl FnOnce() -> Result<(), String>,
    ) -> Result<MutationRun, String> {
        let path = self.path;
        // Checked again before each write: a test run may have replaced the file.
        let file = || {
            checkout_file(dir, path)
                .ok_or_else(|| format!("{path} is not a regular file of the checkout."))
        };
        let original = std::fs::read_to_string(file()?)
            .map_err(|_| format!("Could not read {path} to check an asked string."))?;
        if !original
            .get(self.offset..)
            .is_some_and(|s| s.starts_with(self.exact))
        {
            return Err(format!("{path} changed before checking an asked string."));
        }
        let mutated = mutate(&original, self.offset + self.at, self.c);
        std::fs::write(file()?, mutated)
            .map_err(|_| format!("Could not change {path} to check an asked string."))?;
        let started = Instant::now();
        let outcome = run();
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        std::fs::write(file()?, original)
            .map_err(|_| format!("Could not restore {path} after checking an asked string."))?;
        restored()?;
        Ok(MutationRun {
            path: path.to_owned(),
            occurrence: self.occurrence,
            point: self.point,
            failed: trusted::failing_tests(&outcome)
                .into_iter()
                .map(|name| test_name(dir, &name))
                .collect(),
            caught: caught(&outcome, self.baseline),
            duration_ms,
        })
    }
}

/// A failing test's name as recorded: relative to the checkout `dir` it ran in, with secrets
/// and local paths redacted, and bounded.
pub(crate) fn test_name(dir: &Path, name: &str) -> String {
    let root = dir.to_string_lossy();
    let relative = name
        .replace(&format!("{root}/"), "")
        .replace(&format!("{root}\\"), "");
    tamma_core::redact::sanitize_history_text(&relative, 200)
}

/// Output that shows the tests did not build, load or get collected, beyond
/// [`trusted::compile_error`]: bundler transforms, Python parse errors, pytest collection and
/// Jest suites that failed to run, shell and parser syntax errors.
const BROKEN_RUN: &[&str] = &[
    "Transform failed",
    "ParseError",
    "IndentationError",
    "TabError",
    "ERROR collecting",
    "Test suite failed to run",
    "syntax error:",
    "syntax error,",
    "syntax error near",
    "syntax error at",
    "syntax error in",
    "Syntax error:",
];

/// Whether a run with a changed literal shows a test noticed it: the test command exited on
/// its own with a failure, not timed out or killed, and not broken in its build, parsing or
/// collection. When the unchanged commit's runner summary was read (`baseline.counted`), a
/// test must have failed by count or by name: a non-zero exit with no failed test is not one.
///
/// Build, parse and collection markers are read only in ANSI-stripped lines that do not
/// report a passing test ([`trusted::without_passes`]) and as whole words at their start
/// ([`trusted::contains_marker`]), so neither a passing test's name nor a program's own
/// error class (`FormulaSyntaxError`, `FormulaParseError`) looks like a broken build.
fn caught(outcome: &CommandOutcome, baseline: Baseline) -> bool {
    if outcome.passed() || outcome.timed_out || outcome.exit_code.is_none() {
        return false;
    }
    let text = trusted::without_passes(outcome.full_text());
    if trusted::has_compile_error(&text)
        || BROKEN_RUN
            .iter()
            .any(|s| trusted::contains_marker(&text, s))
    {
        return false;
    }
    if !baseline.counted {
        return true;
    }
    let counts = trusted::parse_counts(outcome);
    counts.failed.is_some_and(|f| f > 0) || !trusted::failing_tests(outcome).is_empty()
}

/// The file at `path` in the checkout `dir`, when it is a regular file inside it: a path of
/// plain names only (no `..`, root or prefix), not a symlink, and inside `dir` once resolved.
fn checkout_file(dir: &Path, path: &str) -> Option<PathBuf> {
    let rel = Path::new(path);
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    let file = dir.join(rel);
    let meta = std::fs::symlink_metadata(&file).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let root = dir.canonicalize().ok()?;
    file.canonicalize().ok()?.starts_with(root).then_some(file)
}

/// The points of `exact` to change, each with the byte index and the character there: the
/// first, the last, and an inner one: the first inner space (the one a test that collapses
/// or strips spaces cannot notice), else the first inner symbol, else the middle character,
/// for a string of three or more.
fn points(exact: &str) -> Vec<(Point, usize, char)> {
    let chars: Vec<(usize, char)> = exact.char_indices().collect();
    let n = chars.len();
    let at = |i: usize| chars[i];
    let mut out = match n {
        0 => return Vec::new(),
        1 => return vec![(Point::First, at(0).0, at(0).1)],
        _ => vec![
            (Point::First, at(0).0, at(0).1),
            (Point::Last, at(n - 1).0, at(n - 1).1),
        ],
    };
    let inner_where = |f: fn(char) -> bool| (1..n.saturating_sub(1)).find(|&i| f(chars[i].1));
    let inner = inner_where(char::is_whitespace)
        .or_else(|| inner_where(|c| !c.is_alphanumeric()))
        .or_else(|| (n >= 3).then_some(n / 2));
    if let Some(i) = inner {
        out.push((Point::Inner, at(i).0, at(i).1));
    }
    out
}

/// `text` with the character `c` at byte `start` changed to another letter.
fn mutate(text: &str, start: usize, c: char) -> String {
    let other = if c == 'Z' { 'Y' } else { 'Z' };
    format!("{}{other}{}", &text[..start], &text[start + c.len_utf8()..])
}

/// Each place (path, byte offset in the file) where an added line of one of the `added`
/// files holds `exact` as written. Only regular files inside the checkout are read
/// ([`checkout_file`]). A test line that holds it more than once is skipped: changing one of
/// two copies an assertion compares with each other fails it whatever the program shows.
fn places(dir: &Path, added: &[Added], exact: &str) -> Vec<(String, usize)> {
    use crate::expected_literal::{code_places, expected_places, is_whole_literal, Lang};
    let mut out: Vec<(bool, String, usize)> = Vec::new();
    for Added { path, lines, test } in added {
        if *test && is_test_data_or_helper(path) {
            continue;
        }
        let Some(text) = checkout_file(dir, path).and_then(|f| std::fs::read_to_string(f).ok())
        else {
            continue;
        };
        let lang = Lang::of(path);
        let offsets = if *test {
            expected_places(&text, lang, exact)
        } else {
            code_places(&text, lang, exact)
        };
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        out.extend(
            offsets
                .into_iter()
                .filter(|&at| lines.contains(&(line_starts.partition_point(|&s| s <= at) - 1)))
                .map(|at| {
                    // The whole literal or markup text, across all files, is tried first.
                    let whole = is_whole_literal(&text, at, exact.len());
                    (!whole, path.clone(), at)
                }),
        );
    }
    // Stable: file order holds within each kind.
    out.sort_by_key(|(rest, _, _)| *rest);
    out.into_iter().map(|(_, path, at)| (path, at)).collect()
}

/// Added test lines that assert `exact` as an expected value, but were excluded from
/// [`places`] solely because the same test or its enclosing file also holds `exact` as
/// setup/input (never direct tautologies).
fn tainted_input_places(dir: &Path, added: &[Added], exact: &str) -> Vec<(String, usize)> {
    use crate::expected_literal::{expected_places_classified, Lang};
    let mut out = Vec::new();
    for Added { path, lines, test } in added {
        if !*test || is_test_data_or_helper(path) {
            continue;
        }
        let Some(text) = checkout_file(dir, path).and_then(|f| std::fs::read_to_string(f).ok())
        else {
            continue;
        };
        let lang = Lang::of(path);
        let offsets = expected_places_classified(&text, lang, exact).tainted_by_input;
        if offsets.is_empty() {
            continue;
        }
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        out.extend(
            offsets
                .into_iter()
                .filter(|&at| lines.contains(&(line_starts.partition_point(|&s| s <= at) - 1)))
                .map(|at| (path.clone(), at)),
        );
    }
    out
}

/// Whether a test path is a fixture, mock, test data or a helper rather than a test: a
/// literal there is something a test feeds in or builds with, not what it expects.
fn is_test_data_or_helper(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let parts: Vec<&str> = p.split('/').collect();
    let dirs = &parts[..parts.len().saturating_sub(1)];
    let file = parts.last().copied().unwrap_or_default();
    let data_dir = dirs.iter().any(|d| {
        let bare = d.trim_matches('_').replace(['_', '-'], "");
        matches!(
            bare.as_str(),
            "fixtures"
                | "fixture"
                | "testdata"
                | "mocks"
                | "mock"
                | "snapshots"
                | "helpers"
                | "helper"
                | "utils"
                | "util"
                | "support"
                | "data"
                | "stubs"
                | "fakes"
                | "testutils"
                | "testhelpers"
                | "testsupport"
        ) || (bare.starts_with("test")
            && [
                "util", "helper", "support", "data", "fixture", "mock", "stub", "fake",
            ]
            .iter()
            .any(|w| bare.contains(w)))
    });
    const DATA: &[&str] = &[
        ".json", ".jsonc", ".json5", ".csv", ".tsv", ".txt", ".yaml", ".yml", ".toml", ".xml",
        ".html", ".htm", ".snap", ".ini", ".env", ".log", ".dat", ".sql", ".svg",
    ];
    let helper_file = ["helper", "util", "fixture", "mock", "stub", "fake", "setup"]
        .iter()
        .any(|w| file.contains(w));
    data_dir || helper_file || DATA.iter().any(|ext| p.ends_with(ext))
}

/// A file the change adds lines to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Added {
    path: String,
    /// The indexes (from 0) of its added lines in the checked file.
    lines: Vec<usize>,
    /// It is a test path ([`trusted::is_test_path`]).
    test: bool,
}

/// Whether `path` is a prose document: what it says is not what the program shows, and a
/// test that reads it proves nothing about the program.
fn is_prose(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".md", ".markdown", ".rst", ".adoc", ".asciidoc"]
        .iter()
        .any(|ext| p.ends_with(ext))
}

/// The files `diff` adds lines to, prose documents left out ([`is_prose`]): each path with
/// the indexes (from 0) of its added lines in the checked file, read from the hunk headers
/// (`@@ -3,0 +4,2 @@`), and whether it is a test path. A symlink (mode `120000`) is not a file
/// the runs change.
fn added_lines(diff: &str) -> Vec<Added> {
    let mut files: Vec<Added> = Vec::new();
    let mut header = true;
    let mut link = false;
    let mut next = 0usize;
    for l in diff.lines() {
        if l.starts_with("diff --git") {
            header = true;
            link = false;
            files.push(Added {
                path: String::new(),
                lines: Vec::new(),
                test: false,
            });
        } else if let Some(hunk) = l.strip_prefix("@@ ") {
            header = false;
            next = hunk
                .split_whitespace()
                .find_map(|t| t.strip_prefix('+'))
                .and_then(|t| t.split(',').next())
                .and_then(|n| n.parse::<usize>().ok())
                .map_or(0, |n| n.saturating_sub(1));
        } else if header {
            link |= l == "new file mode 120000"
                || l == "new mode 120000"
                || (l.starts_with("index ") && l.ends_with(" 120000"));
            if let (Some(path), Some(file)) = (l.strip_prefix("+++ "), files.last_mut()) {
                let path = path.trim();
                let path = path.strip_prefix("b/").unwrap_or(path);
                if !link && path != "/dev/null" && !is_prose(path) {
                    file.path = path.to_owned();
                    file.test = trusted::is_test_path(path);
                }
            }
        } else if l.starts_with('+') {
            if let Some(file) = files.last_mut() {
                file.lines.push(next);
            }
            next += 1;
        } else if l.starts_with(' ') {
            next += 1;
        }
    }
    files.retain(|f| !f.path.is_empty() && !f.lines.is_empty());
    files
}

#[cfg(test)]
fn prove_in_place(
    given: &[(String, String)],
    checked: &Checked<'_>,
    prior: &[Proof],
    run: &mut dyn FnMut() -> CommandOutcome,
    restored: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<Proof>, String> {
    prove(given, checked, prior, |mutations| {
        mutations
            .iter()
            .map(|m| m.run(checked.dir, &mut *run, restored))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: &str = "€50.00 → $54.25";

    fn given() -> Vec<(String, String)> {
        vec![(ROW.to_owned(), "ASK-1".to_owned())]
    }

    const PASSED: Baseline = Baseline {
        passed: true,
        counted: true,
    };

    fn test_cmd() -> Vec<String> {
        vec!["npm".to_owned(), "test".to_owned()]
    }

    /// Proves `given` on the checkout `dir` of `diff`, with the test command `npm test`.
    fn prove_in(
        given: &[(String, String)],
        diff: &str,
        dir: &Path,
        baseline: Baseline,
        prior: &[Proof],
        run: &mut dyn FnMut() -> CommandOutcome,
    ) -> Result<Vec<Proof>, String> {
        let test = test_cmd();
        let checked = Checked {
            diff,
            test: &test,
            dir,
            baseline,
        };
        prove_in_place(given, &checked, prior, run, &|| Ok(()))
    }

    fn outcome(pass: bool, failing: &str) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(i32::from(!pass)),
            timed_out: false,
            output_tail: if pass {
                "test result: ok. 1 passed; 0 failed".into()
            } else {
                format!("test {failing} ... FAILED\ntest result: FAILED. 0 passed; 1 failed")
            },
            full_output: None,
            report: None,
        }
    }

    /// A checkout with `src/row.js` as `code` and the diff that added its lines.
    fn checkout(code: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/row.js"), code).unwrap();
        let n = code.lines().count();
        let added: String = code.lines().map(|l| format!("+{l}\n")).collect();
        let diff = format!(
            "diff --git a/src/row.js b/src/row.js\n--- /dev/null\n+++ b/src/row.js\n@@ -0,0 +1,{n} @@\n{added}"
        );
        (dir, diff)
    }

    /// Proves the row in `code`, with a test suite that passes when `passes` says so of the
    /// code as it is at each run.
    fn prove_with(code: &str, passes: impl Fn(&str) -> bool) -> Proof {
        let (dir, diff) = checkout(code);
        let path = dir.path().join("src/row.js");
        let baseline = passes(&std::fs::read_to_string(&path).unwrap());
        let mut run = || {
            let now = std::fs::read_to_string(&path).unwrap();
            outcome(passes(&now), "row::shows_the_row")
        };
        let restored = || -> Result<(), String> {
            (std::fs::read_to_string(&path).unwrap() == code)
                .then_some(())
                .ok_or_else(|| "changed".to_owned())
        };
        let test = test_cmd();
        let checked = Checked {
            diff: &diff,
            test: &test,
            dir: dir.path(),
            baseline: Baseline {
                passed: baseline,
                counted: true,
            },
        };
        let mut proofs = prove_in_place(&given(), &checked, &[], &mut run, &restored).unwrap();
        // The checkout is left as it was.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), code);
        proofs.remove(0)
    }

    const CODE: &str = "export const row = () => '€50.00 → $54.25';\n";

    /// A test that compares the produced row as written notices each change of it.
    #[test]
    fn a_test_comparing_the_row_exactly_proves_it() {
        let p = prove_with(CODE, |code| code.contains("'€50.00 → $54.25'"));
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
        let points: Vec<Point> = p.runs.iter().map(|r| r.point).collect();
        assert_eq!(points, [Point::First, Point::Last, Point::Inner]);
        assert!(p
            .runs
            .iter()
            .all(|r| r.caught && r.failed == ["row::shows_the_row"]));
        assert!(!p.cap_hit);
    }

    /// The false dones of review round 5, as runs: each leaves some change unnoticed.
    #[test]
    fn a_change_no_test_notices_leaves_the_row_unproven() {
        type Passes<'a> = &'a dyn Fn(&str) -> bool;
        let cases: [(&str, Passes); 6] = [
            // A test that never calls the code, a skipped or disabled test, a test comparing
            // a constant of another file: they pass whatever the code says.
            ("never calls the code", &|_| true),
            // A loose `contains`.
            ("contains a part", &|c| c.contains("50.00")),
            // A slice or substring of the output.
            ("slice of the start", &|c| c.contains("'€50.00 → $54.2")),
            // A comparison after collapsing or replacing the spaces.
            ("spaces normalised", &|c| {
                c.replace([' ', 'Z'], "").contains("€50.00→$54.25")
            }),
            // Only the end is compared.
            ("ends with", &|c| c.contains("$54.25'")),
            // Case folded.
            ("case folded", &|c| {
                c.to_lowercase()
                    .replace('z', " ")
                    .contains("€50.00 → $54.25")
            }),
        ];
        for (name, passes) in cases {
            let p = prove_with(CODE, passes);
            assert_eq!(p.verdict, Verdict::NotProven, "{name}: {p:?}");
            assert!(
                p.runs.iter().any(|r| !r.caught && r.failed.is_empty()),
                "{name}"
            );
        }
    }

    /// A later check reuses a verdict only for the same change: the whole diff and the test
    /// command the same (the landed commit after the check before merge). A repair that edits
    /// any other file, a test file, the literal's file, or a different test command runs the
    /// string again.
    #[test]
    fn a_verdict_is_reused_only_for_the_same_change() {
        let earlier = prove_with(CODE, |code| code.contains("'€50.00 → $54.25'"));
        assert_eq!(earlier.verdict, Verdict::Proven);
        let prior = [earlier.clone()];
        let runs_for = |diff: &str, dir: &Path, test: &[String]| {
            let mut runs = 0;
            let mut run = || {
                runs += 1;
                outcome(false, "t")
            };
            let checked = Checked {
                diff,
                test,
                dir,
                baseline: PASSED,
            };
            let p = prove_in_place(&given(), &checked, &prior, &mut run, &|| Ok(())).unwrap();
            (p[0].reused, runs)
        };
        // The same change and command: reused, no run.
        let (dir, diff) = checkout(CODE);
        assert_eq!(runs_for(&diff, dir.path(), &test_cmd()), (true, 0));
        // The same change with another test command: run again.
        let other_cmd = vec!["npm".to_owned(), "run".to_owned(), "unit".to_owned()];
        assert_eq!(runs_for(&diff, dir.path(), &other_cmd), (false, 3));
        // A repair that edits another source file (no literal, not a test path), such as the
        // caller that wires the row in: run again.
        let caller = "diff --git a/src/render.js b/src/render.js\n--- a/src/render.js\n+++ b/src/render.js\n@@ -1 +1 @@\n-x\n+y\n";
        assert_eq!(
            runs_for(&format!("{diff}{caller}"), dir.path(), &test_cmd()),
            (false, 3)
        );
        // An inline test module in another source file: run again.
        let inline = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -9,0 +10 @@\n+#[cfg(test)] mod t {}\n";
        assert_eq!(
            runs_for(&format!("{diff}{inline}"), dir.path(), &test_cmd()),
            (false, 3)
        );
        // A test of the change: run again.
        let test = "diff --git a/test/row.test.js b/test/row.test.js\n--- /dev/null\n+++ b/test/row.test.js\n@@ -0,0 +1 @@\n+t\n";
        assert_eq!(
            runs_for(&format!("{diff}{test}"), dir.path(), &test_cmd()),
            (false, 3)
        );
        // The file holding the literal: run again.
        let changed = format!("{CODE}export const more = 1;\n");
        let (dir, diff) = checkout(&changed);
        assert_eq!(runs_for(&diff, dir.path(), &test_cmd()), (false, 3));
        // Another string, or a failing baseline, is never taken from it.
        let (dir, diff) = checkout(CODE);
        let mut run = || outcome(false, "t");
        let other_origin = [("€50.00 → $54.25".to_owned(), "ASK-2".to_owned())];
        assert!(
            !prove_in(&other_origin, &diff, dir.path(), PASSED, &prior, &mut run).unwrap()[0]
                .reused
        );
        let failing = Baseline {
            passed: false,
            counted: true,
        };
        let failed = prove_in(&given(), &diff, dir.path(), failing, &prior, &mut run).unwrap();
        assert_eq!(
            (failed[0].verdict, failed[0].reused),
            (Verdict::BaselineFailed, false)
        );
    }

    /// A runner that answers for fewer mutations than were asked is an error, never a proof.
    #[test]
    fn a_runner_that_drops_a_mutation_result_is_an_error() {
        let (dir, diff) = checkout(CODE);
        let test = test_cmd();
        let checked = Checked {
            diff: &diff,
            test: &test,
            dir: dir.path(),
            baseline: PASSED,
        };
        let err = prove(&given(), &checked, &[], |mutations| {
            assert!(mutations.len() > 1);
            Ok(Vec::new())
        })
        .unwrap_err();
        assert!(err.contains("account for every"), "{err}");
    }

    /// A file that moved under the offsets found earlier is refused, and left as it was.
    #[test]
    fn a_mutation_refuses_a_file_that_changed_since_its_place_was_found() {
        let (dir, diff) = checkout(CODE);
        let path = dir.path().join("src/row.js");
        let test = test_cmd();
        let checked = Checked {
            diff: &diff,
            test: &test,
            dir: dir.path(),
            baseline: PASSED,
        };
        let shifted = format!("// moved\n{CODE}");
        let err = prove(&given(), &checked, &[], |mutations| {
            // The row's places were measured on CODE; the file now holds `shifted`.
            std::fs::write(&path, &shifted).unwrap();
            mutations
                .iter()
                .map(|m| m.run(dir.path(), || panic!("ran on a moved file"), || Ok(())))
                .collect()
        })
        .unwrap_err();
        assert!(err.contains("changed before checking"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), shifted);
    }

    /// A string with no point to change is never proven: nothing ran to show it.
    #[test]
    fn a_string_with_no_point_is_not_proven() {
        let (dir, diff) = checkout(CODE);
        let mut runs = 0;
        let mut run = || {
            runs += 1;
            outcome(false, "t")
        };
        let empty = [(String::new(), "ASK-1".to_owned())];
        let p = prove_in(&empty, &diff, dir.path(), PASSED, &[], &mut run).unwrap();
        assert_eq!(p[0].verdict, Verdict::NotProven, "{p:?}");
        assert_eq!(runs, 0);
    }

    /// A failing test's name is kept relative to the checkout, with secrets redacted.
    #[test]
    fn a_failing_test_s_name_is_project_relative_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let raw = format!(
            "{}/test/row.test.js > row token=abc123",
            dir.path().display()
        );
        let name = test_name(dir.path(), &raw);
        assert!(name.starts_with("test/row.test.js > row"), "{name}");
        assert!(!name.contains("abc123"), "{name}");
        assert!(test_name(dir.path(), &"x".repeat(500)).len() <= 200);
        // A Windows checkout's separator.
        let windows = format!("{}\\test\\row.test.js > row", dir.path().display());
        assert!(
            test_name(dir.path(), &windows).starts_with("test\\row.test.js > row"),
            "{windows}"
        );
    }

    /// A string built at run time, or written with escapes, with no test line holding it
    /// either: no run can prove it.
    #[test]
    fn a_literal_not_in_the_added_code_is_not_found() {
        for code in [
            "export const row = (a, b) => `€${a} → $${b}`;\n",
            "export const row = () => '€50.00 \\u2192 $54.25';\n",
        ] {
            let p = prove_with(code, |_| false);
            assert_eq!(p.verdict, Verdict::NotFound, "{code}");
            assert!(p.runs.is_empty());
        }
        // The literal in lines the change did not add, of the code and of a test file.
        let (dir, _) = checkout(CODE);
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/row.test.js"), format!("x\n{CODE}")).unwrap();
        let diff = "diff --git a/tests/row.test.js b/tests/row.test.js\n--- /dev/null\n+++ b/tests/row.test.js\n@@ -0,0 +1 @@\n+x\ndiff --git a/src/row.js b/src/row.js\n--- a/src/row.js\n+++ b/src/row.js\n@@ -3 +3 @@\n+y\n";
        let mut run = || outcome(false, "t");
        let proofs = prove_in(&given(), diff, dir.path(), PASSED, &[], &mut run).unwrap();
        assert_eq!(proofs[0].verdict, Verdict::NotFound);
    }

    /// gridcalc-sort, v0.1.54: the formula text a delete rewrites ("=SUM(A1:A4)") is built at
    /// run time, so no correct change writes it in its code. The check asked for it there
    /// anyway, and the run looped on `exact_strings` for over two hours while its tests
    /// compared the produced text with the string exactly. Now the literal in the change's
    /// added test lines is changed instead: proven when every change fails a test, not when
    /// a loose test lets one through. A literal in a prose document (SPEC.md) is never a
    /// place, and code that holds the literal is always the place tried.
    #[test]
    fn a_string_built_at_run_time_is_proven_through_its_test_literal() {
        const ENGINE: &str = "export const shrink = (f) => f.replace(/A5\\)/, 'A4)');\n";
        const TEST: &str = "assert.equal(shrink(sheet.A7), \"=SUM(A1:A4)\");\n";
        let formula = [("=SUM(A1:A4)".to_owned(), "AC-28".to_owned())];
        // The checkout: the engine and its test, and a SPEC line that holds the literal.
        let setup = |test: &str| {
            let dir = tempfile::tempdir().unwrap();
            for (path, body) in [
                ("src/ops.js", ENGINE),
                ("test/ops.test.js", test),
                ("SPEC.md", "Delete row 5 and A6 reads `=SUM(A1:A4)`.\n"),
            ] {
                let file = dir.path().join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, body).unwrap();
            }
            let diff = ["SPEC.md", "src/ops.js", "test/ops.test.js"]
                .iter()
                .map(|p| {
                    format!("diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n@@ -0,0 +1 @@\n+x\n")
                })
                .collect::<String>();
            (dir, diff)
        };
        // The test passes while what it compares with is what the engine produces.
        let prove_with_test = |test: &str, passes: &dyn Fn(&str) -> bool| {
            let (dir, diff) = setup(test);
            let path = dir.path().join("test/ops.test.js");
            let mut run = || outcome(passes(&std::fs::read_to_string(&path).unwrap()), "t");
            let p = prove_in(&formula, &diff, dir.path(), PASSED, &[], &mut run).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), test, "restored");
            p.into_iter().next().unwrap()
        };
        let exact = |t: &str| t.contains("\"=SUM(A1:A4)\"");
        let p = prove_with_test(TEST, &exact);
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
        assert!(p.in_tests);
        assert!(p
            .runs
            .iter()
            .all(|r| r.path == "test/ops.test.js" && r.caught));
        // A loose test lets a change through: not proven.
        let p = prove_with_test(TEST, &|t| t.contains("SUM(A1:A4"));
        assert_eq!(p.verdict, Verdict::NotProven, "{p:?}");
        // A line that compares the literal with itself is not a place.
        let p = prove_with_test("assert.equal(\"=SUM(A1:A4)\", \"=SUM(A1:A4)\");\n", &|_| {
            false
        });
        assert_eq!((p.verdict, p.runs.len()), (Verdict::NotFound, 0), "{p:?}");
        // Code that holds the literal is the place, even when a test line holds it too.
        let (dir, _) = setup(TEST);
        std::fs::write(
            dir.path().join("src/ops.js"),
            "export const total = () => '=SUM(A1:A4)';\n",
        )
        .unwrap();
        let (_, diff) = setup(TEST);
        let code = dir.path().join("src/ops.js");
        let mut run = || {
            outcome(
                std::fs::read_to_string(&code)
                    .unwrap()
                    .contains("'=SUM(A1:A4)'"),
                "t",
            )
        };
        let p = prove_in(&formula, &diff, dir.path(), PASSED, &[], &mut run).unwrap();
        assert_eq!(p[0].verdict, Verdict::Proven, "{p:?}");
        assert!(!p[0].in_tests);
        assert!(p[0].runs.iter().all(|r| r.path == "src/ops.js"));
    }

    /// When the tests fail on the unchanged commit, no change can show anything: the string
    /// is not proven and nothing runs.
    #[test]
    fn a_failing_baseline_proves_nothing() {
        let p = prove_with(CODE, |_| false);
        assert_eq!(p.verdict, Verdict::BaselineFailed);
        assert!(p.runs.is_empty());
    }

    /// A run broken in its build, parsing or test collection, killed, or timed out, notices
    /// nothing. When the baseline's runner was read, a failed exit with no failed test does
    /// not either; with an unread runner, a failed exit is all there is.
    #[test]
    fn only_a_failing_test_counts_as_noticing_the_change() {
        let run = |code: Option<i32>, text: &str| CommandOutcome {
            exit_code: code,
            timed_out: false,
            output_tail: text.to_owned(),
            full_output: None,
            report: None,
        };
        assert!(caught(&outcome(false, "t"), PASSED));
        assert!(!caught(&outcome(true, "t"), PASSED));
        let mut timed_out = outcome(false, "t");
        timed_out.timed_out = true;
        assert!(!caught(&timed_out, PASSED));
        let unread = Baseline {
            passed: true,
            counted: false,
        };
        for text in [
            "error[E0308]: mismatched types\nerror: could not compile `app`",
            "✘ [ERROR] Transform failed with 1 error:\nsrc/row.js:1:30: ERROR: Unterminated string",
            "E   ParseError: bad input on line 1",
            "IndentationError: unexpected indent",
            "TabError: inconsistent use of tabs and spaces in indentation",
            "==== ERRORS ====\n____ ERROR collecting tests/test_row.py ____",
            " FAIL  test/row.test.js\n  ● Test suite failed to run\n\n    Unexpected token",
            "./run-tests.sh: line 3: syntax error near unexpected token `)'",
        ] {
            assert!(!caught(&run(Some(1), text), PASSED), "{text}");
            assert!(!caught(&run(Some(1), text), unread), "{text}");
        }
        // Killed by a signal or out of memory: no exit code.
        assert!(!caught(
            &run(None, "test result: FAILED. 0 passed; 1 failed"),
            PASSED
        ));
        // A runner that was read, exiting non-zero with no test failed.
        let none_failed = run(Some(1), "test result: ok. 1 passed; 0 failed");
        assert!(!caught(&none_failed, PASSED));
        assert!(caught(&none_failed, unread));
    }

    /// Gridcalc on v0.1.61: a passing test named "a formula reading a syntax error gets the
    /// error" made every one of 375 runs look broken, so no asked string could ever be proven
    /// and the run looped on the check for two hours. A passing test's line is not a build
    /// error, a failing test whose title mentions "syntax error" is not a shell/parser syntax
    /// error, and a program's own `FormulaSyntaxError` / `FormulaParseError` is not a build
    /// error — while genuine build/collection errors always reject the run even in 1-test
    /// files where `total == fail == 1`.
    #[test]
    fn a_passing_test_named_after_an_error_does_not_hide_a_failing_test() {
        let node = |body: &str, tests: u64, fail: u64| CommandOutcome {
            exit_code: Some(1),
            timed_out: false,
            output_tail: format!(
                "{body}\n\u{2139} tests {tests}\n\u{2139} suites 0\n\u{2139} pass {}\n\
                 \u{2139} fail {fail}\n\u{2139} cancelled 0\n\u{2139} skipped 0\n\
                 \u{2139} todo 0\n\u{2139} duration_ms 590.07",
                tests - fail
            ),
            full_output: None,
            report: None,
        };
        // Passing test named "a formula reading a syntax error gets the error" alongside a
        // real assertion failure on another test -> caught.
        let gridcalc = node(
            "\u{2714} a formula reading a syntax error gets the error, whatever the order (0.29ms)\n\
             \u{2714} ac19_delete_last_row_shrinks_range (2.06ms)\n\
             \u{2716} ac1_sort_buttons_present (1.07ms)\n\
             \u{2716} the served page includes the sort buttons (17.46ms)",
            117,
            2,
        );
        assert!(caught(&gridcalc, PASSED));
        // Failing test whose own title mentions "syntax error" with an assertion failure ->
        // caught (not treated as a shell syntax error).
        let failing_syntax_title = node(
            "\u{2716} a formula reading a syntax error gets the error (0.29ms)\n\
             \x20 AssertionError [ERR_ASSERTION]: Expected '#ERROR!' to equal '#ZRROR!'",
            117,
            1,
        );
        assert!(caught(&failing_syntax_title, PASSED));
        // Program's own error classes ending in `SyntaxError` or `ParseError` -> caught.
        let own_syntax_error = node(
            "\u{2716} ac22_bad_formula_message (0.4ms)\n  FormulaSyntaxError: unexpected \"Z\"",
            117,
            1,
        );
        assert!(caught(&own_syntax_error, PASSED));
        let own_parse_error = node(
            "\u{2716} ac22_bad_formula_message (0.4ms)\n  FormulaParseError: unexpected \"Z\"",
            117,
            1,
        );
        assert!(caught(&own_parse_error, PASSED));
        // Passing test named "a formula reading a syntax error gets the error" alongside a
        // real `SyntaxError:` later in output -> broken build (NOT caught).
        let pass_then_syntax_error = node(
            "\u{2714} a formula reading a syntax error gets the error (0.29ms)\n\
             \u{2716} test/sort.test.js (3.1ms)\n  SyntaxError: Unexpected token '}'",
            117,
            1,
        );
        assert!(!caught(&pass_then_syntax_error, PASSED));
        // 1-test `node --test` file failing with `SyntaxError: Unexpected token` (total == 1,
        // failed == 1) -> broken build (NOT caught).
        let one_test_node_syntax = node(
            "\u{2716} test/row.test.js (2.1ms)\n  SyntaxError: Unexpected token '}'",
            1,
            1,
        );
        let node_counts = trusted::parse_counts(&one_test_node_syntax);
        assert_eq!((node_counts.total, node_counts.failed), (Some(1), Some(1)));
        assert!(!caught(&one_test_node_syntax, PASSED));
        // 1-test `pytest` file with `ERROR collecting` / `SyntaxError` (total == 1, failed == 1)
        // -> broken build (NOT caught).
        let one_test_pytest = CommandOutcome {
            exit_code: Some(2),
            timed_out: false,
            output_tail: "==== ERRORS ====\n\
                          ____ ERROR collecting tests/test_row.py ____\n\
                          SyntaxError: invalid syntax\n\
                          ==== 1 error in 0.12s ===="
                .to_owned(),
            full_output: None,
            report: None,
        };
        let py_counts = trusted::parse_counts(&one_test_pytest);
        assert_eq!((py_counts.total, py_counts.failed), (Some(1), Some(1)));
        assert!(!caught(&one_test_pytest, PASSED));
        // ANSI-colored SyntaxError in a 1-test file -> broken build (NOT caught).
        let ansi_broken = node(
            "\u{2716} test/row.test.js (2.1ms)\n  \x1b[31mSyntaxError\x1b[0m: Unexpected token '}'",
            1,
            1,
        );
        assert!(!caught(&ansi_broken, PASSED));
    }

    /// A change that breaks the build at every point proves nothing: the string is not proven.
    #[test]
    fn a_mutation_that_breaks_the_build_does_not_prove_the_string() {
        let (dir, diff) = checkout(CODE);
        let mut run = || CommandOutcome {
            exit_code: Some(1),
            timed_out: false,
            output_tail: "✘ [ERROR] Transform failed with 1 error".into(),
            full_output: None,
            report: None,
        };
        let p = prove_in(&given(), &diff, dir.path(), PASSED, &[], &mut run).unwrap();
        assert_eq!(p[0].verdict, Verdict::NotProven, "{p:?}");
        assert!(p[0].runs.iter().all(|r| !r.caught));
    }

    /// The runs change only regular files inside the checkout: a tracked symlink to a file
    /// outside it, a symlink in a directory of its path, or a path that leaves the checkout is
    /// never read or written, so the file outside keeps its bytes.
    #[cfg(unix)]
    #[test]
    fn a_symlink_or_a_path_out_of_the_checkout_is_never_written() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("row.js");
        std::fs::write(&target, CODE).unwrap();
        let mut run = || outcome(false, "t");
        let added = "@@ -0,0 +1 @@\n+export const row = () => '€50.00 → $54.25';\n";
        // A tracked symlink, with its mode in the diff and without it.
        let (dir, _) = checkout("");
        std::fs::remove_file(dir.path().join("src/row.js")).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("src/row.js")).unwrap();
        for header in [
            "diff --git a/src/row.js b/src/row.js\nnew file mode 120000\n--- /dev/null\n+++ b/src/row.js\n",
            "diff --git a/src/row.js b/src/row.js\n--- /dev/null\n+++ b/src/row.js\n",
        ] {
            let diff = format!("{header}{added}");
            let p = prove_in(&given(), &diff, dir.path(), PASSED, &[], &mut run).unwrap();
            assert_eq!(p[0].verdict, Verdict::NotFound, "{header}");
        }
        // A directory of the path is a symlink out of the checkout.
        let (dir, _) = checkout("");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("lib")).unwrap();
        let diff = format!(
            "diff --git a/lib/row.js b/lib/row.js\n--- /dev/null\n+++ b/lib/row.js\n{added}"
        );
        let p = prove_in(&given(), &diff, dir.path(), PASSED, &[], &mut run).unwrap();
        assert_eq!(p[0].verdict, Verdict::NotFound);
        // A path that climbs out of the checkout.
        let inner = outside.path().join("co");
        std::fs::create_dir_all(&inner).unwrap();
        let diff =
            format!("diff --git a/../row.js b/../row.js\n--- /dev/null\n+++ b/../row.js\n{added}");
        let p = prove_in(&given(), &diff, &inner, PASSED, &[], &mut run).unwrap();
        assert_eq!(p[0].verdict, Verdict::NotFound);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), CODE);
        // The mode line alone keeps a symlink out of the added lines.
        let link = format!("diff --git a/src/a b/src/a\nindex 0000000..1111111 120000\n--- a/src/a\n+++ b/src/a\n{added}");
        assert!(added_lines(&link).is_empty());
        assert!(checkout_file(dir.path(), "src/row.js").is_some());
        // A symlink is refused even when it points inside the checkout.
        std::os::unix::fs::symlink(
            dir.path().join("src/row.js"),
            dir.path().join("src/alias.js"),
        )
        .unwrap();
        assert!(checkout_file(dir.path(), "src/alias.js").is_none());
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "src/../src/row.js",
            "./src/row.js",
            "lib/row.js",
        ] {
            assert!(checkout_file(dir.path(), bad).is_none(), "{bad}");
        }
    }

    /// A test run that swaps the checked file for a symlink to a file outside the checkout
    /// stops the runs: nothing is written through it.
    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_symlink_during_a_run_is_not_written() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("victim.txt");
        std::fs::write(&target, "keep").unwrap();
        let (dir, diff) = checkout(CODE);
        let file = dir.path().join("src/row.js");
        let mut run = || {
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&target, &file).unwrap();
            outcome(false, "t")
        };
        let err = prove_in(&given(), &diff, dir.path(), PASSED, &[], &mut run).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    }

    /// A literal written more than once is tried at the next place only while unproven, up to
    /// three places, and the cap is recorded.
    #[test]
    fn each_place_is_tried_until_one_proves_it_up_to_the_cap() {
        let twice = "const a = '€50.00 → $54.25';\nconst b = '€50.00 → $54.25';\n";
        // Only the second place is what the test compares.
        let p = prove_with(twice, |c| {
            c.lines().nth(1).unwrap().contains("'€50.00 → $54.25'")
        });
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
        assert_eq!(p.occurrences, 2);
        assert_eq!(p.runs.len(), 6);
        assert!(p.runs[..3].iter().all(|r| r.occurrence == 1 && !r.caught));
        assert!(p.runs[3..].iter().all(|r| r.occurrence == 2 && r.caught));
        // The first place proves it: the second is not tried.
        let p = prove_with(twice, |c| {
            c.lines().next().unwrap().contains("'€50.00 → $54.25'")
        });
        assert_eq!((p.verdict, p.runs.len()), (Verdict::Proven, 3));
        let four: String = (0..4)
            .map(|i| format!("const r{i} = '€50.00 → $54.25';\n"))
            .collect();
        let p = prove_with(&four, |c| {
            c.lines().nth(3).unwrap().contains("'€50.00 → $54.25'")
        });
        assert_eq!(p.verdict, Verdict::NotProven);
        assert!(p.cap_hit);
        assert_eq!(p.occurrences, 4);
        assert_eq!(p.runs.len(), 9, "three places, three runs each");
    }

    /// The points: the first and last character, and an inner space or symbol (else the middle
    /// one); a change is always to another character.
    #[test]
    fn the_points_and_their_changes() {
        let last = ROW.len() - 1;
        assert_eq!(
            points(ROW),
            [
                (Point::First, 0, '€'),
                (Point::Last, last, '5'),
                (Point::Inner, 8, ' ')
            ]
        );
        assert_eq!(
            points("a.b-c"),
            [
                (Point::First, 0, 'a'),
                (Point::Last, 4, 'c'),
                (Point::Inner, 1, '.')
            ]
        );
        assert_eq!(
            points("ok"),
            [(Point::First, 0, 'o'), (Point::Last, 1, 'k')]
        );
        // One character is one point; none is none.
        assert_eq!(points("€"), [(Point::First, 0, '€')]);
        assert!(points("").is_empty());
        assert_eq!(
            points("abc"),
            [
                (Point::First, 0, 'a'),
                (Point::Last, 2, 'c'),
                (Point::Inner, 1, 'b')
            ]
        );
        assert_eq!(mutate("x 'ok' y", 3, 'o'), "x 'Zk' y");
        assert_eq!(mutate("x 'Zk' y", 3, 'Z'), "x 'Yk' y");
        let arrow = CODE.find('→').unwrap();
        assert_eq!(mutate(CODE, arrow, '→'), CODE.replace("0 → ", "0 Z "));
    }

    /// A checkout holding `files`, every line of each added by the change.
    fn checkout_files(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let mut diff = String::new();
        for (path, body) in files {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, body).unwrap();
            let n = body.lines().count();
            let added: String = body.lines().map(|l| format!("+{l}\n")).collect();
            diff.push_str(&format!(
                "diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{n} @@\n{added}"
            ));
        }
        (dir, diff)
    }

    /// Proves `exact` on a checkout of `files` with a suite that fails as soon as any
    /// literal of it changes anywhere (the most a mutation can show), and says how.
    fn prove_files(files: &[(&str, &str)], exact: &str) -> Proof {
        let (dir, diff) = checkout_files(files);
        let root = dir.path().to_owned();
        let paths: Vec<std::path::PathBuf> = files.iter().map(|(p, _)| root.join(p)).collect();
        let bodies: Vec<String> = files.iter().map(|(_, b)| (*b).to_owned()).collect();
        let mut run = || {
            let same = paths
                .iter()
                .zip(&bodies)
                .all(|(p, b)| std::fs::read_to_string(p).unwrap() == *b);
            outcome(same, "t")
        };
        let given = [(exact.to_owned(), "AC-1".to_owned())];
        prove_in(&given, &diff, &root, PASSED, &[], &mut run)
            .unwrap()
            .remove(0)
    }

    const ENGINE_JS: &str = "export const sort = (sheet) => sheet;\n";

    /// Review of PR #627, finding 1: only an expected value proves a run-time string. An input
    /// the test feeds in, a fixture or a helper is not one, whatever the tests do with it.
    #[test]
    fn an_input_or_a_fixture_literal_never_proves_a_string() {
        let input = "test('sort keeps the formula', () => {\n  sheet.set(\"D2\", \"=B2*C2\");\n  sortRows(sheet);\n  assert.equal(sheet.value(\"D3\"), 20);\n});\n";
        let p = prove_files(
            &[("src/ops.js", ENGINE_JS), ("test/sort.test.js", input)],
            "=B2*C2",
        );
        assert_eq!((p.verdict, p.runs.len()), (Verdict::NotFound, 0), "{p:?}");
        // A fixture, a mock, test data or a helper file: never a place.
        for path in [
            "test/fixtures/sheet.json",
            "test/fixtures/sheet.js",
            "__mocks__/ops.js",
            "test/testdata/expected.txt",
            "test/test_helpers/expect.js",
            "test/helpers.test.js",
            // Review round 3: a helper or data directory, whatever its name starts with.
            "tests/helpers/sheet.js",
            "test/utils/sheet.js",
            "tests/support/sheet.test.js",
            "test/data/sheet.test.js",
            "test/testutils/sheet.js",
            "src/__fixtures__/sheet.test.js",
            "test/test_fixtures/sheet.test.js",
            "test/test_mocks/sheet.test.js",
        ] {
            let body = "it('d', () => {\n  assert.equal(out, \"=B2*C2\");\n});\n";
            let p = prove_files(&[("src/ops.js", ENGINE_JS), (path, body)], "=B2*C2");
            assert_eq!(p.verdict, Verdict::NotFound, "{path}: {p:?}");
        }
        // The expected value of an assertion, over several lines too, does.
        for body in [
            "test('d', () => {\n  assert.equal(sorted.D3, \"=B2*C2\");\n});\n",
            "it('d', () => {\n  assert.equal(\n    sorted.D3,\n    \"=B2*C2\",\n  );\n});\n",
            "it('d', () => {\n  expect(sorted.D3)\n    .toBe('=B2*C2');\n});\n",
            "def test_d():\n    assert sorted_sheet['D3'] == '=B2*C2'\n",
        ] {
            let path = if body.starts_with("def") {
                "tests/test_sort.py"
            } else {
                "test/sort.test.js"
            };
            let p = prove_files(&[("src/ops.js", ENGINE_JS), (path, body)], "=B2*C2");
            assert_eq!(p.verdict, Verdict::Proven, "{body}: {p:?}");
            assert!(p.in_tests);
        }
    }

    /// Review of PR #627, finding 2: an assertion that compares the literal with itself, over
    /// several lines, with an `expected` constant, or with a stub that returns it, passes
    /// whatever the program shows: not a place.
    #[test]
    fn a_tautology_over_lines_constants_or_stubs_never_proves_a_string() {
        let direct =
            "it('t', () => {\n  assert.equal(\n    \"=SUM(A1:A4)\",\n    \"=SUM(A1:A4)\",\n  );\n});\n";
        let p = prove_files(
            &[("src/ops.js", ENGINE_JS), ("test/ops.test.js", direct)],
            "=SUM(A1:A4)",
        );
        assert_eq!(
            (p.verdict, p.runs.len()),
            (Verdict::NotFound, 0),
            "{direct}: {p:?}"
        );
        for body in [
            "it('t', () => {\n  const expected = \"=SUM(A1:A4)\";\n  assert.equal(expected, \"=SUM(A1:A4)\");\n});\n",
            "it('t', () => {\n  const stub = () => \"=SUM(A1:A4)\";\n  assert.equal(stub(), \"=SUM(A1:A4)\");\n});\n",
            // The constant or stub at the top of the file, around the test's block.
            "const stub = () => \"=SUM(A1:A4)\";\nit('t', () => {\n  assert.equal(stub(), \"=SUM(A1:A4)\");\n});\n",
        ] {
            let p = prove_files(&[("src/ops.js", ENGINE_JS), ("test/ops.test.js", body)], "=SUM(A1:A4)");
            assert_eq!(
                (p.verdict, p.runs.len()),
                (Verdict::InputAlsoHolds, 0),
                "{body}: {p:?}"
            );
        }
        // A sibling test that feeds the literal in does not taint this one's expected value.
        let sibling = "it('a', () => {\n  sheet.set('A6', \"=SUM(A1:A4)\");\n});\nit('b', () => {\n  assert.equal(after.A6, \"=SUM(A1:A4)\");\n});\n";
        let p = prove_files(
            &[("src/ops.js", ENGINE_JS), ("test/ops.test.js", sibling)],
            "=SUM(A1:A4)",
        );
        assert_eq!(p.verdict, Verdict::Proven, "{p:?}");
    }

    /// Gridcalc run 10 (AC-12) and roombook (AC-28): when a test's own setup holds the literal
    /// that an assertion checks against produced output, record `input_also_holds` with zero
    /// mutation runs rather than `not_found` (still never `proven`).
    #[test]
    fn an_assertion_whose_test_setup_also_holds_the_literal_records_input_also_holds() {
        let gridcalc = "test('ac12_sort_rewrites_formula', () => {\n  const sheet = { D2: '=B2*C2', D3: '=B3*C3', D4: '=B4*C4' };\n  const out = sort(sheet);\n  assert.equal(out.D4, '=B4*C4');\n});\n";
        let p = prove_files(
            &[("src/ops.js", ENGINE_JS), ("test/sort.test.js", gridcalc)],
            "=B4*C4",
        );
        assert_eq!(
            (p.verdict, p.runs.len(), p.occurrences, p.in_tests),
            (Verdict::InputAlsoHolds, 0, 1, true),
            "{p:?}"
        );
    }

    /// Review of PR #627, finding 5: a comment in the code that names a run-time string is not
    /// the string in the program, so it does not keep the proof from the test's expected
    /// value; a real literal in the code still does.
    #[test]
    fn a_comment_naming_the_string_is_not_its_literal_in_the_code() {
        let test = "it('t', () => {\n  assert.equal(after.A6, \"=SUM(A1:A4)\");\n});\n";
        for code in [
            "// rewrites \"=SUM(A1:A5)\" to \"=SUM(A1:A4)\"\nexport const shrink = (f) => f;\n",
            "/*\n * \"=SUM(A1:A4)\" after a delete\n */\nexport const shrink = (f) => f;\n",
        ] {
            let p = prove_files(
                &[("src/ops.js", code), ("test/ops.test.js", test)],
                "=SUM(A1:A4)",
            );
            assert_eq!(p.verdict, Verdict::Proven, "{code}: {p:?}");
            assert!(p.in_tests && p.runs.iter().all(|r| r.path == "test/ops.test.js"));
        }
        let p = prove_files(
            &[
                ("src/ops.py", "# \"=SUM(A1:A4)\"\nx = 1\n"),
                (
                    "tests/test_ops.py",
                    "def test_t():\n    assert got == \"=SUM(A1:A4)\"\n",
                ),
            ],
            "=SUM(A1:A4)",
        );
        assert!(p.in_tests, "{p:?}");
        // Review round 3: a trailing comment and the inside of a block comment in the code
        // never hold it.
        for code in [
            "export const shrink = (f) => f; // \"=SUM(A1:A4)\"\n",
            "export const shrink = (f) => f; /* \"=SUM(A1:A4)\" */\n",
            "/* the total\n   now \"=SUM(A1:A4)\" */\nexport const shrink = (f) => f;\n",
        ] {
            let p = prove_files(
                &[("src/ops.js", code), ("test/ops.test.js", test)],
                "=SUM(A1:A4)",
            );
            assert!(p.in_tests, "{code}: {p:?}");
        }
        // A line of code that starts with `*` is code, not a block comment's line.
        let p = prove_files(
            &[(
                "src/ops.c",
                "void total(const char **out) {\n  *out = \"=SUM(A1:A4)\";\n}\n",
            )],
            "=SUM(A1:A4)",
        );
        assert!(
            !p.in_tests && p.runs.iter().all(|r| r.path == "src/ops.c"),
            "{p:?}"
        );
        // A literal in the code is the place, never the test's.
        let code = "export const total = () => \"=SUM(A1:A4)\"; // \"=SUM(A1:A4)\"\n";
        let p = prove_files(
            &[("src/ops.js", code), ("test/ops.test.js", test)],
            "=SUM(A1:A4)",
        );
        assert!(
            !p.in_tests && p.runs.iter().all(|r| r.path == "src/ops.js"),
            "{p:?}"
        );
    }

    fn added(path: &str, lines: &[usize], test: bool) -> Added {
        Added {
            path: path.to_owned(),
            lines: lines.to_vec(),
            test,
        }
    }

    /// The added lines are placed by the hunk headers, past context lines and removed lines;
    /// test paths are marked, and prose documents left out.
    #[test]
    fn added_lines_are_placed_by_their_hunk_headers() {
        let d = "diff --git a/src/a.js b/src/a.js\n--- a/src/a.js\n+++ b/src/a.js\n@@ -1,3 +1,3 @@\n keep\n-old\n+new\n keep\n@@ -9 +9,2 @@\n+x\n+y\ndiff --git a/t/a.test.js b/t/a.test.js\n--- a/t/a.test.js\n+++ b/t/a.test.js\n@@ -1 +1 @@\n+z\ndiff --git a/src/b.js b/src/b.js\n--- /dev/null\n+++ b/src/b.js\n@@ -0,0 +1 @@\n+w\ndiff --git a/src/gone.js b/src/gone.js\n--- a/src/gone.js\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\ndiff --git a/SPEC.md b/SPEC.md\n--- a/SPEC.md\n+++ b/SPEC.md\n@@ -1 +1 @@\n+=SUM(A1:A4)\n";
        assert_eq!(
            added_lines(d),
            [
                added("src/a.js", &[1, 8, 9], false),
                added("t/a.test.js", &[0], true),
                added("src/b.js", &[0], false)
            ]
        );
        // Only the one `b/` prefix is dropped: a folder named `b` is kept.
        let d = "diff --git a/b/x.js b/b/x.js\n--- /dev/null\n+++ b/b/x.js\n@@ -0,0 +1 @@\n+w\n";
        assert_eq!(added_lines(d), [added("b/x.js", &[0], false)]);
        // A removed line that reads like a file header is not one.
        let d = "diff --git a/src/a.js b/src/a.js\n--- a/src/a.js\n+++ b/src/a.js\n@@ -1 +1 @@\n--- x\n+++ y\n";
        assert_eq!(added_lines(d), [added("src/a.js", &[0], false)]);
        assert!(is_prose("docs/Guide.MD") && is_prose("README.rst"));
        assert!(!is_prose("src/app.js") && !is_prose("public/index.html"));
    }
}

/// The gridcalc-sort v0.1.54 benchmark run's asked strings, replayed on its change.
#[cfg(test)]
#[path = "exact_strings_gridcalc_v0154_tests.rs"]
mod gridcalc_v0154_tests;
