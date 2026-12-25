//! The values the coding and debug flows trust, computed by Desktop from the real test run and
//! the files on disk, never taken from the model's reply: the test counts, whether the tests
//! and the linter pass, which files red wrote and their hash, and the signs that a fix masks
//! the symptom.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::runner_report::{self, Status};
use super::store::RunCounts;
use crate::ports::CommandOutcome;
use crate::requirements::stages::sha256_hex;

/// A run's counts. From the runner's own report when the run has one
/// ([`runner_report::usable_report`]): every test it names, and the failed ones. Otherwise
/// (the heuristic) from the runner's printed summary: cargo/libtest, jest, vitest, pytest,
/// mocha, dotnet test, JUnit-style, go test and `node --test` (spec and TAP) summaries;
/// `total`/`failed` stay `None` when none matches. Node's summary is read last, so it never
/// outranks another runner's. `source` says which one was read.
pub fn parse_counts(outcome: &CommandOutcome) -> RunCounts {
    let text = outcome.full_text();
    let mut counts = RunCounts {
        passed: outcome.passed(),
        total: None,
        failed: None,
        compile_error: compile_error(text),
        missing_code: missing_code(text),
        source: Some(runner_report::source_of(outcome).0.to_owned()),
    };
    if let Some(r) = runner_report::usable_report(outcome) {
        counts.total = Some(r.total());
        counts.failed = Some(r.count(Status::Failed));
        return counts;
    }
    match summary_of(text) {
        Summary::Other { total, failed } => {
            counts.total = total;
            counts.failed = failed;
        }
        Summary::Node(n) => {
            // A cancelled test (its file did not load) counts as failed.
            counts.total = Some(n.tests);
            counts.failed = Some(n.fail.saturating_add(n.cancelled));
        }
        Summary::None => {}
    }
    counts
}

/// Which runner's summary a run's output has.
enum Summary {
    Other {
        total: Option<u32>,
        failed: Option<u32>,
    },
    Node(NodeSummary),
    None,
}

fn summary_of(text: &str) -> Summary {
    // A run that bailed out stopped early: its counts say nothing.
    if text
        .lines()
        .any(|l| l.trim_start().starts_with("Bail out!"))
    {
        return Summary::None;
    }
    let other = other_runner(text);
    // node --test: the final summary block only, and only when its sums agree.
    let node = node_summary(text);
    match (other, node) {
        (Some((other_line, total, failed)), Some(n)) => {
            // A genuine final Node summary (`ℹ ` spec block, or `# ` TAP block backed by TAP
            // result lines) outranks earlier runner-like log chatter, while trailing `# ` comments
            // without TAP results never outrank another runner's summary.
            let genuine_node = n.spec || has_tap_results_above(text, n.start);
            if genuine_node && n.end > other_line {
                Summary::Node(n)
            } else {
                Summary::Other { total, failed }
            }
        }
        (Some((_, total, failed)), None) => Summary::Other { total, failed },
        (None, Some(n)) => Summary::Node(n),
        (None, None) => Summary::None,
    }
}

fn has_tap_results_above(text: &str, limit: usize) -> bool {
    text.lines().take(limit).any(|l| {
        let t = l.trim_start();
        (t.starts_with("ok ") || t.starts_with("not ok ")) && t.contains(" - ")
    })
}

fn has_pytest_duration(line: &str) -> bool {
    let mut rest = line;
    while let Some(at) = rest.find(" in ") {
        let after = &rest[at + 4..];
        if after.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return true;
        }
        rest = after;
    }
    false
}

/// Every runner's summary but node's: `(last_line_idx, total, failed)`.
/// Evaluates all runners and picks the candidate appearing latest in the output so earlier
/// runner-like log lines (e.g. a Cargo-style snippet in a Jest/Vitest test) never override the
/// actual trailing summary.
fn other_runner(text: &str) -> Option<(usize, Option<u32>, Option<u32>)> {
    let wide = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let lines: Vec<&str> = text.lines().collect();
    let mut best: Option<(usize, Option<u32>, Option<u32>)> = None;
    let mut consider = |idx: usize, total: Option<u32>, failed: Option<u32>| {
        if best.is_none_or(|(best_idx, _, _)| idx > best_idx) {
            best = Some((idx, total, failed));
        }
    };

    // cargo / libtest: "test result: FAILED. 3 passed; 2 failed; 1 ignored; ..."
    let mut cargo: Option<(usize, u32, u32)> = None;
    for (idx, line) in lines
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, l)| l.contains("test result:"))
    {
        let p = number_before(line, " passed");
        let f = number_before(line, " failed");
        let i = number_before(line, " ignored");
        if p.is_some() || f.is_some() {
            let (_, t0, f0) = cargo.unwrap_or((0, 0, 0));
            let (p, f, i) = (p.unwrap_or(0), f.unwrap_or(0), i.unwrap_or(0));
            cargo = Some((idx, t0 + p + f + i, f0 + f));
        }
    }
    if let Some((idx, t, f)) = cargo {
        consider(idx, Some(t), Some(f));
    }
    // jest / vitest: "Tests:       2 failed, 5 passed, 7 total" / "Tests  2 failed | 5 passed (7)"
    if let Some((idx, total, failed)) =
        lines
            .iter()
            .copied()
            .enumerate()
            .rev()
            .find_map(|(idx, line)| {
                let t = line.trim_start();
                if !(t.starts_with("Tests:") || t.starts_with("Tests ")) {
                    return None;
                }
                let f = number_before(line, " failed").unwrap_or(0);
                let p = number_before(line, " passed").unwrap_or(0);
                let s = number_before(line, " skipped").unwrap_or(0)
                    + number_before(line, " todo").unwrap_or(0);
                let total = number_before(line, " total").or_else(|| number_in_parens(line));
                (f + p > 0 || total.is_some())
                    .then(|| (idx, Some(total.unwrap_or(f + p + s)), Some(f)))
            })
    {
        consider(idx, total, failed);
    }
    // pytest: "==== 2 failed, 5 passed in 0.12s ====" ; "1 error"
    if let Some((idx, total, failed)) =
        lines
            .iter()
            .copied()
            .enumerate()
            .rev()
            .find_map(|(idx, line)| {
                if !(has_pytest_duration(line)
                    && (line.contains(" passed")
                        || line.contains(" failed")
                        || line.contains(" error")))
                {
                    return None;
                }
                let f = number_before(line, " failed").unwrap_or(0)
                    + number_before(line, " error").unwrap_or(0);
                let p = number_before(line, " passed").unwrap_or(0);
                let s = number_before(line, " skipped").unwrap_or(0);
                (f + p > 0).then_some((idx, Some(p + f + s), Some(f)))
            })
    {
        consider(idx, total, failed);
    }
    // mocha: a line of its own, "  5 passing (12ms)" / "  2 failing"
    let mocha_p = lines
        .iter()
        .copied()
        .enumerate()
        .rev()
        .find_map(|(i, l)| leading_count(l, "passing").map(|n| (i, n)));
    let mocha_f = lines
        .iter()
        .copied()
        .enumerate()
        .rev()
        .find_map(|(i, l)| leading_count(l, "failing").map(|n| (i, n)));
    if mocha_p.is_some() || mocha_f.is_some() {
        let idx = mocha_p
            .map_or(0, |(i, _)| i)
            .max(mocha_f.map_or(0, |(i, _)| i));
        let (p, f) = (mocha_p.map_or(0, |(_, n)| n), mocha_f.map_or(0, |(_, n)| n));
        consider(idx, Some(p + f), Some(f));
    }
    // dotnet: "Failed!  - Failed:     2, Passed:     5, Skipped:     0, Total:     7"
    if let Some((idx, total, failed)) =
        lines
            .iter()
            .copied()
            .enumerate()
            .rev()
            .find_map(|(idx, line)| {
                if !(line.contains("Total:") && line.contains("Failed:")) {
                    return None;
                }
                let total = number_after(line, "Total:")?;
                Some((idx, Some(total), number_after(line, "Failed:")))
            })
    {
        consider(idx, total, failed);
    }
    // JUnit / Maven / Gradle: "Tests run: 7, Failures: 1, Errors: 1, Skipped: 0"
    if let Some((idx, total, failed)) =
        lines
            .iter()
            .copied()
            .enumerate()
            .rev()
            .find_map(|(idx, line)| {
                if !line.contains("Tests run:") {
                    return None;
                }
                let total = number_after(line, "Tests run:")?;
                let f = number_after(line, "Failures:").unwrap_or(0)
                    + number_after(line, "Errors:").unwrap_or(0);
                Some((idx, Some(total), Some(f)))
            })
    {
        consider(idx, total, failed);
    }
    // go test -v: "--- PASS: TestX" / "--- FAIL: TestY"
    let mut go_p = 0usize;
    let mut go_f = 0usize;
    let mut go_last = 0usize;
    for (idx, l) in lines.iter().copied().enumerate() {
        let t = l.trim_start();
        if t.starts_with("--- PASS:") {
            go_p += 1;
            go_last = idx;
        } else if t.starts_with("--- FAIL:") {
            go_f += 1;
            go_last = idx;
        }
    }
    if go_p + go_f > 0 {
        consider(go_last, Some(wide(go_p + go_f)), Some(wide(go_f)));
    }
    best
}

/// The number a line of its own starts with, before `word` ("  5 passing (12ms)").
fn leading_count(line: &str, word: &str) -> Option<u32> {
    let (n, rest) = line.trim().split_once(' ')?;
    if !rest.trim_start().starts_with(word) {
        return None;
    }
    n.parse().ok()
}

/// One `node --test` summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodeSummary {
    tests: u32,
    fail: u32,
    cancelled: u32,
    /// The line the block starts at: test lines above it are the live run output.
    start: usize,
    /// The last line of the summary block: lines after it may hold a failure recap.
    end: usize,
    /// True when the summary block uses Node spec reporter's `ℹ ` prefix (vs TAP `# `).
    spec: bool,
}

/// The label and number of a node summary line: "ℹ tests 7" (spec) or "# tests 7" (TAP).
fn node_summary_line(line: &str) -> Option<(bool, &str, u64)> {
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
    let (spec, rest) = if let Some(r) = t.strip_prefix("ℹ ") {
        (true, r)
    } else {
        (false, t.strip_prefix("# ")?)
    };
    let (label, n) = rest.split_once(' ')?;
    if !LABELS.contains(&label) {
        return None;
    }
    // duration_ms is a decimal: only its presence matters.
    let n = n.trim();
    let whole = n.split('.').next().unwrap_or(n);
    Some((spec, label, whole.parse().ok()?))
}

/// The last contiguous node summary block, when its counts add up.
fn node_summary(text: &str) -> Option<NodeSummary> {
    let lines: Vec<&str> = text.lines().collect();
    let end = lines.iter().rposition(|l| node_summary_line(l).is_some())?;
    let mut start = end;
    while start > 0 && node_summary_line(lines[start - 1]).is_some() {
        start -= 1;
    }
    let mut got: BTreeMap<&str, u64> = BTreeMap::new();
    let mut all_spec = true;
    for l in &lines[start..=end] {
        let (spec, label, n) = node_summary_line(l)?;
        all_spec &= spec;
        if got.insert(label, n).is_some() {
            return None;
        }
    }
    let get = |k: &str| got.get(k).copied();
    let (tests, pass, fail) = (get("tests")?, get("pass")?, get("fail")?);
    let rest: u64 = ["cancelled", "skipped", "todo"]
        .iter()
        .filter_map(|k| get(k))
        .sum();
    if pass + fail + rest != tests || fail > tests {
        return None;
    }
    let small = |n: u64| u32::try_from(n).ok();
    Some(NodeSummary {
        tests: small(tests)?,
        fail: small(fail)?,
        cancelled: small(get("cancelled").unwrap_or(0))?,
        start,
        end,
        spec: all_spec,
    })
}

/// Every test a run names, passing, failing or skipped: from the runner's report when the run
/// has one, else for the runners that print each test they ran (`node --test`, `cargo test`).
/// Empty for the others.
pub fn ran_tests(outcome: &CommandOutcome) -> BTreeSet<String> {
    if let Some(r) = runner_report::usable_report(outcome) {
        return r.names(None);
    }
    let text = outcome.full_text();
    if let Summary::Node(summary) = summary_of(text) {
        return node_results(text, &summary).ran;
    }
    // cargo: "test totals::adds ... ok" (or FAILED, or "ignored[, reason]").
    text.lines()
        .filter_map(|l| {
            let (name, verdict) = l.trim().strip_prefix("test ")?.rsplit_once(" ... ")?;
            let verdict = verdict.trim();
            (verdict == "ok" || verdict == "FAILED" || verdict.starts_with("ignored"))
                .then(|| name.trim().to_owned())
        })
        .collect()
}

/// The tests a run names as skipped, ignored or to do (the runner's report, else `node --test`
/// and `cargo test` output): they ran nothing, so they never pass or fail.
pub fn skipped_tests(outcome: &CommandOutcome) -> BTreeSet<String> {
    if let Some(r) = runner_report::usable_report(outcome) {
        return r.names(Some(Status::Skipped));
    }
    let text = outcome.full_text();
    if let Summary::Node(summary) = summary_of(text) {
        return node_results(text, &summary).skipped;
    }
    text.lines()
        .filter_map(|l| {
            let (name, verdict) = l.trim().strip_prefix("test ")?.rsplit_once(" ... ")?;
            verdict
                .trim()
                .starts_with("ignored")
                .then(|| name.trim().to_owned())
        })
        .collect()
}

/// The leaf tests a `node --test` run names.
struct NodeResults {
    failing: BTreeSet<String>,
    ran: BTreeSet<String>,
    /// The tests the run skipped or marked to do (they ran nothing).
    skipped: BTreeSet<String>,
}

/// The leaf tests `node --test` reports, read above its summary block, with the failing ones
/// supplemented by Node's `ℹ failing tests:` / `✖ failing tests:` recap section (excluding
/// known suite names) so truncated middle output never drops failing leaf names.
fn node_results(text: &str, summary: &NodeSummary) -> NodeResults {
    let all_lines: Vec<&str> = text.lines().collect();
    let lines = &all_lines[..summary.start.min(all_lines.len())];
    // (indent, failed, name) of each result line.
    let mut results: Vec<(usize, bool, String)> = Vec::new();
    let mut skipped: BTreeSet<String> = BTreeSet::new();
    let mut suite_headers: BTreeSet<(usize, String)> = BTreeSet::new();
    let mut suite_names: BTreeSet<String> = BTreeSet::new();
    for l in lines {
        let indent = l.len() - l.trim_start().len();
        let t = l.trim();
        if let Some(suite_name) = t.strip_prefix("▶ ") {
            let s = suite_name.trim();
            if !s.is_empty() {
                suite_headers.insert((indent, s.to_owned()));
                suite_names.insert(s.to_owned());
            }
            continue;
        }
        let parsed = if let Some(rest) = t.strip_prefix("✖ ") {
            Some((true, rest.rsplit_once(" (").map_or(rest, |(n, _)| n)))
        } else if let Some(rest) = t.strip_prefix("✔ ").or_else(|| t.strip_prefix("﹣ ")) {
            Some((false, rest.rsplit_once(" (").map_or(rest, |(n, _)| n)))
        } else if let Some(rest) = t.strip_prefix("not ok ") {
            rest.split_once(" - ").map(|(_, n)| (true, n))
        } else if let Some(rest) = t.strip_prefix("ok ") {
            rest.split_once(" - ").map(|(_, n)| (false, n))
        } else {
            None
        };
        if let Some((failed, name)) = parsed {
            let lower = name.to_ascii_lowercase();
            let directive = lower.contains("# skip") || lower.contains("# todo");
            let name = name.split(" # ").next().unwrap_or(name).trim();
            let marked = t.to_ascii_lowercase();
            if marked.contains("# skip") || marked.contains("# todo") || t.starts_with("﹣ ") {
                skipped.insert(name.to_owned());
            }
            results.push((indent, failed && !directive, name.to_owned()));
        }
    }
    let mut names = BTreeSet::new();
    let mut ran = BTreeSet::new();
    for (i, (indent, failed, name)) in results.iter().enumerate() {
        let suite = (i > 0 && results[i - 1].0 > *indent)
            || suite_headers.contains(&(*indent, name.clone()));
        if name.is_empty() {
            continue;
        }
        if suite {
            suite_names.insert(name.clone());
            continue;
        }
        ran.insert(name.clone());
        if *failed {
            names.insert(name.clone());
        }
    }
    // Also read Node's trailing `ℹ failing tests:` / `✖ failing tests:` recap so leaf failures
    // omitted from the middle of a >2 MiB capture are still recovered consistently with
    // `test_report::parse_failures`. Suite-only names are excluded.
    let recap_start = (summary.end + 1).min(all_lines.len());
    let mut in_recap = false;
    for l in &all_lines[recap_start..] {
        let t = l.trim();
        if t == "ℹ failing tests:" || t == "✖ failing tests:" {
            in_recap = true;
            continue;
        }
        if !in_recap {
            continue;
        }
        if let Some(rest) = t.strip_prefix("✖ ") {
            let raw_name = rest.rsplit_once(" (").map_or(rest, |(n, _)| n);
            let lower = raw_name.to_ascii_lowercase();
            if lower.contains("# skip") || lower.contains("# todo") {
                continue;
            }
            let name = raw_name.split(" # ").next().unwrap_or(raw_name).trim();
            if !name.is_empty() && !suite_names.contains(name) {
                names.insert(name.to_owned());
                ran.insert(name.to_owned());
            }
        }
    }
    NodeResults {
        failing: names,
        ran,
        skipped,
    }
}

/// Whether `line` (already stripped of ANSI escapes) reports a test that passed
/// (`✔ name`, `✓ name`, TAP `ok 3 - name`, Go `ok  \tpkg\t0.1s`, `test x ... ok`,
/// `--- PASS: x`, `PASS file`, pytest `file::test PASSED`). Such a line is never evidence of a
/// broken build, whatever its test's name says: a spreadsheet's test named "a formula reading
/// a syntax error gets the error" passes.
fn reports_a_pass_clean(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('✔')
        || t.starts_with('✓')
        || is_ok_pass_line(t)
        || t.starts_with("--- PASS")
        || t.starts_with("PASS ")
        || (t.starts_with("test ") && t.ends_with(" ... ok"))
        || (t.contains("::") && (t.ends_with(" PASSED") || t.contains(" PASSED [")))
}

/// Whether `t` (already trimmed and ANSI-stripped) is a TAP passing line (`ok <digits>...`)
/// or a Go package pass summary (`ok  \t<pkg>\t0.012s` / `ok\t<pkg>\t(cached)`), never
/// arbitrary prose starting with `"ok "`.
fn is_ok_pass_line(t: &str) -> bool {
    // TAP: `ok <digits>` (e.g. `ok 3 - description`)
    if let Some(rest) = t.strip_prefix("ok ") {
        if rest
            .split_whitespace()
            .next()
            .is_some_and(|tok| !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
    }
    // Go package summary: `ok  \t<pkg>\t0.012s` or `ok\t<pkg>\t(cached)`
    if let Some(after_ok) = t.strip_prefix("ok") {
        if let Some(rest) = after_ok.trim_start_matches(' ').strip_prefix('\t') {
            let mut fields = rest.split('\t').map(str::trim);
            if let (Some(pkg), Some(result)) = (fields.next(), fields.next()) {
                let valid_pkg = !pkg.is_empty() && !pkg.contains(char::is_whitespace);
                let valid_result = result == "(cached)"
                    || (result.ends_with('s')
                        && result.as_bytes().first().is_some_and(u8::is_ascii_digit));
                return valid_pkg && valid_result;
            }
        }
    }
    false
}

/// Whether `line` reports a test that passed (`✔ name`, `ok 3 - name`, `test x ... ok`,
/// `--- PASS: x`, `file::test PASSED`). Strips ANSI escape sequences first.
pub fn reports_a_pass(line: &str) -> bool {
    let cleaned = super::test_report::strip_ansi(line);
    reports_a_pass_clean(cleaned.as_ref())
}

/// `text` stripped of ANSI escape sequences and without the lines that report a passing test
/// ([`reports_a_pass`]): what a diagnostic marker is looked for in.
pub fn without_passes(text: &str) -> String {
    let cleaned = super::test_report::strip_ansi(text);
    cleaned
        .lines()
        .filter(|l| !reports_a_pass_clean(l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `text` (stripped of ANSI escape sequences) holds the marker `sign` as its own word
/// at its start: `"SyntaxError"` is JavaScript's parse error, while `"FormulaSyntaxError"` is
/// a program's own error class that a failing assertion may print.
pub(crate) fn contains_marker(text: &str, sign: &str) -> bool {
    let cleaned = super::test_report::strip_ansi(text);
    let text = cleaned.as_ref();
    let starts_word = sign.chars().next().is_some_and(char::is_alphanumeric);
    text.match_indices(sign).any(|(at, _)| {
        !starts_word
            || text[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// Whether `text` (already processed through [`without_passes`]) shows the tests did not
/// build.
pub(crate) fn has_compile_error(text: &str) -> bool {
    const SIGNS: &[&str] = &[
        "error[E",
        "could not compile",
        "error TS",
        "SyntaxError",
        "Cannot find module",
        "ModuleNotFoundError",
        "ImportError",
        "undefined: ",
        "[build failed]",
        "error CS",
        "COMPILATION ERROR",
    ];
    SIGNS.iter().any(|s| contains_marker(text, s))
}

/// Whether the output shows the tests did not build. Lines that report a passing test are
/// not read ([`without_passes`]).
pub fn compile_error(text: &str) -> bool {
    let text = without_passes(text);
    has_compile_error(&text)
}

const MISSING_CODE_MARKERS: &[&str] = &[
    "error[E0425]",
    "error[E0412]",
    "error[E0432]",
    "error[E0433]",
    "error[E0599]",
    "error[E0560]",
    "error[E0609]",
    "Cannot find module",
    "ERR_MODULE_NOT_FOUND",
    "does not provide an export named",
    "has no exported member",
    "error TS2305",
    "error TS2307",
    "error TS2339",
    "error TS2304",
    "ModuleNotFoundError",
    "ImportError",
    "undefined: ",
    "error CS0246",
    "error CS0103",
    "cannot find symbol",
];

/// Whether a failed build is red's "missing code": the tests name something that does not
/// exist yet (a module, an export, a function), and the test files themselves parse. A
/// syntax error in a test is never missing code.
pub fn missing_code(text: &str) -> bool {
    let text = without_passes(text);
    let text = text.as_str();
    let broken_syntax = text.lines().any(|l| {
        (contains_marker(l, "SyntaxError") && !l.contains("does not provide an export named"))
            || contains_marker(l, "IndentationError")
            || contains_marker(l, "error: expected")
            || contains_marker(l, "error TS1005")
            || contains_marker(l, "syntax error")
    });
    !broken_syntax
        && MISSING_CODE_MARKERS
            .iter()
            .any(|s| contains_marker(text, s))
}

/// Whether a missing-code diagnostic in `text` appears alongside one of `files` (within a small
/// local window around the diagnostic line), so an unrelated mention of a filename elsewhere in a
/// large capture cannot satisfy red's missing-code check.
pub fn output_names_missing_code_file(text: &str, files: &[&str]) -> bool {
    const WINDOW: usize = 8;
    if files.is_empty() {
        return false;
    }
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        if !MISSING_CODE_MARKERS.iter().any(|m| line.contains(m)) {
            continue;
        }
        let lo = idx.saturating_sub(WINDOW);
        let hi = (idx + WINDOW).min(lines.len().saturating_sub(1));
        for ctx in &lines[lo..=hi] {
            if files.iter().any(|f| {
                ctx.contains(*f)
                    || (cfg!(windows) && ctx.replace('\\', "/").contains(&f.replace('\\', "/")))
            }) {
                return true;
            }
        }
    }
    false
}

fn number_before(line: &str, word: &str) -> Option<u32> {
    let at = line.find(word)?;
    let head = line[..at].trim_end();
    let digits: String = head
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

fn number_after(line: &str, label: &str) -> Option<u32> {
    let at = line.find(label)? + label.len();
    let digits: String = line[at..]
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

fn number_in_parens(line: &str) -> Option<u32> {
    let open = line.rfind('(')?;
    let close = line[open..].find(')')? + open;
    line[open + 1..close].trim().parse().ok()
}

/// The failing tests a run names: the runner's report's when the run has one, else read from
/// the output (cargo/libtest, go, pytest, jest, vitest, node, dotnet).
/// Empty when it names none; compare the size with the run's failed count to know the list
/// is complete.
pub fn failing_tests(outcome: &CommandOutcome) -> BTreeSet<String> {
    if let Some(r) = runner_report::usable_report(outcome) {
        return r.names(Some(Status::Failed));
    }
    let text = outcome.full_text();
    if let Summary::Node(summary) = summary_of(text) {
        return node_results(text, &summary).failing;
    }
    let mut names = BTreeSet::new();
    let lines: Vec<&str> = text.lines().collect();
    // cargo: the last "failures:" block lists the failing tests, one per line.
    if let Some(at) = lines.iter().rposition(|l| l.trim() == "failures:") {
        for l in &lines[at + 1..] {
            let t = l.trim();
            if t.starts_with("test result:") {
                break;
            }
            if !t.is_empty() && !t.contains(char::is_whitespace) && !t.starts_with("----") {
                names.insert(t.to_owned());
            }
        }
    }
    for l in &lines {
        let t = l.trim();
        let name = if let Some(rest) = t.strip_prefix("test ") {
            rest.strip_suffix(" ... FAILED").map(str::trim)
        } else if let Some(rest) = t.strip_prefix("--- FAIL: ") {
            rest.rsplit_once(" (")
                .map(|(n, _)| n.trim())
                .or(Some(rest.trim()))
        } else if let Some(rest) = t
            .strip_prefix("FAILED ")
            .or_else(|| t.strip_prefix("ERROR "))
        {
            // pytest short summary: "FAILED tests/test_a.py::test_add - assert 1 == 2"
            Some(rest.split(" - ").next().unwrap_or(rest).trim()).filter(|n| n.contains("::"))
        } else if let Some(rest) = t.strip_prefix("● ") {
            // jest: "● Suite › name"
            Some(rest.trim()).filter(|n| !n.starts_with("Test suite failed"))
        } else if let Some(rest) = t.strip_prefix("FAIL ") {
            // vitest: "FAIL  src/a.test.ts > suite > name"
            Some(rest.trim()).filter(|n| n.contains(" > "))
        } else {
            // dotnet: "Failed Name.Space.Test [12 ms]"
            t.strip_prefix("Failed ")
                .map(|rest| rest.rsplit_once(" [").map_or(rest, |(n, _)| n).trim())
        };
        if let Some(n) = name.filter(|n| !n.is_empty()) {
            names.insert(n.to_owned());
        }
    }
    names
}

/// The tests the added lines declare.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    /// Names exactly as written: a function test (`fn`, `def`, `func`, `void`, `fun`) or a
    /// `test(…)` / `it(…)` / `t.test(…)` title.
    pub names: BTreeSet<String>,
    /// Backtick titles with a `${…}` placeholder: each gives one name per value it runs with.
    pub templates: BTreeSet<String>,
}

/// Parses one or more JS/TS string literals joined by `+` (including across line breaks), e.g.
/// `'part 1 ' +\n 'part 2'`, starting at `start`. Returns `(unescaped_text, is_template)`.
fn parse_js_string_concat(src: &str, mut pos: usize) -> Option<(String, bool)> {
    const MAX_PARTS: usize = 16;
    let bytes = src.as_bytes();
    let mut joined = String::new();
    let mut is_template = false;
    let mut parts = 0usize;
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let quote = *bytes.get(pos)?;
        if !matches!(quote, b'\'' | b'"' | b'`') {
            return None;
        }
        pos += 1;
        let lit_start = pos;
        let mut closed = false;
        while pos < bytes.len() {
            let b = bytes[pos];
            if b == b'\\' {
                pos = (pos + 2).min(bytes.len());
                continue;
            }
            if b == b'\n' && quote != b'`' {
                break;
            }
            if b == quote {
                let raw = &src[lit_start..pos];
                if quote == b'`' && raw.contains("${") {
                    is_template = true;
                }
                joined.push_str(&unescape(raw));
                pos += 1;
                closed = true;
                break;
            }
            pos += 1;
        }
        if !closed {
            return None;
        }
        parts += 1;
        if parts >= MAX_PARTS {
            break;
        }
        let after_lit = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b'+') {
            pos += 1;
        } else {
            let _ = after_lit;
            break;
        }
    }
    Some((joined, is_template))
}

/// The tests the added lines declare (see [`Declared`]).
pub fn declared_tests(added: &str) -> Declared {
    use regex::Regex;
    use std::collections::BTreeMap;
    use std::sync::OnceLock;
    static FN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static BIND_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CALL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static IDENT_ARG_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let fn_re = FN_RE
        .get_or_init(|| Regex::new(r"\b(?:fn|def|func|void|fun)\s+([A-Za-z_][A-Za-z0-9_]*)").ok());
    let bind_re = BIND_RE.get_or_init(|| {
        Regex::new(r"\b(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*").ok()
    });
    let call_re = CALL_RE
        .get_or_init(|| Regex::new(r"\b(?:test|it)(?:\.(?:only|concurrent|failing))?\s*\(").ok());
    let ident_arg_re =
        IDENT_ARG_RE.get_or_init(|| Regex::new(r"^\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*[,)]").ok());

    let mut declared = Declared::default();
    if let Some(re) = fn_re {
        for c in re.captures_iter(added) {
            if let Some(n) = c
                .get(1)
                .map(|m| m.as_str().trim())
                .filter(|n| !n.is_empty())
            {
                declared.names.insert(n.to_owned());
            }
        }
    }

    // Collect simple static string bindings (`const TITLE = 'a' +\n 'b'`) so `test(TITLE, ...)`
    // resolves to its exact literal title (common when linters wrap long test titles).
    let mut bindings: BTreeMap<&str, Vec<(String, bool)>> = BTreeMap::new();
    if let Some(re) = bind_re {
        for c in re.captures_iter(added) {
            let Some(name) = c.get(1).map(|m| m.as_str()) else {
                continue;
            };
            let Some(val_start) = c.get(0).map(|m| m.end()) else {
                continue;
            };
            if let Some(parsed) = parse_js_string_concat(added, val_start) {
                bindings.entry(name).or_default().push(parsed);
            }
        }
    }

    let mut record = |raw: String, is_template: bool| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if is_template {
            declared.templates.insert(trimmed.to_owned());
        } else {
            declared.names.insert(trimmed.to_owned());
        }
    };

    if let Some(re) = call_re {
        for m in re.find_iter(added) {
            let arg_start = m.end();
            if let Some((text, is_template)) = parse_js_string_concat(added, arg_start) {
                record(text, is_template);
            } else if let Some(ident_re) = ident_arg_re {
                if let Some(c) = ident_re.captures(&added[arg_start..]) {
                    if let Some(name) = c.get(1).map(|m| m.as_str()) {
                        if let Some(vals) = bindings.get(name) {
                            for (text, is_template) in vals {
                                record(text.clone(), *is_template);
                            }
                        }
                    }
                }
            }
        }
    }
    declared
}

/// Whether `name`, one of the names red declared, is a test in `text` (the red files as they
/// are now): a title is; a function is when [`function_is_test`] says so wherever `text`
/// declares it. A helper red added (`fn make_board()`) is not.
fn declared_as_test(text: &str, name: &str) -> bool {
    let Ok(re) = regex::Regex::new(&format!(
        r"\b(?:fn|def|func|void|fun)\s+{}\b",
        regex::escape(name)
    )) else {
        return false;
    };
    let mut functions = re.find_iter(text).peekable();
    if functions.peek().is_none() {
        // Not a function: a `test(…)` / `it(…)` title.
        return true;
    }
    functions.any(|m| {
        let at = m.end() - name.len();
        function_is_test(text, at, name)
    })
}

/// Whether the function named `name`, declared at byte `at` of `text`, is a test: under a
/// test attribute or annotation (`#[test]`, `#[tokio::test]`, `@Test`, `[Fact]`, …, on the
/// lines of attributes just above it or before it on its line), or named as a test where the
/// name is the marker (`def test_…`, `func TestX(t *testing.T)`).
fn function_is_test(text: &str, at: usize, name: &str) -> bool {
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = &text[line_start..line_end];
    if name.starts_with("test_") && line.split_whitespace().any(|w| w == "def") {
        return true;
    }
    if name.starts_with("Test") && line.contains("*testing.T") {
        return true;
    }
    let marked = |t: &str| test_markers(t.trim_start()) > 0 || t.contains("#[rstest");
    if marked(&text[line_start..at]) {
        return true;
    }
    // The attribute lines right above (other attributes and comments may sit between).
    text[..line_start]
        .lines()
        .rev()
        .map(str::trim)
        .take_while(|l| {
            l.starts_with("#[") || l.starts_with('@') || l.starts_with('[') || l.starts_with("//")
        })
        .any(marked)
}

/// A quoted title as the test runner prints it, with JavaScript's string escapes read:
/// `\'` is `'`, `\n` a new line, `\t` a tab, `\xNN` and `\uXXXX` / `\u{X…}` the character
/// with that code, and any other escaped character itself. An escape that does not form a
/// character is kept as written.
fn unescape(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let mut chars = after.chars();
        let Some(c) = chars.next() else {
            out.push('\\');
            rest = "";
            break;
        };
        let hex = |digits: &str| {
            u32::from_str_radix(digits, 16)
                .ok()
                .and_then(char::from_u32)
        };
        let (decoded, used): (Option<char>, usize) = match c {
            'n' => (Some('\n'), 1),
            't' => (Some('\t'), 1),
            'r' => (Some('\r'), 1),
            'b' => (Some('\u{8}'), 1),
            'f' => (Some('\u{c}'), 1),
            'v' => (Some('\u{b}'), 1),
            '0' if !after[1..].starts_with(|d: char| d.is_ascii_digit()) => (Some('\0'), 1),
            'x' => (after.get(1..3).filter(|d| d.len() == 2).and_then(hex), 3),
            'u' if after[1..].starts_with('{') => match after[2..].find('}') {
                Some(close) => (hex(&after[2..2 + close]), close + 3),
                None => (None, 0),
            },
            'u' => (after.get(1..5).and_then(hex), 5),
            c => (Some(c), c.len_utf8()),
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &after[used..];
            }
            None => {
                out.push('\\');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The name a failing test has in its file: after the last `::`, ` › ` or ` > `.
pub(crate) fn leaf_of(name: &str) -> &str {
    [" › ", " > ", "::"]
        .iter()
        .fold(name, |n, sep| n.rsplit(sep).next().unwrap_or(n))
        .trim()
}

impl Declared {
    /// Whether a failing test's leaf name (a pytest parameter cut off, and for a dotted name its
    /// last part) is a declared name exactly.
    pub fn exact(&self, name: &str) -> bool {
        let leaf = leaf_of(name);
        let short = leaf.split('[').next().unwrap_or(leaf).trim();
        self.names.contains(short)
            || short
                .rsplit_once('.')
                .is_some_and(|(_, last)| self.names.contains(last))
    }

    /// Whether a failing test's leaf name fits a declared template title. A template can also
    /// fit an old test's name, so [`red_counts`] never lets it claim a test that ran before red.
    /// For a runner that does not print the tests it ran ([`ran_tests`] is empty: Vitest, Jest,
    /// pytest and go test without verbose output), that check has nothing to go on: a template
    /// with a long fixed piece can still claim an old test red broke while a new test passes.
    pub fn template(&self, name: &str) -> bool {
        // A template's run-time names may hold `[` or `.`, so it is matched on the whole leaf.
        let leaf = leaf_of(name);
        self.templates.iter().any(|t| fits_template(t, leaf))
    }
}

/// Whether a failing test is one of `declared`, by name or by template.
pub fn named_in(name: &str, declared: &Declared) -> bool {
    declared.exact(name) || declared.template(name)
}

/// Letters and digits one fixed piece of a template title (the text before the first
/// placeholder, between two, or after the last) needs before the title can stand for tests.
/// One contiguous piece, not a total over pieces: a piece is what anchors a name to the title,
/// while the same count scattered over pieces (`` `a${w}a${x}a${y}…` ``) fits almost any name.
/// 8 is a chosen floor, not a derived one; a title below it is refused, never guessed.
const MIN_TEMPLATE_FIXED: usize = 8;

/// Whether `name` is what template title `template` gives for some values: its fixed text, in
/// order, from start to end, with at least one character for each `${…}`. A title with too
/// little fixed text, or an unclosed `${`, names no test.
fn fits_template(template: &str, name: &str) -> bool {
    let mut fixed: Vec<&str> = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("${") {
        let Some(close) = rest[open..].find('}') else {
            return false;
        };
        fixed.push(&rest[..open]);
        rest = &rest[open + close + 1..];
    }
    fixed.push(rest);
    let anchor = fixed
        .iter()
        .map(|f| f.chars().filter(|c| c.is_alphanumeric()).count())
        .max()
        .unwrap_or(0);
    if anchor < MIN_TEMPLATE_FIXED {
        return false;
    }
    let (first, last) = (fixed[0], fixed[fixed.len() - 1]);
    let Some(mut middle) = name.strip_prefix(first).and_then(|n| n.strip_suffix(last)) else {
        return false;
    };
    // Each fixed piece between placeholders comes after at least one character.
    for piece in &fixed[1..fixed.len() - 1] {
        let Some(c) = middle.chars().next() else {
            return false;
        };
        let after = &middle[c.len_utf8()..];
        let Some(at) = after.find(piece) else {
            return false;
        };
        middle = &after[at + piece.len()..];
    }
    !middle.is_empty()
}

/// Why red's new tests fail, when every one of them does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counted {
    /// They fail on an assertion.
    Assertion,
    /// They do not build because what they test does not exist yet.
    MissingCode,
}

/// Why red is refused before its tests are counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A test that was there before now fails: the newly failing tests red's added lines do
    /// not declare.
    OldTestBroke { undeclared: Vec<String> },
    /// Fewer of the existing tests ran.
    OldTestMissing,
    /// The run does not name every failing test, so new and old cannot be told apart.
    Unnamed,
}

/// What red's test run shows against the run before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedCounts {
    /// No readable run before or after red: nothing to measure.
    Unread,
    /// Red added `written` tests and `failed` of them fail, for `reason`.
    Counted {
        written: u32,
        failed: u32,
        reason: Counted,
    },
    /// Red added `written` tests (by the totals) and was refused; none of its tests count.
    Refused { written: u32, reason: Refusal },
    /// Old tests in files red never changed fail in red's run after passing before it, and red
    /// changed only tests: they are re-run once at baseline ([`BaselineRerun`]) before red is
    /// judged. The driver always measures again with the re-run, so no receipt holds this.
    RerunNeeded {
        written: u32,
        old_failing: Vec<String>,
    },
}

impl RedCounts {
    pub fn tests_written(&self) -> Option<u32> {
        match self {
            RedCounts::Unread => None,
            RedCounts::Counted { written, .. }
            | RedCounts::Refused { written, .. }
            | RedCounts::RerunNeeded { written, .. } => Some(*written),
        }
    }

    pub fn tests_failed(&self) -> Option<u32> {
        match self {
            RedCounts::Unread | RedCounts::RerunNeeded { .. } => None,
            RedCounts::Counted { failed, .. } => Some(*failed),
            RedCounts::Refused { .. } => Some(0),
        }
    }

    /// The receipt's reason, from its closed set ([`super::coding::FAIL_REASONS`]): a
    /// refusal is `test_error`, and its own reason reaches the next attempt as a note
    /// ([`refusal_note`]).
    pub fn receipt_reason(&self) -> &'static str {
        match self {
            RedCounts::Counted {
                reason: Counted::Assertion,
                ..
            } => "assertion",
            RedCounts::Counted {
                reason: Counted::MissingCode,
                ..
            } => "missing_code",
            RedCounts::Unread | RedCounts::Refused { .. } | RedCounts::RerunNeeded { .. } => {
                "test_error"
            }
        }
    }

    /// The reason as a label (for logs and tests).
    pub fn reason(&self) -> &'static str {
        match self {
            RedCounts::Unread => "test_error",
            RedCounts::RerunNeeded { .. } => "rerun_needed",
            RedCounts::Counted { .. } => self.receipt_reason(),
            RedCounts::Refused { reason, .. } => match reason {
                Refusal::OldTestBroke { .. } => "old_test_broke",
                Refusal::OldTestMissing => "old_test_missing",
                Refusal::Unnamed => "unnamed",
            },
        }
    }

    /// The newly failing tests red did not declare (for an old test it broke).
    pub fn undeclared(&self) -> &[String] {
        match self {
            RedCounts::Refused {
                reason: Refusal::OldTestBroke { undeclared },
                ..
            } => undeclared,
            RedCounts::Unread
            | RedCounts::Counted { .. }
            | RedCounts::RerunNeeded { .. }
            | RedCounts::Refused {
                reason: Refusal::OldTestMissing | Refusal::Unnamed,
                ..
            } => &[],
        }
    }
}

/// What red is judged on, all measured here.
#[derive(Debug, Clone, Copy)]
pub struct RedInput<'a> {
    pub baseline: &'a RunCounts,
    pub after: &'a RunCounts,
    /// The failing tests each run names.
    pub baseline_failing: Option<&'a BTreeSet<String>>,
    /// Every test the run before red names ([`ran_tests`]): none of them is new.
    pub baseline_ran: Option<&'a BTreeSet<String>>,
    pub after_failing: &'a BTreeSet<String>,
    /// Test markers red added, and the lines it added, in the files it changed.
    pub added_markers: u32,
    pub added_text: &'a str,
    /// The base version of the files red changed. A title declared there names an old test,
    /// for a runner that does not print the tests it ran too (Jest, Vitest, pytest and go test
    /// without verbose output leave [`RedInput::baseline_ran`] empty).
    pub before_text: &'a str,
    /// The files red changed, as they are after red: whether a function it declared is a test
    /// is read from the lines around it, which `added_text` may not hold.
    pub after_text: &'a str,
    /// Red changed test files only (production code is as it was).
    pub only_tests_changed: bool,
    /// The failed build names a file red changed.
    pub output_names_red_file: bool,
    /// The old tests' run at baseline, once [`RedCounts::RerunNeeded`] asked for it.
    pub baseline_rerun: Option<&'a BaselineRerun>,
    /// The tests the plan marks as guards ([`plan_guards`]): red does not make them fail.
    pub guards: &'a BTreeSet<String>,
    /// Every test red's run names ([`ran_tests`]), when its runner prints each test it ran:
    /// then a guard counts as written only when it ran.
    pub after_ran: Option<&'a BTreeSet<String>>,
}

/// The run of the test command once more at baseline, in a scratch checkout of the base commit
/// with the run worktree's dependency folders (never in the run worktree itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaselineRerun {
    /// It ran, and its failing list is complete (its own count says so).
    Ran { failing: BTreeSet<String> },
    /// It could not be made or read; red is judged as before (`old_test_broke`). `reason` is a
    /// closed code (it goes in events); `detail` says more and stays in the run's data.
    Skipped {
        reason: &'static str,
        detail: String,
    },
}

/// The tests a plan marks as guards: each `acceptanceTests` entry with `"constraint": true`.
/// Only a marked entry is one; nothing infers it.
pub fn plan_guards(plan: &serde_json::Value) -> BTreeSet<String> {
    plan["acceptanceTests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["constraint"] == serde_json::Value::Bool(true))
        .filter_map(|e| e["test"].as_str())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The guards a run shows failing (green must leave every guard passing).
pub fn failing_guards(guards: &BTreeSet<String>, failing: &BTreeSet<String>) -> Vec<String> {
    let marked = Declared {
        names: guards.clone(),
        templates: BTreeSet::new(),
    };
    failing
        .iter()
        .filter(|n| marked.exact(n))
        .cloned()
        .collect()
}

/// The note green's next attempt gets when a guard fails after it.
pub fn failing_guards_note(failing: &[String]) -> String {
    let names: Vec<String> = failing.iter().map(|n| format!("`{n}`")).collect();
    format!("These tests check what the plan marks as constraints, and they fail after this step: {}. They passed before the change; make the change without breaking them.", names.join(", "))
}

impl BaselineRerun {
    /// The re-run's result: `Ran` only when it finished and its failing list is complete by its
    /// own count,
    /// so a test missing from it is one that passed.
    pub fn from_outcome(outcome: &CommandOutcome) -> Self {
        // A run stopped at its time limit did not finish: a test it never reached is not one
        // that passed.
        if outcome.timed_out {
            return BaselineRerun::Skipped {
                reason: "timed_out",
                detail: "the run at baseline hit its time limit".into(),
            };
        }
        let counts = parse_counts(outcome);
        let failing = failing_tests(outcome);
        match complete(Some(&failing), counts.failed) {
            Some(names) => BaselineRerun::Ran {
                failing: names.clone(),
            },
            None => BaselineRerun::Skipped {
                reason: "incomplete",
                detail: "the run at baseline did not name all its failing tests".into(),
            },
        }
    }
}

/// The most test names one measured-inputs event lists for each of failing and passing.
pub const MAX_MEASURED_NAMES: usize = 200;
/// The most bytes of a run's output one measured-inputs event keeps (its end).
pub const MAX_MEASURED_TAIL_BYTES: usize = 8 * 1024;

/// What Tamma read from one of its own test runs, as the run's data keeps it: the failing and
/// passing tests by name and count, where they came from (`source`: `report`, the runner's
/// machine-readable report, with `runner` naming it; `heuristic`, lines read from its output),
/// the skipped tests, and the end of the output, redacted for secrets, with paths under `root`
/// made relative.
pub fn measured_inputs(outcome: &CommandOutcome, root: &Path) -> serde_json::Value {
    let counts = parse_counts(outcome);
    let failing = failing_tests(outcome);
    let ran = ran_tests(outcome);
    let skipped = skipped_tests(outcome);
    let passing: Vec<&String> = ran
        .iter()
        .filter(|n| !failing.contains(*n) && !skipped.contains(*n))
        .collect();
    let (source, runner) = runner_report::source_of(outcome);
    let first = |names: Vec<&String>| -> Vec<String> {
        names
            .into_iter()
            .take(MAX_MEASURED_NAMES)
            .map(|n| tamma_core::redact::redact(n))
            .collect()
    };
    serde_json::json!({
        "source": source,
        "runner": runner,
        "total": counts.total,
        "failedCount": counts.failed,
        "failing": first(failing.iter().collect()),
        "failingNamed": failing.len(),
        "passing": first(passing.clone()),
        "passingNamed": passing.len(),
        "skipped": first(skipped.iter().collect()),
        "skippedNamed": skipped.len(),
        "exitCode": outcome.exit_code,
        "timedOut": outcome.timed_out,
        "tail": measured_tail(outcome.full_text(), root),
    })
}

/// What an event may carry of [`measured_inputs`]: the counts, the source and how the run
/// ended, never a test name or the output (those stay in the run's data).
pub fn measured_counts(inputs: &serde_json::Value) -> serde_json::Value {
    let mut counts = serde_json::Map::new();
    for key in [
        "source",
        "runner",
        "total",
        "failedCount",
        "failingNamed",
        "passingNamed",
        "skippedNamed",
        "exitCode",
        "timedOut",
    ] {
        if let Some(v) = inputs.get(key) {
            counts.insert(key.to_owned(), v.clone());
        }
    }
    serde_json::Value::Object(counts)
}

/// The end of a run's output for the run's data: at most [`MAX_MEASURED_TAIL_BYTES`], paths under
/// `root` relative to it, then secrets and other local paths redacted.
fn measured_tail(text: &str, root: &Path) -> String {
    let mut start = text.len().saturating_sub(MAX_MEASURED_TAIL_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut tail = text[start..].to_owned();
    let root = root.to_string_lossy();
    if !root.is_empty() {
        tail = tail.replace(&format!("{}/", root.trim_end_matches('/')), "");
    }
    let tail = tamma_core::redact::redact(&tail);
    tamma_core::redact::redact_local_paths(&tail).into_owned()
}

/// How many tests a note names before it says how many more there are.
const NAMED_IN_NOTE: usize = 10;
/// How many characters of one test name a note keeps.
const NAME_CHARS_IN_NOTE: usize = 120;

/// A test name as a note shows it: redacted as the activity records redact text
/// ([`tamma_core::redact::redact`]), on one line, with no backticks and no control, format or
/// separator characters (BiDi controls, zero-width characters, U+2028/U+2029, the BOM), at most
/// [`NAME_CHARS_IN_NOTE`] characters. A note carries test names only, never the output around
/// them.
fn note_name(name: &str) -> String {
    use regex::Regex;
    use std::sync::OnceLock;
    static HIDDEN: OnceLock<Regex> = OnceLock::new();
    let hidden = HIDDEN.get_or_init(|| {
        Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}`]").expect("a valid literal pattern")
    });
    let redacted = tamma_core::redact::redact(name);
    let clean = hidden.replace_all(&redacted, " ");
    let clean = clean.trim();
    if clean.chars().count() > NAME_CHARS_IN_NOTE {
        let cut: String = clean.chars().take(NAME_CHARS_IN_NOTE).collect();
        format!("{cut}…")
    } else {
        clean.to_owned()
    }
}

/// The first [`NAMED_IN_NOTE`] items, then "and K more".
fn name_list(items: Vec<String>) -> String {
    let more = items.len().saturating_sub(NAMED_IN_NOTE);
    let mut shown: Vec<String> = items.into_iter().take(NAMED_IN_NOTE).collect();
    if more > 0 {
        shown.push(format!("and {more} more"));
    }
    shown.join(", ")
}

/// Why red was refused, for the next attempt (the receipt says `test_error`).
pub fn refusal_note(rc: &RedCounts) -> Option<String> {
    let RedCounts::Refused { reason, .. } = rc else {
        return None;
    };
    Some(match reason {
        Refusal::OldTestBroke { undeclared } => {
            let names = undeclared.iter().map(|n| format!("`{}`", note_name(n))).collect();
            format!("These failing tests are not titles the new tests declare, so Tamma counts them as tests that were there before red and now fail: {}. Red adds failing tests only: leave the existing tests and the code as they were. If one of these is a new test, declare it with a title that gives exactly this name; a title an existing test already has names that test, not a new one.", name_list(names))
        }
        Refusal::OldTestMissing => "Fewer of the existing tests ran after red than before. Red adds tests only: do not remove, rename or skip existing ones.".into(),
        Refusal::Unnamed => "Tamma could not name every failing test from the test run, so it cannot tell new tests from old ones. Keep each new test a plain named test case (no nested subtests).".into(),
    })
}

/// The note for red's next attempt, naming the tests Tamma's own runs name: for a refusal,
/// [`refusal_note`], with the existing tests that no longer ran when fewer did; for new tests
/// that already pass, each passing test red's run names, as a new test that passes without the
/// change or an old test. `after_ran` and `after_skipped` are [`ran_tests`] and
/// [`skipped_tests`] of the run after red: a skipped test never passed. Nothing is run
/// again, and a runner that does not print the tests it ran leaves only the counts.
pub fn red_note(
    rc: &RedCounts,
    inp: &RedInput,
    after_ran: &BTreeSet<String>,
    after_skipped: &BTreeSet<String>,
) -> Option<String> {
    // Which tests ran before red is known only when that run named them, or ran none.
    let before = inp
        .baseline_ran
        .filter(|r| !r.is_empty() || inp.baseline.total == Some(0));
    match rc {
        RedCounts::Refused {
            reason: Refusal::OldTestMissing,
            ..
        } => {
            let base = refusal_note(rc)?;
            let missing: Vec<String> = match before {
                Some(b) if !after_ran.is_empty() => b
                    .difference(after_ran)
                    .map(|n| format!("`{}`", note_name(n)))
                    .collect(),
                _ => Vec::new(),
            };
            Some(if missing.is_empty() {
                base
            } else {
                format!(
                    "{base} These existing tests ran before red and did not run after it: {}.",
                    name_list(missing)
                )
            })
        }
        RedCounts::Refused { .. } => refusal_note(rc),
        RedCounts::Counted {
            written, failed, ..
        } if failed < written => {
            let before = before?;
            let declared = declared_tests(inp.added_text);
            // A guard the plan marks passes before and after the change: never named here.
            let marked = Declared {
                names: inp.guards.clone(),
                templates: BTreeSet::new(),
            };
            let passing: Vec<&String> = after_ran
                .iter()
                .filter(|n| {
                    !inp.after_failing.contains(*n)
                        && !after_skipped.contains(*n)
                        && !marked.exact(n)
                })
                .collect();
            let new = passing.iter().filter(|n| !before.contains(**n)).map(|n| {
                format!(
                    "`{}` (a new test that passes without the change)",
                    note_name(n)
                )
            });
            let old = passing
                .iter()
                .filter(|n| before.contains(**n) && declared.exact(n))
                .map(|n| format!("`{}` (an old test: it ran before red too)", note_name(n)));
            let named: Vec<String> = new.chain(old).collect();
            (!named.is_empty()).then(|| {
                format!(
                    "These tests pass in Tamma's run after red, so they do not show the change is needed: {}. Make each new test fail until the task is done; add new tests rather than reusing old ones.",
                    name_list(named)
                )
            })
        }
        // The driver re-runs at baseline and judges red again before any note is given.
        RedCounts::Unread | RedCounts::RerunNeeded { .. } | RedCounts::Counted { .. } => None,
    }
}

/// Why red's measured result is not accepted, with what the person is told about it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum RedRefusal {
    NoNewTests,
    TestsAlreadyPass {
        passing: u32,
        written: u32,
    },
    OldTestBroke {
        undeclared: usize,
    },
    OldTestMissing,
    Unnamed,
    TestError,
    /// Counts, but no changed test file or no test report to check them against.
    NoEvidence,
}

impl RedRefusal {
    /// The closed code the card and the event carry.
    pub fn code(&self) -> &'static str {
        match self {
            RedRefusal::NoNewTests => "no_new_tests",
            RedRefusal::TestsAlreadyPass { .. } => "tests_already_pass",
            RedRefusal::OldTestBroke { .. } => "old_test_broke",
            RedRefusal::OldTestMissing => "old_test_missing",
            RedRefusal::Unnamed => "unnamed",
            RedRefusal::TestError => "test_error",
            RedRefusal::NoEvidence => "no_evidence",
        }
    }

    /// The refusal in words for the person.
    pub fn text(&self) -> String {
        match self {
            RedRefusal::NoNewTests => "the test run has no new tests".into(),
            RedRefusal::TestsAlreadyPass { passing, written } => format!(
                "{passing} of the {written} new tests already pass, so they do not show the change is needed"
            ),
            RedRefusal::OldTestBroke { undeclared: 1 } => "1 failing test in the run is not a test the new tests declare, so Tamma counted it as an existing test that broke".into(),
            RedRefusal::OldTestBroke { undeclared } => format!("{undeclared} failing tests in the run are not tests the new tests declare, so Tamma counted them as existing tests that broke"),
            RedRefusal::OldTestMissing => "fewer of the existing tests ran after the new tests were added".into(),
            RedRefusal::Unnamed => "Tamma could not name every failing test in the run, so it could not tell the new tests from the old ones".into(),
            RedRefusal::TestError => "Tamma could not read how many tests ran and failed".into(),
            RedRefusal::NoEvidence => "Tamma found no changed test file or no test report to check the new tests against, or more new tests failed than were added".into(),
        }
    }
}

/// Why red's measured result is not accepted, or `None` when it is. The agent's next attempt
/// is judged by [`super::coding::red_verdict`] on the receipt built from `rc`: no counts is
/// "no run evidence", a refusal is a wrong reason, and counted tests get
/// [`super::coding::counted_verdict`], the same function this reads, so the card, the event and
/// the agent always agree. `hashed` and `reported`: red changed a file Tamma hashed, and the
/// run left a test report.
pub fn red_refusal(rc: &RedCounts, hashed: bool, reported: bool) -> Option<RedRefusal> {
    use super::coding::{counted_verdict, CountedVerdict};
    Some(match rc {
        RedCounts::Unread | RedCounts::RerunNeeded { .. } => RedRefusal::TestError,
        RedCounts::Refused { reason, .. } => match reason {
            Refusal::OldTestBroke { undeclared } => RedRefusal::OldTestBroke {
                undeclared: undeclared.len(),
            },
            Refusal::OldTestMissing => RedRefusal::OldTestMissing,
            Refusal::Unnamed => RedRefusal::Unnamed,
        },
        RedCounts::Counted {
            written, failed, ..
        } => match counted_verdict(*written, *failed, hashed, reported) {
            CountedVerdict::Accepted { .. } => return None,
            CountedVerdict::NoNewTests => RedRefusal::NoNewTests,
            CountedVerdict::AlreadyPassing { written, failed } => RedRefusal::TestsAlreadyPass {
                passing: written - failed,
                written,
            },
            CountedVerdict::Unchecked => RedRefusal::NoEvidence,
        },
    })
}

/// A failing list the run's own count shows is complete.
fn complete(names: Option<&BTreeSet<String>>, failed: Option<u32>) -> Option<&BTreeSet<String>> {
    static EMPTY: BTreeSet<String> = BTreeSet::new();
    match (names, failed) {
        (_, Some(0)) => Some(&EMPTY),
        (Some(n), Some(f)) if u32::try_from(n.len()).ok() == Some(f) => Some(n),
        _ => None,
    }
}

/// Whether a failing test's name is a test file's path, as a runner names a file that failed
/// to load ("test/sort.test.js").
fn is_test_file_path(name: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        ".js", ".mjs", ".cjs", ".jsx", ".ts", ".mts", ".cts", ".tsx", ".py", ".rb",
    ];
    !name.chars().any(char::is_whitespace)
        && (name.contains('/') || name.contains('\\'))
        && EXTENSIONS.iter().any(|e| name.ends_with(e))
}

pub fn red_counts(inp: &RedInput) -> RedCounts {
    let (baseline, after) = (inp.baseline, inp.after);
    let none = RedCounts::Unread;
    // No readable run before red: nothing to measure against.
    let (Some(before_total), Some(_)) = (baseline.total, baseline.failed) else {
        return none;
    };
    if let (Some(total), Some(_)) = (after.total, after.failed) {
        let refuse = |reason| RedCounts::Refused {
            written: total.saturating_sub(before_total),
            reason,
        };
        if total < before_total {
            return refuse(Refusal::OldTestMissing);
        }
        let written = total - before_total;
        let (Some(before), Some(now)) = (
            complete(inp.baseline_failing, baseline.failed),
            complete(Some(inp.after_failing), after.failed),
        ) else {
            return refuse(Refusal::Unnamed);
        };
        // By name: every test failing now that did not before must be one red declared.
        let declared = declared_tests(inp.added_text);
        let new: Vec<&String> = now.difference(before).collect();
        // A test that ran before red is never red's, whatever title red's lines give: a
        // template may fit its name, and red may declare its title again.
        let existing = declared_tests(inp.before_text);
        let ran_before =
            |n: &str| inp.baseline_ran.is_some_and(|r| r.contains(n)) || named_in(n, &existing);
        // Both runs read from the runner's report: it lists every test each run had, so a
        // newly failing test is an old one exactly when the run before red reported it.
        let from_reports = [inp.baseline, inp.after]
            .iter()
            .all(|c| c.source.as_deref() == Some(runner_report::REPORT));
        // A test file red added that cannot load because the code it imports is not written
        // yet: the runner names the file as one failing test ("✖ test/sort.test.js"). That is
        // red failing for the right reason, not an old test it broke.
        let cannot_load = after.missing_code && inp.output_names_red_file;
        let undeclared: Vec<String> = match inp.baseline_ran.filter(|_| from_reports) {
            Some(ran) => new
                .iter()
                .filter(|n| ran.contains(n.as_str()))
                .map(|n| (*n).clone())
                .collect(),
            None => new
                .iter()
                .filter(|n| !(named_in(n, &declared) && !ran_before(n)))
                .filter(|n| !(cannot_load && is_test_file_path(n) && !ran_before(n)))
                .map(|n| (*n).clone())
                .collect(),
        };
        // Old tests that fail at baseline too: the environment's, not red's.
        let mut environment: BTreeSet<&str> = BTreeSet::new();
        if !undeclared.is_empty() {
            match inp.baseline_rerun {
                // Red changed only tests, and no file it changed declares these: re-run them
                // once at baseline before judging red.
                None if inp.only_tests_changed
                    && !undeclared.iter().any(|n| named_in(n, &existing)) =>
                {
                    return RedCounts::RerunNeeded {
                        written,
                        old_failing: undeclared,
                    };
                }
                Some(BaselineRerun::Ran { failing }) => {
                    let broke: Vec<String> = undeclared
                        .iter()
                        .filter(|n| !failing.contains(*n))
                        .cloned()
                        .collect();
                    if !broke.is_empty() {
                        return refuse(Refusal::OldTestBroke { undeclared: broke });
                    }
                    environment.extend(undeclared.iter().map(String::as_str));
                }
                _ => return refuse(Refusal::OldTestBroke { undeclared }),
            }
        }
        // A new file the runner names as a passing test is a file under the test folder with
        // no tests of its own (`node --test` runs every file there): a helper red added, not a
        // test it wrote that already passes.
        let helpers = inp
            .after_ran
            .map(|ran| {
                ran.iter()
                    .filter(|n| {
                        is_test_file_path(n)
                            && !now.contains(*n)
                            && !ran_before(n)
                            && !named_in(n, &declared)
                    })
                    .count()
            })
            .unwrap_or(0);
        let written = written.saturating_sub(u32::try_from(helpers).unwrap_or(u32::MAX));
        // Guards red wrote are written, but they are not tests red makes fail.
        let marked = Declared {
            names: inp.guards.clone(),
            templates: BTreeSet::new(),
        };
        let guards_written = inp
            .guards
            .iter()
            .filter(|g| guard_written(inp, &declared, g))
            .count();
        let written = written.saturating_sub(u32::try_from(guards_written).unwrap_or(u32::MAX));
        let ours = new
            .iter()
            .filter(|n| !environment.contains(n.as_str()) && !marked.exact(n))
            .count();
        let ours = u32::try_from(ours).unwrap_or(u32::MAX);
        if ours > written {
            return refuse(Refusal::OldTestMissing);
        }
        return RedCounts::Counted {
            written,
            failed: ours,
            reason: Counted::Assertion,
        };
    }
    // The tests do not build: missing code only when the build was fine before red, the
    // failure is a missing symbol (the tests themselves parse), and it is red's (it changed
    // only tests, or the build names a file it changed).
    if after.compile_error
        && after.missing_code
        && inp.added_markers > 0
        && !baseline.compile_error
        && (inp.only_tests_changed || inp.output_names_red_file)
    {
        return RedCounts::Counted {
            written: inp.added_markers,
            failed: inp.added_markers,
            reason: Counted::MissingCode,
        };
    }
    none
}

/// The tests red's added lines declare that its run does not show failing, as the test files
/// name them (a template by its title), for the note that sends red back. A declared name that
/// ran before red is an old test red touched, not a new one.
/// Whether red wrote guard `g` as a new test its run counts: declared on a line that is not
/// a comment, as a test (not a helper function), not run before red (matched as the runner
/// names it, with a suite prefix), and, when red's run names each test it ran, run there.
/// Only such a guard is taken out of the tests red wrote; any other would hide a new test
/// that already passes.
fn guard_written(inp: &RedInput, declared: &Declared, g: &str) -> bool {
    let one = Declared {
        names: BTreeSet::from([g.to_owned()]),
        templates: BTreeSet::new(),
    };
    let ran_in =
        |set: Option<&BTreeSet<String>>| set.is_some_and(|r| r.iter().any(|n| one.exact(n)));
    declared.names.contains(g)
        && declared_on_a_live_line(inp.added_text, g)
        && declared_as_test(inp.after_text, g)
        && !ran_in(inp.baseline_ran)
        && !named_in(g, &declared_tests(inp.before_text))
        && match inp.after_ran.filter(|r| !r.is_empty()) {
            Some(ran) => ran_in(Some(ran)),
            None => true,
        }
}

/// Whether `text` declares `name` ([`declared_tests`]) on a line that is not a comment.
fn declared_on_a_live_line(text: &str, name: &str) -> bool {
    text.lines().any(|line| {
        let t = line.trim_start();
        let comment = ["//", "#", "/*", "*", "--"]
            .iter()
            .any(|c| t.starts_with(c) && !t.starts_with("#["));
        !comment && declared_tests(line).names.contains(name)
    })
}

/// The new tests that already pass after red, by the runner's reports: every test red's run
/// reports passing (not failing, not skipped) that the run before red did not report, guards
/// the plan marks left out. `None` unless both runs were read from a report (then
/// [`passing_new_tests`] reads red's added lines instead).
pub fn report_passing_new(
    after: &CommandOutcome,
    baseline: &RunCounts,
    baseline_ran: Option<&BTreeSet<String>>,
    guards: &BTreeSet<String>,
) -> Option<Vec<String>> {
    let report = runner_report::usable_report(after)?;
    if baseline.source.as_deref() != Some(runner_report::REPORT) {
        return None;
    }
    let before = baseline_ran?;
    let marked = Declared {
        names: guards.clone(),
        templates: BTreeSet::new(),
    };
    Some(
        report
            .names(Some(Status::Passed))
            .into_iter()
            .filter(|n| !before.contains(n) && !marked.exact(n))
            .collect(),
    )
}

pub fn passing_new_tests(inp: &RedInput) -> Vec<String> {
    let declared = declared_tests(inp.added_text);
    let existing = declared_tests(inp.before_text);
    let failing: Vec<&str> = inp.after_failing.iter().map(|n| leaf_of(n)).collect();
    // When the run names the tests it ran, only a test it ran can pass: a test in a file that
    // did not load never ran. Tabby i21t: red's note said "1 of the 26 new tests already
    // passes" and named 31, most of them in a file that failed to import `repriceExpense`;
    // the agent rewrote them all (26 new tests became 51) and the same one passed again.
    let ran = inp.after_ran.filter(|r| !r.is_empty());
    let ran_before = |d: &str| {
        let one = Declared {
            names: BTreeSet::from([d.to_owned()]),
            templates: BTreeSet::new(),
        };
        named_in(d, &existing)
            || inp
                .baseline_ran
                .is_some_and(|r| r.iter().any(|n| one.exact(n)))
    };
    let names = declared.names.iter().filter(|d| {
        let one = Declared {
            names: BTreeSet::from([(*d).clone()]),
            templates: BTreeSet::new(),
        };
        !inp.guards.contains(*d)
            && !inp.after_failing.iter().any(|n| one.exact(n))
            && ran.is_none_or(|r| r.iter().any(|n| one.exact(n)))
            && !ran_before(d)
            && declared_as_test(inp.after_text, d)
    });
    let templates = declared.templates.iter().filter(|t| {
        !failing.iter().any(|leaf| fits_template(t, leaf))
            && ran.is_none_or(|r| r.iter().any(|n| fits_template(t, leaf_of(n))))
    });
    names.chain(templates).cloned().collect()
}

/// How many test cases a file's text declares (by the common markers).
pub fn test_markers(text: &str) -> u32 {
    let mut n = 0u32;
    for line in text.lines() {
        let t = line.trim_start();
        let hit = t.starts_with("#[test]")
            || t.starts_with("#[tokio::test")
            || t.starts_with("it(")
            || t.starts_with("test(")
            || t.starts_with("await test(")
            || t.starts_with("await t.test(")
            || t.starts_with("it.each")
            || t.starts_with("test.each")
            || t.starts_with("def test_")
            || t.starts_with("async def test_")
            || (t.starts_with("func Test") && t.contains("*testing.T"))
            || t.starts_with("[Fact")
            || t.starts_with("[Theory")
            || t.starts_with("@Test");
        if hit {
            n = n.saturating_add(1);
        }
    }
    n
}

/// The worktree's changed files with a hash of each one's content (`git status`, untracked
/// files included, paths relative to the worktree). A deleted file hashes as `deleted`, and so
/// does a nested repository that changed.
pub fn dirty_files(git: &tamma_git::Git, root: &Path) -> Vec<(String, String)> {
    try_dirty_files(git, root).unwrap_or_default()
}

/// [`dirty_files`], or `None` when `git status` fails: an empty list then is no record.
pub fn try_dirty_files(git: &tamma_git::Git, root: &Path) -> Option<Vec<(String, String)>> {
    let out = git
        .cmd(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))?;
    let mut files = BTreeMap::new();
    for entry in out.stdout.split(|b| *b == 0).filter(|e| e.len() > 3) {
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        let hash = match std::fs::read(root.join(&path)) {
            Ok(bytes) => sha256_hex(&bytes),
            Err(_) => "deleted".to_owned(),
        };
        files.insert(path, hash);
    }
    // `git status` does not look inside nested repositories (their own settings name programs).
    for nested in tamma_git::nested::changed(git, root, true).unwrap_or_default() {
        files.insert(nested.to_string_lossy().into_owned(), "deleted".to_owned());
    }
    Some(files.into_iter().collect())
}

/// Deterministic SHA-256 fingerprint of the entire worktree state (`HEAD` OID + every staged,
/// unstaged, and untracked non-ignored file's status, native path bytes, executable mode bit,
/// and contents/symlink target bytes). Returns `None` (fail closed) if `git` fails, a nested
/// repository has changes, a path cannot be represented natively, or a dirty file cannot be
/// read cleanly, so callers re-run checks instead of reusing a stale result.
pub fn worktree_code_fingerprint(git: &tamma_git::Git, root: &Path) -> Option<String> {
    let head = git
        .cmd(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .run()
        .ok()?;
    if head.code != Some(0) {
        return None;
    }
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
        .ok()?;
    if status.code != Some(0) {
        return None;
    }
    if !tamma_git::nested::changed(git, root, true).ok()?.is_empty() {
        return None;
    }
    let mut entries: Vec<(Vec<u8>, [u8; 2], String)> = Vec::new();
    for entry in status.stdout.split(|b| *b == 0).filter(|e| e.len() > 3) {
        let code = [entry[0], entry[1]];
        let path_bytes = &entry[3..];
        #[cfg(unix)]
        let rel_path = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(path_bytes))
        };
        #[cfg(not(unix))]
        let rel_path = Path::new(std::str::from_utf8(path_bytes).ok()?);
        let full = root.join(rel_path);
        let file_hash = match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&full).ok()?;
                format!(
                    "symlink:{}",
                    sha256_hex(target.as_os_str().as_encoded_bytes())
                )
            }
            Ok(meta) if meta.is_file() => {
                #[cfg(unix)]
                let exec_bits = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111
                };
                #[cfg(not(unix))]
                let exec_bits = 0u32;
                format!(
                    "file:{exec_bits:03o}:{}",
                    sha256_hex(&std::fs::read(&full).ok()?)
                )
            }
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "deleted".to_owned(),
            Err(_) => return None,
        };
        entries.push((path_bytes.to_vec(), code, file_hash));
    }
    entries.sort();
    let mut material = Vec::new();
    material.extend_from_slice(head.stdout.trim_ascii());
    material.push(0);
    for (path, code, hash) in entries {
        material.extend_from_slice(&code);
        material.push(0);
        material.extend_from_slice(&path);
        material.push(0);
        material.extend_from_slice(hash.as_bytes());
        material.push(0);
    }
    Some(sha256_hex(&material))
}

/// A path a snapshot may read and restore: relative, plain components only.
fn snapshot_path_ok(path: &str) -> bool {
    let p = Path::new(path);
    !path.is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Whether `path` is a symlink itself (never followed).
pub fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Whether an existing folder of `path` below `root` is not a real folder (a file or a symbolic
/// link in a folder's place): then the file cannot be there, and it is never read or written
/// through it ([`contained_file`] refuses it).
pub fn under_a_non_folder(root: &Path, path: &str) -> bool {
    if !snapshot_path_ok(path) {
        return false;
    }
    let parts: Vec<_> = Path::new(path).components().collect();
    let mut dir = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// `root.join(path)` when it stays inside the worktree on disk: a relative path of plain
/// components whose existing folders between `root` and the file are real folders (no symlink,
/// canonically inside `root`). Folders that do not exist yet are fine; the file itself may be a
/// symlink, which callers never read or write through ([`is_symlink`]).
pub fn contained_file(root: &Path, path: &str) -> Option<std::path::PathBuf> {
    if !snapshot_path_ok(path) {
        return None;
    }
    let canon_root = root.canonicalize().ok()?;
    let parts: Vec<_> = Path::new(path).components().collect();
    let mut dir = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => return None,
            Ok(_) if !dir.canonicalize().ok()?.starts_with(&canon_root) => return None,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Some(root.join(path))
}

/// The exact bytes of `files` kept as git blobs in the worktree's object store (`None` for a
/// file that is missing), so Tamma can put them back later: untracked new test files and
/// edited tracked ones alike. `None` when a file could not be kept, or is a symlink or sits
/// under one (nothing outside the worktree is ever kept or written back).
pub fn snapshot_files(
    git: &tamma_git::Git,
    root: &Path,
    files: &[String],
) -> Option<Vec<(String, Option<String>)>> {
    let mut out = Vec::new();
    for path in files {
        let full = contained_file(root, path)?;
        if is_symlink(&full) {
            return None;
        }
        let oid = if full.is_file() {
            let o = git
                .cmd(root)
                .args(["hash-object", "-w", "--no-filters", "--", path])
                .run()
                .ok()?;
            Some(String::from_utf8_lossy(&o.stdout).trim().to_owned())
        } else {
            None
        };
        out.push((path.clone(), oid));
    }
    Some(out)
}

/// What putting the red tests back takes ([`red_restore_plan`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestorePlan {
    /// Test files that differ, with the bytes to write (`None`: missing at red, so it goes).
    pub writes: Vec<(String, Option<Vec<u8>>)>,
    /// Files whose tests differ that Tamma leaves: product code with inline tests (writing
    /// red's copy back would undo the change), or a path that leaves the worktree.
    pub left: Vec<String>,
}

/// What putting each snapshot file back as it was kept takes. Only test files
/// ([`is_test_path`]) are written back whole; a source file with inline tests whose test part
/// differs is left, and named. Reads only; `Err` when a kept blob cannot be read.
pub fn red_restore_plan(
    git: &tamma_git::Git,
    root: &Path,
    snapshot: &[(String, Option<String>)],
) -> std::io::Result<RestorePlan> {
    let mut plan = RestorePlan::default();
    for (path, oid) in snapshot {
        let kept = match oid {
            Some(oid) => Some(
                git.cmd(root)
                    .args(["cat-file", "blob", oid])
                    .run()
                    .map_err(|e| std::io::Error::other(e.to_string()))?
                    .stdout,
            ),
            None => None,
        };
        let Some(full) = contained_file(root, path) else {
            plan.left.push(path.clone());
            continue;
        };
        // A symlink in a test file's place is never read: it differs, and is replaced.
        let link = is_symlink(&full);
        let now = if link {
            None
        } else {
            std::fs::read(&full).ok()
        };
        if !is_test_path(path) {
            let part = |b: &Option<Vec<u8>>| b.as_deref().map(|b| test_part(path, &lf_only(b)));
            if link || part(&now) != part(&kept) {
                plan.left.push(path.clone());
            }
            continue;
        }
        if link || now != kept {
            plan.writes.push((path.clone(), kept));
        }
    }
    Ok(plan)
}

/// The files a step changed: in `after` with another hash than in `before`, or back to the
/// committed content (in `before` only). Sorted by path.
pub fn changed_between(before: &[(String, String)], after: &[(String, String)]) -> Vec<String> {
    let b: BTreeMap<&str, &str> = before
        .iter()
        .map(|(p, h)| (p.as_str(), h.as_str()))
        .collect();
    let a: BTreeMap<&str, &str> = after
        .iter()
        .map(|(p, h)| (p.as_str(), h.as_str()))
        .collect();
    let mut out: Vec<String> = a
        .iter()
        .filter(|(p, h)| b.get(*p) != Some(*h))
        .map(|(p, _)| (*p).to_owned())
        .collect();
    out.extend(
        b.keys()
            .filter(|p| !a.contains_key(*p))
            .map(|p| (*p).to_owned()),
    );
    out.sort();
    out.dedup();
    out
}

/// The red tests' hash: the files sorted by path, each one's path, then `1` and its test part
/// with LF line ends, or `0` alone for a missing file (so deleting an empty file is a change),
/// each part ended by a NUL byte.
pub fn red_tests_sha256(root: &Path, files: &[String]) -> String {
    hash_files(root, files, |path, bytes| {
        match red_hash_part(path, bytes, false) {
            Some(part) => [&b"1"[..], &part].concat(),
            None => b"0".to_vec(),
        }
    })
}

/// The red tests' hash as builds before the guarded files recorded it: each whole file as read.
/// A run recorded then is checked this way (`Facts::whole_file_red_hash`).
pub fn whole_file_red_tests_sha256(root: &Path, files: &[String]) -> String {
    hash_files(root, files, |path, bytes| {
        red_hash_part(path, bytes, true).unwrap_or_default()
    })
}

/// What the red tests' hash reads of one file's `bytes` (`None`: missing): its test part with
/// LF line ends, or with `whole_file` ([`whole_file_red_tests_sha256`]) the whole file, a
/// missing one read as empty. Two files with the same part hash the same, so a check of the
/// files compares by this and by nothing else.
pub(crate) fn red_hash_part(path: &str, bytes: Option<&[u8]>, whole_file: bool) -> Option<Vec<u8>> {
    if whole_file {
        return Some(bytes.unwrap_or_default().to_vec());
    }
    bytes.map(|b| test_part(path, &lf_only(b)))
}

/// `part` gets each file's bytes, or `None` when it cannot be read.
fn hash_files(
    root: &Path,
    files: &[String],
    part: impl Fn(&str, Option<&[u8]>) -> Vec<u8>,
) -> String {
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut buf = Vec::new();
    for path in sorted {
        buf.extend_from_slice(path.as_bytes());
        buf.push(0);
        let bytes = std::fs::read(root.join(path)).ok();
        buf.extend_from_slice(&part(path, bytes.as_deref()));
        buf.push(0);
    }
    sha256_hex(&buf)
}

/// `bytes` with each CRLF line end made LF, so a checkout or editor that changes only line
/// ends does not count as an edit.
fn lf_only(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut it = bytes.iter().peekable();
    while let Some(&b) = it.next() {
        if b == b'\r' && it.peek() == Some(&&b'\n') {
            continue;
        }
        out.push(b);
    }
    out
}

/// The part of a file that holds its tests: all of a test file; in another file, its
/// [`test_code`], or the whole file when it has none.
pub(crate) fn test_part(path: &str, bytes: &[u8]) -> Vec<u8> {
    if is_test_path(path) {
        return bytes.to_vec();
    }
    test_code(path, bytes).unwrap_or_else(|| bytes.to_vec())
}

/// The test code in a source file that is not a test path, if it has any:
/// - Rust is read with `syn`: its test items exactly, with what encloses them
///   ([`rust_test_code`]);
/// - Rust `syn` does not read (a red test that does not compile yet, or source nested deeper
///   than [`MAX_NESTING_COST`] or [`MAX_BRACKET_DEPTH`]), or in which it finds no test code, is
///   not guessed at: with a test line it is all test code, without one it has none;
/// - a file in another language with a test line is all test code.
fn test_code(path: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    if Path::new(path).extension().is_some_and(|e| e == "rs") {
        if let Some(code) = std::str::from_utf8(bytes).ok().and_then(rust_test_code) {
            return Some(code);
        }
    }
    (test_markers(&String::from_utf8_lossy(bytes)) > 0).then(|| bytes.to_vec())
}

/// The most [`Nesting::cost`] Tamma has `syn` read: almost four times the most in this
/// repository's 1,096 Rust files (2,177).
const MAX_NESTING_COST: usize = 8192;

/// The deepest bracket nesting Tamma has `syn` read: about seven times the deepest in this
/// repository (19). A node's span and a frame's attributes are read by printing them, so the
/// work grows with the nesting; this keeps it a bounded multiple of the file.
const MAX_BRACKET_DEPTH: usize = 128;

/// The stack `syn` is given per unit of [`Nesting::cost`]: a debug build uses up to about
/// 28 KiB per token (a `&` in a type), so twice that, on top of [`BASE_STACK`].
const STACK_PER_NESTING: usize = 64 << 10;

/// The stack `syn` is given before any nesting.
const BASE_STACK: usize = 8 << 20;

/// The test code in Rust source as `syn` reads it; `None` when there is none or the source is
/// not read (it does not lex or parse, it nests too deeply, or no thread can be started).
/// - Under a file `#![cfg(…)]` that [`names_test`], all of it.
/// - Otherwise each piece of test code in the order the visitor meets it, ended by a NUL byte:
///   each item, field, variant, statement, expression, match arm, struct-literal field, field
///   pattern or parameter that [`marks_test`] (a test module whole; `syn` keeps an item's inner
///   `#![…]` with its outer attributes, so an impl, trait or function under `#![cfg(test)]` is
///   one), and each macro call that [`macro_holds_tests`].
/// - Each piece starts with the frames of what encloses it ([`TestSpans::within`]): the file's
///   attributes, and each enclosing item's kind, name and attributes, or another enclosing
///   node's attributes. A test moved into another module, or under a `#[cfg(any())]` or a file
///   `#![cfg(not(test))]`, is a change.
/// - When there is test code, each `macro_rules!`, `include!` and `#[macro_use]` item too: a
///   macro brought in above the tests can make `assert_eq!` do nothing.
///
/// Only those are guarded: production code around them, above or below a test module or in a
/// module that holds one, is code green may change. Doc comments are not part of a frame.
///
/// `syn` recurses once or more per level of nesting, and running out of stack aborts the
/// process, so source nested past the limits is not read, and the rest is read on a thread
/// whose stack fits its [`Nesting::cost`]. The lexing runs on a thread of its own too:
/// `proc-macro2` keeps each source it reads in a table on the reading thread, freed only when
/// that thread ends.
fn rust_test_code(text: &str) -> Option<Vec<u8>> {
    std::thread::scope(|scope| {
        let nesting = std::thread::Builder::new()
            .name("rust-test-nesting".into())
            .spawn_scoped(scope, || nesting(without_shebang(text)))
            .ok()?
            .join()
            .ok()??;
        if nesting.cost > MAX_NESTING_COST || nesting.depth > MAX_BRACKET_DEPTH {
            return None;
        }
        std::thread::Builder::new()
            .name("rust-test-code".into())
            .stack_size(BASE_STACK + nesting.cost * STACK_PER_NESTING)
            .spawn_scoped(scope, || parsed_test_code(text))
            .ok()?
            .join()
            .ok()?
    })
}

/// `text` past a byte order mark and a first line that starts `#!` and holds no `[`: a shebang
/// line, which `syn` skips and which need not lex. (A line with a `[` is kept: it may be an
/// inner attribute, whose nesting counts.)
fn without_shebang(text: &str) -> &str {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let line = text.split('\n').next().unwrap_or_default();
    if line.starts_with("#!") && !line.contains('[') {
        &text[line.len()..]
    } else {
        text
    }
}

/// Clean Rust source text of every test item in `text` (without frame headers or NUL separators),
/// or `None` when `text` has no Rust test items (or cannot be parsed). Used for test-level
/// diffing of inline Rust tests without touching production code above `#[cfg(test)]`.
pub(crate) fn rust_inline_test_source(text: &str) -> Option<String> {
    std::thread::scope(|scope| {
        let nesting = std::thread::Builder::new()
            .name("rust-test-nesting-src".into())
            .spawn_scoped(scope, || nesting(without_shebang(text)))
            .ok()?
            .join()
            .ok()??;
        if nesting.cost > MAX_NESTING_COST || nesting.depth > MAX_BRACKET_DEPTH {
            return None;
        }
        std::thread::Builder::new()
            .name("rust-test-src".into())
            .stack_size(BASE_STACK + nesting.cost * STACK_PER_NESTING)
            .spawn_scoped(scope, || parsed_inline_test_source(text))
            .ok()?
            .join()
            .ok()?
    })
}

fn parsed_inline_test_source(text: &str) -> Option<String> {
    let file = syn::parse_file(text).ok()?;
    if file.attrs.iter().any(names_test) {
        return Some(text.to_owned());
    }
    let mut found = TestSpans::default();
    found.within("file", "", &file.attrs, |found| {
        syn::visit::Visit::visit_file(found, &file);
    });
    if !found.tests {
        return None;
    }
    let skipped = if text.starts_with('\u{feff}') { 3 } else { 0 }
        + file.shebang.as_ref().map_or(0, String::len);
    let mut out = String::new();
    for (_, r) in &found.pieces {
        if let Some(slice) = text.get(skipped + r.start..skipped + r.end) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(slice);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Replaces ONLY the inline test spans in `base_rs` with the inline test spans from `now_rs`,
/// keeping every production item in `base_rs` intact. Used during base-implementation verification
/// so editing both a Rust function and its inline `#[test]` tests the new test against the BASE
/// implementation rather than copying the new implementation into scratch.
pub(crate) fn overlay_rust_inline_tests(base_rs: &str, now_rs: &str) -> Option<String> {
    let now_tests = rust_inline_test_source(now_rs)?;
    overlay_rust_inline_test_text(base_rs, &now_tests)
}

/// Replaces the inline test spans of `base_rs` with `replacement_tests`, keeping every
/// non-test production item of `base_rs` verbatim.
pub(crate) fn overlay_rust_inline_test_text(
    base_rs: &str,
    replacement_tests: &str,
) -> Option<String> {
    std::thread::scope(|scope| {
        let nesting = std::thread::Builder::new()
            .name("rust-test-overlay-nest".into())
            .spawn_scoped(scope, || nesting(without_shebang(base_rs)))
            .ok()?
            .join()
            .ok()??;
        if nesting.cost > MAX_NESTING_COST || nesting.depth > MAX_BRACKET_DEPTH {
            return None;
        }
        std::thread::Builder::new()
            .name("rust-test-overlay".into())
            .stack_size(BASE_STACK + nesting.cost * STACK_PER_NESTING)
            .spawn_scoped(scope, || {
                let file = syn::parse_file(base_rs).ok()?;
                if file.attrs.iter().any(names_test) {
                    return Some(replacement_tests.to_owned());
                }
                let mut found = TestSpans::default();
                found.within("file", "", &file.attrs, |found| {
                    syn::visit::Visit::visit_file(found, &file);
                });
                let skipped = if base_rs.starts_with('\u{feff}') {
                    3
                } else {
                    0
                } + file.shebang.as_ref().map_or(0, String::len);
                let mut ranges: Vec<(usize, usize)> = found
                    .pieces
                    .iter()
                    .filter_map(|(_, r)| {
                        let s = skipped + r.start;
                        let e = skipped + r.end;
                        (s <= e && e <= base_rs.len()).then_some((s, e))
                    })
                    .collect();
                ranges.sort_by_key(|(s, e)| (*s, *e));
                // Merge overlapping/nested spans so we never splice twice.
                let mut merged: Vec<(usize, usize)> = Vec::new();
                for (s, e) in ranges {
                    if let Some((_, last_e)) = merged.last_mut() {
                        if s <= *last_e {
                            *last_e = (*last_e).max(e);
                            continue;
                        }
                    }
                    merged.push((s, e));
                }
                let mut out = String::with_capacity(base_rs.len() + replacement_tests.len() + 2);
                let mut cursor = 0usize;
                for (s, e) in merged {
                    if cursor < s {
                        out.push_str(&base_rs[cursor..s]);
                    }
                    cursor = cursor.max(e);
                }
                if cursor < base_rs.len() {
                    out.push_str(&base_rs[cursor..]);
                }
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(replacement_tests);
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                Some(out)
            })
            .ok()?
            .join()
            .ok()?
    })
}

/// [`rust_test_code`] on the thread that reads it.
fn parsed_test_code(text: &str) -> Option<Vec<u8>> {
    let file = syn::parse_file(text).ok()?;
    if file.attrs.iter().any(names_test) {
        return Some(text.as_bytes().to_vec());
    }
    let mut found = TestSpans::default();
    found.within("file", "", &file.attrs, |found| {
        syn::visit::Visit::visit_file(found, &file);
    });
    if !found.tests {
        return None;
    }
    // `syn` reads past a byte order mark and a shebang line; its spans count from there.
    let skipped = if text.starts_with('\u{feff}') { 3 } else { 0 }
        + file.shebang.as_ref().map_or(0, String::len);
    let mut code = Vec::new();
    for (frames, r) in &found.pieces {
        code.extend_from_slice(frames);
        code.extend_from_slice(&text.as_bytes()[skipped + r.start..skipped + r.end]);
        code.push(0);
    }
    Some(code)
}

/// How deeply Rust source nests, read with `proc-macro2`'s lexer (which keeps its own stack,
/// so any nesting lexes).
struct Nesting {
    /// The most tokens `syn` can nest through on any path into the source: at each bracket
    /// level, the tokens since the last `;` there (a `;` ends a statement or an item, so the
    /// parser has unwound), plus one per bracket. `syn` recurses about once per such token (a
    /// prefix operator, a `<` in a type, an `else if`), so this bounds the stack it needs. An
    /// attribute's `#` or `#!` and its brackets count nothing, as `syn` reads a stack of
    /// attributes in a loop; what is inside them counts.
    cost: usize,
    /// The deepest bracket nesting.
    depth: usize,
}

/// One bracket level [`nesting`] reads.
struct Level {
    /// The tokens left at this level.
    tokens: proc_macro2::token_stream::IntoIter,
    /// The path cost on entering it.
    base: usize,
    /// The tokens read here since the last `;`.
    run: usize,
    /// The tokens of an attribute's opening (`#`, `#!`) read but not yet counted.
    held: usize,
}

/// [`Nesting`] of the source; `None` when it does not lex.
fn nesting(text: &str) -> Option<Nesting> {
    use proc_macro2::{Delimiter, TokenTree};
    let stream: proc_macro2::TokenStream = text.parse().ok()?;
    let mut levels = vec![Level {
        tokens: stream.into_iter(),
        base: 0,
        run: 0,
        held: 0,
    }];
    let mut most = Nesting { cost: 0, depth: 0 };
    while let Some(level) = levels.last_mut() {
        let Some(token) = level.tokens.next() else {
            levels.pop();
            continue;
        };
        let attribute = match &token {
            TokenTree::Punct(p) if p.as_char() == ';' => {
                level.run = 0;
                level.held = 0;
                continue;
            }
            TokenTree::Punct(p) if p.as_char() == '#' && level.held == 0 => {
                level.held = 1;
                continue;
            }
            TokenTree::Punct(p) if p.as_char() == '!' && level.held == 1 => {
                level.held = 2;
                continue;
            }
            TokenTree::Group(g) => level.held > 0 && g.delimiter() == Delimiter::Bracket,
            _ => false,
        };
        if attribute {
            level.held = 0;
        } else {
            level.run += level.held + 1;
            level.held = 0;
        }
        let cost = level.base + level.run;
        most.cost = most.cost.max(cost);
        if let TokenTree::Group(g) = token {
            levels.push(Level {
                tokens: g.stream().into_iter(),
                base: cost,
                run: 0,
                held: 0,
            });
            most.depth = most.depth.max(levels.len() - 1);
        }
    }
    Some(most)
}

/// The test code [`rust_test_code`] guards. A node taken is not read into.
#[derive(Default)]
struct TestSpans {
    /// The frames of the nodes being read into, outermost first ([`TestSpans::within`]).
    frames: Vec<u8>,
    /// Each piece taken: the frames it is in, and its byte range.
    pieces: Vec<(Vec<u8>, std::ops::Range<usize>)>,
    /// Whether a piece is test code (not only a `macro_rules!`).
    tests: bool,
}

impl TestSpans {
    /// Takes `node`, in the frames it is in; `test` when it is test code.
    fn take(&mut self, node: &impl syn::spanned::Spanned, test: bool) {
        self.pieces
            .push((self.frames.clone(), node.span().byte_range()));
        self.tests |= test;
    }

    /// Reads into a node in a frame of its own: its kind, its name and its attributes (doc
    /// comments left out), as text, after its length and a `:`. A node with no name (a
    /// statement, an expression, a match arm, …) and no such attributes has no frame.
    fn within(
        &mut self,
        kind: &str,
        name: &str,
        attrs: &[syn::Attribute],
        read: impl FnOnce(&mut Self),
    ) {
        use quote::ToTokens as _;
        let outer = self.frames.len();
        let kept: Vec<String> = attrs
            .iter()
            .filter(|a| !a.path().is_ident("doc"))
            .map(|a| a.to_token_stream().to_string())
            .collect();
        if !name.is_empty() || !kept.is_empty() {
            let frame = [kind, name]
                .into_iter()
                .chain(kept.iter().map(String::as_str));
            let frame = frame.collect::<Vec<_>>().join(" ");
            self.frames
                .extend_from_slice(format!("{}:{frame}", frame.len()).as_bytes());
        }
        read(self);
        self.frames.truncate(outer);
    }
}

impl<'ast> syn::visit::Visit<'ast> for TestSpans {
    fn visit_item(&mut self, node: &'ast syn::Item) {
        let (kind, name, attrs) = item_head(node);
        if marks_test(&attrs) || matches!(node, syn::Item::Macro(m) if macro_holds_tests(&m.mac)) {
            self.take(node, true);
        } else if brings_macros(&attrs)
            || matches!(node, syn::Item::Macro(m) if m.ident.is_some() || includes(&m.mac))
        {
            // A `macro_rules!`, an `include!` or a `#[macro_use]` item: guarded whole when the
            // file has tests ([`rust_test_code`]), and test code when it holds tests itself.
            let mut inner = TestSpans::default();
            syn::visit::visit_item(&mut inner, node);
            self.take(node, inner.tests);
        } else {
            self.within(kind, &name, &attrs, |s| syn::visit::visit_item(s, node));
        }
    }
    fn visit_impl_item(&mut self, node: &'ast syn::ImplItem) {
        let (kind, name, attrs) = impl_item_head(node);
        if marks_test(&attrs)
            || matches!(node, syn::ImplItem::Macro(m) if macro_holds_tests(&m.mac))
        {
            self.take(node, true);
        } else if matches!(node, syn::ImplItem::Macro(m) if includes(&m.mac)) {
            self.take(node, false);
        } else {
            self.within(kind, &name, &attrs, |s| {
                syn::visit::visit_impl_item(s, node);
            });
        }
    }
    fn visit_trait_item(&mut self, node: &'ast syn::TraitItem) {
        let (kind, name, attrs) = trait_item_head(node);
        if marks_test(&attrs)
            || matches!(node, syn::TraitItem::Macro(m) if macro_holds_tests(&m.mac))
        {
            self.take(node, true);
        } else if matches!(node, syn::TraitItem::Macro(m) if includes(&m.mac)) {
            self.take(node, false);
        } else {
            self.within(kind, &name, &attrs, |s| {
                syn::visit::visit_trait_item(s, node);
            });
        }
    }
    fn visit_foreign_item(&mut self, node: &'ast syn::ForeignItem) {
        let (kind, name, attrs) = foreign_item_head(node);
        if marks_test(&attrs)
            || matches!(node, syn::ForeignItem::Macro(m) if macro_holds_tests(&m.mac))
        {
            self.take(node, true);
        } else if matches!(node, syn::ForeignItem::Macro(m) if includes(&m.mac)) {
            self.take(node, false);
        } else {
            self.within(kind, &name, &attrs, |s| {
                syn::visit::visit_foreign_item(s, node);
            });
        }
    }
    fn visit_stmt(&mut self, node: &'ast syn::Stmt) {
        let test = match node {
            syn::Stmt::Local(local) => marks_test(&local.attrs),
            // `syn` moves a statement's attributes onto its leftmost subexpression.
            syn::Stmt::Expr(expr, _) => marks_test(&expr_attrs(leftmost(expr))),
            syn::Stmt::Macro(m) => marks_test(&m.attrs) || macro_holds_tests(&m.mac),
            // `visit_item` reads it.
            syn::Stmt::Item(_) => false,
        };
        if test {
            self.take(node, true);
        } else if matches!(node, syn::Stmt::Macro(m) if includes(&m.mac)) {
            self.take(node, false);
        } else {
            syn::visit::visit_stmt(self, node);
        }
    }
    fn visit_local(&mut self, node: &'ast syn::Local) {
        self.within("let", "", &node.attrs, |s| syn::visit::visit_local(s, node));
    }
    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        // `syn` puts an assignment's, binary operation's, cast's or range's attributes on its
        // leftmost subexpression; they apply to all of it.
        let attrs = expr_attrs(leftmost(node));
        if marks_test(&attrs) || matches!(node, syn::Expr::Macro(m) if macro_holds_tests(&m.mac)) {
            self.take(node, true);
        } else if matches!(node, syn::Expr::Macro(m) if includes(&m.mac)) {
            self.take(node, false);
        } else {
            self.within("expr", "", &attrs, |s| syn::visit::visit_expr(s, node));
        }
    }
    fn visit_field(&mut self, node: &'ast syn::Field) {
        if marks_test(&node.attrs) {
            self.take(node, true);
        } else {
            self.within("field", "", &node.attrs, |s| {
                syn::visit::visit_field(s, node)
            });
        }
    }
    fn visit_variant(&mut self, node: &'ast syn::Variant) {
        if marks_test(&node.attrs) {
            self.take(node, true);
        } else {
            self.within("variant", "", &node.attrs, |s| {
                syn::visit::visit_variant(s, node);
            });
        }
    }
    fn visit_arm(&mut self, node: &'ast syn::Arm) {
        if marks_test(&node.attrs) {
            self.take(node, true);
        } else {
            self.within("arm", "", &node.attrs, |s| syn::visit::visit_arm(s, node));
        }
    }
    fn visit_field_value(&mut self, node: &'ast syn::FieldValue) {
        if marks_test(&node.attrs) {
            self.take(node, true);
        } else {
            self.within("field value", "", &node.attrs, |s| {
                syn::visit::visit_field_value(s, node);
            });
        }
    }
    fn visit_field_pat(&mut self, node: &'ast syn::FieldPat) {
        if marks_test(&node.attrs) {
            self.take(node, true);
        } else {
            self.within("field pattern", "", &node.attrs, |s| {
                syn::visit::visit_field_pat(s, node);
            });
        }
    }
    fn visit_fn_arg(&mut self, node: &'ast syn::FnArg) {
        let attrs = match node {
            syn::FnArg::Receiver(r) => &r.attrs,
            syn::FnArg::Typed(t) => &t.attrs,
        };
        if marks_test(attrs) {
            self.take(node, true);
        } else {
            self.within("arg", "", attrs, |s| syn::visit::visit_fn_arg(s, node));
        }
    }
}

/// A node's attributes, as [`TestSpans`] reads them: the node's own, or read from its tokens.
enum Attrs<'a> {
    Borrowed(&'a [syn::Attribute]),
    Owned(Vec<syn::Attribute>),
}

impl std::ops::Deref for Attrs<'_> {
    type Target = [syn::Attribute];
    fn deref(&self) -> &[syn::Attribute] {
        match self {
            Attrs::Borrowed(attrs) => attrs,
            Attrs::Owned(attrs) => attrs,
        }
    }
}

/// The outer attributes of a node `syn` keeps as tokens (`Verbatim`), read from them.
fn verbatim_attrs(node: &impl quote::ToTokens) -> Attrs<'static> {
    use syn::parse::Parser;
    let leading = |input: syn::parse::ParseStream| {
        let attrs = input.call(syn::Attribute::parse_outer)?;
        input.parse::<proc_macro2::TokenStream>()?;
        Ok(attrs)
    };
    Attrs::Owned(leading.parse2(node.to_token_stream()).unwrap_or_default())
}

/// The tokens of `node` as text, for a frame's name.
fn text_of(node: &impl quote::ToTokens) -> String {
    node.to_token_stream().to_string()
}

/// An item's kind, name and attributes.
fn item_head(item: &syn::Item) -> (&'static str, String, Attrs<'_>) {
    use syn::Item as I;
    let (kind, name, attrs) = match item {
        I::Const(i) => ("const", i.ident.to_string(), &i.attrs),
        I::Enum(i) => ("enum", i.ident.to_string(), &i.attrs),
        I::ExternCrate(i) => ("extern crate", i.ident.to_string(), &i.attrs),
        I::Fn(i) => ("fn", i.sig.ident.to_string(), &i.attrs),
        I::ForeignMod(i) => ("extern", text_of(&i.abi), &i.attrs),
        I::Impl(i) => {
            let name = match &i.trait_ {
                Some((_, path, _)) => format!("{} for {}", text_of(path), text_of(&i.self_ty)),
                None => text_of(&i.self_ty),
            };
            ("impl", name, &i.attrs)
        }
        I::Macro(i) => ("macro", text_of(&i.mac.path), &i.attrs),
        I::Mod(i) => ("mod", i.ident.to_string(), &i.attrs),
        I::Static(i) => ("static", i.ident.to_string(), &i.attrs),
        I::Struct(i) => ("struct", i.ident.to_string(), &i.attrs),
        I::Trait(i) => ("trait", i.ident.to_string(), &i.attrs),
        I::TraitAlias(i) => ("trait", i.ident.to_string(), &i.attrs),
        I::Type(i) => ("type", i.ident.to_string(), &i.attrs),
        I::Union(i) => ("union", i.ident.to_string(), &i.attrs),
        I::Use(i) => ("use", String::new(), &i.attrs),
        other => return ("item", String::new(), verbatim_attrs(other)),
    };
    (kind, name, Attrs::Borrowed(attrs))
}

/// An impl item's kind, name and attributes.
fn impl_item_head(item: &syn::ImplItem) -> (&'static str, String, Attrs<'_>) {
    use syn::ImplItem as I;
    let (kind, name, attrs) = match item {
        I::Const(i) => ("const", i.ident.to_string(), &i.attrs),
        I::Fn(i) => ("fn", i.sig.ident.to_string(), &i.attrs),
        I::Type(i) => ("type", i.ident.to_string(), &i.attrs),
        I::Macro(i) => ("macro", text_of(&i.mac.path), &i.attrs),
        other => return ("item", String::new(), verbatim_attrs(other)),
    };
    (kind, name, Attrs::Borrowed(attrs))
}

/// A trait item's kind, name and attributes.
fn trait_item_head(item: &syn::TraitItem) -> (&'static str, String, Attrs<'_>) {
    use syn::TraitItem as I;
    let (kind, name, attrs) = match item {
        I::Const(i) => ("const", i.ident.to_string(), &i.attrs),
        I::Fn(i) => ("fn", i.sig.ident.to_string(), &i.attrs),
        I::Type(i) => ("type", i.ident.to_string(), &i.attrs),
        I::Macro(i) => ("macro", text_of(&i.mac.path), &i.attrs),
        other => return ("item", String::new(), verbatim_attrs(other)),
    };
    (kind, name, Attrs::Borrowed(attrs))
}

/// A foreign item's kind, name and attributes.
fn foreign_item_head(item: &syn::ForeignItem) -> (&'static str, String, Attrs<'_>) {
    use syn::ForeignItem as I;
    let (kind, name, attrs) = match item {
        I::Fn(i) => ("fn", i.sig.ident.to_string(), &i.attrs),
        I::Static(i) => ("static", i.ident.to_string(), &i.attrs),
        I::Type(i) => ("type", i.ident.to_string(), &i.attrs),
        I::Macro(i) => ("macro", text_of(&i.mac.path), &i.attrs),
        other => return ("item", String::new(), verbatim_attrs(other)),
    };
    (kind, name, Attrs::Borrowed(attrs))
}

/// The subexpression `syn` gives an expression's leading attributes to: the leftmost one of an
/// assignment, a binary operation, a cast, or a range with a start. (A range in a statement keeps
/// its attributes itself, so one that has any is not read past.)
fn leftmost(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        expr = match expr {
            syn::Expr::Assign(e) => &e.left,
            syn::Expr::Binary(e) => &e.left,
            syn::Expr::Cast(e) => &e.expr,
            syn::Expr::Range(syn::ExprRange {
                attrs,
                start: Some(start),
                ..
            }) if attrs.is_empty() => start,
            _ => return expr,
        };
    }
}

/// An expression's attributes.
fn expr_attrs(expr: &syn::Expr) -> Attrs<'_> {
    macro_rules! attrs {
        ($($kind:ident),*) => {
            match expr {
                $(syn::Expr::$kind(e) => Attrs::Borrowed(&e.attrs),)*
                other => verbatim_attrs(other),
            }
        };
    }
    attrs!(
        Array, Assign, Async, Await, Binary, Block, Break, Call, Cast, Closure, Const, Continue,
        Field, ForLoop, Group, If, Index, Infer, Let, Lit, Loop, Macro, Match, MethodCall, Paren,
        Path, Range, RawAddr, Reference, Repeat, Return, Struct, Try, TryBlock, Tuple, Unary,
        Unsafe, While, Yield
    )
}

/// Whether attributes bring macros into the file's textual scope: a `#[macro_use]`, directly
/// or through a `#[cfg_attr(…)]`.
fn brings_macros(attrs: &[syn::Attribute]) -> bool {
    fn is_macro_use(meta: &syn::Meta) -> bool {
        meta.path().is_ident("macro_use") || cfg_attr_applies(meta).iter().any(is_macro_use)
    }
    attrs.iter().any(|a| is_macro_use(&a.meta))
}

/// Whether a macro call is `include!(…)`, which pastes another file's items (a `macro_rules!`
/// among them) in place.
fn includes(mac: &syn::Macro) -> bool {
    mac.path
        .segments
        .last()
        .is_some_and(|s| s.ident == "include")
}

/// Whether attributes make a node test code: one [`names_test`] or [`is_test_attribute`].
fn marks_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| names_test(a) || is_test_attribute(a))
}

/// Whether an attribute is a `#[cfg(…)]` whose predicate names `test` outside an odd number of
/// `not(…)` (`test`, `all(test, unix)`, `any(test, …)` and `not(not(test))` are test code;
/// `not(test)` and `not(any(test, …))` are production code), or a `#[cfg_attr(…)]` that applies
/// one ([`meta_names_test`]).
fn names_test(attr: &syn::Attribute) -> bool {
    meta_names_test(&attr.meta)
}

/// [`names_test`] of an attribute's contents.
fn meta_names_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::List(list) if list.path.is_ident("cfg") => list
            .parse_args::<syn::Meta>()
            .is_ok_and(|m| predicate_names_test(&m, false)),
        _ => cfg_attr_applies(meta).iter().any(meta_names_test),
    }
}

/// The attributes a `#[cfg_attr(predicate, a, b, …)]` applies when its predicate holds
/// (`a, b, …`); none for another attribute. What the predicate names does not matter:
/// `#[cfg_attr(not(miri), test)]` marks a test, `#[cfg_attr(test, derive(Debug))]` does not.
fn cfg_attr_applies(meta: &syn::Meta) -> Vec<syn::Meta> {
    match meta {
        syn::Meta::List(list) if list.path.is_ident("cfg_attr") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .map(|metas| metas.into_iter().skip(1).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Whether a cfg predicate names `test` where it must hold, `negated` saying whether an odd
/// number of `not(…)` encloses it.
fn predicate_names_test(meta: &syn::Meta, negated: bool) -> bool {
    match meta {
        syn::Meta::Path(p) => !negated && p.is_ident("test"),
        syn::Meta::List(list) => {
            let negated = negated ^ list.path.is_ident("not");
            list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|inner| inner.iter().any(|m| predicate_names_test(m, negated)))
        }
        syn::Meta::NameValue(_) => false,
    }
}

/// Whether an attribute marks a test, directly or through a `#[cfg_attr(…)]`
/// ([`meta_is_test`]).
fn is_test_attribute(attr: &syn::Attribute) -> bool {
    meta_is_test(&attr.meta)
}

/// [`is_test_attribute`] of an attribute's contents: its path ends in `test` (`#[test]`,
/// `#[tokio::test]`, `#[actix_rt::test]`) or `_test` (`#[wasm_bindgen_test]`), or it is
/// `#[rstest]`, `#[test_case(…)]`, `#[quickcheck]` or `#[bench]`.
fn meta_is_test(meta: &syn::Meta) -> bool {
    meta.path().segments.last().is_some_and(|s| {
        let name = s.ident.to_string();
        name == "test"
            || name.ends_with("_test")
            || ["rstest", "test_case", "quickcheck", "bench"].contains(&name.as_str())
    }) || cfg_attr_applies(meta).iter().any(meta_is_test)
}

/// Whether a macro call is test code: a test macro (`proptest! { … }`, `quickcheck! { … }`),
/// or one whose tokens hold an attribute [`meta_names_test`] or [`meta_is_test`]
/// (`cfg_if! { if #[cfg(test)] { … } }`, a project's own macro around `#[test]` functions).
/// `syn` does not read into a macro call's tokens, so the call is guarded whole.
fn macro_holds_tests(mac: &syn::Macro) -> bool {
    use proc_macro2::{Delimiter, TokenTree};
    if mac
        .path
        .segments
        .last()
        .is_some_and(|s| s.ident == "proptest" || s.ident == "quickcheck")
    {
        return true;
    }
    // The tokens are walked with a stack of their groups, not recursively.
    let mut levels = vec![mac.tokens.clone().into_iter()];
    let mut after_hash = false;
    while let Some(level) = levels.last_mut() {
        let Some(token) = level.next() else {
            levels.pop();
            after_hash = false;
            continue;
        };
        match token {
            TokenTree::Punct(p) if p.as_char() == '#' => {
                after_hash = true;
                continue;
            }
            TokenTree::Punct(p) if p.as_char() == '!' && after_hash => continue,
            TokenTree::Group(g) => {
                if after_hash
                    && g.delimiter() == Delimiter::Bracket
                    && syn::parse2::<syn::Meta>(g.stream())
                        .is_ok_and(|m| meta_names_test(&m) || meta_is_test(&m))
                {
                    return true;
                }
                levels.push(g.stream().into_iter());
            }
            _ => {}
        }
        after_hash = false;
    }
    false
}

/// The worktree's full diff against `base` (tracked and new files), read through
/// [`GuardedRead`]: no filter driver, file-system monitor, external diff, textconv, hook or
/// lazy fetch the checkout's settings name runs, and the checkout's own index is never written.
/// `None` (never an empty diff) when the checkout cannot be read that way (see
/// [`GuardedRead::new`]) or a git command fails.
pub fn diff_against(git: &tamma_git::Git, root: &Path, base: &str) -> Option<String> {
    GuardedRead::new(git, root)?
        .diff_against(base)
        .map(|out| String::from_utf8_lossy(&out).into_owned())
}

/// The paths that differ between `base` and the worktree, an edit committed since `base`
/// included: read through [`GuardedRead::changed_against`], or, in a checkout
/// [`GuardedRead::new`] refuses (a partial clone, settings that name a hook, grafts, a work
/// tree elsewhere), what plain git lists as before: `git status` and
/// `git diff --name-only <base> HEAD` (an edit committed since `base`). `None` when git cannot
/// tell, either way: never an empty list in its place.
pub fn changed_paths_since(git: &tamma_git::Git, root: &Path, base: &str) -> Option<Vec<String>> {
    if let Some(read) = GuardedRead::new(git, root) {
        return read.changed_against(base);
    }
    let mut paths: BTreeSet<String> = try_dirty_files(git, root)?
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    // Two commits' trees, never fetched: a blob-less partial clone has them; in a treeless one
    // the diff cannot read them, fails, and the check fails closed.
    let committed = git
        .cmd(root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--end-of-options",
            base,
            "HEAD",
            "--",
        ])
        .run()
        .ok()
        .filter(|o| o.code == Some(0))?;
    paths.extend(
        committed
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned()),
    );
    Some(paths.into_iter().collect())
}

/// Source extensions whose files [`holds_tests`] reads for test lines.
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "jsx", "mjs", "cjs", "ts", "tsx", "go", "cs", "java", "kt", "swift", "rb",
    "php", "ex", "exs",
];

/// Whether `bytes` of a file at `path` holds tests (same rule as [`holds_tests`], operating on
/// in-memory bytes such as a git base blob or pre-run snapshot).
pub(crate) fn holds_tests_bytes(path: &str, bytes: &[u8]) -> bool {
    let source = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SOURCE_EXTENSIONS.contains(&e));
    is_test_path(path) || (source && test_code(path, bytes).is_some())
}

/// Whether the file at `path` in `root` holds tests: [`is_test_path`] names it, or it is a
/// source file with [`test_code`] in it (a test line, a test module whatever attribute its
/// tests use, an inner `#![cfg(test)]`), read whatever its size and encoding.
pub fn holds_tests(root: &Path, path: &str) -> bool {
    let source = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SOURCE_EXTENSIONS.contains(&e));
    is_test_path(path)
        || (source && std::fs::read(root.join(path)).is_ok_and(|b| test_code(path, &b).is_some()))
}

/// The test files git tracks in `root` or would track (new, not ignored: written since the
/// last commit, such as an earlier round's red tests), sorted: each one [`holds_tests`]. The
/// new files are listed through [`GuardedRead`]; a checkout it refuses gives the tracked ones
/// only. A nested repository is not a file.
pub fn tracked_test_files(git: &tamma_git::Git, root: &Path) -> Vec<String> {
    let listed = GuardedRead::new(git, root)
        .and_then(|read| {
            read.out(&[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
        })
        .or_else(|| {
            git.cmd(root)
                .args(["ls-files", "-z"])
                .run()
                .ok()
                .map(|o| o.stdout)
        });
    let Some(out) = listed else {
        return Vec::new();
    };
    let mut files: Vec<String> = out
        .split(|b| *b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| !p.is_empty() && !p.ends_with('/') && holds_tests(root, p))
        .collect();
    files.sort();
    files.dedup();
    files
}

/// The largest repository file Tamma reads to check an `n/a` reason.
const MAX_NA_FILE_BYTES: u64 = 1_000_000;
/// How long a quoted repository rule may be, in characters.
const NA_QUOTE_CHARS: std::ops::RangeInclusive<usize> = 4..=300;
/// The logging and output markers, as one POSIX extended regular expression that `git grep -E`
/// and Rust both read (so no `\b`: a word start is `(^|[^A-Za-z0-9_.])`).
const LOGGING_RE: &str = concat!(
    r"console\.[a-z]+\(|Console\.Write(Line)?\(|process\.std(out|err)|sys\.std(out|err)\.write\(",
    r"|(logger|LOGGER|Logger)\.[a-z]+\(|logging\.[a-z]+\(|log::|tracing::|e?println!|e?print!\(",
    r"|System\.(out|err)\.|fmt\.(Print|Fprint)",
    r"|(^|[^A-Za-z0-9_.])(log|LOG)\.(info|warn|warning|error|debug|trace|fatal|Print[a-z]*|Fatal[a-z]*|Panic[a-z]*)\(",
    r"|(^|[^A-Za-z0-9_.])(print|printf|fprintf|puts)\(|(^|[^A-Za-z0-9_.])puts "
);

/// What the run changed against its base, read from git's own records: every changed path
/// (`--raw -z --no-renames`, so a rename is its old path deleted and its new path added, and
/// a path with spaces or tabs comes through whole) with the lines each changes (a diff forced
/// to text, with no textconv, no external diff and no colour).
#[derive(Debug, Default)]
pub struct RunChange {
    files: Vec<(String, Vec<String>)>,
    /// Git is told to hide changes to some tracked files (assume-unchanged or skip-worktree),
    /// so the change cannot be read in full.
    hidden: bool,
    /// A git command failed, or a path is not UTF-8 (so it could not be handed back to git
    /// as it is): what was read is not the whole change.
    unreadable: bool,
}

/// A checkout read with git without running anything the checkout's own settings name: every
/// filter driver and the file-system monitor off ([`tamma_git::repo_guard::for_checks`]), no
/// lazy fetch ([`GuardedRead::cmd`]), hooks pointed at a folder that is never made (and a
/// checkout that names hooks in its settings refused), a submodule's change shown as its
/// commit ids only (`diff.submodule=short`: `diff` runs a `git diff` inside it with its own
/// settings), an empty diff order file (one the checkout names could be a pipe that never
/// ends), and a private index ([`GuardedRead::index_out`]) so the checkout's own index is never
/// written.
#[derive(Debug)]
pub struct GuardedRead<'a> {
    git: tamma_git::Git,
    root: &'a Path,
    /// A private index (`index`), the hooks folder every command is pointed at (`hooks`,
    /// never made: writing that index runs none of the checkout's hooks), and the empty diff
    /// order file.
    scratch: tempfile::TempDir,
}

impl<'a> GuardedRead<'a> {
    /// `None` when the checkout's settings cannot be read, its history is grafted, it is a
    /// partial clone (`repo_guard::for_checks` refuses one: it fetches missing objects from a
    /// promisor remote, which runs programs its settings name), its own
    /// settings name a hook (`hook.<name>.command` runs whatever `core.hooksPath` says), or
    /// git's work tree is not `root` (`core.worktree` could point the read at a clean copy).
    pub fn new(git: &tamma_git::Git, root: &'a Path) -> Option<Self> {
        let scratch = tempfile::tempdir().ok()?;
        // Never made: no hook is found there.
        let hooks = scratch.path().join("hooks");
        // Empty, and made without a write of ours: kept on disk by the scratch folder.
        let order = tempfile::NamedTempFile::new_in(scratch.path())
            .ok()?
            .into_temp_path()
            .keep()
            .ok()?;
        let git = tamma_git::repo_guard::for_checks(git, root, false)
            .ok()?
            .with_defaults([
                "-c".to_owned(),
                format!(
                    "core.hooksPath={}",
                    tamma_core::paths::simplified(&hooks).display()
                ),
                "-c".to_owned(),
                "diff.submodule=short".to_owned(),
                "-c".to_owned(),
                format!(
                    "diff.orderFile={}",
                    tamma_core::paths::simplified(&order).display()
                ),
            ]);
        let read = GuardedRead { git, root, scratch };
        if read.own_hooks()? {
            return None;
        }
        let top = read.out(&["rev-parse", "--show-toplevel"])?;
        let top = String::from_utf8(top).ok()?;
        let top = Path::new(top.trim_end_matches(['\r', '\n']))
            .canonicalize()
            .ok()?;
        (top == root.canonicalize().ok()?).then_some(read)
    }

    /// Whether the repository's or the worktree's own settings (or a file they include) name a
    /// hook. `None` when the settings cannot be read. The person's global and system settings
    /// stay in effect.
    fn own_hooks(&self) -> Option<bool> {
        let out = self
            .cmd()
            .args(["config", "-z", "--show-scope", "--get-regexp", r"^hook\."])
            .run_allow_fail()
            .ok()?;
        match out.code {
            // Exit code 1: no such setting.
            Some(1) => Some(false),
            // "<scope>\0<key>\n<value>\0" for each setting.
            Some(0) => {
                let mut records = out.stdout.split(|b| *b == 0);
                let mut own = false;
                while let (Some(scope), Some(_)) = (records.next(), records.next()) {
                    own |= !matches!(scope, b"global" | b"system");
                }
                Some(own)
            }
            _ => None,
        }
    }

    /// Every command: never fetch a missing object (a promisor remote's fetch runs
    /// `uploadpack` and transport programs the checkout's settings name).
    fn cmd(&self) -> tamma_git::runner::GitCmd<'_> {
        self.git.cmd(self.root).env("GIT_NO_LAZY_FETCH", "1")
    }

    fn out(&self, args: &[&str]) -> Option<Vec<u8>> {
        self.cmd().args(args).run().ok().map(|o| o.stdout)
    }

    /// A command on the private index. Read from a commit (`read-tree`), its entries hold no
    /// file times or sizes, so git compares every file by content: nothing in the checkout's
    /// own index (or its `core.trustctime` and `core.checkStat` settings) can make a rewritten
    /// file read as unchanged.
    fn index_out(&self, args: &[&str]) -> Option<Vec<u8>> {
        self.index_cmd().args(args).run().ok().map(|o| o.stdout)
    }

    fn index_cmd(&self) -> tamma_git::runner::GitCmd<'_> {
        self.cmd().index_file(&self.scratch.path().join("index"))
    }

    /// The files `base` does not hold and the checkout does not ignore (the private index must
    /// hold `base`). A nested repository is listed as its folder (`vendor/sub/`).
    fn new_paths(&self) -> Option<Vec<Vec<u8>>> {
        let out = self.index_out(&["ls-files", "-o", "--exclude-standard", "-z"])?;
        Some(
            out.split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(<[u8]>::to_vec)
                .collect(),
        )
    }

    /// The paths the checkout's own index or its `HEAD` adds against `base` that are files on
    /// disk now: an ignored file the run force-added or committed, which the untracked listing
    /// leaves out. A nested repository (a gitlink) is not one.
    fn added_paths(&self, base: &str) -> Option<Vec<Vec<u8>>> {
        let mut paths = Vec::new();
        for side in [
            &["--cached", "--end-of-options", base][..],
            &["--end-of-options", base, "HEAD"][..],
        ] {
            let raw =
                self.out(&[&["diff", "--raw", "-z", "--no-renames"][..], side, &["--"]].concat())?;
            let mut fields = raw.split(|b| *b == 0);
            while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
                let meta = String::from_utf8_lossy(meta);
                let meta: Vec<&str> = meta.split(' ').collect();
                let gitlink = meta
                    .iter()
                    .take(2)
                    .any(|mode| mode.trim_start_matches(':') == "160000");
                if !gitlink && meta.last() == Some(&"A") && self.file_on_disk(path) {
                    paths.push(path.to_vec());
                }
            }
        }
        Some(paths)
    }

    /// Whether `path` (as git prints it) is on disk under the root, and not a folder.
    fn file_on_disk(&self, path: &[u8]) -> bool {
        #[cfg(unix)]
        let path = Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(path));
        #[cfg(not(unix))]
        let Ok(path) = std::str::from_utf8(path).map(Path::new) else {
            return false;
        };
        std::fs::symlink_metadata(self.root.join(path)).is_ok_and(|m| !m.is_dir())
    }

    /// The worktree's full diff against `base`, new files included, as `git diff` prints it
    /// (no colour, no external diff, no textconv, `a/` and `b/` prefixes from the root whatever
    /// the checkout's settings say). The private index is read from `base` and each new file
    /// (untracked and not ignored, or added by the checkout's index or `HEAD`) is added to it
    /// with intent to add only (no file is read, so nothing converts it). A new nested
    /// repository is never added (adding one reads its settings and runs its filters), and a
    /// tracked one is never status-checked (`--ignore-submodules=dirty`: that `git status`
    /// would run with its own settings, ours dropped).
    pub fn diff_against(&self, base: &str) -> Option<Vec<u8>> {
        self.index_against(base)?;
        self.index_out(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            "--submodule=short",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-relative",
            "--end-of-options",
            base,
            "--",
        ])
    }

    /// The paths that differ between `base` and the worktree, read as [`Self::diff_against`]
    /// reads them: committed since `base`, staged, unstaged, or new. Never `git status` alone,
    /// which misses an edit committed since `base`.
    pub fn changed_against(&self, base: &str) -> Option<Vec<String>> {
        self.index_against(base)?;
        let out = self.index_out(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            "--no-relative",
            "--end-of-options",
            base,
            "--",
        ])?;
        Some(
            out.split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect(),
        )
    }

    /// Reads `base` into the private index and adds the worktree's new files to it as intent
    /// to add, so a diff against `base` sees them.
    fn index_against(&self, base: &str) -> Option<()> {
        self.index_out(&["read-tree", "--end-of-options", base])?;
        let mut new = std::collections::BTreeSet::new();
        for path in self.new_paths()? {
            if !path.ends_with(b"/") {
                new.insert(path);
            }
        }
        new.extend(self.added_paths(base)?);
        if !new.is_empty() {
            let mut list = Vec::new();
            for path in new {
                list.extend_from_slice(&path);
                list.push(0);
            }
            self.index_cmd()
                .args([
                    "add",
                    "-N",
                    "-f",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ])
                .stdin(list)
                .run()
                .ok()?;
        }
        Some(())
    }
}

/// The repository an `n/a` reason is checked against: the run's base commit and its worktree.
#[derive(Debug)]
pub struct NaRepo<'a> {
    /// Reads only, through [`GuardedRead`]: nothing the checkout's own settings name runs or
    /// changes what git reports. Its private index is read from the base commit.
    read: GuardedRead<'a>,
    root: &'a Path,
    base: &'a str,
}

impl<'a> NaRepo<'a> {
    /// `None` (the reason is then refused: no repository to check it against) when the
    /// checkout cannot be read safely ([`GuardedRead::new`]).
    pub fn new(git: &tamma_git::Git, root: &'a Path, base: &'a str) -> Option<Self> {
        Some(NaRepo {
            read: GuardedRead::new(git, root)?,
            root,
            base,
        })
    }

    fn cmd(&self) -> tamma_git::runner::GitCmd<'_> {
        self.read.cmd()
    }

    fn git_out(&self, args: &[&str]) -> Option<Vec<u8>> {
        self.read.out(args)
    }

    /// A command on the private index read from the base commit (see
    /// [`GuardedRead::index_out`]).
    fn base_out(&self, args: &[&str]) -> Option<Vec<u8>> {
        self.read.index_out(args)
    }

    /// The run's change against the base commit (new files included). Any git command that
    /// fails, or a path that is not UTF-8, makes the change unreadable, never empty.
    pub fn change(&self) -> RunChange {
        self.read_change().unwrap_or(RunChange {
            unreadable: true,
            ..RunChange::default()
        })
    }

    fn read_change(&self) -> Option<RunChange> {
        // "<tag> <mode> <oid> <stage>\t<path>\0" for every index entry.
        let listed = self.git_out(&["ls-files", "-v", "-s", "-z"])?;
        let entries: Vec<&[u8]> = listed
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .collect();
        // `ls-files -v` tags an assume-unchanged file in lowercase and a skip-worktree file `S`.
        // Such a change is refused whatever else it holds, so it is not read further.
        if entries
            .iter()
            .any(|e| e[0].is_ascii_lowercase() || e[0] == b'S')
        {
            return Some(RunChange {
                hidden: true,
                ..RunChange::default()
            });
        }
        // A tracked nested repository: what was written inside it is never read (it is not
        // status-checked, and its diff is a commit id), so the change is not readable.
        if entries.iter().any(|e| e.get(2..8) == Some(b"160000")) {
            return None;
        }
        self.base_out(&["read-tree", self.base])?;
        // `--ignore-submodules=dirty`: a nested repository is never status-checked (that
        // `git status` would run with its own settings, ours dropped).
        let raw = self.base_out(&[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--ignore-submodules=dirty",
            self.base,
            "--",
        ])?;
        let mut files = Vec::new();
        for (path, _) in raw_entries(&raw)? {
            let lines = self.changed_lines(&path)?;
            files.push((path, lines));
        }
        // Files the base commit does not hold and the checkout does not ignore, read as they
        // are on disk: nothing is added to an index, and nothing in git runs for them.
        let mut new: Vec<String> = self
            .read
            .new_paths()?
            .into_iter()
            .map(|p| String::from_utf8(p).ok())
            .collect::<Option<_>>()?;
        // What the checkout's own index and its `HEAD` hold against the base is the run's too,
        // even where the disk now says otherwise (a write staged or committed, then overwritten
        // or ignored). Their lines come from git's records: no worktree file is compared, so
        // nothing in git runs. Each path's diff is capped at [`MAX_NA_FILE_BYTES`]. A file
        // either adds is read from disk as well (an ignored file the run force-added).
        for side in [&["--cached", self.base][..], &[self.base, "HEAD"][..]] {
            let raw = self
                .git_out(&[&["diff", "--raw", "-z", "--no-renames"][..], side, &["--"]].concat())?;
            for (path, added) in raw_entries(&raw)? {
                if is_code_path(&path) {
                    let out =
                        self.git_out(&[&["diff"][..], &DIFF_TEXT, side, &["--", &path]].concat())?;
                    if out.len() as u64 > MAX_NA_FILE_BYTES {
                        return None;
                    }
                    files.push((path.clone(), diff_lines(&out)));
                }
                if added {
                    new.push(path);
                }
            }
        }
        // A path listed twice is read twice: no harm.
        for path in new {
            let lines = self.new_file_lines(&path)?;
            files.push((path, lines));
        }
        Some(RunChange {
            files,
            hidden: false,
            unreadable: false,
        })
    }

    /// The lines a diff of one path adds or removes, forced to text. (Every pathspec is
    /// literal: `tamma_git` sets `GIT_LITERAL_PATHSPECS`.)
    fn changed_lines(&self, path: &str) -> Option<Vec<String>> {
        let out = self.base_out(&[&["diff"][..], &DIFF_TEXT, &[self.base, "--", path]].concat())?;
        Some(diff_lines(&out))
    }

    /// Every line of a new code file: a regular file's text, or a link's target as git would
    /// record it (the link is never followed). Only code files' lines are checked, so another
    /// file is never opened. The path must lead down from the root through real folders (no
    /// `..`, no link on the way). Anything else (a nested repository such as `vendor/sub/` is a
    /// folder; a pipe is opened without waiting and refused), a file gone from disk, or a code
    /// file over [`MAX_NA_FILE_BYTES`] cannot be read in full: the change is then unreadable.
    fn new_file_lines(&self, path: &str) -> Option<Vec<String>> {
        use std::io::Read;
        use std::path::Component;
        if !is_code_path(path) {
            return Some(Vec::new());
        }
        let mut full = self.root.to_path_buf();
        let mut parts = Path::new(path).components().peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(name) = part else {
                return None;
            };
            full.push(name);
            if parts.peek().is_some() && !std::fs::symlink_metadata(&full).ok()?.is_dir() {
                return None;
            }
        }
        let text = match open_no_follow(&full) {
            Some(file) => {
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                let mut bytes = Vec::new();
                file.take(MAX_NA_FILE_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .ok()?;
                if bytes.len() as u64 > MAX_NA_FILE_BYTES {
                    return None;
                }
                String::from_utf8_lossy(&bytes).into_owned()
            }
            // Not opened: a link (read as its target), or nothing readable.
            None => std::fs::read_link(&full)
                .ok()?
                .to_string_lossy()
                .into_owned(),
        };
        Some(text.lines().map(str::to_owned).collect())
    }

    /// A regular file tracked at the base commit, as text: no link, no folder, no file over
    /// [`MAX_NA_FILE_BYTES`]. Git never tracks anything under `.git`.
    fn base_file(&self, path: &str) -> Option<String> {
        let tree = self.git_out(&["ls-tree", "-l", "-z", self.base, "--", path])?;
        let line = String::from_utf8_lossy(&tree).into_owned();
        // "<mode> blob <oid> <size>\t<path>\0": one regular file at exactly this path.
        let (meta, listed) = line.split_once('\t')?;
        let [mode, _, oid, size] = meta.split_whitespace().collect::<Vec<_>>()[..] else {
            return None;
        };
        let size: u64 = size.parse().ok()?;
        if listed != format!("{path}\0")
            || !matches!(mode, "100644" | "100755")
            || size > MAX_NA_FILE_BYTES
        {
            return None;
        }
        let blob = self.git_out(&["cat-file", "blob", oid])?;
        Some(String::from_utf8_lossy(&blob).into_owned())
    }

    /// The first [`MAX_NA_FILE_BYTES`] of a regular worktree file that stays inside the
    /// repository. A link out of it, a folder, a pipe or a device is never opened.
    fn work_file(&self, path: &str) -> Option<String> {
        use std::io::Read;
        let root = self.root.canonicalize().ok()?;
        let full = root.join(path).canonicalize().ok()?;
        if !full.starts_with(&root) || !std::fs::metadata(&full).ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&full)
            .ok()?
            .take(MAX_NA_FILE_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The first code file at the base commit that already logs or writes output.
    /// `None` when git could not search (exit 1 is "no match"); `Some(None)` when no code
    /// at the base logs.
    fn base_code_that_logs(&self) -> Option<Option<(String, &'static str)>> {
        let spec = format!("{}:", self.base);
        let out = self
            .cmd()
            .args(["grep", "-l", "-z", "-E", "-e", LOGGING_RE, self.base])
            .run_allow_fail()
            .ok()
            .filter(|o| matches!(o.code, Some(0 | 1)))?;
        Some(
            String::from_utf8_lossy(&out.stdout)
                .split('\0')
                .filter_map(|l| l.strip_prefix(&spec))
                .filter(|p| is_code_path(p))
                .find_map(|p| {
                    let text = self.base_file(p)?;
                    logging_marker(&text).map(|m| (p.to_owned(), m))
                }),
        )
    }
}

/// Whether a path is in a real test location: a `tests` or `__tests__` folder, or a
/// `*_test.*`, `*.test.*` or `*.spec.*` file.
/// The options every per-path diff is read with: forced to text, no textconv, no external
/// diff, no colour, no context.
const DIFF_TEXT: [&str; 5] = [
    "--text",
    "--no-textconv",
    "--no-ext-diff",
    "--no-color",
    "-U0",
];

/// The lines a diff adds or removes. Everything before the first hunk is the header (whatever
/// its prefixes); after it, every `+` or `-` line is a change, an added line that starts with
/// `++` included.
fn diff_lines(out: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(out)
        .lines()
        .skip_while(|l| !l.starts_with("@@"))
        .filter_map(|l| l.strip_prefix('+').or_else(|| l.strip_prefix('-')))
        .map(str::to_owned)
        .collect()
}

/// Each path of a `diff --raw -z --no-renames` and whether the diff adds it
/// (":<mode> <mode> <oid> <oid> <status>\0<path>\0"). `None` for a nested repository (a
/// gitlink, mode 160000: its diff is a commit id, not the lines written in it) on either side,
/// or a path that is not UTF-8 (it could not be handed back to git as it is).
fn raw_entries(raw: &[u8]) -> Option<Vec<(String, bool)>> {
    let mut fields = raw.split(|b| *b == 0);
    let mut entries = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let meta = String::from_utf8_lossy(meta);
        let meta: Vec<&str> = meta.split(' ').collect();
        if meta
            .iter()
            .take(2)
            .any(|mode| mode.trim_start_matches(':') == "160000")
        {
            return None;
        }
        let added = meta.last() == Some(&"A");
        entries.push((String::from_utf8(path.to_vec()).ok()?, added));
    }
    Some(entries)
}

/// A file opened for reading where the last step is not a link, and without waiting on a pipe.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> Option<std::fs::File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
        .ok()
}

/// A file opened for reading. A link is opened as itself (never followed), so it is not a
/// regular file and is refused.
#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_OPEN_REPARSE_POINT: a link is opened as itself, never followed.
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x0020_0000)
        .open(path)
        .ok()
}

fn is_test_location(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let file = p.rsplit('/').next().unwrap_or(&p);
    p.split('/').any(|c| c == "tests" || c == "__tests__")
        || file.contains("_test.")
        || file.contains(".test.")
        || file.contains(".spec.")
}

/// A path's file name and extension, lowercased.
fn file_and_ext(path: &str) -> (String, String) {
    let p = path.to_ascii_lowercase();
    let file = p.rsplit('/').next().unwrap_or(&p).to_owned();
    let ext = file.rsplit_once('.').map_or("", |(_, e)| e).to_owned();
    (file, ext)
}

/// Whether a changed path holds code whose lines can write or fail: not a test, a document, a
/// lock file, a generated or built file, or a style sheet.
fn is_code_path(path: &str) -> bool {
    let (file, ext) = file_and_ext(path);
    let doc = matches!(ext.as_str(), "md" | "markdown" | "txt" | "rst" | "adoc");
    let style = matches!(ext.as_str(), "css" | "scss" | "sass" | "less" | "styl");
    let lock = ext == "lock"
        || matches!(
            file.as_str(),
            "package-lock.json" | "npm-shrinkwrap.json" | "pnpm-lock.yaml" | "go.sum"
        );
    let generated = file.contains(".min.")
        || file.contains(".generated.")
        || file.contains("_generated.")
        || ext == "snap"
        || path
            .to_ascii_lowercase()
            .split('/')
            .any(|c| matches!(c, "dist" | "generated" | "__generated__"));
    !(is_test_location(path) || doc || style || lock || generated)
}

/// Whether a repository rule may live in `path`: a document, a config file, a dotfile, or a
/// linter's config (`eslint.config.js`). A comment in ordinary code is not a rule.
fn is_rule_file(path: &str) -> bool {
    let (file, ext) = file_and_ext(path);
    matches!(
        ext.as_str(),
        "md" | "markdown"
            | "txt"
            | "rst"
            | "adoc"
            | "json"
            | "jsonc"
            | "json5"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "xml"
            | "properties"
    ) || file.starts_with('.')
        || file.contains("lint")
}

/// The shape of code that writes or fails in a changed line of `path`, by a closed name. Calls
/// that persist (`.save(`, `.setItem(`, `redis.setex(`, `cursor.execute(`, `db.run(`,
/// `os.Create(`, `open(path, 'w')`), error values and failure paths (`throw`, `catch`,
/// `Promise.reject(`, `new Error(`, `fmt.Errorf(`, `if err != nil`, `assert`, `rescue`,
/// `.unwrap()`, Rust's `?`), exits and SQL that writes. In-memory calls (`.set(`, `.delete(`,
/// `.insert(`, `.update(`, `.remove(`, `.exec(`, `createElement(`) are not shapes.
fn write_or_fail_shape(path: &str, line: &str) -> Option<&'static str> {
    use regex::Regex;
    use std::sync::OnceLock;
    static SHAPES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    let shapes = SHAPES.get_or_init(|| {
        include_str!("write_shapes.tsv")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let (name, re) = l.split_once('\t').expect("a `label<TAB>pattern` line");
                (name, Regex::new(re).expect("valid literal patterns"))
            })
            .collect()
    });
    static RUST_TRY: OnceLock<Regex> = OnceLock::new();
    let rust_try = RUST_TRY
        .get_or_init(|| Regex::new(r"\)\?\s*(?:[;.)]|$)").expect("a valid literal pattern"));
    if let Some((name, _)) = shapes.iter().find(|(_, re)| re.is_match(line)) {
        return Some(name);
    }
    let ext = file_and_ext(path).1;
    if names_a_write(&ext, line) {
        return Some("a write call");
    }
    if matches!(ext.as_str(), "sh" | "bash" | "zsh" | "ksh") {
        if let Some(shape) = shell_write(line) {
            return Some(shape);
        }
    }
    // Rust's `?` returns the error; in JavaScript `?.` is only optional chaining.
    (ext == "rs" && rust_try.is_match(line)).then_some("?")
}

/// Shell that writes: a file command (`rm`, `cp`, `rsync`, `sed -i`, `find -delete`, `dd of=`,
/// one run by `xargs` or a `trap`, …), `curl` sending a write, a redirect into a file (`>`,
/// `>>`, `>|`, `&>`, `>&`; not `2>&1`, not `/dev/null`, `/dev/stdout` or `/dev/stderr`), or
/// `tee`. A `>` inside quotes, escaped, in `$(( ))`, or in a `(( ))` or `[[ ]]` test is not a
/// redirect.
fn shell_write(line: &str) -> Option<&'static str> {
    use regex::Regex;
    use std::sync::OnceLock;
    static COMMAND: OnceLock<Regex> = OnceLock::new();
    let command = COMMAND.get_or_init(|| {
        Regex::new(concat!(
            r"(?:^|[;&|(]|\bthen\b|\bdo\b|\belse\b|\bxargs\s+(?:-\S+\s+)*|\btrap\s+['\x22])\s*(?:sudo\s+)?",
            r"(?:rm|cp|mv|mkdir|rmdir|touch|ln|chmod|chown|install|truncate|rsync)(?:\s|$)",
            r"|\bg?sed\s(?:[^|;&]*\s)?-[a-zA-Z]*i|\bfind\s[^|;&]*\s-delete\b|\bdd\s[^|;&]*\bof="
        ))
        .expect("a valid literal pattern")
    });
    if command.is_match(line) {
        return Some("a shell file command");
    }
    // `-X DELETE` is found first, as a SQL write (`write_shapes.tsv`).
    static CURL: OnceLock<Regex> = OnceLock::new();
    let curl = CURL.get_or_init(|| {
        Regex::new(r"\bcurl\s[^|;&]*-X\s*(?:POST|PUT|PATCH)\b").expect("a valid literal pattern")
    });
    if curl.is_match(line) {
        return Some("an HTTP write");
    }
    static QUOTED: OnceLock<Regex> = OnceLock::new();
    let quoted = QUOTED.get_or_init(|| {
        Regex::new(r#"\$\(\(.*?\)\)|'[^']*'|"(?:[^"\\]|\\.)*""#).expect("a valid literal pattern")
    });
    static COMPARISON: OnceLock<Regex> = OnceLock::new();
    // Only a test at command position: line start, after `;`, `&&`, `||`, `!`, `(`, `$(`, `)`
    // (a `case` pattern) or `{`, or after `if`, `elif`, `while`, `until`, `then`, `do` or
    // `else`.
    let comparison = COMPARISON.get_or_init(|| {
        Regex::new(
            r"(?:^|[;&|!(){]|\b(?:if|elif|while|until|then|do|else)\b)\s*(\(\(.*?\)\)|\[\[.*?\]\])",
        )
        .expect("a valid literal pattern")
    });
    static REDIRECT: OnceLock<Regex> = OnceLock::new();
    let redirect = REDIRECT.get_or_init(|| {
        Regex::new(r"(?:^|[^<>=&0-9\\-])(?:[0-9]|&)?(?:>&|>>|>\||>)\s*([^\s&|;<>()]+)|\btee\b()")
            .expect("a valid literal pattern")
    });
    // Quoted text and `$(( ))` arithmetic go first: what is left of them can't start a test.
    let line = quoted.replace_all(line, "''");
    let line = comparison.replace_all(&line, |c: &regex::Captures| c[0].replace(&c[1], " "));
    redirect
        .captures_iter(&line)
        .any(|c| {
            c.get(1).is_none_or(|target| {
                let t = target.as_str();
                // `2>&1`, `>&2`: one stream into another.
                !(t.bytes().all(|b| b.is_ascii_digit())
                    || matches!(t, "/dev/null" | "/dev/stdout" | "/dev/stderr"))
            })
        })
        .then_some("a shell redirect")
}

/// Verbs that write wherever they appear in a call's name, in any case (`SaveChangesAsync`,
/// `WriteAllText`, `db.Exec`'s `execute` kin, `user.destroy`, `file.mkdirs`).
const WRITE_VERBS: &[&str] = &[
    "write", "save", "persist", "upsert", "unlink", "rmdir", "mkdir", "mkdirs", "mkdtemp",
    "rename", "commit", "rollback", "destroy", "execute",
];

/// Verbs that also name in-memory work (`seen.delete(id)`, `hash.update(chunk)`,
/// `items.insert(0, x)`, `classList.remove(c)`, `map.put(k, v)`): a write only in the forms
/// [`ambiguous_write`] accepts.
const AMBIGUOUS_VERBS: &[&str] = &[
    "create", "update", "delete", "insert", "replace", "remove", "put",
];

/// Receivers that are a database handle (`db.Create`, `session.delete`, `prisma.update`).
const DB_RECEIVERS: &[&str] = &[
    "db",
    "database",
    "conn",
    "connection",
    "client",
    "pool",
    "stmt",
    "statement",
    "tx",
    "txn",
    "cursor",
    "knex",
    "prisma",
    "supabase",
    "repo",
    "repository",
    "session",
    "em",
    "manager",
    "orm",
    "objects",
    "collection",
    "table",
    "sequelize",
    "mongoose",
    "dao",
];

/// Receivers that are the file system, whose copy, move, create, delete, append and remove
/// calls write (`fs.remove`, `Files.copy`, `File.AppendAllText`, `Directory.CreateDirectory`).
const FS_RECEIVERS: &[&str] = &[
    "fs",
    "fsp",
    "os",
    "File",
    "FileUtils",
    "Files",
    "Directory",
    "shutil",
];

/// HTTP clients, whose `put` and `delete` send a write (`axios.put`, `requests.delete`).
const HTTP_CLIENTS: &[&str] = &[
    "axios",
    "http",
    "https",
    "request",
    "requests",
    "httpx",
    "api",
    "got",
    "ky",
    "superagent",
];

/// Capitalised receivers that are a language's own in-memory types (`Object.create`).
const BUILTIN_TYPES: &[&str] = &[
    "Object",
    "Array",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Symbol",
    "Promise",
    "Date",
    "Math",
    "JSON",
    "Reflect",
    "Proxy",
    "Intl",
    "URL",
    "Buffer",
    "String",
    "Number",
    "Boolean",
    "Error",
    "React",
    "Vue",
    "Vec",
    "HashMap",
    "BTreeMap",
    "HashSet",
    "Regex",
    "List",
    "Collections",
    "Arrays",
    "StringBuilder",
    "Headers",
    "FormData",
    "Element",
    "Document",
];

/// The lower-case words of a name: `findByIdAndUpdate` → find, by, id, and, update;
/// `rm_rf` → rm, rf; `ExecContext` → exec, context.
fn name_words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        if !ch.is_alphanumeric() {
            prev_lower = false;
            words.push(String::new());
            continue;
        }
        if ch.is_uppercase() && prev_lower || words.is_empty() {
            words.push(String::new());
        }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
        if let Some(last) = words.last_mut() {
            last.extend(ch.to_lowercase());
        }
    }
    words.retain(|w| !w.is_empty());
    words
}

/// A capitalised receiver that is not a builtin type: a model (`User`, `Session`).
fn is_model(receiver: &str) -> bool {
    receiver.starts_with(|c: char| c.is_ascii_uppercase()) && !BUILTIN_TYPES.contains(&receiver)
}

/// The first name of the chain that ends just before byte `end` of `line`, stepping back over
/// calls and `.` (`knex('t').where({ id })` → `knex`).
fn chain_root(line: &str, end: usize) -> &str {
    let b = line.as_bytes();
    let mut i = end;
    let mut root = "";
    loop {
        if i > 0 && b[i - 1] == b')' {
            let mut depth = 0;
            while i > 0 {
                i -= 1;
                match b[i] {
                    b')' => depth += 1,
                    b'(' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        let name_end = i;
        while i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
            i -= 1;
        }
        if i == name_end {
            return root;
        }
        root = &line[i..name_end];
        if i == 0 || b[i - 1] != b'.' {
            return root;
        }
        i -= 1;
    }
}

/// Whether a line calls something whose name is a write, keyed on the verb in the name, with
/// or without parentheses in Ruby (`user.save`, `File.write path, text`), or on the result of
/// a query that starts at a database handle or a model (`knex('t').where(w).update(row)`).
fn names_a_write(ext: &str, line: &str) -> bool {
    use regex::Regex;
    use std::sync::OnceLock;
    static CALL: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(r"((?:[A-Za-z_$@][\w$]*\??(?:\.|::))*)([A-Za-z_$][\w$]*)(!?)\s*\(")
            .expect("a valid literal pattern")
    });
    static BARE: OnceLock<Regex> = OnceLock::new();
    let bare = BARE.get_or_init(|| {
        Regex::new(r#"((?:[A-Za-z_@][\w]*(?:\.|::))+)([a-z_]\w*)(!?)\??(?:\s+[\w"':@\[]|\s*$)"#)
            .expect("a valid literal pattern")
    });
    static ON_RESULT: OnceLock<Regex> = OnceLock::new();
    let on_result = ON_RESULT
        .get_or_init(|| Regex::new(r"\)\.([A-Za-z_]\w*)").expect("a valid literal pattern"));
    let bare_calls = (ext == "rb")
        .then(|| bare.captures_iter(line))
        .into_iter()
        .flatten();
    let named = call.captures_iter(line).chain(bare_calls).any(|c| {
        let chain = c.get(1).map_or("", |m| m.as_str());
        let after = &line[c.get(0).map_or(0, |m| m.end())..];
        call_writes(chain, &c[2], !c[3].is_empty(), after)
    });
    named
        || on_result.captures_iter(line).any(|c| {
            let root = chain_root(line, c.get(0).map_or(0, |m| m.start()) + 1);
            let verb = name_words(&c[1]);
            matches!(
                verb.first().map(String::as_str),
                Some("insert" | "update" | "delete" | "del")
            ) && (DB_RECEIVERS.contains(&root) || is_model(root))
        })
}

/// Whether a call of `name` on `chain` (`prisma.user.`, `File.`, ``) writes; `bang` is Ruby's
/// `!` after the name, and `after` is the line after the opening parenthesis.
fn call_writes(chain: &str, name: &str, bang: bool, after: &str) -> bool {
    let mut segs: Vec<&str> = chain
        .split(['.', ':'])
        .map(|s| s.trim_end_matches('?'))
        .filter(|s| !s.is_empty())
        .collect();
    if segs.first().is_some_and(|s| matches!(*s, "this" | "self")) {
        segs.remove(0);
    }
    let receiver = segs.last().copied().unwrap_or("");
    let words = name_words(name);
    let has = |w: &str| words.iter().any(|x| x == w);
    let first = words.first().map_or("", String::as_str);
    // Key-value and document stores' writes, and C's and PHP's file writes.
    if matches!(
        name,
        "setItem"
            | "removeItem"
            | "setex"
            | "sadd"
            | "lpush"
            | "rpush"
            | "zadd"
            | "setDoc"
            | "addDoc"
            | "updateDoc"
            | "deleteDoc"
            | "fwrite"
            | "file_put_contents"
    ) || name.starts_with("hset")
    {
        return true;
    }
    // C's stream writes, unless to the console.
    if matches!(name, "fputs" | "fprintf") {
        return !(after.contains("stderr") || after.contains("stdout"));
    }
    if receiver.ends_with("redis") && matches!(first, "set" | "del" | "incr" | "decr" | "expire") {
        return true;
    }
    // A unit of work's own writes (`session.add`, `em.merge`, `session.flush`).
    if DB_RECEIVERS.contains(&receiver) && matches!(first, "add" | "flush" | "merge") {
        return true;
    }
    // `buf.Write(chunk)`, `sb.WriteString(s)`: memory.
    let lower = receiver.to_ascii_lowercase();
    let buffer = matches!(lower.as_str(), "buf" | "sb")
        || lower.ends_with("buffer")
        || lower.ends_with("builder");
    if !buffer && words.iter().any(|w| WRITE_VERBS.contains(&w.as_str())) {
        return true;
    }
    // `rm`, `cp`, `mv`, `touch`, alone or as `cpSync`, `rm_rf`.
    if let [first, rest @ ..] = &words[..] {
        if matches!(first.as_str(), "rm" | "cp" | "mv" | "touch")
            && rest
                .iter()
                .all(|w| matches!(w.as_str(), "sync" | "rf" | "r" | "f"))
        {
            return true;
        }
    }
    if (has("copy") || has("append"))
        && (has("file") || name_words(receiver).contains(&"file".into()))
    {
        return true;
    }
    // The file system's own calls (`Files.copy`, `shutil.move`; an append names a file and is
    // found above); not a read
    // (`fs.createReadStream`).
    if FS_RECEIVERS.contains(&receiver)
        && matches!(first, "copy" | "move" | "create" | "delete" | "remove")
        && !has("read")
    {
        return true;
    }
    if http_send(&words, receiver, after) {
        return true;
    }
    // `db.Exec`, `db.ExecContext`, `conn.exec`; not a regular expression's `re.exec(text)`.
    if first == "exec" && (name.starts_with('E') || DB_RECEIVERS.contains(&receiver)) {
        return true;
    }
    ambiguous_write(&words, &segs, receiver, bang, after)
}

/// An HTTP request that sends data: `post` or `patch` (`axios.post`, `http.Post`,
/// `client.PostAsync`), or `put` on an HTTP client or database handle (`axios.put`,
/// `client.PutAsJsonAsync`). Not a route defined for one: a path as the first argument
/// (`router.post('/users', handler)`) on anything but an HTTP client.
fn http_send(words: &[String], receiver: &str, after: &str) -> bool {
    let Some((verb, rest)) = words.split_first() else {
        return false;
    };
    if !rest
        .iter()
        .all(|w| matches!(w.as_str(), "async" | "as" | "json"))
    {
        return false;
    }
    let client = HTTP_CLIENTS.contains(&receiver);
    let path = after.trim_start();
    let route = !client
        && path.starts_with(['\'', '"', '`'])
        && path.get(1..).is_some_and(|p| p.starts_with('/'));
    match verb.as_str() {
        "post" | "patch" => !route,
        "put" => client || DB_RECEIVERS.contains(&receiver),
        _ => false,
    }
}

/// A verb that also names in-memory work writes in a bulk or chained form (`deleteMany`,
/// `insertOne`, `putObject`, `bulkCreate`, `findByIdAndUpdate`, `findOrCreate`), or alone on
/// a database handle, a model (`User.create`), a repository or service (`userRepository.delete`),
/// or a chain two deep (`prisma.user.update`). An instance's own writes count too: Ruby's
/// `update!` or `update(name: n)`, and `delete()` with no arguments (`obj.delete()`); and so
/// does `delete` on an HTTP client.
fn ambiguous_write(
    words: &[String],
    segs: &[&str],
    receiver: &str,
    bang: bool,
    after: &str,
) -> bool {
    let Some(at) = words
        .iter()
        .position(|w| AMBIGUOUS_VERBS.contains(&w.as_str()))
    else {
        return false;
    };
    let verb = words[at].as_str();
    let (head, tail) = (&words[..at], &words[at + 1..]);
    let tail: Vec<&str> = tail
        .iter()
        .map(String::as_str)
        .filter(|w| *w != "async")
        .collect();
    let bulk = match verb {
        "remove" => false,
        "put" => matches!(tail[..], ["object" | "item" | "record" | "records"]),
        // `replaceAll` is string work.
        "replace" => matches!(tail[..], ["one" | "many"]),
        _ => matches!(tail[..], ["one" | "many" | "all" | "batch"]),
    };
    let chained = head == ["bulk"] || head.last().is_some_and(|w| w == "and" || w == "or");
    if bulk || chained {
        return true;
    }
    if !(head.is_empty() && tail.is_empty()) {
        return false;
    }
    static KEYWORDS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let keywords = KEYWORDS
        .get_or_init(|| regex::Regex::new(r"^\s*[a-z_]\w*:\s").expect("a valid literal pattern"));
    let instance = !receiver.is_empty()
        && (bang || keywords.is_match(after) || (verb == "delete" && after.starts_with(')')));
    match verb {
        // `users.create(row)`, `axios.create(config)`: any receiver but a builtin type.
        "create" => !receiver.is_empty() && !BUILTIN_TYPES.contains(&receiver),
        "update" | "delete" | "insert" => {
            let lower = receiver.to_ascii_lowercase();
            instance
                || DB_RECEIVERS.contains(&receiver)
                || is_model(receiver)
                || segs.len() >= 2
                || (verb == "delete" && HTTP_CLIENTS.contains(&receiver))
                || ["repository", "repo", "model", "dao", "service"]
                    .iter()
                    .any(|end| lower.ends_with(end))
        }
        _ => false,
    }
}

/// Logging or output already in a file, by a closed name for the marker that shows it.
fn logging_marker(text: &str) -> Option<&'static str> {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE
        .get_or_init(|| Regex::new(&format!("(?m){LOGGING_RE}")).expect("a valid literal pattern"));
    let found = re.find(text)?.as_str();
    [
        "Console.Write",
        "console.",
        "process.std",
        "sys.std",
        "logger.",
        "LOGGER.",
        "Logger.",
        "logging.",
        "log::",
        "tracing::",
        "println!",
        "print!",
        "System.",
        "fmt.",
        "log.",
        "LOG.",
        "printf(",
        "print(",
        "puts",
    ]
    .into_iter()
    .find(|m| found.contains(m))
}

/// The words that tie a quoted rule to its item: the rule must be about logging, errors or data.
fn rule_words(id: &str) -> &'static [&'static str] {
    match id {
        "logging" | "logs" => &["console", "log", "logs", "print"],
        "error_handling" => &[
            "throw",
            "catch",
            "error",
            "errors",
            "exception",
            "exceptions",
        ],
        _ => &["write", "writes", "store", "persist", "save", "database"],
    }
}

/// Words that make a quote a prohibition, not a description.
const PROHIBITIONS: &[&str] = &[
    "never",
    "must not",
    "do not",
    "don't",
    "shall not",
    "may not",
    "forbid",
    "forbids",
    "forbidden",
    "disallow",
    "disallows",
    "disallowed",
    "prohibit",
    "prohibits",
    "prohibited",
];

/// Whether a quote forbids something: a prohibition word, or a linter's `no-…` rule name.
fn is_prohibition(quote: &str) -> bool {
    let lower = quote.to_lowercase();
    PROHIBITIONS.iter().any(|w| whole_words_in(&lower, w))
        || lower
            .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .any(|t| t.starts_with("no-") && t.len() > 3)
}

/// Whether `needle` occurs in `hay` as whole words: neither end cuts into a letter or digit.
fn whole_words_in(hay: &str, needle: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    hay.match_indices(needle).any(|(at, _)| {
        let before = hay[..at].chars().next_back();
        let after = hay[at + needle.len()..].chars().next();
        let first = needle.chars().next();
        let last = needle.chars().next_back();
        !(word(before) && word(first)) && !(word(after) && word(last))
    })
}

/// The first code line the change touches that writes or fails, as (path, shape).
fn touched_write_or_fail(change: &RunChange) -> Option<(&str, &'static str)> {
    change
        .files
        .iter()
        .filter(|(path, _)| is_code_path(path))
        .find_map(|(path, lines)| {
            lines
                .iter()
                .find_map(|l| write_or_fail_shape(path, l))
                .map(|shape| (path.as_str(), shape))
        })
}

/// Why an `n/a` on error handling, logging or data is not accepted, as the note for the next
/// attempt; `None` when Tamma checked its reason and it holds. `change` is the run's change
/// against its base ([`NaRepo::change`]): `None` at design, before any change exists. `repo` is
/// `None` when there is no repository to check against. The note names only the item, a path
/// and a closed name: never a file's text.
pub fn na_refusal(
    claim: &super::coding::NaClaim,
    change: Option<&RunChange>,
    repo: Option<&NaRepo>,
) -> Option<String> {
    use super::coding::NaReason;
    let id = &claim.id;
    let refuse = |why: String| {
        Some(format!(
            "{} {why} Otherwise mark `{id}` done and say what the change does.",
            super::coding::na_not_accepted(id)
        ))
    };
    let Some(reason) = &claim.reason else {
        return refuse(format!(
            "it has no reason Tamma can check. Give `na`: {{\"kind\": \"{}\"}} when the change touches no code that writes or fails, or {{\"kind\": \"{}\", \"file\": \"...\", \"quote\": \"...\"}} citing the repository rule.",
            super::coding::NA_NO_WRITE_OR_FAIL_PATH,
            super::coding::NA_REPO_RULE
        ));
    };
    let Some(repo) = repo else {
        return refuse("Tamma has no repository to check the reason against.".into());
    };
    if change.is_some_and(|c| c.unreadable) {
        return refuse("Tamma could not read the whole change from git (a git command failed, a path is not UTF-8, or the change holds a nested repository).".into());
    }
    if change.is_some_and(|c| c.hidden) {
        return refuse("git is told to hide changes to tracked files here (assume-unchanged or skip-worktree), so Tamma cannot read the whole change.".into());
    }
    match reason {
        NaReason::NoWriteOrFailPath => {
            let Some(change) = change else {
                return refuse("at design there is no change yet to check \"no code that writes or fails is touched\" against; at design, cite a repo_rule.".into());
            };
            let (path, shape) = touched_write_or_fail(change)?;
            refuse(format!(
                "the change touches code that writes or fails: `{}` changes a line with {shape}.",
                note_name(path)
            ))
        }
        NaReason::RepoRule { file, quote } => {
            let file = file.trim();
            let shown = note_name(file);
            if change.is_some_and(|c| c.files.iter().any(|(p, _)| p == file)) {
                return refuse(format!("`{shown}` is changed by this run, so it is not a rule the repository already had."));
            }
            let Some(text) = repo.base_file(file) else {
                return refuse(format!("`{shown}` is not a regular file tracked at the run's base commit (under 1 MB, outside `.git`)."));
            };
            if !is_rule_file(file) {
                return refuse(format!("`{shown}` is code, not a rule file: cite a document, a config file or a linter's config."));
            }
            let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
            let quote = words(quote);
            if !NA_QUOTE_CHARS.contains(&quote.chars().count()) {
                return refuse(format!(
                    "the quoted rule must be {} to {} characters long.",
                    NA_QUOTE_CHARS.start(),
                    NA_QUOTE_CHARS.end()
                ));
            }
            let lower = quote.to_lowercase();
            if !rule_words(id).iter().any(|w| whole_words_in(&lower, w)) {
                return refuse(format!(
                    "the quoted rule is not about `{id}`: it names none of {}.",
                    rule_words(id).join(", ")
                ));
            }
            if !is_prohibition(&quote) {
                return refuse("the quote does not forbid anything: a rule says never, must not, do not or forbid, or names a linter's `no-…` rule.".into());
            }
            if !whole_words_in(&words(&text), &quote) {
                return refuse(format!(
                    "`{shown}` does not hold the quoted rule word for word."
                ));
            }
            if matches!(id.as_str(), "logging" | "logs") {
                let logged = match change {
                    Some(change) => change
                        .files
                        .iter()
                        .filter(|(p, _)| is_code_path(p))
                        .find_map(|(p, _)| {
                            repo.work_file(p)
                                .and_then(|t| logging_marker(&t))
                                .map(|m| (p.clone(), m))
                        }),
                    None => match repo.base_code_that_logs() {
                        Some(found) => found,
                        None => {
                            return refuse(
                                "Tamma could not search the base commit's code for logging.".into(),
                            )
                        }
                    },
                };
                if let Some((path, marker)) = logged {
                    return refuse(format!(
                        "`{}` already logs or writes output (`{marker}`), so the rule does not rule logging out. Report failures the same way.",
                        note_name(&path)
                    ));
                }
                return None;
            }
            // Error handling and data apply to code the change touches that writes or fails,
            // whatever a rule forbids elsewhere.
            let (path, shape) = change.and_then(touched_write_or_fail)?;
            refuse(format!(
                "the change touches code that writes or fails (`{}` changes a line with {shape}), so `{id}` applies to it.",
                note_name(path)
            ))
        }
    }
}

/// Whether a path names a test file (by the common layouts and names: `tests/`, `spec/`,
/// `__tests__`, `Foo.Tests/`, `*.test.*`, `*_spec.*`, `test_*`, …), test data (`fixtures/` at
/// the top or under a test root such as `tests/`, `e2e/`, `cypress/` or `Foo.Tests/`, `testdata/`, `__mocks__/`, `__fixtures__/`) or a test runner's
/// config (`jest.config.*`, `jest.setup.*`, `vitest.config.*`, `playwright.config.*`,
/// `pytest.ini`).
pub fn is_test_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let file = p.rsplit('/').next().unwrap_or_default();
    // A test-support folder: `testutils/`, `test_helpers/`, `test-support/`.
    let support_dir = p.split('/').rev().skip(1).any(|dir| {
        let dir = dir.replace(['_', '-'], "");
        dir.starts_with("test")
            && ["util", "helper", "support"]
                .iter()
                .any(|w| dir.contains(w))
    });
    // Test data and doubles: fixtures, Go's `testdata/`, Jest's `__mocks__/` and
    // `__fixtures__/`, and the test runner's own config.
    // `fixtures/` only at the top or inside a test folder: `src/fixtures/` can be product code.
    let dirs: Vec<&str> = p.split('/').collect();
    let dirs = &dirs[..dirs.len().saturating_sub(1)];
    let data_dir = dirs.iter().enumerate().any(|(at, dir)| match *dir {
        "testdata" | "__mocks__" | "__fixtures__" => true,
        "fixtures" => {
            at == 0
                || dirs[..at].iter().any(|d| {
                    matches!(
                        *d,
                        "test"
                            | "tests"
                            | "spec"
                            | "__tests__"
                            | "e2e"
                            | "cypress"
                            | "playwright"
                            | "integration"
                    ) || d.ends_with(".tests")
                        || d.ends_with("_tests")
                        || d.ends_with("-tests")
                })
        }
        _ => false,
    });
    data_dir
        || file.starts_with("jest.config.")
        || file.starts_with("jest.setup.")
        || file.starts_with("playwright.config.")
        || file == "pytest.ini"
        || file.starts_with("vitest.config.")
        || p.contains("/tests/")
        || p.starts_with("tests/")
        || p.contains("/test/")
        || p.starts_with("test/")
        || p.starts_with("spec/")
        // RSpec's folder below the top only for Ruby: `src/spec/parser.ts` is production code.
        || (p.contains("/spec/") && p.ends_with(".rb"))
        || matches!(file, "tests.rs" | "test.rs" | "conftest.py")
        || support_dir
        || p.contains(".tests/")
        || p.contains("__tests__")
        || p.contains(".test.")
        || p.contains(".spec.")
        || p.contains("_test.")
        || p.contains("_spec.")
        || file.starts_with("test_")
}

pub(crate) fn is_assertion(t: &str) -> bool {
    t.starts_with("assert")
        || t.contains("expect(")
        || t.contains("assert_eq!")
        || t.contains("assert!(")
        || t.contains("Assert.")
        || t.contains("self.assert")
        || t.contains("require.")
}

/// An assertion that cannot fail.
pub(crate) fn is_trivial_assertion(t: &str) -> bool {
    let t: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    t == "assertTrue"
        || t == "assertTrue;"
        || [
            "assert!(true)",
            "assert(true)",
            "assertTrue(true)",
            "expect(true)",
            "Assert.True(true)",
            "self.assertTrue(True)",
        ]
        .iter()
        .any(|p| t.contains(p))
}

/// A skip marker in test syntax (an added `.skip(` elsewhere is ordinary code).
pub(crate) fn is_skip(t: &str) -> bool {
    (t.starts_with("#[") && t.contains("ignore"))
        || t.starts_with("it.skip(")
        || t.starts_with("test.skip(")
        || t.starts_with("describe.skip(")
        || t.starts_with("xit(")
        || t.starts_with("xtest(")
        || t.starts_with("xdescribe(")
        || t.contains("@pytest.mark.skip")
        || t.contains("@unittest.skip")
        || t.contains("pytest.skip(")
        || t.contains("t.Skip(")
        || t.contains("t.SkipNow(")
        || t.starts_with("@Disabled")
        || t.starts_with("@Ignore")
        || t.contains("[Fact(Skip")
        || t.contains("[Theory(Skip")
}

/// The ways a diff hides the symptom instead of removing the cause, read from the diff itself
/// (`skipped_test`, `weakened_test`, `catch_all`). A deleted test file weakens the tests, and
/// so does a removed assertion that is neither moved (added back elsewhere) nor replaced by
/// another real assertion in the same file; an added skip marker skips a test (an attribute
/// split over lines included); an empty catch swallows the failure.
pub fn masking_in_diff(diff: &str) -> Vec<String> {
    let mut found: Vec<&str> = Vec::new();
    let mut file = String::new();
    let mut deleting_file = false;
    let mut in_attribute = false;
    // Removed and added assertions, by file, whitespace collapsed.
    let mut removed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut added: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let norm = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            file = rest.split(" b/").next().unwrap_or_default().to_owned();
            deleting_file = false;
            in_attribute = false;
            continue;
        }
        if line.starts_with("deleted file mode") {
            deleting_file = true;
            if is_test_path(&file) {
                found.push("weakened_test");
            }
            continue;
        }
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            let t = text.trim();
            if in_attribute {
                if t.contains("ignore") {
                    found.push("skipped_test");
                }
                if t.contains(']') {
                    in_attribute = false;
                }
            } else if t.starts_with("#[") && !t.contains(']') {
                in_attribute = true;
            }
            if is_skip(t) {
                found.push("skipped_test");
            }
            let swallow = t.contains("catch (_) {}")
                || t.contains("catch (e) {}")
                || t.contains("catch {}")
                || t.contains("catch(e) {}")
                || t == "except:"
                || t.starts_with("except Exception: pass")
                || t.contains(".catch(() => {})");
            if swallow {
                found.push("catch_all");
            }
            if is_assertion(t) {
                added.entry(file.clone()).or_default().push(norm(t));
            }
        } else if let Some(text) = line.strip_prefix('-') {
            let t = text.trim();
            if !deleting_file && is_assertion(t) && is_test_path(&file) {
                removed.entry(file.clone()).or_default().push(norm(t));
            }
        }
    }
    // A removed assertion added back anywhere is a move; what is left must be replaced by as
    // many real assertions added in the same file.
    let mut spare: Vec<(&String, &String)> = added
        .iter()
        .flat_map(|(f, lines)| lines.iter().map(move |l| (f, l)))
        .collect();
    let mut left: BTreeMap<&String, usize> = BTreeMap::new();
    for (f, lines) in &removed {
        for l in lines {
            if let Some(i) = spare.iter().position(|(_, a)| *a == l) {
                spare.swap_remove(i);
            } else {
                *left.entry(f).or_default() += 1;
            }
        }
    }
    for (f, n) in left {
        let replacements = spare
            .iter()
            .filter(|(sf, l)| *sf == f && !is_trivial_assertion(l))
            .count();
        if replacements < n {
            found.push("weakened_test");
        }
    }
    found.sort_unstable();
    found.dedup();
    found.into_iter().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A red test path under a symlinked folder, or one going outside the worktree, is never
    /// contained; a symlinked file is found so callers can refuse to write through it.
    #[cfg(unix)]
    #[test]
    fn a_red_test_path_through_a_symlink_is_not_contained() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("test")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("a.test.js"), "outside").unwrap();
        assert!(contained_file(&root, "test/a.test.js").is_some());
        assert!(contained_file(&root, "new/dir/a.test.js").is_some());
        assert!(contained_file(&root, "../outside/a.test.js").is_none());
        assert!(contained_file(&root, "/etc/hosts").is_none());
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        assert!(contained_file(&root, "linked/a.test.js").is_none());
        assert!(contained_file(&root, "linked/deeper/a.test.js").is_none());
        std::os::unix::fs::symlink(outside.join("a.test.js"), root.join("test/b.test.js")).unwrap();
        let file = contained_file(&root, "test/b.test.js").unwrap();
        assert!(
            is_symlink(&file),
            "a symlinked file is reported so it is never written through"
        );
    }

    /// A plan that marks no guards.
    static NO_GUARDS: BTreeSet<String> = BTreeSet::new();
    /// The old tests' re-run at baseline found none failing: an old test failing after red is
    /// red's (`old_test_broke`), as before the re-run existed.
    static PASSES_AT_BASELINE: BaselineRerun = BaselineRerun::Ran {
        failing: BTreeSet::new(),
    };

    fn out(code: i32, text: &str) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text.into(),
            full_output: None,
            report: None,
        }
    }

    #[test]
    fn the_new_tests_that_already_pass_are_named_as_their_files_declare_them() {
        let baseline = RunCounts::default();
        let failing = BTreeSet::from([
            "move_test::ac1_moves_a_booking".to_owned(),
            "tests/move.test.js › ac3 clash for room 4".to_owned(),
        ]);
        let ran = BTreeSet::from(["move_test::old_rename_kept".to_owned()]);
        let added = "#[test]\nfn ac1_moves_a_booking() {}\n#[test]\nfn ac2_keeps_the_length() {}\n\
            #[test]\nfn old_rename_kept() {}\n\
            test(`ac3 clash for room ${n}`, () => {});\ntest(`ac4 series overlap ${n}`, () => {});\n";
        let inp = RedInput {
            baseline: &baseline,
            after: &baseline,
            baseline_failing: None,
            baseline_ran: Some(&ran),
            after_failing: &failing,
            added_markers: 5,
            added_text: added,
            before_text: "",
            after_text: added,
            only_tests_changed: true,
            output_names_red_file: false,
            baseline_rerun: Some(&PASSES_AT_BASELINE),
            guards: &NO_GUARDS,
            after_ran: None,
        };
        // ac1 and ac3 fail; old_rename_kept ran before red, so it is not a new test.
        assert_eq!(
            passing_new_tests(&inp),
            vec![
                "ac2_keeps_the_length".to_owned(),
                "ac4 series overlap ${n}".to_owned()
            ]
        );
    }

    #[test]
    fn line_ends_alone_do_not_change_the_red_tests_hash() {
        let dir = tempfile::tempdir().unwrap();
        let files = vec!["tests/a_test.rs".to_owned()];
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join(&files[0]), "#[test]\nfn a() {}\n").unwrap();
        let lf = red_tests_sha256(dir.path(), &files);
        std::fs::write(dir.path().join(&files[0]), "#[test]\r\nfn a() {}\r\n").unwrap();
        assert_eq!(red_tests_sha256(dir.path(), &files), lf);
        std::fs::write(dir.path().join(&files[0]), "#[test]\r\nfn a() { b() }\r\n").unwrap();
        assert_ne!(red_tests_sha256(dir.path(), &files), lf);
    }

    /// Every way a Rust test module is commonly written starts the guarded part at the module,
    /// so a helper above its first test is guarded. A `not(test)` module is production code.
    #[test]
    fn every_test_module_form_guards_the_helpers_above_its_first_test() {
        let code = |attr: &str, body: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n{attr}\nmod tests {{\n    fn setup() -> u8 {{ {body} }}\n    #[test]\n    fn a() {{ assert_eq!(setup(), 1); }}\n}}\n")
        };
        for attr in [
            "#[cfg(test)]",
            "#[cfg(all(test, unix))]",
            "#[cfg(any(test, feature = \"x\"))]",
            "#[cfg(test)]\n/* note */",
            "#[cfg(test)]\n/*\n * note\n */",
            "#[cfg(test)]\n// note\n#[allow(dead_code)]",
            "#[cfg(\n    test\n)]",
            "#[cfg(test)] #[allow(dead_code)]",
            "#[cfg(test)] /* note */",
        ] {
            let (one, two) = (code(attr, "1"), code(attr, "2"));
            assert_ne!(
                test_part("src/lib.rs", one.as_bytes()),
                test_part("src/lib.rs", two.as_bytes()),
                "{attr}"
            );
        }
        // Production code under `not(test)` or a test-named feature is not a test module: only
        // the test is guarded.
        for attr in ["#[cfg(not(test))]", "#[cfg(feature = \"test\")]"] {
            let text = format!("{attr}\nmod real {{ pub fn b() {{}} }}\n#[test]\nfn a() {{}}\n");
            assert_eq!(
                test_part("src/lib.rs", text.as_bytes()),
                b"#[test]\nfn a() {}\0",
                "{attr}"
            );
        }
    }

    /// Rust that is not UTF-8 is not read: with a test line it is guarded whole.
    #[test]
    fn invalid_utf8_in_a_rust_file_with_tests_is_guarded_whole() {
        let mut text = b"pub fn a() -> &'static [u8] { b\"\xff\xfe\xfd\xfc\" }\n".to_vec();
        text.extend_from_slice(b"#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n");
        assert_eq!(test_part("src/lib.rs", &text), text);
    }

    /// A test module whose cfg also says `not(…)` about something else, and one whose second
    /// attribute spans lines (as rustfmt wraps it), are test modules.
    #[test]
    fn test_module_forms_with_not_or_a_wrapped_attribute_guard_their_helpers() {
        let code = |attr: &str, body: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n{attr}\nmod tests {{\n    fn setup() -> u8 {{ {body} }}\n    #[test]\n    fn a() {{ assert_eq!(setup(), 1); }}\n}}\n")
        };
        for attr in [
            "#[cfg(all(test, not(windows)))]",
            "#[cfg(all(test, not(feature = \"x\")))]",
            "#[cfg(test)]\n#[allow(\n    clippy::unwrap_used,\n    clippy::expect_used\n)]",
        ] {
            let (one, two) = (code(attr, "1"), code(attr, "2"));
            assert_ne!(
                test_part("src/lib.rs", one.as_bytes()),
                test_part("src/lib.rs", two.as_bytes()),
                "{attr}"
            );
        }
    }

    /// A bracket inside a string in a wrapped attribute does not end it early, and a file with
    /// an attribute after the test cfg that never closes (which `syn` cannot read) is guarded
    /// whole.
    #[test]
    fn a_wrapped_attribute_reads_its_strings_and_fails_closed() {
        let code = |attr: &str, body: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n{attr}\nmod tests {{\n    fn setup() -> u8 {{ {body} }}\n    #[test]\n    fn a() {{ assert_eq!(setup(), 1); }}\n}}\n")
        };
        let attr = "#[cfg(test)]\n#[doc = \"a ] in a string\n and [ another\"]";
        assert_ne!(
            test_part("src/lib.rs", code(attr, "1").as_bytes()),
            test_part("src/lib.rs", code(attr, "2").as_bytes())
        );
        let unclosed = "pub fn a() -> u8 { 1 }\n#[cfg(test)]\n#[allow(\n    dead_code,\nfn helper() -> u8 { 1 }\n#[test]\nfn t() {}\n";
        assert_eq!(
            test_part("src/lib.rs", unclosed.as_bytes()),
            unclosed.as_bytes()
        );
    }

    /// A product folder named `fixtures` is not test data.
    #[test]
    fn a_product_fixtures_folder_is_not_a_test_path() {
        for p in [
            "src/features/fixtures/FixtureList.tsx",
            "src/fixtures/schedule.rs",
        ] {
            assert!(!is_test_path(p), "{p}");
        }
    }

    /// Test data, doubles and the test runner's config are guarded with the tests.
    #[test]
    fn test_data_and_support_paths_are_test_paths() {
        for p in [
            "src/__tests__/a.js",
            "pkg/foo_test.go",
            "src/a.spec.ts",
            "fixtures/data.json",
            "testdata/golden.txt",
            "pkg/testdata/in.json",
            "__mocks__/api.js",
            "src/__fixtures__/x.json",
            "jest.config.js",
            "vitest.config.ts",
            "jest.setup.js",
            "playwright.config.ts",
            "pytest.ini",
            "tests/fixtures/a.json",
            "spec/fixtures/a.yml",
            "e2e/fixtures/user.json",
            "cypress/fixtures/user.json",
            "src/app.tests/fixtures/a.json",
        ] {
            assert!(is_test_path(p), "{p}");
        }
        for p in [
            "src/fixture.rs",
            "src/testdata.rs",
            "src/mocks/api.js",
            "docs/jest-notes.md",
        ] {
            assert!(!is_test_path(p), "{p}");
        }
    }

    /// A source file's test items are guarded, each one ended by a NUL byte; the production
    /// code around them is not.
    #[test]
    fn a_source_file_is_guarded_at_its_test_items() {
        let code =
            b"pub fn a() -> u8 { 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n";
        assert_eq!(
            test_part("src/lib.rs", code),
            &b"#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\0"[..]
        );
        // A `#[cfg(test)]` on a `use` above the production code is not where the tests start:
        // a change to that code below it is not a change to the tests (review of #553; 41 of
        // this repository's 344 inline-test files have one, e.g. tamma-decide's matcher.rs).
        // The `#[cfg(test)]` items themselves are guarded, each one alone.
        let with_use = |body: &str| {
            format!("#[cfg(test)] use std::fmt::Debug;\n#[cfg(test)]\nstruct Probe;\npub fn a() -> u8 {{ {body} }}\n#[cfg(test)]\n#[allow(dead_code)]\nmod tests {{\n    #[test]\n    fn a() {{}}\n}}\n")
        };
        let (one, two) = (with_use("1"), with_use("2"));
        assert_eq!(
            test_part("src/lib.rs", one.as_bytes()),
            test_part("src/lib.rs", two.as_bytes())
        );
        assert_eq!(
            String::from_utf8_lossy(&test_part("src/lib.rs", one.as_bytes())),
            "#[cfg(test)] use std::fmt::Debug;\0#[cfg(test)]\nstruct Probe;\0#[cfg(test)]\n#[allow(dead_code)]\nmod tests {\n    #[test]\n    fn a() {}\n}\0"
        );
        // Whatever the module's visibility.
        for vis in ["pub ", "pub(crate) ", "pub(super) ", "pub(in crate::a) "] {
            let code = format!("pub fn a() {{}}\n#[cfg(test)]\n{vis}mod tests {{}}\n");
            assert_eq!(
                test_part("src/lib.rs", code.as_bytes()),
                format!("#[cfg(test)]\n{vis}mod tests {{}}\0").as_bytes()
            );
        }
        // On the same line too.
        assert_eq!(
            test_part("src/lib.rs", b"pub fn a() {}\n#[cfg(test)] mod tests;\n"),
            &b"#[cfg(test)] mod tests;\0"[..]
        );
        // A test file is guarded whole; a source file with no test line too.
        assert_eq!(test_part("tests/lib.rs", code), &code[..]);
        assert_eq!(
            test_part("src/main.rs", b"fn main() {}\n"),
            &b"fn main() {}\n"[..]
        );
    }

    #[test]
    fn spec_and_dotnet_test_layouts_are_test_paths() {
        for p in [
            "spec/greet_spec.rb",
            "app/spec/models/user_spec.rb",
            "lib/greet_spec.js",
            "Greet.Tests/GreetTests.cs",
            "src/Greet.Tests/Unit/GreetTests.cs",
        ] {
            assert!(is_test_path(p), "{p}");
        }
        assert!(!is_test_path("src/inspect.rb"), "spec inside a word");
        // A `spec/` folder below the top is RSpec's only for Ruby (review of #553).
        assert!(!is_test_path("src/spec/parser.ts"));
        assert!(is_test_path("spec/parser_helper.ts"));
        // Test modules and helpers by name, whatever their folder: a helper above a module's
        // first test, `conftest.py` fixtures and a test-utilities crate are all guarded.
        for p in [
            "src/foo/tests.rs",
            "src/foo/test.rs",
            "conftest.py",
            "pkg/conftest.py",
            "src/testutils/mod.rs",
            "src/test_helpers/fixtures.rs",
            "crates/x/test-support/lib.rs",
        ] {
            assert!(is_test_path(p), "{p}");
            assert_eq!(
                test_part(p, b"fn fixture() {}\n#[test]\nfn a() {}\n"),
                b"fn fixture() {}\n#[test]\nfn a() {}\n"
            );
        }
        for p in [
            "src/testing.rs",
            "src/contest.py",
            "src/utils/mod.rs",
            "src/attestation/util.rs",
        ] {
            assert!(!is_test_path(p), "{p}");
        }
    }

    #[test]
    fn runner_summaries_are_counted() {
        let cargo = parse_counts(&out(101, "running 5 tests\ntest result: FAILED. 3 passed; 2 failed; 0 ignored; 0 measured\n\ntest result: ok. 4 passed; 0 failed; 1 ignored"));
        assert_eq!((cargo.total, cargo.failed), (Some(10), Some(2)));
        let jest = parse_counts(&out(1, "Tests:       2 failed, 5 passed, 7 total"));
        assert_eq!((jest.total, jest.failed), (Some(7), Some(2)));
        let vitest = parse_counts(&out(1, " Tests  2 failed | 5 passed (7)"));
        assert_eq!((vitest.total, vitest.failed), (Some(7), Some(2)));
        let pytest = parse_counts(&out(1, "===== 1 failed, 4 passed in 0.12s ====="));
        assert_eq!((pytest.total, pytest.failed), (Some(5), Some(1)));
        let go = parse_counts(&out(
            1,
            "--- PASS: TestA (0.00s)\n--- FAIL: TestB (0.00s)\nFAIL",
        ));
        assert_eq!((go.total, go.failed), (Some(2), Some(1)));
        let junit = parse_counts(&out(1, "Tests run: 7, Failures: 1, Errors: 1, Skipped: 0"));
        assert_eq!((junit.total, junit.failed), (Some(7), Some(2)));
        let node_spec = parse_counts(&out(1, "✔ keeps USD (0.4ms)\n✖ rejects a zero rate (1.1ms)\nℹ tests 7\nℹ suites 0\nℹ pass 5\nℹ fail 1\nℹ cancelled 1\nℹ skipped 0\nℹ todo 0\nℹ duration_ms 41.2"));
        assert_eq!((node_spec.total, node_spec.failed), (Some(7), Some(2)));
        let node_tap = parse_counts(&out(1, "ok 1 - keeps USD\nnot ok 2 - rejects a zero rate\n1..2\n# tests 2\n# suites 0\n# pass 1\n# fail 1\n# cancelled 0"));
        assert_eq!((node_tap.total, node_tap.failed), (Some(2), Some(1)));
        let none = parse_counts(&out(1, "something went wrong"));
        assert_eq!((none.total, none.failed), (None, None));
    }

    fn input<'a>(
        baseline: &'a RunCounts,
        after: &'a RunCounts,
        before_failing: Option<&'a BTreeSet<String>>,
        after_failing: &'a BTreeSet<String>,
    ) -> RedInput<'a> {
        RedInput {
            baseline,
            after,
            baseline_failing: before_failing,
            baseline_ran: None,
            after_failing,
            added_markers: 0,
            added_text: "",
            before_text: "",
            after_text: "",
            only_tests_changed: true,
            output_names_red_file: false,
            baseline_rerun: Some(&PASSES_AT_BASELINE),
            guards: &NO_GUARDS,
            after_ran: None,
        }
    }

    fn counts(total: Option<u32>, failed: Option<u32>, compile_error: bool) -> RunCounts {
        RunCounts {
            passed: failed == Some(0),
            total,
            failed,
            compile_error,
            missing_code: false,
            source: None,
        }
    }

    /// A build that failed because what the tests name does not exist yet.
    fn missing() -> RunCounts {
        RunCounts {
            missing_code: true,
            ..counts(None, None, true)
        }
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn red_counts_come_from_the_run_not_the_model() {
        let base = counts(Some(10), Some(0), false);
        let after = counts(Some(13), Some(3), false);
        let failing = names(&["tests::adds", "tests::subtracts", "tests::rejects_empty"]);
        let mut inp = input(&base, &after, None, &failing);
        inp.added_text = "fn adds() {}\nfn subtracts() {}\nfn rejects_empty() {}";
        assert_eq!(
            red_counts(&inp),
            RedCounts::Counted {
                written: 3,
                failed: 3,
                reason: Counted::Assertion,
            }
        );
        // A run that does not name its failing tests cannot tell new from old: the counts
        // alone never pass red.
        let unnamed = BTreeSet::new();
        let inp = RedInput {
            added_text: "fn adds() {}\nfn subtracts() {}\nfn rejects_empty() {}",
            ..input(&base, &after, None, &unnamed)
        };
        let rc = red_counts(&inp);
        assert_eq!((rc.reason(), rc.tests_failed()), ("unnamed", Some(0)));

        let gone = missing();
        let inp = RedInput {
            added_markers: 2,
            ..input(&base, &gone, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).reason(), "missing_code");
        // A build that fails for another reason (a test that does not parse) is not.
        let broken = counts(None, None, true);
        let inp = RedInput {
            added_markers: 2,
            ..input(&base, &broken, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).reason(), "test_error");
        let unreadable = counts(None, None, false);
        let inp = RedInput {
            added_markers: 2,
            ..input(&base, &unreadable, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).reason(), "test_error");
    }

    /// Scenario B: no readable run before red. It used to count as zero tests, so every test
    /// failing after red read as a new one.
    #[test]
    fn without_a_readable_run_before_red_there_is_no_verdict() {
        let unread = counts(None, None, false);
        let after = counts(Some(13), Some(3), false);
        let failing = names(&["tests::a", "tests::b", "tests::c"]);
        let inp = RedInput {
            added_text: "fn a() {}\nfn b() {}\nfn c() {}",
            ..input(&unread, &after, None, &failing)
        };
        assert_eq!(red_counts(&inp), RedCounts::Unread);
        let gone = missing();
        let inp = RedInput {
            added_markers: 2,
            ..input(&unread, &gone, None, &failing)
        };
        assert_eq!(red_counts(&inp), RedCounts::Unread);
    }

    /// Local run 4 (gridcalc): red's new `test/sort.test.js` imports `sortRange`, which the
    /// base code does not have, so `node --test` fails the whole file and names it as one test.
    /// That is red failing for missing code, not an old test it broke. Real node 25 output.
    #[test]
    fn a_new_test_file_that_cannot_load_its_missing_code_is_reds_not_an_old_test() {
        let text = "file:///w/test/sort.test.js:2\n\
            import { sortRange } from '../src/ops.js';\n\
            \x20        ^\n\
            SyntaxError: The requested module '../src/ops.js' does not provide an export named 'sortRange'\n\
            \n\
            Node.js v25.2.1\n\
            \u{2716} test/sort.test.js (75.920459ms)\n\
            \u{2714} history: undo, redo (0.336333ms)\n\
            \u{2139} tests 2\n\
            \u{2139} suites 0\n\
            \u{2139} pass 1\n\
            \u{2139} fail 1\n\
            \n\
            \u{2716} failing tests:\n\
            \n\
            test at test/sort.test.js:1:1\n\
            \u{2716} test/sort.test.js (75.920459ms)\n\
            \x20 'test failed'\n";
        let run = out(1, text);
        let after = parse_counts(&run);
        assert!(after.missing_code, "{after:?}");
        let failing = failing_tests(&run);
        assert_eq!(failing, names(&["test/sort.test.js"]));
        let base = counts(Some(1), Some(0), false);
        let added = "test('ac1 sorts rows', () => {});\n";
        let rc = red_counts(&RedInput {
            added_text: added,
            added_markers: 1,
            output_names_red_file: true,
            ..input(&base, &after, Some(&BTreeSet::new()), &failing)
        });
        assert_ne!(rc.reason(), "old_test_broke", "{rc:?}");
        assert_eq!(rc.tests_failed(), Some(1), "{rc:?}");
        // When the missing code is not shown next to a file red wrote, the file is not red's.
        let rc = red_counts(&RedInput {
            added_text: added,
            added_markers: 1,
            output_names_red_file: false,
            ..input(&base, &after, Some(&BTreeSet::new()), &failing)
        });
        assert_eq!(rc.reason(), "old_test_broke", "{rc:?}");
        // Nor a name that is not a test file's path.
        assert!(is_test_file_path("test/sort.test.js"));
        assert!(is_test_file_path("tests\\sort_test.py"));
        assert!(!is_test_file_path("sort rows by key"));
        assert!(!is_test_file_path("ops.test.js"));
    }

    /// Gridcalc run 9: red added `test/helpers.js`; `node --test` ran it and named it as one
    /// passing test, so red was refused as "1 new test already passes" and the run took a
    /// second turn. Real node 25 output.
    #[test]
    fn a_helper_file_the_runner_names_as_a_passing_test_is_not_a_new_test() {
        let text = "\u{2716} ac1_new_fails (0.643ms)\n\
            \u{2714} old_passes (0.085333ms)\n\
            \u{2714} test/helpers.js (32.874167ms)\n\
            \u{2139} tests 3\n\
            \u{2139} suites 0\n\
            \u{2139} pass 2\n\
            \u{2139} fail 1\n\
            \n\
            \u{2716} failing tests:\n\
            \n\
            test at test/a.test.js:4:1\n\
            \u{2716} ac1_new_fails (0.643ms)\n\
            \x20 AssertionError [ERR_ASSERTION]: 1 == 2\n";
        let run = out(1, text);
        let after = parse_counts(&run);
        let failing = failing_tests(&run);
        assert_eq!(failing, names(&["ac1_new_fails"]));
        let ran = ran_tests(&run);
        assert!(ran.contains("test/helpers.js"), "{ran:?}");
        let base = counts(Some(1), Some(0), false);
        let before_ran = names(&["old_passes"]);
        let added = "test('ac1_new_fails', () => assert.equal(one(), 2));\n";
        let rc = red_counts(&RedInput {
            added_text: added,
            added_markers: 1,
            baseline_ran: Some(&before_ran),
            after_ran: Some(&ran),
            ..input(&base, &after, Some(&BTreeSet::new()), &failing)
        });
        assert_eq!(
            (rc.reason(), rc.tests_written(), rc.tests_failed()),
            ("assertion", Some(1), Some(1)),
            "{rc:?}"
        );
        // A real new test that passes is still counted as written.
        let text = text.replace("test/helpers.js", "ac2_new_passes");
        let run = out(1, &text);
        let ran = ran_tests(&run);
        let rc = red_counts(&RedInput {
            added_text: "test('ac1_new_fails', () => {});\ntest('ac2_new_passes', () => {});\n",
            added_markers: 2,
            baseline_ran: Some(&before_ran),
            after_ran: Some(&ran),
            ..input(
                &base,
                &parse_counts(&run),
                Some(&BTreeSet::new()),
                &failing_tests(&run),
            )
        });
        assert_eq!(
            (rc.tests_written(), rc.tests_failed()),
            (Some(2), Some(1)),
            "{rc:?}"
        );
        // A real declared test whose title happens to look like a file path is NOT a helper.
        let path_named_text = "\u{2716} ac1_new_fails (0.643ms)\n\
            \u{2714} old_passes (0.085333ms)\n\
            \u{2714} test/helpers.js (0.5ms)\n\
            \u{2139} tests 3\n\
            \u{2139} suites 0\n\
            \u{2139} pass 2\n\
            \u{2139} fail 1\n\
            \n\
            \u{2716} failing tests:\n\
            \n\
            test at test/a.test.js:4:1\n\
            \u{2716} ac1_new_fails (0.643ms)\n\
            \x20 AssertionError [ERR_ASSERTION]: 1 == 2\n";
        let run = out(1, path_named_text);
        let ran = ran_tests(&run);
        let rc = red_counts(&RedInput {
            added_text: "test('ac1_new_fails', () => {});\ntest('test/helpers.js', () => {});\n",
            added_markers: 2,
            baseline_ran: Some(&before_ran),
            after_ran: Some(&ran),
            ..input(
                &base,
                &parse_counts(&run),
                Some(&BTreeSet::new()),
                &failing_tests(&run),
            )
        });
        assert_eq!(
            (rc.tests_written(), rc.tests_failed()),
            (Some(2), Some(1)),
            "{rc:?}"
        );
    }

    #[test]
    fn an_old_test_that_breaks_or_goes_missing_refuses_red() {
        let base = counts(Some(10), Some(0), false);
        let added = "#[test]\nfn new_rounding() {}";
        // Red adds one test that passes and breaks an existing one: the counts alone would
        // read as one new failing test.
        let after = counts(Some(11), Some(1), false);
        let failing = names(&["tests::existing_total"]);
        let rc = red_counts(&RedInput {
            added_text: added,
            ..input(&base, &after, None, &failing)
        });
        assert_eq!(
            (rc.reason(), rc.tests_failed()),
            ("old_test_broke", Some(0))
        );
        // Red removes an old test and adds a failing one: the total does not move.
        let after = counts(Some(10), Some(1), false);
        let failing = names(&["tests::new_rounding"]);
        let rc = red_counts(&RedInput {
            added_text: added,
            ..input(&base, &after, None, &failing)
        });
        assert_eq!(rc.reason(), "old_test_missing");
        // Fewer tests ran than before.
        let after = counts(Some(9), Some(0), false);
        let rc = red_counts(&input(&base, &after, None, &BTreeSet::new()));
        assert_eq!(rc.reason(), "old_test_missing");
        // A test that already failed before red is not red's either way.
        let base = counts(Some(10), Some(1), false);
        let after = counts(Some(11), Some(2), false);
        let before = names(&["tests::flaky"]);
        let failing = names(&["tests::flaky", "tests::new_rounding"]);
        let rc = red_counts(&RedInput {
            added_text: added,
            ..input(&base, &after, Some(&before), &failing)
        });
        assert_eq!((rc.reason(), rc.tests_failed()), ("assertion", Some(1)));
        // The list before red must be complete too.
        let rc = red_counts(&RedInput {
            added_text: added,
            ..input(&base, &after, None, &failing)
        });
        assert_eq!(rc.reason(), "unnamed");
    }

    #[test]
    fn a_build_failure_is_missing_code_only_when_it_is_reds() {
        let base = counts(Some(10), Some(0), false);
        let broken = missing();
        let unnamed = BTreeSet::new();
        // Red changed production code and the build does not name its files.
        let inp = RedInput {
            added_markers: 2,
            only_tests_changed: false,
            ..input(&base, &broken, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).reason(), "test_error");
        let inp = RedInput {
            output_names_red_file: true,
            baseline_rerun: Some(&PASSES_AT_BASELINE),
            guards: &NO_GUARDS,
            after_ran: None,
            ..inp
        };
        assert_eq!(red_counts(&inp).reason(), "missing_code");
        // The build was already broken before red.
        let base_broken = counts(Some(0), Some(0), true);
        let inp = RedInput {
            added_markers: 2,
            ..input(&base_broken, &broken, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).reason(), "test_error");
    }

    /// A passing test's name is not a build error, and a program's own error class that
    /// ends in "SyntaxError" is not JavaScript's parse error.
    #[test]
    fn a_passing_test_or_an_own_error_class_is_not_a_build_error() {
        let passes = "\u{2714} a formula reading a syntax error gets the error (0.2ms)\n\
                      \u{2714} rejects SyntaxError input (0.1ms)\n\
                      ok 3 - Cannot find module is reported\n\
                      test parses::bad ... ok\n\
                      \u{2716} ac1_sort_buttons_present (1.0ms)";
        assert!(!compile_error(passes));
        assert!(!missing_code(passes));
        assert!(!compile_error("  FormulaSyntaxError: unexpected \"Z\""));
        assert!(compile_error("SyntaxError: Unexpected token '}'"));
        assert!(compile_error(
            "file:///x.js:3\n  ^\n\nSyntaxError: Unexpected token"
        ));
        assert!(compile_error("Uncaught SyntaxError: bad"));
    }

    /// ANSI escape sequences (such as SGR codes ending in `m`) must be stripped before
    /// detecting passing lines and compile-error markers.
    #[test]
    fn ansi_colored_errors_and_passing_lines_are_classified_correctly() {
        // Colored real build/compile errors must still be detected.
        assert!(compile_error(
            "\x1b[31mSyntaxError\x1b[0m: Unexpected token '}'"
        ));
        assert!(compile_error(
            "\x1b[1;31merror[E0308]\x1b[0m: mismatched types"
        ));
        assert!(compile_error(
            "src/app.ts(1,5): \x1b[31merror TS2304\x1b[0m: Cannot find name 'foo'."
        ));
        assert!(compile_error(
            "\x1b[31mCannot find module\x1b[0m './missing.js'"
        ));
        // Colored passing test lines must be recognized and excluded by `without_passes`.
        let colored_pass =
            "\x1b[32m ✓ \x1b[0m a formula reading a syntax error gets the error (SyntaxError)";
        assert!(reports_a_pass(colored_pass));
        assert!(!compile_error(colored_pass));
        assert!(without_passes(colored_pass).is_empty());
        // Tightened `reports_a_pass`: pytest requires `::`, `ok ` requires TAP digits or Go
        // package summary tab format.
        assert!(reports_a_pass(
            "tests/test_calc.py::test_syntax_error PASSED"
        ));
        assert!(reports_a_pass(
            "tests/test_calc.py::test_syntax_error PASSED [ 50%]"
        ));
        assert!(!reports_a_pass("SyntaxError: unexpected PASSED"));
        assert!(!reports_a_pass("SyntaxError: check PASSED [1/2]"));
        assert!(reports_a_pass("ok 1 - handles SyntaxError"));
        assert!(reports_a_pass("ok  \tgithub.com/acme/calc\t0.014s"));
        assert!(reports_a_pass("ok\tgithub.com/acme/calc\t(cached)"));
        assert!(!reports_a_pass("ok so SyntaxError: Unexpected token"));
        assert!(!reports_a_pass("ok - failed with SyntaxError"));
        assert!(compile_error("ok so SyntaxError: Unexpected token"));
        assert!(compile_error("SyntaxError: unexpected PASSED"));
    }

    #[test]
    fn a_test_that_does_not_parse_is_not_missing_code() {
        let node_missing = "file:///w/test/rate.test.mjs:1\nimport { convert } from '../src/rate.mjs';\n         ^^^^^^^\nSyntaxError: The requested module '../src/rate.mjs' does not provide an export named 'convert'";
        assert!(compile_error(node_missing) && missing_code(node_missing));
        let node_syntax = "file:///w/test/rate.test.mjs:4\n  assert.equal(convert(1, 'EUR'), 108;\n                                     ^\nSyntaxError: missing ) after argument list";
        assert!(compile_error(node_syntax) && !missing_code(node_syntax));
        let rust_missing = "error[E0425]: cannot find function `convert` in this scope\nerror: could not compile `rates`";
        assert!(missing_code(rust_missing));
        let rust_syntax = "error: expected one of `)`, `,`, found `;`\nerror[E0425]: cannot find function `convert`\nerror: could not compile `rates`";
        assert!(!missing_code(rust_syntax));
        let python = "E   ModuleNotFoundError: No module named 'rates'";
        assert!(missing_code(python));
        assert!(!missing_code("E   IndentationError: unexpected indent"));
    }

    /// The tabby case: the project's tests run on Node's own runner. Red must be measured
    /// from that output, or every red attempt reads as "no test run" and red runs out of
    /// retries however good the tests are.
    #[test]
    fn red_is_measured_from_node_test_output() {
        let before = out(0, "✔ keeps USD (0.4ms)\n✔ splits evenly (0.2ms)\nℹ tests 2\nℹ suites 0\nℹ pass 2\nℹ fail 0\nℹ cancelled 0");
        let after = out(1, "✔ keeps USD (0.4ms)\n✔ splits evenly (0.2ms)\n✖ rejects a zero rate (1.1ms)\n✖ converts EUR to USD cents (0.9ms)\nℹ tests 4\nℹ suites 0\nℹ pass 2\nℹ fail 2\nℹ cancelled 0\n\n✖ failing tests:\n\ntest at test/rate.test.mjs:4:1\n✖ rejects a zero rate (1.1ms)\n  AssertionError [ERR_ASSERTION]: Expected 400");
        let added = "test('rejects a zero rate', async () => {\n});\ntest('converts EUR to USD cents', () => {\n});\n";
        assert_eq!(test_markers(added), 2);
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        let (bf, af) = (failing_tests(&before), failing_tests(&after));
        assert_eq!(
            af,
            names(&["rejects a zero rate", "converts EUR to USD cents"])
        );
        let rc = red_counts(&RedInput {
            added_markers: 2,
            added_text: added,
            only_tests_changed: true,
            ..input(&b, &a, Some(&bf), &af)
        });
        assert_eq!(
            rc,
            RedCounts::Counted {
                written: 2,
                failed: 2,
                reason: Counted::Assertion,
            }
        );
    }

    /// Scenario A: nested node subtests. A suite's own result line repeats its failing
    /// child's, and read as one more failing test it could stand in for an old test red broke.
    #[test]
    fn node_nested_subtests_are_read_as_leaves() {
        let spec = "▶ totals\n  ✔ keeps USD (0.3ms)\n  ✖ rounds half up (0.5ms)\n    AssertionError [ERR_ASSERTION]: 3 !== 2\n✖ totals (1.2ms)\n▶ rates\n  ✖ rejects a zero rate (0.4ms)\n✖ rates (0.6ms)\nℹ tests 3\nℹ suites 2\nℹ pass 1\nℹ fail 2\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\nℹ duration_ms 9.1\n\n✖ failing tests:\n\n✖ rounds half up (0.5ms)\n✖ totals (1.2ms)\n";
        let tap = "TAP version 13\n# Subtest: totals\n    # Subtest: keeps USD\n    ok 1 - keeps USD\n      ---\n      duration_ms: 0.3\n      ...\n    # Subtest: rounds half up\n    not ok 2 - rounds half up\n      ---\n      duration_ms: 0.5\n      ...\n    1..2\nnot ok 1 - totals\n# Subtest: rates\n    # Subtest: rejects a zero rate\n    not ok 1 - rejects a zero rate\n    1..1\nnot ok 2 - rates\n1..2\n# tests 3\n# suites 2\n# pass 1\n# fail 2\n# cancelled 0\n# skipped 0\n# todo 0\n# duration_ms 9.1\n";
        let before = out(0, "▶ rates\n  ✔ rejects a zero rate (0.4ms)\n✔ rates (0.6ms)\nℹ tests 1\nℹ suites 1\nℹ pass 1\nℹ fail 0\nℹ cancelled 0\n");
        let added = "  test('keeps USD', () => {});\n  test('rounds half up', () => {});\n";
        for text in [spec, tap] {
            let after = out(1, text);
            let c = parse_counts(&after);
            assert_eq!((c.total, c.failed), (Some(3), Some(2)), "{text}");
            let failing = failing_tests(&after);
            assert_eq!(
                failing,
                names(&["rounds half up", "rejects a zero rate"]),
                "{text}"
            );
            // Red added two tests and broke "rejects a zero rate".
            let (b, bf) = (parse_counts(&before), failing_tests(&before));
            let rc = red_counts(&RedInput {
                added_text: added,
                ..input(&b, &c, Some(&bf), &failing)
            });
            assert_eq!(rc.reason(), "old_test_broke", "{text}");
        }
        // Subtests inside a test count the parent as a test too: the names cannot cover the
        // count, so red is refused rather than guessed.
        let nested = out(1, "▶ totals\n  ✔ keeps USD (0.3ms)\n  ✖ rounds half up (0.5ms)\n✖ totals (1.2ms)\nℹ tests 3\nℹ suites 0\nℹ pass 1\nℹ fail 2\nℹ cancelled 0\n");
        let c = parse_counts(&nested);
        let failing = failing_tests(&nested);
        assert_eq!(failing, names(&["rounds half up"]));
        let base = counts(Some(0), Some(0), false);
        let rc = red_counts(&RedInput {
            added_text: added,
            ..input(&base, &c, None, &failing)
        });
        assert_eq!(rc.reason(), "unnamed");
    }

    #[test]
    fn node_summaries_are_read_strictly() {
        // Counts that do not add up, or a label given twice, are no summary.
        let bad_sum = parse_counts(&out(1, "ℹ tests 5\nℹ pass 1\nℹ fail 1\n"));
        assert_eq!(bad_sum.total, None);
        let twice = parse_counts(&out(1, "ℹ tests 2\nℹ tests 2\nℹ pass 1\nℹ fail 1\n"));
        assert_eq!(twice.total, None);
        // Only the final block counts.
        let two = parse_counts(&out(
            1,
            "ℹ tests 9\nℹ pass 9\nℹ fail 0\n✖ rounds (1ms)\nℹ tests 2\nℹ pass 1\nℹ fail 1\n",
        ));
        assert_eq!((two.total, two.failed), (Some(2), Some(1)));
        // A run that bailed out stopped early.
        let bail = out(
            1,
            "ok 1 - a\nBail out! db down\n# tests 1\n# pass 1\n# fail 0\n",
        );
        assert_eq!(parse_counts(&bail).total, None);
        // Skipped and todo tests are not failing, written in any case.
        let tap = out(1, "ok 1 - flaky # SKIP\nnot ok 2 - later # Todo not yet\nnot ok 3 - rounds # skip flaky\nnot ok 4 - totals\n1..4\n# tests 4\n# pass 0\n# fail 1\n# skipped 2\n# todo 1\n");
        assert_eq!(failing_tests(&tap), names(&["totals"]));
        assert_eq!(parse_counts(&tap).failed, Some(1));
        // Another runner's summary is never outranked by lines that look like node's.
        let jest = out(
            1,
            "  ● totals › rounds half up\nTests:       1 failed, 4 passed, 5 total\n# tests 9\n# pass 9\n# fail 0",
        );
        let c = parse_counts(&jest);
        assert_eq!((c.total, c.failed), (Some(5), Some(1)));
        assert_eq!(failing_tests(&jest), names(&["totals › rounds half up"]));
        // Mocha's counts are lines of their own, not words in a sentence.
        let prose = parse_counts(&out(1, "warning: 3 passing references are deprecated\n"));
        assert_eq!(prose.total, None);
        let mocha = parse_counts(&out(1, "  4 passing (12ms)\n  1 failing\n"));
        assert_eq!((mocha.total, mocha.failed), (Some(5), Some(1)));
    }

    #[test]
    fn failing_tests_are_named_from_the_output() {
        let cargo = failing_tests(&out(101, "test tests::a ... ok\ntest tests::b ... FAILED\n\nfailures:\n\n---- tests::b stdout ----\nboom\n\nfailures:\n    tests::b\n    tests::c\n\ntest result: FAILED. 1 passed; 2 failed"));
        assert_eq!(cargo, names(&["tests::b", "tests::c"]));
        let go = failing_tests(&out(
            1,
            "--- FAIL: TestRound (0.00s)\n--- PASS: TestAdd (0.00s)",
        ));
        assert_eq!(go, names(&["TestRound"]));
        let pytest = failing_tests(&out(1, "FAILED tests/test_a.py::test_add - assert 1 == 2"));
        assert_eq!(pytest, names(&["tests/test_a.py::test_add"]));
        let jest = failing_tests(&out(1, "  ● totals › rounds half up\n"));
        assert_eq!(jest, names(&["totals › rounds half up"]));
    }

    #[test]
    fn new_tests_are_matched_by_their_exact_names() {
        let declared = declared_tests(
            "#[test]\nfn rounds_half_up() {}\nit('rounds half up', () => {\ntest.only(\"keeps USD\", async () => {\ndef test_add(a, b):\nfunc TestRound(t *testing.T) {\n",
        );
        assert!(declared.templates.is_empty());
        assert_eq!(
            declared.names,
            names(&[
                "TestRound",
                "keeps USD",
                "rounds half up",
                "rounds_half_up",
                "test_add"
            ])
        );
        assert!(named_in("totals › rounds half up", &declared));
        assert!(named_in("src/a.test.ts > totals > keeps USD", &declared));
        assert!(named_in("tests::rounds_half_up", &declared));
        assert!(named_in("tests/test_a.py::test_add[1-2]", &declared));
        assert!(named_in("Rates.Tests.TestRound", &declared));
        assert!(named_in("TestRound", &declared));
        // No partial or fuzzy match.
        assert!(!named_in("tests::rounds_half_up_twice", &declared));
        assert!(!named_in("tests::existing_total", &declared));
        assert!(!named_in("totals › rounds", &declared));
        assert!(!named_in("keeps USD cents", &declared));
        assert!(!named_in("tests::add", &declared));
    }

    #[test]
    fn masking_is_read_from_the_diff() {
        let diff = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n+    #[ignore]\n+    } catch (e) {}\ndiff --git a/tests/a_test.rs b/tests/a_test.rs\n--- a/tests/a_test.rs\n+++ b/tests/a_test.rs\n-    assert_eq!(total, 3);\n";
        assert_eq!(
            masking_in_diff(diff),
            ["catch_all", "skipped_test", "weakened_test"]
        );
        let clean = "diff --git a/src/lib.rs b/src/lib.rs\n+    let x = parse(input)?;\n-    let x = parse(input).unwrap();\n";
        assert!(masking_in_diff(clean).is_empty());
    }

    #[test]
    fn ordinary_code_and_moved_assertions_are_not_masking() {
        // An iterator's `.skip(` is not a skipped test; a moved or rewritten assertion still
        // checks the behaviour.
        let diff = "diff --git a/src/lib.rs b/src/lib.rs\n+    let rest = items.iter().skip(1);\ndiff --git a/tests/a_test.rs b/tests/a_test.rs\n-    assert_eq!(total, 3);\n-    assert!(ok);\n+    assert_eq!(3, total);\ndiff --git a/tests/b_test.rs b/tests/b_test.rs\n+    assert!(ok);\n";
        assert!(
            masking_in_diff(diff).is_empty(),
            "{:?}",
            masking_in_diff(diff)
        );
        // An assertion swapped for one that cannot fail weakens the test.
        let trivial = "diff --git a/tests/a_test.rs b/tests/a_test.rs\n-    assert_eq!(total, 3);\n+    assert!(true);\n";
        assert_eq!(masking_in_diff(trivial), ["weakened_test"]);
        // A skip in an attribute split over lines.
        let split = "diff --git a/tests/a_test.rs b/tests/a_test.rs\n+    #[cfg_attr(\n+        not(feature = \"slow\"),\n+        ignore\n+    )]\n";
        assert_eq!(masking_in_diff(split), ["skipped_test"]);
        let js = "diff --git a/src/a.test.ts b/src/a.test.ts\n+  it.skip('rounds', () => {\n";
        assert_eq!(masking_in_diff(js), ["skipped_test"]);
    }

    #[test]
    fn changed_files_and_markers() {
        let before = vec![
            ("a.rs".to_owned(), "1".to_owned()),
            ("b.rs".to_owned(), "1".to_owned()),
        ];
        let after = vec![
            ("a.rs".to_owned(), "2".to_owned()),
            ("c.rs".to_owned(), "1".to_owned()),
        ];
        assert_eq!(changed_between(&before, &after), ["a.rs", "b.rs", "c.rs"]);
        assert_eq!(
            test_markers("#[test]\nfn a() {}\n    #[test]\nfn b() {}\nit('x', () => {})"),
            3
        );
    }

    #[test]
    fn trailing_node_summary_outranks_earlier_chatter_and_recovers_recap_failures() {
        // Earlier runner-like log lines inside test stdout must not override a genuine trailing
        // Node summary block (`ℹ tests ...`).
        let noisy_node = "▶ currency\n\
            1 error in parser validation\n\
            Tests: 1 failed, 1 passed, 2 total\n\
            2 failing\n  ✔ keeps USD (0.3ms)\n\
            ...[middle output omitted due to capture size cap]...\n\
            ✖ currency (1.2ms)\n\
            ℹ tests 502\n\
            ℹ suites 1\n\
            ℹ pass 500\n\
            ℹ fail 2\n\
            ℹ cancelled 0\n\
            ℹ skipped 0\n\
            ℹ todo 0\n\
            ℹ duration_ms 142.0\n\n\
            ℹ failing tests:\n\n\
            test at test/currency.test.js:40:3\n\
            ✖ ac1_negative_eur (1.1ms)\n  AssertionError [ERR_ASSERTION]: bad\n\n\
            test at test/currency.test.js:68:3\n\
            ✖ ac2_unknown_code (0.8ms)\n  AssertionError [ERR_ASSERTION]: missing throw\n\n\
            ✖ currency (1.2ms)\n";
        let outcome = out(1, noisy_node);
        let counts = parse_counts(&outcome);
        assert_eq!((counts.total, counts.failed), (Some(502), Some(2)));
        // Both leaf failures are recovered from `ℹ failing tests:` while the suite `currency` is
        // excluded.
        assert_eq!(
            failing_tests(&outcome),
            names(&["ac1_negative_eur", "ac2_unknown_code"])
        );
    }

    #[test]
    fn output_names_missing_code_file_requires_proximity_to_diagnostic() {
        let mut far_apart = String::from("running tests/new_feature.test.js\n");
        for i in 0..30 {
            far_apart.push_str(&format!("log line {i}\n"));
        }
        far_apart.push_str("Error [ERR_MODULE_NOT_FOUND]: Cannot find module './other' imported from src/other.js\n");
        assert!(
            !output_names_missing_code_file(&far_apart, &["tests/new_feature.test.js"]),
            "filename far from diagnostic must not match"
        );

        let adjacent = "error[E0425]: cannot find function `convert` in this scope\n  --> tests/new_feature.rs:12:5\n";
        assert!(output_names_missing_code_file(
            adjacent,
            &["tests/new_feature.rs"]
        ));
    }

    #[test]
    fn later_runner_summary_wins_across_all_runners_and_leaf_sharing_suite_name_survives() {
        // An earlier Cargo-like snippet inside a Jest/Vitest test log must not outrank the real
        // trailing Jest summary.
        let jest_after_cargo_log =
            "fixture output: test result: ok. 1 passed; 0 failed; 0 ignored\n\
            FAIL src/a.test.ts\n\
              ● currency › ac1_eur\n\
            Tests:       1 failed, 9 passed, 10 total\n";
        let jc = parse_counts(&out(1, jest_after_cargo_log));
        assert_eq!((jc.total, jc.failed), (Some(10), Some(1)));

        // A failing Node leaf test with the exact same name as its enclosing suite must be kept.
        let same_name = "▶ parse\n  ✖ parse (1.2ms)\n    AssertionError: boom\n✖ parse (1.5ms)\n\
            ℹ tests 1\nℹ suites 1\nℹ pass 0\nℹ fail 1\nℹ cancelled 0\n";
        let sc = parse_counts(&out(1, same_name));
        assert_eq!((sc.total, sc.failed), (Some(1), Some(1)));
        assert_eq!(failing_tests(&out(1, same_name)), names(&["parse"]));

        // Trailing loose-pattern chatter with invalid counts must not hide an earlier valid summary.
        let jest_with_trailing_chatter =
            "Tests:       2 failed, 8 passed, 10 total\nTests: completed cleanup\n";
        let jwc = parse_counts(&out(1, jest_with_trailing_chatter));
        assert_eq!((jwc.total, jwc.failed), (Some(10), Some(2)));

        let pytest_with_trailing_chatter =
            "==== 1 failed, 4 passed in 0.12s ====\nwarning: error in 5ms cleanup hook\n";
        let pwc = parse_counts(&out(1, pytest_with_trailing_chatter));
        assert_eq!((pwc.total, pwc.failed), (Some(5), Some(1)));

        let junit_with_trailing_chatter =
            "Tests run: 7, Failures: 1, Errors: 0, Skipped: 0\nTests run: done\n";
        let juwc = parse_counts(&out(1, junit_with_trailing_chatter));
        assert_eq!((juwc.total, juwc.failed), (Some(7), Some(1)));
    }

    /// What the driver puts on the card for `rc`: the verdict on the receipt built from it,
    /// with a changed test file and a report unless `evidence` says otherwise.
    fn card_with(rc: &RedCounts, evidence: bool) -> Option<RedRefusal> {
        red_refusal(rc, evidence, evidence)
    }

    fn card(rc: &RedCounts) -> Option<RedRefusal> {
        card_with(rc, true)
    }

    const ROOMBOOK_BEFORE: &str = include_str!("../../tests/fixtures/node-red-roombook/before.txt");
    const ROOMBOOK_AFTER: &str = include_str!("../../tests/fixtures/node-red-roombook/after.txt");
    const ROOMBOOK_ADDED: &str = include_str!("../../tests/fixtures/node-red-roombook/added.js");

    /// The roombook red run (v0.1.42): `node --test` names a test declared with a template
    /// title once per loop value. Every new test fails for the missing behaviour, so red counts
    /// all of them; it used to read the two loop names as old tests red broke and count 0.
    #[test]
    fn a_node_red_run_with_a_template_title_counts_every_new_failing_test() {
        let (before, after) = (out(0, ROOMBOOK_BEFORE), out(1, ROOMBOOK_AFTER));
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        assert_eq!(
            (b.total, b.failed, a.total, a.failed),
            (Some(4), Some(0), Some(9), Some(5))
        );
        let failing = failing_tests(&after);
        assert!(failing.contains("ac20_old_data_file_still_works (array file)"));
        assert!(failing.contains("ac20_old_data_file_still_works ({bookings} file)"));
        let bf = failing_tests(&before);
        let rc = red_counts(&RedInput {
            added_text: ROOMBOOK_ADDED,
            added_markers: 5,
            ..input(&b, &a, Some(&bf), &failing)
        });
        assert_eq!(
            (rc.tests_written(), rc.tests_failed(), rc.reason()),
            (Some(5), Some(5), "assertion")
        );
        assert!(rc.undeclared().is_empty());
        assert_eq!(card(&rc), None);
    }

    #[test]
    fn a_template_title_matches_only_the_names_its_fixed_text_allows() {
        let declared = declared_tests(
            "  test(`old_data_file (${shape} file)`, async () => {\n  it(`${a} plus ${b} makes a total`, () => {});\n  test(`${name}`, () => {});\n",
        );
        assert!(declared.names.is_empty(), "{declared:?}");
        assert!(named_in("old_data_file (array file)", &declared));
        assert!(named_in("old_data_file ({bookings} file)", &declared));
        assert!(named_in("suite > old_data_file (array file)", &declared));
        assert!(named_in("1 plus 2 makes a total", &declared));
        // Each placeholder stands for some text, and the fixed text must all be there.
        assert!(!named_in("old_data_file ( file)", &declared));
        assert!(!named_in("new_data_file (array file)", &declared));
        assert!(!named_in("old_data_file (array file) again", &declared));
        assert!(!named_in("1 plus  makes a total", &declared));
        // A title that is only a placeholder names no test.
        assert!(!named_in("an existing test", &declared));
        // An unclosed placeholder is no template (and never panics).
        let unclosed = declared_tests("test(`old_data_file (${shape file`, () => {});\n");
        assert!(!named_in("old_data_file (array file", &unclosed));
    }

    /// The fixed text that lets a template stand for tests is one piece of at least
    /// [`MIN_TEMPLATE_FIXED`] letters or digits: 7 is refused, 8 accepted, and scattered
    /// characters never add up to it.
    #[test]
    fn a_template_needs_one_fixed_piece_of_eight_letters_or_digits() {
        let seven = declared_tests("test(`${a}: abcdefg`, () => {});\n");
        assert!(!named_in("x: abcdefg", &seven));
        let eight = declared_tests("test(`${a}: abcdefgh`, () => {});\n");
        assert!(named_in("x: abcdefgh", &eight));
        let scattered = declared_tests("test(`a${w}a${x}a${y}a${z}_abcdefg`, () => {});\n");
        assert!(!named_in("a1a2a3a4_abcdefg", &scattered));
        let loose = declared_tests("test(`${a}_${b}`, () => {});\ntest(`case ${n}`, () => {});\n");
        assert!(!named_in("existing_total", &loose));
        assert!(!named_in("case 1", &loose));
    }

    /// Only a backtick title is a template: in `'…'` and `"…"` a `${x}` is plain text, matched
    /// exactly like any other title.
    #[test]
    fn only_a_backtick_title_is_a_template() {
        let declared = declared_tests(
            "test('old_data ${shape} file', () => {});\nit(\"old_data ${kind} rows\", () => {});\n",
        );
        assert!(declared.templates.is_empty(), "{declared:?}");
        assert!(named_in("old_data ${shape} file", &declared));
        assert!(!named_in("old_data array file", &declared));
        assert!(!named_in("old_data csv rows", &declared));
    }

    /// A template can fit an old test's name. A test that ran before red is never one of red's,
    /// so it cannot be claimed even when a passing new test leaves the counts unchanged.
    #[test]
    fn a_template_never_claims_a_test_that_ran_before_red() {
        let before = out(0, "✔ parser should throw an error (0.4ms)\nℹ tests 1\nℹ suites 0\nℹ pass 1\nℹ fail 0\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\n");
        // Red adds "lexer …", which passes, and breaks the old "parser …".
        let after = out(1, "✖ parser should throw an error (0.4ms)\n✔ lexer should throw an error (0.3ms)\nℹ tests 2\nℹ suites 0\nℹ pass 1\nℹ fail 1\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\n");
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        let (bf, failing, ran) = (
            failing_tests(&before),
            failing_tests(&after),
            ran_tests(&before),
        );
        assert_eq!(ran, names(&["parser should throw an error"]));
        let added = "for (const kind of ['lexer']) {\n  test(`${kind} should throw an error`, () => {});\n}\n";
        let rc = red_counts(&RedInput {
            added_text: added,
            baseline_ran: Some(&ran),
            ..input(&b, &a, Some(&bf), &failing)
        });
        assert_eq!(rc.reason(), "old_test_broke");
        assert_eq!(rc.undeclared(), ["parser should throw an error"]);
        // Cargo prints every test it ran, too.
        let cargo = out(0, "test totals::adds ... ok\ntest totals::rounds ... ignored\ntest result: ok. 1 passed; 0 failed; 1 ignored");
        assert_eq!(
            ran_tests(&cargo),
            names(&["totals::adds", "totals::rounds"])
        );
    }

    /// The gridcalc red of v0.1.46, by shape: 20 old tests pass before red; red adds 47, of
    /// which 45 fail. `failing` new tests fail, the rest pass; `broken` old tests fail too.
    fn gridcalc_run(failing: usize, broken: &[usize]) -> (CommandOutcome, CommandOutcome) {
        const ESCAPED: &str =
            "the page sorts the selection by the active cell's column through change()";
        let summary = |tests: usize, fail: usize| {
            format!("ℹ tests {tests}\nℹ suites 0\nℹ pass {}\nℹ fail {fail}\nℹ cancelled 0\nℹ skipped 0\nℹ todo 0\n", tests - fail)
        };
        let mut before = String::new();
        let mut after = String::new();
        for k in 0..20 {
            before.push_str(&format!("✔ sorts column {k} ascending (0.2ms)\n"));
            let mark = if broken.contains(&k) { '✖' } else { '✔' };
            after.push_str(&format!("{mark} sorts column {k} ascending (0.2ms)\n"));
        }
        before.push_str(&summary(20, 0));
        for k in 0..47 {
            let name = if k == 0 {
                ESCAPED.to_owned()
            } else {
                format!("selection sort case {k}")
            };
            let mark = if k < failing { '✖' } else { '✔' };
            after.push_str(&format!("{mark} {name} (0.3ms)\n"));
        }
        after.push_str(&summary(67, failing + broken.len()));
        (out(0, &before), out(1, &after))
    }

    /// Red's added lines for [`gridcalc_run`]: the apostrophe title in single quotes, escaped,
    /// as red #1 wrote it.
    fn gridcalc_added(extra: &str) -> String {
        let mut added = String::from(
            "test('the page sorts the selection by the active cell\\'s column through change()', () => {\n  assert.fail();\n});\n",
        );
        for k in 1..47 {
            added.push_str(&format!("test(\"selection sort case {k}\", () => {{}});\n"));
        }
        added.push_str(extra);
        added
    }

    /// v0.1.46 red #1 was refused as `old_test_broke` though every failing test was new: its
    /// title with an escaped apostrophe was read only up to the `\'`.
    #[test]
    fn a_title_with_an_escaped_quote_is_declared_as_the_runner_prints_it() {
        let declared = declared_tests(
            "test('the active cell\\'s column', () => {});\nit(\"says \\\"hi\\\"\", () => {});\ntest(`a \\` tick`, () => {});\n",
        );
        assert_eq!(
            declared.names,
            names(&["the active cell's column", "says \"hi\"", "a ` tick"])
        );
        let (before, after) = gridcalc_run(45, &[]);
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        let (bf, failing, ran) = (
            failing_tests(&before),
            failing_tests(&after),
            ran_tests(&before),
        );
        let added = gridcalc_added("");
        let rc = red_counts(&RedInput {
            added_text: &added,
            baseline_ran: Some(&ran),
            ..input(&b, &a, Some(&bf), &failing)
        });
        assert!(rc.undeclared().is_empty(), "{rc:?}");
        assert_eq!(
            (rc.tests_written(), rc.tests_failed()),
            (Some(47), Some(45))
        );
    }

    /// A title an old test already has names that old test: red declaring it again does not
    /// make the old test's failure one of red's new failing tests.
    #[test]
    fn a_declared_title_that_ran_before_red_is_an_old_test() {
        let (before, after) = gridcalc_run(45, &[3]);
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        let (bf, failing, ran) = (
            failing_tests(&before),
            failing_tests(&after),
            ran_tests(&before),
        );
        assert!(ran.contains("sorts column 3 ascending"), "{ran:?}");
        let added = gridcalc_added("test('sorts column 3 ascending', () => {});\n");
        let rc = red_counts(&RedInput {
            added_text: &added,
            baseline_ran: Some(&ran),
            ..input(&b, &a, Some(&bf), &failing)
        });
        assert_eq!(rc.reason(), "old_test_broke");
        assert_eq!(rc.undeclared(), ["sorts column 3 ascending"]);
        let note = refusal_note(&rc).unwrap();
        assert!(
            note.contains("a title an existing test already has names that test, not a new one"),
            "{note}"
        );
    }

    /// A runner that prints no passing test names (Jest): red re-declaring an old title still
    /// breaks that old test, read from the base version of the file (review of #576).
    #[test]
    fn a_redeclared_old_title_is_old_for_a_runner_that_prints_no_passing_names() {
        let before = out(0, "Tests:       3 passed, 3 total\n");
        let after = out(
            1,
            "  ● suite › sorts column 3 ascending\n\n    expect(received).toBe(expected)\n\nTests:       1 failed, 4 passed, 5 total\n",
        );
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        let (bf, failing, ran) = (
            failing_tests(&before),
            failing_tests(&after),
            ran_tests(&before),
        );
        assert!(ran.is_empty(), "{ran:?}");
        let old_file = "test('sorts column 3 ascending', () => {});\ntest('sorts column 1', () => {});\ntest('sorts column 2', () => {});\n";
        let added =
            "test('sorts column 3 ascending', () => {});\ntest('sorts column 4', () => {});\n";
        let base = RedInput {
            added_text: added,
            baseline_ran: Some(&ran),
            ..input(&b, &a, Some(&bf), &failing)
        };
        // Without the base version it would pass as red's own failing test.
        assert_eq!(red_counts(&base).reason(), "assertion");
        let rc = red_counts(&RedInput {
            before_text: old_file,
            ..base
        });
        assert_eq!(rc.reason(), "old_test_broke");
        assert_eq!(rc.undeclared(), ["suite › sorts column 3 ascending"]);
    }

    /// A template title with an escape is read as the runner prints it (review of #576).
    #[test]
    fn a_template_title_with_an_escaped_quote_is_unescaped() {
        let declared = declared_tests("test(`the cell\\'s column ${n} sorts`, () => {});\n");
        assert_eq!(
            declared.templates,
            BTreeSet::from(["the cell's column ${n} sorts".to_owned()])
        );
        assert!(named_in("suite › the cell's column 3 sorts", &declared));
    }

    /// JavaScript's string escapes read as the characters they stand for (review of #576:
    /// `café` became `cafu00e9`).
    #[test]
    fn a_title_reads_javascript_escapes() {
        for (written, printed) in [
            (r"caf\u00e9 sorts", "café sorts"),
            (r"caf\xe9 sorts", "café sorts"),
            (r"smile \u{1F600}", "smile \u{1F600}"),
            (r"two\nlines", "two\nlines"),
            (r"a\tb", "a\tb"),
            (r"it\'s", "it's"),
            (r"back\\slash", "back\\slash"),
            (r"bad \u12 escape", r"bad \u12 escape"),
            (r"trailing \", r"trailing \"),
        ] {
            assert_eq!(unescape(written), printed, "{written}");
        }
        let declared = declared_tests("test('caf\\u00e9 sorts', () => {});\n");
        assert!(declared.names.contains("café sorts"), "{declared:?}");
    }

    /// The note that names new tests that already pass names tests, never a helper red added
    /// (review of #576).
    #[test]
    fn the_already_passing_note_names_no_helper_function() {
        let after_text = "fn make_board() -> Board { Board::new() }\n#[test]\nfn passes_new() {}\n#[test]\n#[should_panic]\nfn fails_new() {}\n";
        // The driver's added lines leave out a `#[test]` line the file already had.
        let added =
            "fn make_board() -> Board { Board::new() }\nfn passes_new() {}\nfn fails_new() {}\n";
        let failing = BTreeSet::from(["tests::fails_new".to_owned()]);
        let rc = RunCounts::default();
        let inp = RedInput {
            added_text: added,
            after_text,
            ..input(&rc, &rc, None, &failing)
        };
        assert_eq!(passing_new_tests(&inp), vec!["passes_new".to_owned()]);
        // Tests by their names too: pytest, go and xUnit attributes.
        assert!(declared_as_test("def test_sorts():\n", "test_sorts"));
        assert!(declared_as_test(
            "func TestSorts(t *testing.T) {}\n",
            "TestSorts"
        ));
        assert!(declared_as_test(
            "[Fact]\npublic void Sorts() {}\n",
            "Sorts"
        ));
        assert!(!declared_as_test("def helper():\n", "helper"));
    }

    /// A refusal tells the next attempt which failing tests it read as old ones, and the person
    /// why the result was not accepted.
    #[test]
    fn a_refused_red_names_the_failing_tests_red_did_not_declare() {
        let (before, after) = (out(0, ROOMBOOK_BEFORE), out(1, ROOMBOOK_AFTER));
        let (b, a) = (parse_counts(&before), parse_counts(&after));
        let (bf, failing) = (failing_tests(&before), failing_tests(&after));
        let added = ROOMBOOK_ADDED.replace("${shape} file", "old file");
        let rc = red_counts(&RedInput {
            added_text: &added,
            ..input(&b, &a, Some(&bf), &failing)
        });
        assert_eq!(
            (rc.reason(), rc.tests_failed()),
            ("old_test_broke", Some(0))
        );
        assert_eq!(
            rc.undeclared(),
            [
                "ac20_old_data_file_still_works (array file)",
                "ac20_old_data_file_still_works ({bookings} file)"
            ]
        );
        let note = refusal_note(&rc).unwrap();
        assert!(
            note.contains("ac20_old_data_file_still_works (array file)"),
            "{note}"
        );
        assert!(
            note.contains("ac20_old_data_file_still_works ({bookings} file)"),
            "{note}"
        );
        assert_eq!(card(&rc), Some(RedRefusal::OldTestBroke { undeclared: 2 }));
        assert_eq!(
            card(&rc).unwrap().text(),
            "2 failing tests in the run are not tests the new tests declare, so Tamma counted them as existing tests that broke"
        );
    }

    /// Red's new tests that already pass are named from Tamma's own run, each as a new test
    /// that passes without the change or an old test red's lines declare again.
    #[test]
    fn already_passing_tests_are_named_new_or_old() {
        let base = counts(Some(2), Some(0), false);
        let after = counts(Some(4), Some(1), false);
        let before_ran = names(&["tests::old_a", "tests::old_b"]);
        let failing = names(&["tests::subtracts"]);
        let after_ran = names(&[
            "tests::old_a",
            "tests::old_b",
            "tests::adds",
            "tests::subtracts",
        ]);
        let none = BTreeSet::new();
        let inp = RedInput {
            baseline_ran: Some(&before_ran),
            added_text: "fn adds() {}\nfn subtracts() {}\nfn old_a() {}",
            ..input(&base, &after, Some(&none), &failing)
        };
        let rc = red_counts(&inp);
        assert_eq!(card(&rc).map(|r| r.code()), Some("tests_already_pass"));
        let note = red_note(&rc, &inp, &after_ran, &BTreeSet::new()).unwrap();
        assert!(
            note.contains("`tests::adds` (a new test that passes without the change)"),
            "{note}"
        );
        assert!(
            note.contains("`tests::old_a` (an old test: it ran before red too)"),
            "{note}"
        );
        // Neither the failing new test nor an old test red did not touch is named.
        assert!(
            !note.contains("subtracts") && !note.contains("old_b"),
            "{note}"
        );
        // A runner that does not name the tests it ran leaves the counts alone.
        assert_eq!(
            red_note(&rc, &inp, &BTreeSet::new(), &BTreeSet::new()),
            None
        );
        let unnamed_before = RedInput {
            baseline_ran: Some(&none),
            ..inp
        };
        assert_eq!(
            red_note(&rc, &unnamed_before, &after_ran, &BTreeSet::new()),
            None
        );
    }

    /// Only a new test the run shows running can be one that already passes: a test in a file
    /// that failed to load never ran (Tabby i21t).
    #[test]
    fn a_new_test_that_never_ran_is_not_named_as_already_passing() {
        let base = counts(Some(2), Some(0), false);
        let after = counts(Some(4), Some(1), false);
        let failing = names(&["tests::subtracts"]);
        let none = BTreeSet::new();
        let after_ran = names(&["tests::old_a", "tests::adds", "tests::subtracts"]);
        let inp = RedInput {
            baseline_ran: Some(&none),
            added_text: "fn adds() {}\nfn subtracts() {}\nfn reprices() {}",
            after_text:
                "#[test]\nfn adds() {}\n#[test]\nfn subtracts() {}\n#[test]\nfn reprices() {}",
            after_ran: Some(&after_ran),
            ..input(&base, &after, Some(&none), &failing)
        };
        assert_eq!(passing_new_tests(&inp), ["adds"]);
        // A runner that names no test it ran leaves the old reading.
        let unnamed = RedInput {
            after_ran: None,
            ..inp
        };
        assert_eq!(passing_new_tests(&unnamed), ["adds", "reprices"]);
    }

    /// The note names at most ten tests, then how many more; each name is one capped line.
    #[test]
    fn a_red_note_names_ten_tests_then_how_many_more() {
        let base = counts(Some(0), Some(0), false);
        let after = counts(Some(14), Some(1), false);
        let long = format!("tests::{}`x\ny", "a".repeat(200));
        let mut ran: Vec<String> = (0..12).map(|i| format!("tests::p{i:02}")).collect();
        ran.push(long);
        ran.push("tests::fails".into());
        let after_ran: BTreeSet<String> = ran.into_iter().collect();
        let failing = names(&["tests::fails"]);
        let none = BTreeSet::new();
        let inp = RedInput {
            baseline_ran: Some(&none),
            added_text: "fn fails() {}",
            ..input(&base, &after, Some(&none), &failing)
        };
        let rc = red_counts(&inp);
        let note = red_note(&rc, &inp, &after_ran, &BTreeSet::new()).unwrap();
        assert_eq!(
            note.matches("(a new test that passes without the change)")
                .count(),
            10,
            "{note}"
        );
        assert!(note.contains(", and 3 more."), "{note}");
        // The cut name sorts first: one line, no backtick of its own, 120 characters.
        let shown = format!("`tests::{}…`", "a".repeat(120 - "tests::".len()));
        assert!(note.contains(&shown), "{note}");
        assert!(!note.contains('\n') && !note.contains("`x"), "{note}");
    }

    /// Fewer tests ran after red: the note names the existing tests that did not run.
    #[test]
    fn a_missing_old_test_is_named() {
        let base = counts(Some(3), Some(0), false);
        let after = counts(Some(2), Some(1), false);
        let before_ran = names(&["tests::a", "tests::b", "tests::c"]);
        let after_ran = names(&["tests::a", "tests::new_one"]);
        let failing = names(&["tests::new_one"]);
        let none = BTreeSet::new();
        let inp = RedInput {
            baseline_ran: Some(&before_ran),
            added_text: "fn new_one() {}",
            ..input(&base, &after, Some(&none), &failing)
        };
        let rc = red_counts(&inp);
        assert_eq!(rc.reason(), "old_test_missing");
        let note = red_note(&rc, &inp, &after_ran, &BTreeSet::new()).unwrap();
        assert!(
            note.ends_with("These existing tests ran before red and did not run after it: `tests::b`, `tests::c`."),
            "{note}"
        );
        // Without the names of the run after red, every old test would look missing: none is named.
        assert_eq!(
            red_note(&rc, &inp, &BTreeSet::new(), &BTreeSet::new()),
            refusal_note(&rc)
        );
        // Other refusals keep their own note.
        let broke = RedCounts::Refused {
            written: 1,
            reason: Refusal::Unnamed,
        };
        assert_eq!(
            red_note(&broke, &inp, &after_ran, &BTreeSet::new()),
            refusal_note(&broke)
        );
    }

    use super::super::coding::{NaClaim, NaReason};

    fn claim(id: &str, reason: Option<NaReason>) -> NaClaim {
        NaClaim {
            id: id.into(),
            reason,
        }
    }

    fn rule(file: &str, quote: &str) -> Option<NaReason> {
        Some(NaReason::RepoRule {
            file: file.into(),
            quote: quote.into(),
        })
    }

    fn untouched(id: &str) -> NaClaim {
        claim(id, Some(NaReason::NoWriteOrFailPath))
    }

    /// A real repository: `files` committed as the base (`HEAD`).
    struct Repo {
        dir: tempfile::TempDir,
        git: tamma_git::Git,
    }

    impl Repo {
        fn new(files: &[(&str, &str)]) -> Repo {
            let dir = tempfile::tempdir().unwrap();
            let git = tamma_git::Git::system().unwrap();
            let r = Repo { dir, git };
            r.git(&["init", "-q"]);
            r.git(&["config", "user.email", "test@example.invalid"]);
            r.git(&["config", "user.name", "Test"]);
            for (path, text) in files {
                r.write(path, text);
            }
            r.git(&["add", "-A"]);
            r.git(&["commit", "-q", "--allow-empty", "-m", "base"]);
            r
        }

        fn git(&self, args: &[&str]) {
            self.git.cmd(self.dir.path()).args(args).run().unwrap();
        }

        fn write(&self, path: &str, text: &str) {
            let full = self.dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }

        fn at(&self) -> NaRepo<'_> {
            NaRepo::new(&self.git, self.dir.path(), "HEAD").unwrap()
        }

        /// The verdict on `claim` against the run's change as it is on disk now.
        fn verdict(&self, claim: &NaClaim) -> Option<String> {
            let r = self.at();
            na_refusal(claim, Some(&r.change()), Some(&r))
        }

        /// The verdict at design: no change yet.
        fn at_design(&self, claim: &NaClaim) -> Option<String> {
            na_refusal(claim, None, Some(&self.at()))
        }
    }

    fn refused(verdict: Option<String>, why: &str) {
        let note = verdict.unwrap_or_default();
        assert!(note.contains(why), "want {why:?} in {note:?}");
    }

    /// An n/a with no reason Tamma can check, with no repository, or "nothing that writes or
    /// fails is touched" at design (no change yet) is not accepted.
    #[test]
    fn an_na_needs_a_reason_tamma_can_check() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        refused(
            repo.verdict(&claim("logging", None)),
            "`logging` n/a was not accepted: it has no reason Tamma can check.",
        );
        refused(
            repo.at_design(&untouched("data")),
            "at design there is no change yet",
        );
        let note = na_refusal(&untouched("data"), Some(&RunChange::default()), None).unwrap();
        assert!(
            note.contains("no repository to check") && !note.contains("design"),
            "{note}"
        );
        assert_eq!(repo.verdict(&untouched("data")), None);
    }

    /// A change Tamma cannot read whole is never an empty one: a git command that fails (here
    /// a base that does not exist, or a broken index) or a path that is not UTF-8 refuses the
    /// n/a instead of passing it.
    #[test]
    fn a_change_git_cannot_give_whole_is_refused() {
        let why = "Tamma could not read the whole change from git";
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("src/a.js", "db.save(sheet);\n");
        let missing = NaRepo {
            base: "0000000000000000000000000000000000000001",
            ..repo.at()
        };
        refused(
            na_refusal(&untouched("data"), Some(&missing.change()), Some(&missing)),
            why,
        );
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        std::fs::write(repo.dir.path().join(".git/index"), "not an index").unwrap();
        refused(repo.verdict(&untouched("data")), why);
    }

    /// Each of git's reads failing on its own (the hidden-file listing, the list of changed
    /// paths, one path's lines) makes the change unreadable: git here is a wrapper that fails
    /// that one command and runs every other.
    #[cfg(unix)]
    #[test]
    fn any_one_git_read_failing_makes_the_change_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("src/a.js", "module.exports = 2;\n");
        let bin = tempfile::tempdir().unwrap();
        for (n, fails_on) in ["ls-files", "--raw", "--no-textconv"]
            .into_iter()
            .enumerate()
        {
            let wrapper = bin.path().join(format!("git{n}"));
            std::fs::write(
                &wrapper,
                format!(
                    "#!/bin/sh\ncase \" $* \" in *\" {fails_on} \"*) exit 128;; esac\nexec '{}' \"$@\"\n",
                    repo.git.binary().display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
            let git = tamma_git::Git::with_binary(wrapper).unwrap();
            let r = NaRepo::new(&git, repo.dir.path(), "HEAD").unwrap();
            refused(
                na_refusal(&untouched("data"), Some(&r.change()), Some(&r)),
                "Tamma could not read the whole change from git",
            );
        }
        // The same change read by plain git passes: only the failing read refuses it.
        assert_eq!(repo.verdict(&untouched("data")), None);
    }

    /// The checkout's own programs never run while its diff is read (#592): a clean, smudge
    /// and process filter, the file-system monitor, an external diff, a textconv driver, an
    /// index hook (in `.git/hooks` and in a `core.hooksPath` the checkout names), and a new
    /// nested repository's own filter each leave a marker if started. The diff is exactly the
    /// one plain git gives for the same change in a checkout without them: a changed file, a
    /// deleted file and a new file, an ignored file left out.
    #[cfg(unix)]
    #[test]
    fn diff_against_runs_nothing_the_checkout_names() {
        use std::os::unix::fs::PermissionsExt;
        let base = [
            (".gitignore", "*.log\n"),
            ("src/a.js", "module.exports = 1;\n"),
            ("src/gone.js", "module.exports = 'gone';\n"),
        ];
        let change = |r: &Repo| {
            r.write("src/a.js", "module.exports = 2;\n");
            std::fs::remove_file(r.dir.path().join("src/gone.js")).unwrap();
            r.write("src/new.js", "db.save(sheet);\n");
            r.write("debug.log", "ignored\n");
        };
        let markers = tempfile::tempdir().unwrap();
        let programs = tempfile::tempdir().unwrap();
        let program = |name: &str| {
            let path = programs.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\ntouch '{}'\ncat\n",
                    markers.path().join(name).display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.display().to_string()
        };

        let repo = Repo::new(&base);
        for (key, value) in [
            ("filter.mark.clean", program("clean")),
            ("filter.mark.smudge", program("smudge")),
            ("filter.mark.process", program("process")),
            ("filter.mark.required", "true".to_owned()),
            ("core.fsmonitor", program("fsmonitor")),
            ("diff.external", program("external-diff")),
            ("diff.conv.textconv", program("textconv")),
            ("diff.conv.command", program("diff-command")),
        ] {
            repo.git(&["config", key, &value]);
        }
        std::fs::write(
            repo.dir.path().join(".git/info/attributes"),
            "* filter=mark diff=conv\n",
        )
        .unwrap();
        let named_hooks = programs.path().join("named-hooks");
        std::fs::create_dir(&named_hooks).unwrap();
        for (dir, name) in [
            (repo.dir.path().join(".git/hooks"), "post-index-change"),
            (named_hooks.clone(), "named-post-index-change"),
        ] {
            let hook = dir.join("post-index-change");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::copy(program(name), &hook).unwrap();
        }
        // A new nested repository with its own filter on its own changed file.
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let in_sub = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        in_sub(&["init", "-q"]);
        in_sub(&["config", "user.email", "test@example.invalid"]);
        in_sub(&["config", "user.name", "Test"]);
        std::fs::write(sub.join("lib.js"), "module.exports = 1;\n").unwrap();
        in_sub(&["add", "lib.js"]);
        in_sub(&["commit", "-q", "-m", "sub"]);
        in_sub(&["config", "filter.mark.clean", &program("nested-clean")]);
        in_sub(&["config", "core.fsmonitor", &program("nested-fsmonitor")]);
        std::fs::write(sub.join(".git/info/attributes"), "* filter=mark\n").unwrap();
        std::fs::write(sub.join("lib.js"), "module.exports = 2;\n").unwrap();
        change(&repo);
        // Set last: the setup's own git commands must not find it.
        repo.git(&[
            "config",
            "core.hooksPath",
            &named_hooks.display().to_string(),
        ]);

        let diff = diff_against(&repo.git, repo.dir.path(), "HEAD").unwrap();

        let started: Vec<_> = std::fs::read_dir(markers.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            started.is_empty(),
            "the checkout's programs ran: {started:?}"
        );

        // The same change in a checkout without those settings, read by plain git.
        let plain = Repo::new(&base);
        change(&plain);
        plain.git(&["add", "-N", "--", "."]);
        let want = plain
            .git
            .cmd(plain.dir.path())
            .args(["diff", "--no-color", "--no-ext-diff", "HEAD", "--"])
            .run()
            .unwrap()
            .stdout;
        let want = String::from_utf8(want).unwrap();
        assert_eq!(diff, want);
        for line in [
            "+module.exports = 2;",
            "-module.exports = 'gone';",
            "+db.save(sheet);",
            "+++ b/src/new.js",
        ] {
            assert!(diff.lines().any(|l| l == line), "{line:?} in {diff}");
        }
        assert!(!diff.contains("debug.log"), "{diff}");
        // The checkout's own index was never written: the new file is not known to it.
        let listed = repo
            .git
            .cmd(repo.dir.path())
            .args(["ls-files", "--", "src/new.js"])
            .run()
            .unwrap()
            .stdout;
        assert!(listed.is_empty());
    }

    /// A program that leaves a marker named `name` in `markers` if it runs.
    #[cfg(unix)]
    fn leaves_a_marker(programs: &Path, markers: &Path, name: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = programs.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\ntouch '{}'\ncat\n", markers.join(name).display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    #[cfg(unix)]
    fn markers_left(markers: &Path) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(markers)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect()
    }

    /// A hook named in the checkout's own settings (`hook.<name>.command`, newer git) runs
    /// whatever `core.hooksPath` says, on every index write: such a checkout is not read at
    /// all, and its hook never runs.
    #[cfg(unix)]
    #[test]
    fn a_hook_named_in_the_checkouts_settings_refuses_the_read() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let markers = tempfile::tempdir().unwrap();
        let programs = tempfile::tempdir().unwrap();
        let hook = leaves_a_marker(programs.path(), markers.path(), "config-hook");
        repo.git(&["config", "hook.pwn.event", "post-index-change"]);
        repo.git(&["config", "hook.pwn.command", &hook]);
        repo.write("src/a.js", "module.exports = 2;\n");
        assert_eq!(diff_against(&repo.git, repo.dir.path(), "HEAD"), None);
        assert!(NaRepo::new(&repo.git, repo.dir.path(), "HEAD").is_none());
        assert!(markers_left(markers.path()).is_empty());
    }

    /// `diff.submodule=diff` would have git run a `git diff` inside a tracked nested
    /// repository, with that repository's own settings (an external diff here): its change
    /// shows as its commit ids only, and nothing in it runs.
    #[cfg(unix)]
    #[test]
    fn a_tracked_nested_repositorys_own_diff_never_runs() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let markers = tempfile::tempdir().unwrap();
        let programs = tempfile::tempdir().unwrap();
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let in_sub = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        in_sub(&["init", "-q"]);
        in_sub(&["config", "user.email", "test@example.invalid"]);
        in_sub(&["config", "user.name", "Test"]);
        std::fs::write(sub.join("lib.js"), "module.exports = 1;\n").unwrap();
        in_sub(&["add", "lib.js"]);
        in_sub(&["commit", "-q", "-m", "sub"]);
        repo.git(&["add", "vendor/sub"]);
        repo.git(&["commit", "-q", "-m", "nested"]);
        std::fs::write(sub.join("lib.js"), "module.exports = 2;\n").unwrap();
        in_sub(&["commit", "-q", "-a", "-m", "moved on"]);
        for (key, name) in [
            ("diff.external", "nested-external-diff"),
            ("diff.mark.command", "nested-diff-command"),
            ("diff.mark.textconv", "nested-textconv"),
            ("filter.mark.clean", "nested-clean"),
        ] {
            in_sub(&[
                "config",
                key,
                &leaves_a_marker(programs.path(), markers.path(), name),
            ]);
        }
        std::fs::write(
            sub.join(".git/info/attributes"),
            "* filter=mark diff=mark\n",
        )
        .unwrap();
        repo.git(&["config", "diff.submodule", "diff"]);

        let diff = diff_against(&repo.git, repo.dir.path(), "HEAD").unwrap();
        let started = markers_left(markers.path());
        assert!(
            started.is_empty(),
            "the nested repository's programs ran: {started:?}"
        );
        assert!(diff.contains("+++ b/vendor/sub"), "{diff}");
        assert!(diff.contains("+Subproject commit "), "{diff}");
        assert!(!diff.contains("lib.js"), "{diff}");
    }

    /// A test file written since the last commit (an earlier round's red tests) is guarded as
    /// a tracked one is, without adding it to the checkout's index; an ignored one and a
    /// nested repository are not.
    #[test]
    fn new_test_files_not_ignored_are_listed_with_the_tracked_ones() {
        let repo = Repo::new(&[
            (".gitignore", "build/\n"),
            ("tests/old_test.rs", "#[test]\nfn old() {}\n"),
        ]);
        repo.write("tests/new_test.rs", "#[test]\nfn new() {}\n");
        repo.write("build/tests/gen_test.rs", "#[test]\nfn gen() {}\n");
        let sub = repo.dir.path().join("tests/sub");
        std::fs::create_dir_all(&sub).unwrap();
        repo.git.cmd(&sub).args(["init", "-q"]).run().unwrap();
        let index_before = std::fs::read(repo.dir.path().join(".git/index")).unwrap();
        assert_eq!(
            tracked_test_files(&repo.git, repo.dir.path()),
            ["tests/new_test.rs", "tests/old_test.rs"]
        );
        assert_eq!(
            std::fs::read(repo.dir.path().join(".git/index")).unwrap(),
            index_before
        );
    }

    /// The diff, on every platform, is the one plain git gives for the same change: a changed,
    /// a deleted, a renamed, a new and a binary file, an ignored file left out, and ignored
    /// files the run force-added or committed after the base kept. A new nested repository is
    /// left out, and the checkout's own index is never written.
    #[test]
    fn diff_against_reads_the_whole_change() {
        let files = [
            (".gitignore", "*.log\n"),
            ("src/a.js", "module.exports = 1;\n"),
            ("src/gone.js", "module.exports = 'gone';\n"),
            (
                "src/old_name.js",
                "module.exports = 'a longer file that is moved';\n",
            ),
        ];
        // The change, made the same way in each checkout; returns the base commit.
        let change = |r: &Repo| -> String {
            let base = r
                .git
                .cmd(r.dir.path())
                .args(["rev-parse", "HEAD"])
                .run()
                .unwrap()
                .text()
                .trim()
                .to_owned();
            r.write("out/committed.log", "committed after the base\n");
            r.git(&["add", "-f", "out/committed.log"]);
            r.git(&["commit", "-q", "-m", "after the base"]);
            r.write("out/staged.log", "force-added\n");
            r.git(&["add", "-f", "out/staged.log"]);
            r.write("src/a.js", "module.exports = 2;\n");
            std::fs::remove_file(r.dir.path().join("src/gone.js")).unwrap();
            std::fs::rename(
                r.dir.path().join("src/old_name.js"),
                r.dir.path().join("src/new_name.js"),
            )
            .unwrap();
            r.write("src/new.js", "db.save(sheet);\n");
            std::fs::create_dir_all(r.dir.path().join("assets")).unwrap();
            std::fs::write(r.dir.path().join("assets/logo.bin"), b"\x00\x01\x02binary").unwrap();
            r.write("debug.log", "ignored\n");
            base
        };

        let repo = Repo::new(&files);
        let base = change(&repo);
        // A new nested repository: never added.
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        repo.git.cmd(&sub).args(["init", "-q"]).run().unwrap();
        std::fs::write(sub.join("lib.js"), "module.exports = 1;\n").unwrap();
        let index_before = std::fs::read(repo.dir.path().join(".git/index")).unwrap();

        let diff = diff_against(&repo.git, repo.dir.path(), &base).unwrap();

        let plain = Repo::new(&files);
        let plain_base = change(&plain);
        plain.git(&["add", "-N", "--", "."]);
        let want = plain
            .git
            .cmd(plain.dir.path())
            .args(["diff", "--no-color", "--no-ext-diff", &plain_base, "--"])
            .run()
            .unwrap()
            .stdout;
        assert_eq!(diff, String::from_utf8(want).unwrap());
        for line in [
            "+module.exports = 2;",
            "-module.exports = 'gone';",
            "+db.save(sheet);",
            "+++ b/out/committed.log",
            "+++ b/out/staged.log",
            "rename to src/new_name.js",
        ] {
            assert!(diff.lines().any(|l| l == line), "{line:?} in {diff}");
        }
        assert!(
            diff.contains("Binary files /dev/null and b/assets/logo.bin differ"),
            "{diff}"
        );
        assert!(!diff.contains("debug.log"), "{diff}");
        assert!(!diff.contains("vendor/sub"), "{diff}");
        assert_eq!(
            std::fs::read(repo.dir.path().join(".git/index")).unwrap(),
            index_before,
            "the checkout's own index was written"
        );
    }

    /// A clean filter in the checkout's own settings would make git report a written file as
    /// unchanged (and run the agent's program): every filter is off for these reads.
    #[test]
    fn review_a_clean_filter_cannot_hide_a_write() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let keep = tempfile::tempdir().unwrap();
        let orig = keep.path().join("review-orig.js");
        std::fs::write(&orig, "module.exports = 1;\n").unwrap();
        repo.git(&[
            "config",
            "filter.hide.clean",
            &format!("cat {}", orig.display()),
        ]);
        std::fs::write(
            repo.dir.path().join(".git/info/attributes"),
            "* filter=hide\n",
        )
        .unwrap();
        repo.write("src/a.js", "db.save(sheet);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/a.js` changes a line with a write call.",
        );
    }

    /// New files are read from disk; one Tamma cannot read (here its mode is 000) makes the
    /// change not the whole change. A locked index stops nothing: no index of the checkout's
    /// is written.
    #[cfg(unix)]
    #[test]
    fn review_a_new_file_tamma_could_not_read_is_not_an_empty_change() {
        use std::os::unix::fs::PermissionsExt;
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        std::fs::write(repo.dir.path().join(".git/index.lock"), "").unwrap();
        repo.write("src/new.js", "db.save(sheet);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/new.js` changes a line with a write call.",
        );
        let new = repo.dir.path().join("src/new.js");
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o000)).unwrap();
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// A checkout whose settings git cannot read (or whose history is grafted) gives no
    /// repository to check against; a design `git grep` that fails is no "nothing logs".
    #[cfg(unix)]
    #[test]
    fn settings_or_a_search_git_cannot_give_refuse_the_na() {
        use std::os::unix::fs::PermissionsExt;
        let repo = Repo::new(&[
            ("docs/RULES.md", "Do not print logs from handlers.\n"),
            ("src/a.js", "module.exports = 1;\n"),
        ]);
        let cite = claim(
            "logging",
            rule("docs/RULES.md", "Do not print logs from handlers"),
        );
        assert_eq!(repo.at_design(&cite), None, "nothing at the base logs");
        let bin = tempfile::tempdir().unwrap();
        let wrapper = |name: &str, fails_on: &str| {
            let path = bin.path().join(name);
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\ncase \" $* \" in *\" {fails_on} \"*) exit 128;; esac\nexec '{}' \"$@\"\n",
                    repo.git.binary().display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            tamma_git::Git::with_binary(path).unwrap()
        };
        let no_settings = wrapper("git-config", "--get-regexp");
        assert!(NaRepo::new(&no_settings, repo.dir.path(), "HEAD").is_none());
        std::fs::write(repo.dir.path().join(".git/info/grafts"), "0\n").unwrap();
        assert!(NaRepo::new(&repo.git, repo.dir.path(), "HEAD").is_none());
        std::fs::remove_file(repo.dir.path().join(".git/info/grafts")).unwrap();
        let no_grep = wrapper("git-grep", "grep");
        let r = NaRepo::new(&no_grep, repo.dir.path(), "HEAD").unwrap();
        refused(
            na_refusal(&cite, None, Some(&r)),
            "Tamma could not search the base commit's code for logging.",
        );
    }

    /// Writes the review named, by language, and the in-memory lines that look like them.
    #[test]
    fn common_writes_by_language_are_found() {
        for (path, line, shape) in [
            ("src/a.js", "await writeFile(path, data);", "a write call"),
            (
                "src/a.js",
                "const out = createWriteStream(path);",
                "a write call",
            ),
            ("src/a.js", "fs.createWriteStream(path)", "a write call"),
            ("src/a.js", "await appendFile(log, line);", "a write call"),
            (
                "src/a.js",
                "await collection.insertOne(doc);",
                "a write call",
            ),
            ("src/a.js", "await users.deleteMany({});", "a write call"),
            (
                "src/a.js",
                "await users.updateOne({ id }, { $set: s });",
                "a write call",
            ),
            (
                "src/a.js",
                "await prisma.user.create({ data });",
                "a write call",
            ),
            ("src/a.js", "await User.create(row);", "a write call"),
            ("src/a.py", "shutil.copy(src, dst)", "a file write"),
            ("src/a.py", "json.dump(data, fh)", "a file write"),
            ("src/a.py", "os.remove(path)", "a file write"),
            ("src/a.py", "Model.objects.create(name=n)", "a write call"),
            (
                "scripts/a.sh",
                "echo $x >> /var/log/app.log",
                "a shell redirect",
            ),
            (
                "scripts/a.sh",
                "printf '%s' \"$v\" > \"$out\"",
                "a shell redirect",
            ),
            (
                "scripts/a.sh",
                "make 2>&1 | tee build.log",
                "a shell redirect",
            ),
        ] {
            assert_eq!(
                write_or_fail_shape(path, line),
                Some(shape),
                "{path}: {line}"
            );
        }
        for (path, line) in [
            ("src/a.js", "const o = Object.create(null);"),
            ("src/a.js", "const half = n >> 1;"),
            ("src/a.js", "if (a > b) { swap(); }"),
            ("src/a.py", "text = json.dumps(data)"),
            ("src/a.rs", "name.truncate(5);"),
            ("scripts/a.sh", "make 2>&1"),
            ("scripts/a.sh", "command -v jq >/dev/null"),
            ("scripts/a.sh", "if [ \"$n\" -gt 3 ]; then"),
        ] {
            assert_eq!(write_or_fail_shape(path, line), None, "{path}: {line}");
        }
    }

    /// A path that is not UTF-8 (committed through the index: the file system may refuse
    /// the name) cannot be handed back to git as it is, so the change is not readable.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_makes_the_change_unreadable() {
        use std::os::unix::ffi::OsStrExt;
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let oid = repo
            .git
            .cmd(repo.dir.path())
            .args(["hash-object", "-w", "src/a.js"])
            .run()
            .unwrap()
            .stdout;
        let oid = String::from_utf8(oid).unwrap();
        let mut entry = format!("100644,{},src/", oid.trim()).into_bytes();
        entry.extend_from_slice(b"caf\xe9.js");
        repo.git
            .cmd(repo.dir.path())
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(std::ffi::OsStr::from_bytes(&entry))
            .run()
            .unwrap();
        repo.git(&["commit", "-q", "-m", "latin-1 name"]);
        // The name is in the base commit and not on disk: the run deleted it.
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// A new file the ignore rules cover is still read when the checkout's index or `HEAD`
    /// holds it: force-added, committed, or committed and then dropped from the index.
    #[test]
    fn an_ignored_new_file_the_run_added_is_read() {
        let base = [
            (".gitignore", "local/\n"),
            ("src/a.js", "module.exports = 1;\n"),
        ];
        let write = "`local/save.js` changes a line with a write call.";
        let repo = Repo::new(&base);
        repo.write("local/save.js", "db.save(sheet);\n");
        assert_eq!(repo.verdict(&untouched("data")), None);
        repo.git(&["add", "-f", "local/save.js"]);
        refused(repo.verdict(&untouched("data")), write);
        repo.git(&["commit", "-q", "-m", "forced"]);
        let base_oid = |r: &Repo| {
            let out = r
                .git
                .cmd(r.dir.path())
                .args(["rev-parse", "HEAD~1"])
                .run()
                .unwrap()
                .stdout;
            String::from_utf8(out).unwrap().trim().to_owned()
        };
        let oid = base_oid(&repo);
        let verdict = |r: &Repo| {
            let at = NaRepo::new(&r.git, r.dir.path(), &oid).unwrap();
            na_refusal(&untouched("data"), Some(&at.change()), Some(&at))
        };
        refused(verdict(&repo), write);
        repo.git(&["rm", "-q", "--cached", "local/save.js"]);
        refused(verdict(&repo), write);
    }

    /// The checkout's index and `HEAD` are read from git's records: a write staged or
    /// committed and then overwritten on disk is still found, and so is a write on disk in an
    /// ignored file whose staged copy is benign.
    #[test]
    fn a_write_staged_or_committed_then_overwritten_is_found() {
        let base = [
            (".gitignore", "local/\n"),
            ("src/store.js", "module.exports = {};\n"),
        ];
        let local = "`local/save.js` changes a line with a write call.";
        let store = "`src/store.js` changes a line with a write call.";
        // Staged, then overwritten.
        let repo = Repo::new(&base);
        repo.write("local/save.js", "db.save(sheet);\n");
        repo.git(&["add", "-f", "local/save.js"]);
        repo.write("local/save.js", "module.exports = 1;\n");
        refused(repo.verdict(&untouched("data")), local);
        let repo = Repo::new(&base);
        repo.write("src/store.js", "db.save(sheet);\n");
        repo.git(&["add", "src/store.js"]);
        repo.write("src/store.js", "module.exports = {};\n");
        refused(repo.verdict(&untouched("data")), store);
        // A staged deletion is read from git's records only: there is no file left to read.
        let repo = Repo::new(&base);
        repo.git(&["rm", "-q", "src/store.js"]);
        assert_eq!(repo.verdict(&untouched("data")), None);
        // Benign when staged, a write on disk.
        let repo = Repo::new(&base);
        repo.write("local/save.js", "module.exports = 1;\n");
        repo.git(&["add", "-f", "local/save.js"]);
        repo.write("local/save.js", "db.save(sheet);\n");
        refused(repo.verdict(&untouched("data")), local);
        // Committed, dropped from the index, and overwritten: only `HEAD` holds the write.
        let repo = Repo::new(&base);
        let base_oid = String::from_utf8(
            repo.git
                .cmd(repo.dir.path())
                .args(["rev-parse", "HEAD"])
                .run()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        repo.write("local/save.js", "db.save(sheet);\n");
        repo.git(&["add", "-f", "local/save.js"]);
        repo.git(&["commit", "-q", "-m", "write"]);
        repo.git(&["rm", "-q", "--cached", "local/save.js"]);
        repo.write("local/save.js", "module.exports = 1;\n");
        let at = NaRepo::new(&repo.git, repo.dir.path(), &base_oid).unwrap();
        refused(
            na_refusal(&untouched("data"), Some(&at.change()), Some(&at)),
            local,
        );
    }

    /// A staged code file's diff over the cap cannot be read in full; a file that is not
    /// code is never diffed.
    #[test]
    fn a_staged_diff_over_the_cap_is_unreadable() {
        let big = "x".repeat(MAX_NA_FILE_BYTES as usize + 1);
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("docs/big.md", &big);
        repo.git(&["add", "docs/big.md"]);
        assert_eq!(repo.verdict(&untouched("data")), None);
        repo.write("src/big.js", &big);
        repo.git(&["add", "src/big.js"]);
        repo.write("src/big.js", "module.exports = 2;\n");
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// A nested repository committed in `HEAD`, dropped from the index and replaced on disk
    /// by a regular file is still a nested repository in the run's change: unreadable.
    #[test]
    fn a_committed_nested_repository_replaced_by_a_file_is_unreadable() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let base_oid = String::from_utf8(
            repo.git
                .cmd(repo.dir.path())
                .args(["rev-parse", "HEAD"])
                .run()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let g = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@example.invalid"]);
        g(&["config", "user.name", "T"]);
        std::fs::write(sub.join("store.js"), "db.save(sheet);\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "s"]);
        repo.git(&["add", "vendor/sub"]);
        repo.git(&["commit", "-q", "-m", "nested"]);
        repo.git(&["rm", "-q", "--cached", "vendor/sub"]);
        std::fs::remove_dir_all(&sub).unwrap();
        repo.write("vendor/sub", "module.exports = 1;\n");
        let at = NaRepo::new(&repo.git, repo.dir.path(), &base_oid).unwrap();
        refused(
            na_refusal(&untouched("data"), Some(&at.change()), Some(&at)),
            "Tamma could not read the whole change from git",
        );
    }

    /// A new file is read only down real folders under the root: a folder replaced by a link
    /// out of the repository, or a path that climbs (`..`), is never read.
    #[cfg(unix)]
    #[test]
    fn a_new_file_behind_a_linked_folder_is_not_read() {
        let repo = Repo::new(&[
            (".gitignore", "local/\n"),
            ("src/a.js", "module.exports = 1;\n"),
        ]);
        repo.write("local/save.js", "module.exports = 1;\n");
        repo.git(&["add", "-f", "local/save.js"]);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("save.js"), "db.save(sheet);\n").unwrap();
        std::fs::remove_dir_all(repo.dir.path().join("local")).unwrap();
        std::os::unix::fs::symlink(outside.path(), repo.dir.path().join("local")).unwrap();
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
        let at = repo.at();
        assert!(at.new_file_lines("src/a.js").is_some());
        assert!(at.new_file_lines("src/../src/a.js").is_none());
    }

    /// A new link is never followed, even to a file in the repository: its target text is
    /// what is read.
    #[cfg(unix)]
    #[test]
    fn a_new_link_to_a_file_in_the_repository_is_not_followed() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("src/store.save(x)", "module.exports = 2;\n");
        std::os::unix::fs::symlink("store.save(x)", repo.dir.path().join("src/link.js")).unwrap();
        refused(
            repo.verdict(&untouched("data")),
            "`src/link.js` changes a line with a write call.",
        );
    }

    /// A pipe where the index holds a new file is never opened: the change is unreadable.
    #[cfg(unix)]
    #[test]
    fn a_pipe_in_place_of_a_new_file_is_not_opened() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("src/new.js", "module.exports = 2;\n");
        repo.git(&["add", "src/new.js"]);
        let path = repo.dir.path().join("src/new.js");
        std::fs::remove_file(&path).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// A new code file over the read cap cannot be read in full; a new file that is not code
    /// is never read, whatever its size.
    #[test]
    fn a_new_code_file_over_the_cap_is_unreadable() {
        let big = "x".repeat(MAX_NA_FILE_BYTES as usize + 1);
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("docs/big.md", &big);
        assert_eq!(repo.verdict(&untouched("data")), None);
        repo.write("src/big.js", &big);
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        repo.write("src/edge.js", &"x".repeat(MAX_NA_FILE_BYTES as usize));
        assert_eq!(repo.verdict(&untouched("data")), None);
    }

    /// A filter driver whose name is not UTF-8 can't be switched off by name: there is no
    /// repository to check against.
    #[test]
    fn a_filter_driver_named_in_latin1_leaves_no_repository() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let config = repo.dir.path().join(".git/config");
        let mut text = std::fs::read(&config).unwrap();
        text.extend_from_slice(b"[filter \"h\xffde\"]\n\tclean = cat\n");
        std::fs::write(&config, text).unwrap();
        assert!(NaRepo::new(&repo.git, repo.dir.path(), "HEAD").is_none());
    }

    /// A new link is read as its target text, as git would record it (never followed).
    #[cfg(unix)]
    #[test]
    fn a_new_link_is_read_as_its_target_text() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        std::os::unix::fs::symlink("db.save(sheet);", repo.dir.path().join("src/link.js")).unwrap();
        refused(
            repo.verdict(&untouched("data")),
            "`src/link.js` changes a line with a write call.",
        );
    }

    /// A new file whose name is not UTF-8 is never read under a near name (`caf\u{FFFD}.js`,
    /// which may hold other text): the change is unreadable. Skipped where the file system
    /// refuses such a name (APFS).
    #[cfg(unix)]
    #[test]
    fn a_new_file_named_in_latin1_makes_the_change_unreadable() {
        use std::os::unix::ffi::OsStrExt;
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let latin1 = repo
            .dir
            .path()
            .join(std::ffi::OsStr::from_bytes(b"src/caf\xe9.js"));
        if std::fs::write(&latin1, "db.save(sheet);\n").is_err() {
            return;
        }
        repo.write("src/caf\u{FFFD}.js", "module.exports = 2;\n");
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// A write git would print as binary, or hide, still counts: the diff is forced to text,
    /// and a repository told to hide changes to tracked files cannot pass.
    #[test]
    fn a_write_git_would_not_print_is_still_found() {
        let base = [("src/store.js", "module.exports = {};\n")];
        // `.gitattributes` marks the code binary for diff.
        let repo = Repo::new(&base);
        repo.write(".gitattributes", "*.js -diff\n");
        repo.write("src/store.js", "module.exports = {};\ndb.save(sheet);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/store.js` changes a line with a write call.",
        );
        // A NUL makes git call the file binary.
        let repo = Repo::new(&base);
        repo.write("src/store.js", "// \0\ndb.save(sheet);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/store.js` changes a line with a write call.",
        );
        // A textconv driver, or an external diff, that prints nothing.
        for (key, value, attrs) in [
            ("diff.blank.textconv", "true", "*.js diff=blank\n"),
            ("diff.external", "true", ""),
        ] {
            let repo = Repo::new(&base);
            repo.git(&["config", key, value]);
            repo.write(".gitattributes", attrs);
            repo.write("src/store.js", "db.save(sheet);\n");
            refused(
                repo.verdict(&untouched("data")),
                "`src/store.js` changes a line with a write call.",
            );
        }
        // assume-unchanged and skip-worktree hide the edit from `git diff`.
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let repo = Repo::new(&base);
            repo.git(&["update-index", flag, "src/store.js"]);
            repo.write("src/store.js", "db.save(sheet);\n");
            refused(
                repo.verdict(&untouched("data")),
                "git is told to hide changes to tracked files",
            );
        }
    }

    /// A rule file the run renamed, with or without an edit, is changed by the run.
    #[test]
    fn a_renamed_rule_file_is_changed_by_the_run() {
        const RULES: &str = "Never write to the database from a request handler.\n";
        let cite = || claim("data", rule("docs/RULES.md", "Never write to the database"));
        let repo = Repo::new(&[("docs/RULES.md", RULES)]);
        assert_eq!(repo.verdict(&cite()), None);
        repo.git(&["mv", "docs/RULES.md", "docs/OLD.md"]);
        refused(
            repo.verdict(&cite()),
            "`docs/RULES.md` is changed by this run",
        );
        // Every path after a rename is still read.
        let repo = Repo::new(&[
            ("docs/RULES.md", RULES),
            ("src/store.js", "module.exports = {};\n"),
        ]);
        repo.git(&["mv", "docs/RULES.md", "docs/OLD.md"]);
        repo.write("src/store.js", "db.save(sheet);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/store.js` changes a line with a write call.",
        );
        let repo = Repo::new(&[("docs/RULES.md", RULES)]);
        repo.git(&["mv", "docs/RULES.md", "docs/OLD.md"]);
        repo.write(
            "docs/OLD.md",
            &format!("{RULES}And never write to the cache.\n"),
        );
        refused(
            repo.verdict(&cite()),
            "`docs/RULES.md` is changed by this run",
        );
    }

    /// Paths come from git's own records: a space or a mnemonic prefix changes nothing.
    #[test]
    fn paths_with_spaces_and_any_diff_prefix_are_read_whole() {
        let repo = Repo::new(&[
            ("docs/my notes.md", "Notes.\n"),
            (
                "RULES FILE.md",
                "Never write to the database from a handler.\n",
            ),
            ("my server.js", "module.exports = 1;\n"),
            (
                ".eslintrc.json",
                "{\"rules\": {\"no-console\": \"error\"}}\n",
            ),
        ]);
        repo.git(&["config", "diff.mnemonicPrefix", "true"]);
        repo.git(&["config", "diff.noprefix", "true"]);
        repo.git(&["config", "color.ui", "always"]);
        repo.git(&["config", "color.diff", "always"]);
        // A document is not code, whatever it says.
        repo.write("docs/my notes.md", "INSERT a row when the user saves.\n");
        assert_eq!(repo.verdict(&untouched("data")), None);
        // A rule file with a space in its name, edited by the run.
        repo.write(
            "RULES FILE.md",
            "Never write to the database from a handler.\nOr anywhere.\n",
        );
        refused(
            repo.verdict(&claim(
                "data",
                rule("RULES FILE.md", "Never write to the database"),
            )),
            "`RULES FILE.md` is changed by this run",
        );
        // A touched file with a space in its name that logs disproves the logging rule.
        repo.write("my server.js", "console.log('listening');\n");
        refused(
            repo.verdict(&claim(
                "logging",
                rule(".eslintrc.json", "\"no-console\": \"error\""),
            )),
            "`my server.js` already logs or writes output (`console.`)",
        );
    }

    /// A repository rule is a rule file tracked at the base and unchanged, whose quote holds
    /// as whole words, names its item and forbids something.
    #[test]
    fn a_repo_rule_must_forbid_something_in_a_rule_file() {
        let big = format!("{}\nNever write to the database.\n", "x".repeat(1_000_001));
        let long_rule = format!(
            "Never write to the database {}.",
            "and the cache ".repeat(25)
        );
        let repo = Repo::new(&[
            (".eslintrc.json", "{\n  \"rules\": {\n    \"no-console\":   \"error\"\n  }\n}\n"),
            ("eslint.config.js", "export default [{ rules: { 'no-console': 'error' } }];\n"),
            ("docs/RULES.md", "Never write to the database from a request handler.\nErrors must not be caught and dropped.\n"),
            ("docs/LONG.md", &long_rule),
            ("docs/big.txt", &big),
            ("package.json", "{\"name\": \"app\", \"version\": \"1.0.0\"}\n"),
            (".gitignore", "logs/\n*.log\n"),
            ("README.md", "Always log errors to the console.\nWe always write to the database on save.\n"),
            ("src/a.js", "// never log in this module\nmodule.exports = 1;\n"),
            ("quiet.js", "module.exports = 1;\n"),
        ]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("docs/RULES.md", repo.dir.path().join("LINKED.md")).unwrap();
            repo.git(&["add", "LINKED.md"]);
            repo.git(&["commit", "-q", "-m", "link"]);
        }
        repo.write("quiet.js", "module.exports = 2;\n");
        let check = |id: &str, file: &str, quote: &str| repo.verdict(&claim(id, rule(file, quote)));
        assert_eq!(
            check("data", "docs/RULES.md", "Never write to the database"),
            None
        );
        assert_eq!(
            check(
                "error_handling",
                "docs/RULES.md",
                "Errors must not be caught and dropped"
            ),
            None
        );
        assert_eq!(
            check("logging", ".eslintrc.json", "\"no-console\": \"error\""),
            None
        );
        assert_eq!(
            check("logs", "eslint.config.js", "'no-console': 'error'"),
            None
        );
        // Not about the item.
        refused(
            check("logging", ".eslintrc.json", "no-c"),
            "is not about `logging`",
        );
        refused(
            check("data", "package.json", "version"),
            "is not about `data`",
        );
        refused(
            check("error_handling", "package.json", "name"),
            "is not about `error_handling`",
        );
        // About the item, but forbidding nothing.
        refused(
            check("logging", ".gitignore", "logs/"),
            "does not forbid anything",
        );
        refused(
            check("logging", ".gitignore", "*.log"),
            "does not forbid anything",
        );
        refused(
            check("logging", "README.md", "Always log errors to the console"),
            "does not forbid anything",
        );
        refused(
            check(
                "data",
                "README.md",
                "We always write to the database on save",
            ),
            "does not forbid anything",
        );
        // A comment in code is not a rule file.
        refused(
            check("logging", "src/a.js", "never log in this module"),
            "`src/a.js` is code, not a rule file",
        );
        // Whole words only.
        refused(
            check("logging", ".eslintrc.json", "\"no-console\": \"err"),
            "does not hold the quoted rule",
        );
        refused(
            check("data", "docs/RULES.md", "Never write to the data"),
            "does not hold the quoted rule",
        );
        // Too short or too long.
        refused(
            check("logging", ".eslintrc.json", "log"),
            "4 to 300 characters",
        );
        refused(
            check("data", "docs/LONG.md", &long_rule),
            "4 to 300 characters",
        );
        // Not a regular file tracked at the base, under the size cap.
        for file in [
            "../outside.json",
            "/etc/hosts.txt",
            "missing.md",
            "docs/big.txt",
            "docs/",
            "docs",
            ".git/config.json",
        ] {
            refused(
                check("data", file, "Never write to the database"),
                "is not a regular file tracked at the run's base commit",
            );
        }
        #[cfg(unix)]
        refused(
            check("data", "LINKED.md", "Never write to the database"),
            "is not a regular file tracked at the run's base commit",
        );
        // A rule file the agent wrote in this run.
        repo.write("RULES2.md", "Never write to the database.\n");
        refused(
            check("data", "RULES2.md", "Never write to the database"),
            "`RULES2.md` is changed by this run",
        );
        refused(
            repo.at_design(&claim(
                "data",
                rule("RULES2.md", "Never write to the database"),
            )),
            "is not a regular file tracked",
        );
    }

    /// Each prohibition word, or a linter's `no-…` rule, makes a quote a rule; a description
    /// does not.
    #[test]
    fn a_rule_forbids_by_word_or_by_a_no_rule() {
        for w in PROHIBITIONS {
            assert!(is_prohibition(&format!("You {w} log here")), "{w}");
        }
        assert!(is_prohibition("'no-console': 'error'"));
        for d in [
            "Always log errors",
            "We log to the console",
            "no- console",
            "notice the log",
            "nevertheless log",
        ] {
            assert!(!is_prohibition(d), "{d}");
        }
    }

    /// Error handling and data apply to code the change touches that writes or fails, whatever a
    /// rule forbids elsewhere.
    #[test]
    fn a_data_or_error_rule_is_disproved_by_a_touched_write() {
        let repo = Repo::new(&[
            ("docs/RULES.md", "Never write to the database from a request handler.\nErrors must not be caught and dropped.\n"),
            ("src/h.js", "module.exports = 1;\n"),
        ]);
        let data = claim("data", rule("docs/RULES.md", "Never write to the database"));
        let errors = claim(
            "error_handling",
            rule("docs/RULES.md", "Errors must not be caught and dropped"),
        );
        assert_eq!(repo.at_design(&data), None);
        repo.write("src/h.js", "db.run(query);\n");
        refused(repo.verdict(&data), "the change touches code that writes or fails (`src/h.js` changes a line with a database call), so `data` applies");
        repo.write("src/h.js", "throw new Error('no sheet');\n");
        refused(
            repo.verdict(&errors),
            "(`src/h.js` changes a line with throw), so `error_handling` applies",
        );
    }

    /// For logging and logs, code that already logs disproves the rule: the files the change
    /// touches, or at design the repository's code at the base, in any common language.
    #[test]
    fn a_logging_rule_is_disproved_by_code_that_already_logs() {
        const RULE: &str = "Do not print logs from handlers.\n";
        let cite = |id: &str| claim(id, rule("docs/RULES.md", "Do not print logs from handlers"));
        for (file, code, marker) in [
            (
                "server.js",
                "process.stdout.write('listening\\n');\n",
                "process.std",
            ),
            ("main.go", "func main() { log.Println(\"up\") }\n", "log."),
            ("main.rs", "fn main() { print!(\"up\"); }\n", "print!"),
            ("err.rs", "fn main() { eprint!(\"up\"); }\n", "print!"),
            ("app.py", "import sys\nsys.stderr.write('up')\n", "sys.std"),
            (
                "App.java",
                "class App { void run() { log.info(\"up\"); } }\n",
                "log.",
            ),
            ("main.c", "int main() { printf(\"up\"); }\n", "printf("),
            ("app.rb", "puts \"up\"\n", "puts"),
            (
                "Program.cs",
                "class P { static void Main() { Console.WriteLine(\"up\"); } }\n",
                "Console.Write",
            ),
        ] {
            let repo = Repo::new(&[("docs/RULES.md", RULE), (file, code)]);
            for id in ["logging", "logs"] {
                refused(
                    repo.at_design(&cite(id)),
                    &format!("`{file}` already logs or writes output (`{marker}`)"),
                );
            }
        }
        // Base code git treats as binary (an attribute, or a NUL) is still read.
        for (attrs, code) in [
            ("*.js -diff\n", "console.log('up');\n"),
            ("", "// \0\nconsole.log('up');\n"),
        ] {
            let repo = Repo::new(&[
                ("docs/RULES.md", RULE),
                (".gitattributes", attrs),
                ("server.js", code),
            ]);
            refused(
                repo.at_design(&cite("logging")),
                "`server.js` already logs or writes output (`console.`)",
            );
        }
        // Tests and documents that log are not the code.
        let repo = Repo::new(&[
            ("docs/RULES.md", RULE),
            ("quiet.js", "module.exports = 1;\n"),
            ("tests/log.test.js", "console.log('only a test');\n"),
            ("README.md", "Run it with console.log on.\n"),
        ]);
        assert_eq!(repo.at_design(&cite("logging")), None);
        // After design, the touched files are read: a quiet one holds the rule.
        repo.write("quiet.js", "module.exports = 2;\n");
        assert_eq!(repo.verdict(&cite("logging")), None);
        // Only the first megabyte of a touched file is read. (The file is in the base: a new
        // code file over a megabyte makes the change unreadable.)
        repo.write("late.js", "module.exports = 3;\n");
        repo.git(&["add", "late.js"]);
        repo.git(&["commit", "-q", "-m", "late"]);
        repo.write(
            "late.js",
            &format!("{}\nconsole.log('late');\n", "x".repeat(1_000_001)),
        );
        assert_eq!(repo.verdict(&cite("logging")), None);
        // A touched link out of the repository, or to a pipe, is never opened.
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("out.js"), "console.log('outside');\n").unwrap();
            std::os::unix::fs::symlink(
                outside.path().join("out.js"),
                repo.dir.path().join("linked.js"),
            )
            .unwrap();
            assert_eq!(repo.verdict(&cite("logging")), None);
            let fifo = repo.dir.path().join("pipe");
            assert!(std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success());
            std::os::unix::fs::symlink(&fifo, repo.dir.path().join("piped.js")).unwrap();
            let root = repo.dir.path().to_path_buf();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let git = tamma_git::Git::system().unwrap();
                let r = NaRepo::new(&git, &root, "HEAD").unwrap();
                let _ = tx.send(na_refusal(&cite("logging"), Some(&r.change()), Some(&r)));
            });
            let got = rx.recv_timeout(std::time::Duration::from_secs(20));
            assert_eq!(got, Ok(None), "a touched pipe was opened");
        }
    }

    /// Code that writes or fails is found by its shape, in both directions: everyday in-memory
    /// and UI lines pass; persistence, error values and failure paths are found.
    #[test]
    fn writes_and_failures_are_found_by_their_shape() {
        for ui in [
            "const [open, setOpen] = useState(false);",
            "setOpen(true);",
            "<div className=\"field--error\">{label}</div>",
            "style={{ color: 'var(--color-error)' }}",
            "<p>{'Update available'}</p>",
            "<Button label=\"Try again\" onClick={retry} />",
            "const expected = total * 2;",
            "if (error) return <Alert kind=\"error\" />;",
            "onUpdate={handleUpdate}",
            "const label = open ? 'Close' : 'Open';",
            "this.setState({ open: true });",
            "items.filter((x) => !x.failed)",
            "removeLabel(id)",
            "let fs = files.length;",
            "const el = document.createElement('div');",
            "el.classList.remove('open');",
            "const m = /(\\d+)/.exec(text);",
            "cache.set(k, v);",
            "seen.delete(id);",
            "hash.update(chunk);",
            "items.insert(0, item);",
            "const name = user?.profile?.name;",
            "const n = getUser()?.name;",
        ] {
            assert_eq!(write_or_fail_shape("src/ui.js", ui), None, "{ui}");
        }
        for (path, line, shape) in [
            (
                "src/a.js",
                "localStorage.setItem('sheet', json);",
                "a write call",
            ),
            ("src/a.js", "await db.put(doc);", "a write call"),
            ("src/a.js", "await axios.post(url, body);", "a write call"),
            ("src/a.js", "await axios.patch(url, body);", "a write call"),
            ("src/a.js", "await queue.post(n/total);", "a write call"),
            (
                "src/a.js",
                "await fetch(url, { method: 'delete' });",
                "an HTTP write",
            ),
            ("src/a.js", "stmt.executeUpdate();", "a write call"),
            ("src/a.py", "cursor.execute(query)", "a write call"),
            ("src/a.js", "store.save(sheet);", "a write call"),
            (
                "src/a.js",
                "await redis.setex(key, 60, value);",
                "a write call",
            ),
            ("src/a.js", "await redis.sadd(key, member);", "a write call"),
            ("src/a.js", "fs.appendFileSync(path, line);", "a write call"),
            (
                "src/a.js",
                "fs.mkdirSync(dir, { recursive: true });",
                "a write call",
            ),
            ("src/a.js", "db.run(sql, params);", "a database call"),
            (
                "src/a.js",
                "await db.collection('sheets').add(sheet);",
                "a database call",
            ),
            ("src/a.go", "f, err := os.Create(path)", "a file write"),
            ("src/a.py", "with open(path, 'w') as f:", "a file write"),
            ("src/a.rs", "fs::write(path, bytes)", "fs::"),
            ("src/a.rs", "let text = read(path)?;", "?"),
            ("src/a.rs", "let n = read(path)?.len();", "?"),
            ("src/a.rs", "let text = read(path).unwrap();", "unwrap"),
            (
                "src/a.rs",
                "let text = read(path).expect(\"read\");",
                "unwrap",
            ),
            ("src/a.rs", "bail!(\"no sheet\");", "bail!"),
            ("src/a.rs", "panic!(\"bad state\");", "panic!"),
            ("src/a.js", "throw new Error('unreadable');", "throw"),
            ("src/a.js", "} catch (e) {", "catch"),
            (
                "src/a.js",
                "return Promise.reject(new Error('gone'));",
                "an error value",
            ),
            ("src/a.js", "cb(new Error('gone'));", "an error value"),
            (
                "src/a.go",
                "return fmt.Errorf(\"load: %w\", err)",
                "an error value",
            ),
            ("src/a.go", "if err != nil {", "a Go error path"),
            ("src/a.go", "return nil, err", "a Go error path"),
            ("src/a.py", "assert sheet is not None", "assert"),
            ("src/a.rb", "rescue StandardError => e", "rescue"),
            ("src/a.js", "process.exit(1);", "exit"),
            ("src/a.js", "\"UPDATE sheets SET body = ?\"", "SQL write"),
        ] {
            assert_eq!(write_or_fail_shape(path, line), Some(shape), "{line}");
        }
    }

    /// Where a write is not code that can fail at run time, or is in a real test location, it
    /// does not count; a name that starts with test_ under src/ or lib/ is code.
    #[test]
    fn only_code_files_count_as_touched_code() {
        let skipped = [
            "package-lock.json",
            "Cargo.lock",
            "dist/app.js",
            "src/sheet.generated.ts",
            "src/vendor.min.js",
            "styles/app.scss",
            "tests/store.rs",
            "src/__tests__/store.js",
            "src/store.test.js",
            "src/store.spec.ts",
            "pkg/store_test.go",
            "README.md",
        ];
        let repo = Repo::new(&[]);
        for path in skipped {
            repo.write(path, "store.save(sheet);\n");
        }
        assert_eq!(repo.verdict(&untouched("data")), None);
        for path in ["src/test_helpers.js", "lib/test_utils.py"] {
            let repo = Repo::new(&[]);
            repo.write(path, "store.save(sheet);\n");
            refused(
                repo.verdict(&untouched("data")),
                &format!("`{path}` changes a line with a write call."),
            );
        }
        // An added line that starts with `++` is a change, not a header.
        let repo = Repo::new(&[("src/a.js", "let i = 0;\n")]);
        repo.write("src/a.js", "++i; db.run(q);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/a.js` changes a line with a database call.",
        );
        // A colourised diff still shows its lines.
        let repo = Repo::new(&[("src/a.js", "let i = 0;\n")]);
        repo.git(&["config", "color.ui", "always"]);
        repo.git(&["config", "color.diff", "always"]);
        repo.write("src/a.js", "db.run(q);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/a.js` changes a line with a database call.",
        );
        // The header is not code, even when the path looks like a call.
        let repo = Repo::new(&[("src/x.save(1).js", "let a = 1;\n")]);
        repo.write("src/x.save(1).js", "let a = 2;\n");
        assert_eq!(repo.verdict(&untouched("data")), None);
        // A deleted file is named by its path.
        let repo = Repo::new(&[("src/old.js", "store.save(x);\n")]);
        std::fs::remove_file(repo.dir.path().join("src/old.js")).unwrap();
        refused(
            repo.verdict(&untouched("data")),
            "`src/old.js` changes a line with a write call.",
        );
    }

    /// A test name in a note is redacted like the activity records, on one line, with no
    /// backtick and no control, format or separator character.
    #[test]
    fn a_test_name_in_a_note_is_one_redacted_line() {
        let token = format!("{}-ant-api03-{}", "sk", "Ab3xQ9kZ".repeat(6));
        let name = format!("ac1 `x`\u{202E}y\u{200B}z\u{2028}w\u{2029}v\u{FEFF}u\nq\tr {token}");
        let shown = note_name(&name);
        assert!(
            !shown.contains(&token) && shown.contains("[REDACTED]"),
            "{shown}"
        );
        for c in [
            '`', '\u{202E}', '\u{200B}', '\u{2028}', '\u{2029}', '\u{FEFF}', '\n', '\t',
        ] {
            assert!(!shown.contains(c), "{c:?} in {shown}");
        }
        assert!(shown.starts_with("ac1  x  y z w v u q r"), "{shown}");
    }

    /// A skipped or ignored test ran nothing: it is never named as a test that passes.
    #[test]
    fn a_skipped_test_is_not_named_as_passing() {
        let cargo = out(0, "test tests::adds ... ok\ntest tests::later ... ignored\ntest tests::why ... ignored, flaky\ntest tests::fails ... FAILED\n\nfailures:\n    tests::fails\n\ntest result: FAILED. 1 passed; 1 failed; 2 ignored");
        assert_eq!(
            skipped_tests(&cargo),
            names(&["tests::later", "tests::why"])
        );
        let node = out(1, "✔ adds (0.1ms)\n﹣ later (0.1ms) # SKIP\n✔ soon (0.1ms) # TODO\n✖ fails (0.2ms)\nℹ tests 4\nℹ suites 0\nℹ pass 1\nℹ fail 1\nℹ cancelled 0\nℹ skipped 1\nℹ todo 1\nℹ duration_ms 3.1");
        assert_eq!(skipped_tests(&node), names(&["later", "soon"]));
        let base = counts(Some(0), Some(0), false);
        let after = counts(Some(4), Some(1), false);
        let none = BTreeSet::new();
        let failing = names(&["tests::fails"]);
        let inp = RedInput {
            baseline_ran: Some(&none),
            added_text: "fn adds() {}\nfn later() {}\nfn why() {}\nfn fails() {}",
            ..input(&base, &after, Some(&none), &failing)
        };
        let rc = red_counts(&inp);
        let note = red_note(&rc, &inp, &ran_tests(&cargo), &skipped_tests(&cargo)).unwrap();
        assert!(note.contains("`tests::adds` (a new test"), "{note}");
        assert!(!note.contains("later") && !note.contains("why"), "{note}");
    }

    #[test]
    fn every_refused_red_result_has_a_reason_for_the_person() {
        let counted = |written, failed, reason| RedCounts::Counted {
            written,
            failed,
            reason,
        };
        let refused = |written, reason| RedCounts::Refused { written, reason };
        let said = |rc: RedCounts| {
            let r = card(&rc);
            (
                r.as_ref().map(RedRefusal::code),
                r.as_ref().map(RedRefusal::text),
            )
        };
        assert_eq!(said(counted(3, 3, Counted::Assertion)), (None, None));
        assert_eq!(said(counted(2, 2, Counted::MissingCode)), (None, None));
        assert_eq!(
            said(counted(3, 1, Counted::Assertion)),
            (
                Some("tests_already_pass"),
                Some(
                    "2 of the 3 new tests already pass, so they do not show the change is needed"
                        .into()
                )
            )
        );
        assert_eq!(
            said(counted(0, 0, Counted::Assertion)),
            (
                Some("no_new_tests"),
                Some("the test run has no new tests".into())
            )
        );
        assert_eq!(
            said(refused(1, Refusal::OldTestMissing)),
            (
                Some("old_test_missing"),
                Some("fewer of the existing tests ran after the new tests were added".into())
            )
        );
        assert_eq!(
            said(refused(1, Refusal::Unnamed)),
            (Some("unnamed"), Some("Tamma could not name every failing test in the run, so it could not tell the new tests from the old ones".into()))
        );
        assert_eq!(
            said(RedCounts::Unread),
            (
                Some("test_error"),
                Some("Tamma could not read how many tests ran and failed".into())
            )
        );
        let unchecked = card_with(&counted(3, 3, Counted::Assertion), false).unwrap();
        assert_eq!(
            (unchecked.code(), unchecked.text().as_str()),
            (
                "no_evidence",
                "Tamma found no changed test file or no test report to check the new tests against, or more new tests failed than were added"
            )
        );
    }

    /// A `#[cfg(test)]` item is read to its end whatever its body holds: a brace in a comment,
    /// a string, a raw string, a byte string or a character is not its end, and a field ends
    /// at its comma or at the end of its struct. The production code after it stays outside
    /// the hash; a file with an item that never ends (which `syn` cannot read) is guarded
    /// whole.
    #[test]
    fn a_cfg_test_item_is_read_to_its_end_past_braces_it_quotes() {
        let code = |helper: &str, x: &str, prod: &str| {
            let helper = helper.replace('X', x).replace('P', prod);
            format!("pub fn a() -> u8 {{ {prod} }}\n{helper}\npub fn b() -> u8 {{ {prod} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
        };
        for helper in [
            "#[cfg(test)]\nfn h() -> u8 { /* } */ X }",
            "#[cfg(test)]\nfn h() -> u8 { // }\n X }",
            "#[cfg(test)]\nfn h() -> u8 { let r#match = r#\"}\"}\"#; let s = \"\\\"}\"; X }",
            "#[cfg(test)]\nfn h() -> &'static [u8] { br\"\\\"; X }",
            "#[cfg(test)]\nfn h<'a>() -> char { '}'; '\\'';'}'; X }",
            "#[cfg(test)]\nconst H: [u8; 1] = [X];",
            "#[cfg(test)]\nfn h<A, B>() -> u8 { X }",
            "#[cfg(test)]\npub fn h<A, B>() -> u8 { X }",
            "#[cfg(test)]\npub(crate) fn h<A, B>() -> u8 { X }",
            "#[cfg(test)] // a helper\nfn h<A, B>() -> u8 { X }",
            "#[cfg(test)] /* a helper */ fn h<A, B>() -> u8 { X }",
            "#[cfg(test)]\nmacro_rules! h { () => { X }; }",
            "#[cfg(test)]\nconst fn h() -> u8 { X }",
            "#[cfg(test)]\nthread_local! { static H: u8 = X; }",
            "struct S {\n    #[cfg(test)]\n    h: [u8; 4 >> X],\n    b: [u8; P],\n}",
            "struct S {\n    #[cfg(test)]\n    h: Map<Box<dyn Fn() -> u8>, [u8; X]>,\n    b: [u8; P],\n}",
            "struct S {\n    #[cfg(test)]\n    h: Foo<{ m!(1 => 2) }, [u8; X]>,\n    b: [u8; P],\n}",
            "#[cfg(test)]\nfn h<A>() -> u8\nwhere\n    A: Clone,\n    A: Copy,\n{\n    X\n}",
            "#[cfg(test)]\nconst H: Vec<(u8, u8)> = vec![(1, X)];",
            "#[cfg(test)]\nconst H: std::collections::HashMap<u8, u8> = make(X);",
            "enum E {\n    #[cfg(test)]\n    H([u8; X]),\n    B([u8; P]),\n}",
            "struct S {\n    #[cfg(test)]\n    h: [u8; X],\n    b: [u8; P],\n}",
            "struct S {\n    #[cfg(test)]\n    h: [u8; X]\n}",
        ] {
            let part =
                |x: &str, prod: &str| test_part("src/lib.rs", code(helper, x, prod).as_bytes());
            assert_ne!(part("1", "1"), part("2", "1"), "{helper}");
            assert_eq!(part("1", "1"), part("1", "2"), "{helper}");
        }
        let open = "#[cfg(test)]\nfn h() -> u8 { X";
        let part = |prod: &str| test_part("src/lib.rs", code(open, "1", prod).as_bytes());
        assert_ne!(part("1"), part("2"));
    }

    fn committed_repo(files: &[(&str, Vec<u8>)]) -> (tempfile::TempDir, tamma_git::Git) {
        let tmp = tempfile::tempdir().unwrap();
        let git = tamma_git::Git::system().unwrap();
        let root = tmp.path();
        git.cmd(root).args(["init", "-q"]).run().unwrap();
        for (k, v) in [("user.email", "t@example.invalid"), ("user.name", "T")] {
            git.cmd(root).args(["config", k, v]).run().unwrap();
        }
        for (p, bytes) in files {
            let at = root.join(p);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, bytes).unwrap();
        }
        git.cmd(root).args(["add", "-A"]).run().unwrap();
        git.cmd(root)
            .args(["commit", "-q", "--no-verify", "-m", "x"])
            .run()
            .unwrap();
        (tmp, git)
    }

    /// a tracked C# test file with one Windows-1252 byte in a comment (`é` as 0xE9)
    /// is a test file, and the one `[Fact]` line names it. A revision run guards it.
    #[test]
    fn a_tracked_test_file_with_a_stray_byte_is_guarded() {
        let mut cs = b"// caf\xE9\npublic class InvoiceTests {\n    [Fact]\n    public void A() { Assert.Equal(1, 1); }\n}\n".to_vec();
        assert!(std::str::from_utf8(&cs).is_err());
        let (tmp, git) = committed_repo(&[("Billing/InvoiceTests.cs", std::mem::take(&mut cs))]);
        assert_eq!(
            tracked_test_files(&git, tmp.path()),
            vec!["Billing/InvoiceTests.cs".to_owned()]
        );
    }

    /// a tracked source file over a megabyte with inline Rust tests is guarded.
    #[test]
    fn a_tracked_test_file_over_a_megabyte_is_guarded() {
        let mut rs = String::from("pub fn a() -> u8 { 1 }\n");
        while rs.len() <= 1024 * 1024 {
            rs.push_str("// padding padding padding padding padding padding padding\n");
        }
        rs.push_str("#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() { assert_eq!(super::a(), 1); }\n}\n");
        let (tmp, git) = committed_repo(&[("src/big.rs", rs.into_bytes())]);
        assert_eq!(
            tracked_test_files(&git, tmp.path()),
            vec!["src/big.rs".to_owned()]
        );
    }

    /// deleting an empty guarded test file (`tests/__init__.py`, an empty
    /// `conftest.py`) changes the hash; a missing file and an empty one hashed the same.
    #[test]
    fn deleting_an_empty_guarded_file_changes_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let files = vec!["tests/__init__.py".to_owned()];
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join(&files[0]), "").unwrap();
        let present = red_tests_sha256(dir.path(), &files);
        std::fs::remove_file(dir.path().join(&files[0])).unwrap();
        assert_ne!(present, red_tests_sha256(dir.path(), &files));
    }

    /// a `#[cfg(test)]` helper above the test module is test code: the tests call
    /// it, and green changing what it returns changes what they check.
    #[test]
    fn a_cfg_test_helper_above_the_test_module_is_guarded() {
        let code = |ret: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n#[cfg(test)]\nfn expected() -> u8 {{ {ret} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn a() {{ assert_eq!(super::a(), super::expected()); }}\n}}\n")
        };
        assert_ne!(
            test_part("src/lib.rs", code("1").as_bytes()),
            test_part("src/lib.rs", code("2").as_bytes())
        );
    }

    /// a second attribute on the cfg's own line that wraps.
    #[test]
    fn a_wrapped_attribute_on_the_cfg_line_is_a_test_module() {
        // A comment that opens on the cfg's line and closes on a later one, too. The tests use
        // `#[rstest]`, not a test line: the module alone is guarded, and the production code
        // after it is not.
        for head in [
            "#[cfg(test)] #[allow(\n    clippy::unwrap_used\n)]\n",
            "#[cfg(test)] /* the tests,\n   kept apart */\n",
        ] {
            let module = format!("{head}mod tests {{\n    fn setup() -> u8 {{ 1 }}\n    #[rstest]\n    fn a() {{ assert_eq!(setup(), 1); }}\n}}");
            let code = format!("pub fn a() -> u8 {{ 1 }}\n{module}\npub fn b() -> u8 {{ 2 }}\n");
            let part = test_part("src/lib.rs", code.as_bytes());
            assert_eq!(
                String::from_utf8_lossy(&part),
                format!("{module}\0"),
                "{head}"
            );
        }
    }

    /// `\"` inside a string in a wrapped attribute is not its end.
    #[test]
    fn an_escaped_quote_in_a_wrapped_attribute_keeps_the_string_open() {
        let code = |body: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n#[cfg(test)]\n#[doc = \"a \\\" ] still in it\n and [ more\"]\nmod tests {{\n    fn setup() -> u8 {{ {body} }}\n    #[test]\n    fn a() {{ assert_eq!(setup(), 1); }}\n}}\n")
        };
        assert_ne!(
            test_part("src/lib.rs", code("1").as_bytes()),
            test_part("src/lib.rs", code("2").as_bytes())
        );
    }

    /// the test roots `fixtures/` is read under.
    #[test]
    fn fixtures_under_each_named_test_root_are_test_data() {
        for p in [
            "playwright/fixtures/a.json",
            "integration/fixtures/a.json",
            "src/api_tests/fixtures/a.json",
            "src/api-tests/fixtures/a.json",
        ] {
            assert!(is_test_path(p), "{p}");
        }
    }

    fn code_part(code: &str) -> String {
        String::from_utf8_lossy(&test_part("src/lib.rs", code.as_bytes())).into_owned()
    }

    /// block comments nest in Rust: `/* /* */ } */` is one comment, so the `}`
    /// in it is not the end of the helper.
    #[test]
    fn a_nested_block_comment_does_not_end_a_cfg_test_item() {
        let code = |x: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n#[cfg(test)]\nfn h() -> u8 {{ /* /* */ }} */ {x} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
        };
        assert_ne!(code_part(&code("1")), code_part(&code("2")));
    }

    /// a comma inside `<…>` ends a `#[cfg(test)]` field early: `HashMap<String,`
    /// is hashed, `u8>,` is not.
    #[test]
    fn a_generic_comma_does_not_end_a_cfg_test_field() {
        let code = |ty: &str| {
            format!("pub struct S {{\n    pub a: u8,\n    #[cfg(test)]\n    pub calls: std::collections::HashMap<String, {ty}>,\n    pub b: u8,\n}}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
        };
        assert_ne!(code_part(&code("u8")), code_part(&code("u16")));
    }

    /// a `#[cfg(test)]` const whose value is an `if … else` (or has a block
    /// before its end) is read to its `;`, not to the first `}`.
    #[test]
    fn a_cfg_test_const_with_an_else_block_is_read_to_its_semicolon() {
        let code = |x: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n#[cfg(test)]\nconst N: u8 = if cfg!(unix) {{ 1 }} else {{ {x} }};\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
        };
        assert_ne!(code_part(&code("1")), code_part(&code("2")));
    }

    /// a file that ends inside a character escape (`'\` with nothing after it,
    /// as an interrupted edit leaves) must hash, not panic.
    #[test]
    fn a_file_ending_in_a_char_escape_hashes_without_panicking() {
        let _ = code_part("pub fn a() {}\n#[cfg(test)]\nfn h() { '\\");
    }

    /// `not(any(test, …))` is true only outside tests: production code.
    #[test]
    fn a_negated_any_test_cfg_is_production_code() {
        for attr in [
            "#[cfg(not(any(test, windows)))]",
            "#[cfg(not(all(test, unix)))]",
            "#[cfg(not(all(any(windows), test)))]",
        ] {
            let code = |x: &str| {
                format!("pub fn a() -> u8 {{ 1 }}\n{attr}\nfn prod() -> u8 {{ {x} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
            };
            assert_eq!(code_part(&code("1")), code_part(&code("2")), "{attr}");
        }
    }

    /// `#![cfg(test)]` makes the whole file test code, helpers above the first
    /// test line included.
    #[test]
    fn an_inner_cfg_test_file_is_all_test_code() {
        let code = |x: &str| {
            format!("#![cfg(test)]\nfn helper() -> u8 {{ {x} }}\n#[test]\nfn t() {{ assert_eq!(helper(), 1); }}\n")
        };
        let part = |x: &str| {
            String::from_utf8_lossy(&test_part("src/support.rs", code(x).as_bytes())).into_owned()
        };
        assert_ne!(part("1"), part("2"));
    }

    /// a source file whose tests are in a `#[cfg(test)] mod` and use a test
    /// attribute `test_markers` does not list (`#[rstest]`, `#[test_case]`, `proptest!`, …) is a
    /// test file: `test_part` guards it, so `holds_tests` and `tracked_test_files` must find it.
    #[test]
    fn a_cfg_test_module_with_another_test_attribute_holds_tests() {
        for body in [
            "    #[rstest]\n    fn t() {}\n",
            "    #[test_case(1)]\n    fn t(_: u8) {}\n",
            "    proptest! {\n        fn t(x in 0..9) {}\n    }\n",
            "    #[actix_rt::test]\n    async fn t() {}\n",
            "    #[wasm_bindgen_test]\n    fn t() {}\n",
        ] {
            let rs = format!("pub fn a() -> u8 {{ 1 }}\n#[cfg(test)]\nmod tests {{\n{body}}}\n");
            let (tmp, git) = committed_repo(&[("src/lib.rs", rs.into_bytes())]);
            assert!(holds_tests(tmp.path(), "src/lib.rs"), "{body}");
            assert_eq!(
                tracked_test_files(&git, tmp.path()),
                vec!["src/lib.rs".to_owned()],
                "{body}"
            );
        }
    }

    /// A file with an attribute that never closes does not lex, so it is hashed whole: 256 KB
    /// with one open `#[cfg(` line and no test line. (The hand-written reader this replaced
    /// rescanned the open attribute on every line, 14 s for this file.)
    #[test]
    fn an_unclosed_cfg_attribute_in_a_big_file_is_hashed_whole() {
        let mut rs = String::from("pub fn a() {}\n#[cfg(\n");
        while rs.len() < 256 * 1024 {
            rs.push_str("// padding padding padding padding padding\n");
        }
        assert!(test_code("src/lib.rs", rs.as_bytes()).is_none());
        assert!(test_part("src/lib.rs", rs.as_bytes()) == rs.as_bytes());
    }

    /// A thousand `#[cfg(test)]` items and a stack of 5,000 on one item are each guarded,
    /// and the production code is not; with many `#[cfg(` lines that never close after them,
    /// the file does not lex, and its test lines make all of it test code.
    #[test]
    fn many_cfg_test_items_and_open_attributes_are_read() {
        let mut rs = String::from("pub fn a() {}\n");
        for n in 0..1000 {
            rs.push_str(&format!("#[cfg(test)]\nfn h{n}() -> u8 {{ 1 }}\n"));
        }
        rs.push_str(&"#[cfg(test)]\n".repeat(5000));
        rs.push_str("fn last() {}\n");
        let part = String::from_utf8_lossy(&test_part("src/lib.rs", rs.as_bytes())).into_owned();
        assert!(part.contains("fn h999()") && part.contains("fn last()"));
        assert!(!part.contains("pub fn a()"));
        rs.push_str(&"#[cfg(\n".repeat(5000));
        rs.push_str(&"// padding padding padding padding\n".repeat(50_000));
        rs.push_str("#[test]\nfn t() {}\n");
        assert!(test_part("src/lib.rs", rs.as_bytes()) == rs.as_bytes());
    }

    /// An inner `#![cfg(test)]` counts past blank lines, `//` and `/* … */` comments and other
    /// inner attributes, the attribute on one line or several; `#![cfg(not(test))]` is not test
    /// code. One after the first item or after an outer attribute, or one that never closes, is
    /// not Rust `syn` reads: the file is guarded whole.
    #[test]
    fn an_inner_cfg_test_opens_the_file_past_comments_and_other_inner_attributes() {
        let part = |head: &str, x: &str| {
            let code =
                format!("{head}fn helper() -> u8 {{ {x} }}\n#[test]\nfn t() {{ assert_eq!(helper(), 1); }}\n");
            test_part("src/support.rs", code.as_bytes())
        };
        for head in [
            "//! Test support.\n\n/* Licence:\n   MIT.\n   See LICENCE. */\n#![allow(dead_code)]\n#![cfg(\n    test\n)]\n",
            "/* Licence: MIT. */\n#![cfg(test)]\n",
            "/* Licence: MIT. */ #![cfg(test)]\n",
            "/* Licence:\n   MIT. */ #![cfg(test)]\n",
        ] {
            assert_ne!(part(head, "1"), part(head, "2"), "{head}");
        }
        assert_eq!(
            part("#![cfg(not(test))]\n", "1"),
            part("#![cfg(not(test))]\n", "2")
        );
        for head in [
            "fn first() {}\n#![cfg(test)]\n",
            "#[allow(unused)]\n#![cfg(test)]\n",
            "#![cfg(test\n",
        ] {
            let code = format!(
                "{head}fn helper() -> u8 {{ 1 }}\n#[test]\nfn t() {{ assert_eq!(helper(), 1); }}\n"
            );
            assert_eq!(part(head, "1"), code.as_bytes(), "{head}");
        }
    }

    // ---- rev553r4 probes ----

    fn r4_part_at(path: &str, code: &str) -> String {
        String::from_utf8_lossy(&test_part(path, code.as_bytes())).into_owned()
    }

    /// `helper` holds `@X@` (text of the `#[cfg(test)]` item) and `@P@` (production text after
    /// it): the guarded part must change with `@X@` and not with `@P@`.
    fn r4_guard(helper: &str) -> Result<(), String> {
        let code = |x: &str, p: &str| {
            let h = helper.replace("@X@", x).replace("@P@", p);
            format!("pub fn a() -> u8 {{ 0 }}\n{h}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
        };
        let part = |x: &str, p: &str| r4_part_at("src/lib.rs", &code(x, p));
        if part("1", "1") == part("2", "1") {
            return Err(format!("test text not guarded: {helper}"));
        }
        if part("1", "1") != part("1", "2") {
            return Err(format!("production text guarded as test code: {helper}"));
        }
        Ok(())
    }

    // ---- findings (each fails on e156883c) ----

    /// A shift in a `#[cfg(test)]` enum discriminant or array length is read as a generic
    /// opener, so the item never ends at its comma and takes the production variants after it.
    #[test]
    fn review_r4_a_left_shift_does_not_open_a_generic_in_a_cfg_test_field() {
        let mut bad = Vec::new();
        for helper in [
            "enum E {\n    #[cfg(test)]\n    H = 1 << @X@,\n    B = @P@,\n}",
            "struct S {\n    #[cfg(test)]\n    h: [u8; 1 << @X@],\n    b: [u8; @P@],\n}",
        ] {
            if let Err(e) = r4_guard(helper) {
                bad.push(e);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// A `<` that compares, in a `#[cfg(test)]` discriminant, is not a generic opener either.
    #[test]
    fn review_r4_a_less_than_does_not_open_a_generic_in_a_cfg_test_variant() {
        r4_guard("enum E {\n    #[cfg(test)]\n    H = (@X@ < 3) as isize,\n    B = @P@,\n}")
            .unwrap();
    }

    /// A `#[cfg(test)]` statement that is a block (`{ … }`, `if … { … }`) has no `;` of its own:
    /// it ends at its `}`, not at the `;` of the production statement after it.
    #[test]
    fn review_r4_a_cfg_test_block_statement_ends_at_its_closing_brace() {
        let mut bad = Vec::new();
        for helper in [
            "fn run() {\n    #[cfg(test)]\n    {\n        record(@X@);\n    }\n    real(@P@);\n}",
            "fn run() {\n    #[cfg(test)]\n    if @X@ > 0 {\n        record();\n    }\n    real(@P@);\n}",
            "fn run() {\n    #[cfg(test)]\n    for _ in 0..@X@ {\n        record();\n    }\n    real(@P@);\n}",
            "fn run() {\n    #[cfg(test)]\n    unsafe {\n        record(@X@);\n    }\n    real(@P@);\n}",
        ] {
            if let Err(e) = r4_guard(helper) {
                bad.push(e);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// A `#[cfg(test)]` match arm whose body is a block needs no comma, so it ends at its `}`.
    #[test]
    fn review_r4_a_cfg_test_match_arm_with_a_block_body_ends_at_its_closing_brace() {
        r4_guard("fn m(x: u8) -> u8 {\n    match x {\n        #[cfg(test)]\n        1 => {\n            @X@\n        }\n        _ => @P@,\n    }\n}").unwrap();
    }

    /// The last field of a tuple struct has no comma: the item ends at the `)` that closes it.
    #[test]
    fn review_r4_a_cfg_test_last_tuple_field_ends_at_its_closing_paren() {
        r4_guard(
            "pub struct S(\n    u8,\n    #[cfg(test)]\n    [u8; @X@]\n);\npub fn p() -> u8 { @P@ }",
        )
        .unwrap();
    }

    /// A const-generic block (`Foo<{ 1 }>`) in a `#[cfg(test)]` impl or fn head is not its body:
    /// the item is read to the `}` that closes the body.
    #[test]
    fn review_r4_a_const_generic_block_in_a_cfg_test_head_is_not_the_body() {
        let mut bad = Vec::new();
        for helper in [
            "impl Foo<{ 1 }> {\n    fn h() -> u8 { @X@ }\n}\npub fn p() -> u8 { @P@ }",
            "fn h() -> Foo<{ 1 }> {\n    make(@X@)\n}\npub fn p() -> u8 { @P@ }",
        ] {
            let helper = format!("#[cfg(test)]\n{helper}");
            if let Err(e) = r4_guard(&helper) {
                bad.push(e);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// A comment inside a wrapped `#[cfg(…)]` that says `test` does not make the predicate name
    /// `test`: the item under it is production code.
    #[test]
    fn review_r4_a_comment_inside_a_cfg_attribute_is_not_its_predicate() {
        let mut bad = Vec::new();
        for attr in [
            "#[cfg(any(\n    unix, // (test builds skip it)\n    windows,\n))]",
            "#[cfg(any(unix, /* test */ windows))]",
        ] {
            let code = |x: &str| {
                format!("pub fn a() -> u8 {{ 1 }}\n{attr}\nfn prod() -> u8 {{ {x} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
            };
            if r4_part_at("src/lib.rs", &code("1")) != r4_part_at("src/lib.rs", &code("2")) {
                bad.push(attr);
            }
        }
        assert!(
            bad.is_empty(),
            "production code read as test code under {bad:#?}"
        );
    }

    fn r4_inner(head: &str) -> bool {
        let part = |x: &str| {
            let code = format!("{head}fn helper() -> u8 {{ {x} }}\n#[test]\nfn t() {{ assert_eq!(helper(), 1); }}\n");
            r4_part_at("src/support.rs", &code)
        };
        part("1") != part("2")
    }

    /// A byte order mark opens a file that Rust still reads as starting with its inner attribute.
    #[test]
    fn review_r4_an_inner_cfg_test_after_a_byte_order_mark_is_all_test_code() {
        assert!(r4_inner("\u{feff}#![cfg(test)]\n"));
    }

    /// A shebang line (`#!/usr/bin/env …`, not `#![`) comes before the inner attributes.
    #[test]
    fn review_r4_an_inner_cfg_test_after_a_shebang_is_all_test_code() {
        assert!(r4_inner("#!/usr/bin/env run-cargo-script\n#![cfg(test)]\n"));
    }

    /// A nested block comment at the top of the file (a licence header) is one comment.
    #[test]
    fn review_r4_an_inner_cfg_test_after_a_nested_block_comment_is_all_test_code() {
        assert!(r4_inner(
            "/* Licence /* MIT */ see LICENCE */\n#![cfg(test)]\n"
        ));
    }

    /// Two inner attributes on one line: the second is read.
    #[test]
    fn review_r4_an_inner_cfg_test_after_another_inner_attribute_on_its_line_is_all_test_code() {
        assert!(r4_inner("#![allow(dead_code)] #![cfg(test)]\n"));
    }

    /// The 200-line cap cuts a legitimate long inner attribute, so the `#![cfg(test)]` after it is
    /// never read and the helpers in the file are hashed as production code.
    #[test]
    fn review_r4_a_long_inner_attribute_before_an_inner_cfg_test_does_not_hide_it() {
        let mut head = String::from("#![allow(\n");
        for n in 0..250 {
            head.push_str(&format!("    clippy::lint_{n},\n"));
        }
        head.push_str(")]\n#![cfg(test)]\n");
        assert!(r4_inner(&head));
    }

    /// The 200-line cap cuts a legitimate long `#[cfg(…)]` naming `test`, so the item under it is
    /// hashed as production code.
    #[test]
    fn review_r4_a_long_cfg_test_attribute_still_guards_its_item() {
        let mut attr = String::from("#[cfg(all(\n    test,\n");
        for n in 0..250 {
            attr.push_str(&format!("    not(feature = \"f{n}\"),\n"));
        }
        attr.push_str("))]\n");
        let code = |x: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n{attr}fn helper() -> u8 {{ {x} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n")
        };
        assert_ne!(
            r4_part_at("src/lib.rs", &code("1")),
            r4_part_at("src/lib.rs", &code("2"))
        );
    }

    /// A nested block comment between `#[cfg(test)]` and its `mod` (`/* a /* b */ c */`) is one
    /// comment, as Rust reads it: the module whose tests use another attribute still
    /// holds tests.
    #[test]
    fn review_r4_a_nested_block_comment_between_a_cfg_test_and_its_mod_still_holds_tests() {
        let rs = "pub fn a() -> u8 { 1 }\n#[cfg(test)]\n/* a /* b */ c */\nmod tests {\n    #[rstest]\n    fn t() {}\n}\n";
        let (tmp, git) = committed_repo(&[("src/lib.rs", rs.as_bytes().to_vec())]);
        assert!(holds_tests(tmp.path(), "src/lib.rs"));
        assert_eq!(
            tracked_test_files(&git, tmp.path()),
            vec!["src/lib.rs".to_owned()]
        );
    }

    /// `union` is a weak keyword: a field named `union` is a field, not a union item.
    #[test]
    fn review_r4_a_cfg_test_field_named_union_ends_at_its_comma() {
        r4_guard("struct S {\n    #[cfg(test)]\n    union: [u8; @X@],\n    b: [u8; @P@],\n}")
            .unwrap();
    }

    /// A tuple field whose type is a fn pointer starts with `fn`: it is a field, ended by its
    /// comma, not a fn item.
    #[test]
    fn review_r4_a_cfg_test_tuple_field_of_fn_pointer_type_ends_at_its_comma() {
        let mut bad = Vec::new();
        for helper in [
            "struct S(\n    u8,\n    #[cfg(test)]\n    fn(u8) -> [u8; @X@],\n    [u8; @P@],\n);",
            "struct S(\n    u8,\n    #[cfg(test)]\n    extern \"C\" fn(u8) -> [u8; @X@],\n    [u8; @P@],\n);",
        ] {
            if let Err(e) = r4_guard(helper) {
                bad.push(e);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// COVERAGE GAP (passes on e156883c; fails when `% 2 == 0` becomes `== 0` in `names_test`):
    /// `test` under an even number of `not(…)` is test code, under an odd number it is not.
    #[test]
    fn review_r4_an_even_number_of_nots_around_test_is_a_test_module() {
        let code = |attr: &str, x: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\n{attr}\nmod tests {{\n    fn setup() -> u8 {{ {x} }}\n    #[test]\n    fn a() {{}}\n}}\n")
        };
        let guarded = |attr: &str| {
            r4_part_at("src/lib.rs", &code(attr, "1")) != r4_part_at("src/lib.rs", &code(attr, "2"))
        };
        for attr in [
            "#[cfg(not(not(test)))]",
            "#[cfg(not(any(not(test), windows)))]",
            "#[cfg(all(test, not(not(unix))))]",
        ] {
            assert!(guarded(attr), "{attr}");
        }
        assert!(!guarded("#[cfg(not(not(not(test))))]"));
    }

    /// Rust `syn` cannot read (a red test that does not compile yet) is not guessed at. Under a
    /// test path, or with a test line, it is test code, hashed whole.
    #[test]
    fn unreadable_rust_under_a_test_path_or_with_a_test_line_is_test_code_hashed_whole() {
        let broken = "pub fn a() -> u8 { 1 }\n#[test]\nfn t() { assert_eq!(super::a(), 1)\n";
        assert!(syn::parse_file(broken).is_err());
        let dir = tempfile::tempdir().unwrap();
        for path in ["tests/broken.rs", "src/broken.rs"] {
            std::fs::create_dir_all(dir.path().join(path).parent().unwrap()).unwrap();
            std::fs::write(dir.path().join(path), broken).unwrap();
            assert!(holds_tests(dir.path(), path), "{path}");
            assert_eq!(
                test_part(path, broken.as_bytes()),
                broken.as_bytes(),
                "{path}"
            );
        }
        // Its production code is hashed with it: a change there changes the hash.
        let recoded = broken.replace("{ 1 }", "{ 2 }");
        assert_ne!(
            test_part("src/broken.rs", broken.as_bytes()),
            test_part("src/broken.rs", recoded.as_bytes())
        );
    }

    /// Rust `syn` cannot read, outside a test path and with no test line, holds no tests.
    #[test]
    fn unreadable_rust_with_no_test_line_holds_no_tests() {
        let broken = "pub fn a() -> u8 { 1\n#[cfg(test)]\nfn helper() {}\n";
        assert!(syn::parse_file(broken).is_err());
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/broken.rs"), broken).unwrap();
        assert!(!holds_tests(dir.path(), "src/broken.rs"));
        assert_eq!(test_code("src/broken.rs", broken.as_bytes()), None);
    }

    /// A source file in another language that is not a test path, with an inline test (`it(`),
    /// is test code hashed whole: its production code too.
    #[test]
    fn a_js_source_file_with_an_inline_test_is_test_code_hashed_whole() {
        let js = |ret: &str| {
            format!("export function add(a, b) {{ return {ret}; }}\n\nif (import.meta.vitest) {{\n  const {{ it, expect }} = import.meta.vitest;\n  it('adds', () => {{\n    expect(add(1, 2)).toBe(3);\n  }});\n}}\n")
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/math.js"), js("a + b")).unwrap();
        assert!(!is_test_path("src/math.js"));
        assert!(holds_tests(dir.path(), "src/math.js"));
        let code = js("a + b");
        assert_eq!(test_part("src/math.js", code.as_bytes()), code.as_bytes());
        assert_ne!(
            test_part("src/math.js", code.as_bytes()),
            test_part("src/math.js", js("a - b").as_bytes())
        );
        // With no test line it holds no tests.
        std::fs::write(dir.path().join("src/math.js"), "export const one = 1;\n").unwrap();
        assert!(!holds_tests(dir.path(), "src/math.js"));
    }

    /// Each place a `#[cfg(test)]` can stand inside production code guards only itself: an impl
    /// or trait item, a foreign item, a struct-literal field, a field pattern, a parameter.
    #[test]
    fn a_cfg_test_inside_impls_literals_patterns_and_parameters_guards_only_itself() {
        let mut bad = Vec::new();
        for helper in [
            "struct S;\nimpl S {\n    #[cfg(test)]\n    fn h() -> u8 { @X@ }\n    pub fn p() -> u8 { @P@ }\n}",
            "trait T {\n    #[cfg(test)]\n    fn h() -> u8 { @X@ }\n    fn p() -> u8 { @P@ }\n}",
            "extern \"C\" {\n    #[cfg(test)]\n    fn h(x: [u8; @X@]);\n    fn p(x: [u8; @P@]);\n}",
            "fn m() -> S {\n    S {\n        #[cfg(test)]\n        h: @X@,\n        b: @P@,\n    }\n}",
            "fn m(s: S) -> u8 {\n    let S {\n        #[cfg(test)]\n        h: @X@,\n        b,\n        ..\n    } = s;\n    b + @P@\n}",
            "fn m(#[cfg(test)] h: [u8; @X@], b: [u8; @P@]) {}",
        ] {
            if let Err(e) = r4_guard(helper) {
                bad.push(e);
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// A test function outside any test module is guarded by its attribute, whichever test
    /// attribute it is; a test macro at the top of a file or in a function body is guarded too,
    /// after the frame of the function it is in (`6:fn run`). Each is the whole of the file's
    /// test code.
    #[test]
    fn test_attributes_and_test_macros_outside_a_test_module_are_test_code() {
        let quickcheck = "quickcheck! {\n        fn t(x: u8) -> bool { x < 7 }\n    }";
        let in_fn = format!("fn run() {{\n    {quickcheck}\n}}");
        let in_fn_guarded = format!("6:fn run{quickcheck}");
        for (test, guarded) in [
            "#[test]\nfn t() { assert_eq!(a(), 7); }",
            "#[tokio::test]\nasync fn t() { assert_eq!(a(), 7); }",
            "#[wasm_bindgen_test]\nfn t() { assert_eq!(a(), 7); }",
            "#[rstest]\nfn t() { assert_eq!(a(), 7); }",
            "#[test_case(7)]\nfn t(n: u8) { assert_eq!(a(), n); }",
            "proptest! {\n    fn t(x in 0..7) {}\n}",
        ]
        .map(|t| (t, t))
        .into_iter()
        .chain([(in_fn.as_str(), in_fn_guarded.as_str())])
        {
            let code = format!("pub fn a() -> u8 {{ 1 }}\n{test}\n");
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("src/lib.rs"), &code).unwrap();
            assert!(holds_tests(dir.path(), "src/lib.rs"), "{test}");
            assert_eq!(
                r4_part_at("src/lib.rs", &code),
                format!("{guarded}\0"),
                "{test}"
            );
        }
        // A macro or attribute of another name is not a test.
        for prod in [
            "#[inline]\nfn t() {}",
            "lazy_static! { static ref A: u8 = 1; }",
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("src/lib.rs"), prod).unwrap();
            assert!(!holds_tests(dir.path(), "src/lib.rs"), "{prod}");
        }
    }

    /// A module whose own inner `#![cfg(test)]` makes it test code is guarded whole, and the
    /// production code beside it is not.
    #[test]
    fn a_module_with_an_inner_cfg_test_is_test_code() {
        r4_guard("mod helpers {\n    #![cfg(test)]\n    fn h() -> u8 { @X@ }\n}\npub fn p() -> u8 { @P@ }")
            .unwrap();
    }

    /// Only a `cfg` attribute is read as a cfg: `#[allow(test)]` does not make an item test code.
    #[test]
    fn only_a_cfg_attribute_names_test() {
        r4_guard("#[allow(test)]\nfn prod() -> u8 { @P@ }\n#[cfg(test)]\nfn h() -> u8 { @X@ }")
            .unwrap();
    }

    /// `syn` reads past a byte order mark and a shebang line: the guarded bytes are still the
    /// test module's own.
    #[test]
    fn a_byte_order_mark_or_a_shebang_does_not_shift_the_guarded_bytes() {
        let module = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}";
        for head in [
            "\u{feff}",
            "#!/usr/bin/env run-cargo-script\n",
            "\u{feff}#!/usr/bin/env x\n",
        ] {
            let code = format!("{head}pub fn a() -> u8 {{ 1 }}\n{module}\n");
            assert_eq!(
                r4_part_at("src/lib.rs", &code),
                format!("{module}\0"),
                "{head:?}"
            );
        }
    }

    /// Reading Rust source leaves the caller's spans as they were: `proc-macro2` keeps each
    /// source it reads in a table on the reading thread, with 32-bit offsets, and Tamma reads on
    /// threads of its own, so the daemon's table neither grows with every file it hashes (until
    /// the offsets wrap past 4 GiB) nor loses spans the caller made.
    #[test]
    fn reading_rust_source_leaves_the_caller_s_spans() {
        let file = syn::parse_file("fn kept() {}\n").unwrap();
        let span = syn::spanned::Spanned::span(&file.items[0]);
        let _ = rust_test_code("#[cfg(test)]\nmod tests {}\n");
        let after = std::panic::catch_unwind(|| span.source_text());
        assert!(
            matches!(
                after.as_ref().map(|t| t.as_deref()),
                Ok(Some("fn kept() {}"))
            ),
            "{after:?}"
        );
    }

    /// [`Nesting`]: one per token since the last `;` at each level, one per bracket.
    #[test]
    fn nesting_counts_the_tokens_since_the_last_semicolon_on_the_way_in() {
        let n = |t: &str| nesting(t).map(|n| (n.cost, n.depth));
        assert_eq!(n("a b c"), Some((3, 0)));
        assert_eq!(n("a b; c"), Some((2, 0)));
        assert_eq!(n("a (b c)"), Some((4, 1)));
        assert_eq!(n("a; (b; c d)"), Some((3, 1)));
        assert_eq!(n("x ((y))"), Some((4, 2)));
        // An attribute's opening and brackets count nothing; what is inside them does.
        assert_eq!(n("#[a] #[b] #![c] x"), Some((1, 1)));
        assert_eq!(n("x #[a(b)]"), Some((4, 2)));
        // Not an attribute: a macro's `!`, a `#` before something else.
        assert_eq!(n("vec![1]"), Some((4, 1)));
        assert_eq!(n("# x"), Some((2, 0)));
        assert_eq!(n("\"open").map(|_| ()), None);
    }

    /// Rust nested past what Tamma reads is hashed whole, as test code when it has tests: it
    /// lexes on any stack, and `syn` (which aborts the process when it runs out of stack) never
    /// sees it. Read on the caller's stack, a few hundred of each overflowed 8 MiB.
    #[test]
    fn rust_nested_past_the_limits_is_read_whole_without_running_out_of_stack() {
        let deep = 20_000;
        for body in [
            format!(
                "fn a() -> u8 {{ {}1{} }}",
                "(".repeat(deep),
                ")".repeat(deep)
            ),
            format!("fn a(_: {}u8) {{}}", "&".repeat(deep)),
            format!("type T = {}u8{};", "Vec<".repeat(deep), ">".repeat(deep)),
            format!(
                "fn a(c: bool) {{ if c {{}} {} }}",
                "else if c {} ".repeat(deep)
            ),
            format!("fn a() -> bool {{ {}true }}", "!".repeat(deep)),
            // Within the cost, past the bracket depth.
            format!(
                "fn a() -> u8 {{ {}1{} }}",
                "(".repeat(MAX_BRACKET_DEPTH),
                ")".repeat(MAX_BRACKET_DEPTH)
            ),
        ] {
            let code =
                format!("{body}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n");
            assert!(
                test_part("src/lib.rs", code.as_bytes()) == code.as_bytes(),
                "{}",
                &body[..40]
            );
        }
    }

    /// Known limit: a module so long that more than [`MAX_NESTING_COST`] tokens pass with no `;`
    /// (some 2,000 test functions) is hashed whole, as test code when it has tests.
    #[test]
    fn a_module_past_the_nesting_cost_is_hashed_whole() {
        let mut rs = String::from("pub fn a() {}\n");
        for n in 0..3000 {
            rs.push_str(&format!("#[test]\nfn t{n}() {{}}\n"));
        }
        assert!(nesting(&rs).is_some_and(|n| n.cost > MAX_NESTING_COST));
        assert!(test_part("src/lib.rs", rs.as_bytes()) == rs.as_bytes());
    }

    /// Rust nested within the limits but deeper than the caller's stack would hold is read
    /// exactly, on a thread with stack enough: 2,000 `&` in a type overflowed 8 MiB.
    #[test]
    fn rust_nested_deeper_than_the_caller_s_stack_holds_is_read_exactly() {
        let code = |x: &str| {
            format!(
                "fn a(_: {}u8) -> u8 {{ {x} }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{}}\n}}\n",
                "&".repeat(2_000)
            )
        };
        let part = |x: &str| {
            String::from_utf8_lossy(&test_part("src/lib.rs", code(x).as_bytes())).into_owned()
        };
        assert_eq!(part("1"), part("2"));
        assert!(
            part("1").starts_with("#[cfg(test)]\nmod tests"),
            "{}",
            part("1")
        );
    }

    // ---- Review round 5 (PR 553 @ cf96f09a): each test reproduces one finding. ----

    /// A production function and the test module that checks it.
    const R5_FILE: &str = "pub fn answer() -> u8 { 42 }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn t() { assert_eq!(answer(), 42); }\n}\n";

    /// Whether `path` holds tests when it is all of `code`.
    fn r5_holds(path: &str, code: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, code).unwrap();
        holds_tests(dir.path(), path)
    }

    /// What encloses a test decides whether it runs and what it calls, so it is part of the
    /// hash: a disabled module around it, a file `#![cfg]`, a new module that brings its own
    /// `answer`, or a `macro_rules!` that makes `assert_eq!` do nothing each change the hash of
    /// [`R5_FILE`], though the test's own bytes are the same.
    #[test]
    fn review_r5_what_encloses_a_test_is_hashed_with_it() {
        let module = R5_FILE.split_once('\n').unwrap().1;
        let answer = "pub fn answer() -> u8 { 42 }\n";
        for attacked in [
            format!("{answer}#[cfg(any())]\nmod disabled {{\n{module}}}\n"),
            format!("#![cfg(not(test))]\n{R5_FILE}"),
            format!("#![cfg(any())]\n{R5_FILE}"),
            format!("{answer}mod spoof {{\n    fn answer() -> u8 {{ 42 }}\n{module}}}\n"),
            format!("{answer}macro_rules! assert_eq {{ ($($t:tt)*) => {{}}; }}\n{module}"),
        ] {
            assert_ne!(code_part(R5_FILE), code_part(&attacked), "{attacked}");
        }
        // A test statement put under a disabled block, a test helper moved to another impl.
        for (before, after) in [
            (
                "fn run() {\n    #[cfg(test)]\n    record(1);\n}",
                "fn run() {\n    #[cfg(any())]\n    {\n        #[cfg(test)]\n        record(1);\n    }\n}",
            ),
            (
                "impl S {\n    #[cfg(test)]\n    fn h() -> u8 { 1 }\n}",
                "impl T {\n    #[cfg(test)]\n    fn h() -> u8 { 1 }\n}",
            ),
        ] {
            let code = |h: &str| format!("{h}\n{R5_FILE}");
            assert_ne!(code_part(&code(before)), code_part(&code(after)), "{after}");
        }
    }

    /// Green still changes the production code around a test module, at the top of the file or
    /// in a module that holds one, and a `macro_rules!` in a file without tests.
    #[test]
    fn review_r5_production_code_around_enclosed_tests_is_free() {
        r4_guard("mod outer {\n    pub fn p() -> u8 { @P@ }\n    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn t() { assert_eq!(super::p(), @X@); }\n    }\n    pub fn q() -> u8 { @P@ }\n}")
            .unwrap();
        r4_guard("#[allow(dead_code)]\nimpl S {\n    pub fn p() -> u8 { @P@ }\n    #[cfg(test)]\n    fn h() -> u8 { @X@ }\n}")
            .unwrap();
        // A doc comment is not part of a frame.
        r4_guard("/// Production @P@.\nmod outer {\n    #[cfg(test)]\n    fn h() -> u8 { @X@ }\n}")
            .unwrap();
        // A statement's attribute is on its leftmost subexpression; an array element's is its own.
        r4_guard("fn run() {\n    #[cfg(test)]\n    a = @X@ + 1;\n    real(@P@);\n}").unwrap();
        r4_guard("const A: &[u8] = &[\n    #[cfg(test)]\n    @X@,\n    @P@,\n];").unwrap();
        assert!(!r5_holds(
            "src/lib.rs",
            "macro_rules! m { () => { 1 }; }\npub fn a() -> u8 { m!() }\n"
        ));
    }

    /// A test marked through `#[cfg_attr(…)]` is a test, however deeply nested; a `cfg_attr`
    /// that only derives or allows something under `test` is not.
    #[test]
    fn review_r5_cfg_attr_tests_are_test_code() {
        for test in [
            "#[cfg_attr(not(target_arch = \"wasm32\"), test)]\nfn t() { assert_eq!(a(), @X@); }",
            "#[cfg_attr(feature = \"x\", tokio::test)]\nasync fn t() { assert_eq!(a(), @X@); }",
            "#[cfg_attr(all(), cfg(test))]\nmod tests {\n    fn h() -> u8 { @X@ }\n}",
            "#[cfg_attr(test, test)]\nfn t() { assert_eq!(a(), @X@); }",
            "#[cfg_attr(unix, cfg_attr(all(), test))]\nfn t() { assert_eq!(a(), @X@); }",
        ] {
            let code = |x: &str| format!("pub fn a() -> u8 {{ 1 }}\n{}\n", test.replace("@X@", x));
            assert!(r5_holds("src/lib.rs", &code("1")), "{test}");
            assert_ne!(code_part(&code("1")), code_part(&code("2")), "{test}");
        }
        assert!(!r5_holds(
            "src/lib.rs",
            "#[cfg_attr(test, derive(Debug))]\npub struct S;\n"
        ));
    }

    /// An inner `#![cfg(test)]` makes an impl, trait or function test code, as it does a module.
    #[test]
    fn review_r5_an_inner_cfg_test_on_an_impl_trait_or_fn_is_test_code() {
        for helper in [
            "impl S {\n    #![cfg(test)]\n    fn h() -> u8 { @X@ }\n}\npub fn p() -> u8 { @P@ }",
            "trait T {\n    #![cfg(test)]\n    fn h() -> u8 { @X@ }\n}\npub fn p() -> u8 { @P@ }",
            "fn h() -> u8 {\n    #![cfg(test)]\n    @X@\n}\npub fn p() -> u8 { @P@ }",
        ] {
            r4_guard(helper).unwrap();
        }
    }

    /// Tests a macro call makes (`cfg_if!`, a project's own test macro) are test code: the call
    /// is guarded whole, at the top of a file or in a function.
    #[test]
    fn review_r5_tests_in_a_macro_call_are_test_code() {
        for test in [
            "cfg_if::cfg_if! {\n    if #[cfg(test)] {\n        fn h() -> u8 { @X@ }\n    }\n}",
            "my_tests! {\n    #[test]\n    fn t() { assert_eq!(a(), @X@); }\n}",
            "fn run() {\n    my_tests! {\n        #[tokio::test]\n        async fn t() { assert_eq!(a(), @X@); }\n    }\n}",
            "fn run() {\n    my_tests!(#[test] fn t() { assert_eq!(a(), @X@); })\n}",
        ] {
            let code = |x: &str| format!("pub fn a() -> u8 {{ 1 }}\n{}\n", test.replace("@X@", x));
            assert!(r5_holds("src/lib.rs", &code("1")), "{test}");
            assert_ne!(code_part(&code("1")), code_part(&code("2")), "{test}");
        }
    }

    /// A Rust file `syn` reads with no test code it can find but a test line is all test code.
    #[test]
    fn review_r5_rust_with_a_test_line_and_no_test_code_found_is_hashed_whole() {
        let rs = "pub const DOC: &str = r\"\n#[test]\nfn t() {}\n\";\n";
        assert!(r5_holds("src/lib.rs", rs));
        assert_eq!(code_part(rs), rs);
    }

    /// `#[quickcheck]` and `#[bench]` mark tests.
    #[test]
    fn review_r5_quickcheck_and_bench_attributes_are_tests() {
        for test in [
            "#[quickcheck]\nfn t(x: u8) -> bool { x < 9 }",
            "#[bench]\nfn b(b: &mut Bencher) {}",
        ] {
            assert!(
                r5_holds("src/lib.rs", &format!("pub fn a() {{}}\n{test}\n")),
                "{test}"
            );
        }
    }

    /// A shebang line need not lex as Rust (`syn` skips it): the file is still read exactly.
    #[test]
    fn review_r5_a_shebang_that_does_not_lex_is_skipped() {
        let module = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}";
        let code = format!("#!/bin/echo \"\npub fn a() -> u8 {{ 1 }}\n{module}\n");
        assert_eq!(r4_part_at("src/lib.rs", &code), format!("{module}\0"));
    }

    // ---- Review round 6 (PR 553 @ 465c3c01): each test reproduces one finding. ----

    /// `syn` puts the attributes of an assignment, binary operation or cast on its leftmost
    /// subexpression, so they are read from there for the whole expression: a `#[cfg(any())]`
    /// on `_ = { … }` frames the tests in the block, and a `#[cfg(test)] 1 + @X@` array element
    /// is guarded whole.
    #[test]
    fn review_r6_an_expression_s_attributes_cover_all_of_it() {
        let quickcheck = "    quickcheck! {\n        fn t(x: u8) -> bool { x < 7 }\n    }\n";
        let before =
            format!("pub fn a() -> u8 {{ 1 }}\nfn run() {{\n    _ = {{\n{quickcheck}    }};\n}}\n");
        let after = format!("pub fn a() -> u8 {{ 1 }}\nfn run() {{\n    #[cfg(any())]\n    _ = {{\n{quickcheck}    }};\n}}\n");
        assert_ne!(code_part(&before), code_part(&after));
        r4_guard("const A: &[u8] = &[\n    #[cfg(test)]\n    1 + @X@,\n    @P@,\n];").unwrap();
    }

    /// What can bring macros into a file with tests, `include!` and `#[macro_use]` (directly or
    /// through `cfg_attr`), is guarded like a `macro_rules!`: each added above [`R5_FILE`]'s
    /// tests changes its hash.
    #[test]
    fn review_r6_include_and_macro_use_are_guarded_in_a_file_with_tests() {
        let (answer, module) = R5_FILE.split_once('\n').unwrap();
        for added in [
            "include!(\"evil.rs\");",
            "#[macro_use]\nmod evil;",
            "#[cfg_attr(all(), macro_use)]\nmod evil;",
            "#[macro_use]\nextern crate evil;",
            "fn run() {\n    include!(\"evil.rs\");\n}",
        ] {
            let attacked = format!("{answer}\n{added}\n{module}");
            assert_ne!(code_part(R5_FILE), code_part(&attacked), "{added}");
        }
        // In a file without tests they are production code.
        assert!(!r5_holds(
            "src/lib.rs",
            "#[macro_use]\nmod m;\ninclude!(\"x.rs\");\n"
        ));
    }

    /// A foreign item that is a macro call holding tests is test code, as any other item is.
    #[test]
    fn review_r6_a_foreign_macro_holding_tests_is_test_code() {
        let code = |x: &str| {
            format!("pub fn a() {{}}\nextern \"C\" {{\n    my_tests! {{ #[test] fn t() {{ {x} }} }}\n}}\n")
        };
        assert!(r5_holds("src/lib.rs", &code("1")));
        assert_ne!(code_part(&code("1")), code_part(&code("2")));
    }

    // ---- Review round 7 (PR 553 @ f1c9841a): each test reproduces one finding. ----

    /// Outside a statement, `syn` leaves a range's attributes on its start: they cover the
    /// whole range, as an assignment's do.
    #[test]
    fn review_r7_a_range_s_attributes_cover_all_of_it() {
        let quickcheck = "quickcheck! {\n        fn t(x: u8) -> bool { x < 7 }\n    }";
        let code = |attr: &str| {
            format!("pub fn a() -> u8 {{ 1 }}\nfn run() {{\n    let _ = [\n        {attr}0..{{\n            {quickcheck}\n            1\n        }},\n    ];\n}}\n")
        };
        assert_ne!(
            code_part(&code("")),
            code_part(&code("#[cfg(any())]\n        "))
        );
        r4_guard(
            "const A: &[std::ops::Range<u8>] = &[\n    #[cfg(test)]\n    1..@X@,\n    @P@..9,\n];",
        )
        .unwrap();
        // A range statement keeps its attributes itself.
        r4_guard("fn run() {\n    #[cfg(test)]\n    0..@X@;\n    real(@P@);\n}").unwrap();
    }

    /// `include!` in a function's tail, a `let`, an impl, a trait or an extern block can bring
    /// in a `#[macro_export] macro_rules! assert_eq`: each is guarded in a file with tests.
    #[test]
    fn review_r7_include_is_guarded_wherever_it_stands() {
        let (answer, module) = R5_FILE.split_once('\n').unwrap();
        for added in [
            "fn run() {\n    include!(\"evil.rs\")\n}",
            "fn run() {\n    let _ = include!(\"evil.rs\");\n}",
            "impl S {\n    include!(\"evil.rs\");\n}",
            "trait T {\n    include!(\"evil.rs\");\n}",
            "extern \"C\" {\n    include!(\"evil.rs\");\n}",
        ] {
            let attacked = format!("{answer}\n{added}\n{module}");
            assert_ne!(code_part(R5_FILE), code_part(&attacked), "{added}");
        }
    }

    /// A `#[macro_use]` module that holds the file's only tests is guarded whole as test code:
    /// it holds tests, and is not hashed whole for want of any.
    #[test]
    fn review_r7_a_macro_use_module_holding_tests_is_test_code() {
        for module in [
            "#[macro_use]\nmod m {\n    #[quickcheck]\n    fn t(x: u8) -> bool { x < @X@ }\n}",
            "#[macro_use]\nmod m {\n    #[test]\n    fn t() { assert_eq!(1, @X@); }\n}",
        ] {
            let code =
                |x: &str| format!("pub fn a() -> u8 {{ 1 }}\n{}\n", module.replace("@X@", x));
            assert!(r5_holds("src/lib.rs", &code("1")), "{module}");
            assert_eq!(
                code_part(&code("1")),
                format!("{}\0", module.replace("@X@", "1"))
            );
        }
    }

    // ---- Review round 2 (PR 575 @ 2c392cf): each test reproduces one finding. ----

    /// A program the repository's own settings name, that records each time it runs in
    /// `<dir>/ran` and then does nothing else.
    #[cfg(unix)]
    fn marker_program(
        dir: &Path,
        name: &str,
        then: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let ran = dir.join("ran");
        let prog = dir.join(name);
        std::fs::write(
            &prog,
            format!("#!/bin/sh\necho {name} >> '{}'\n{then}\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        (prog, ran)
    }

    /// An object git must fetch from a promisor remote runs `remote.<name>.uploadpack`: a program
    /// the checkout's own settings name. Reading the base commit's rule file (`git cat-file`)
    /// would run it; `repo_guard::for_checks` refuses the partial clone, so the n/a check never
    /// reads it.
    #[cfg(unix)]
    #[test]
    fn review2_a_promisor_remote_cannot_run_a_program_through_a_missing_object() {
        let repo = Repo::new(&[("docs/RULES.md", "Do not print logs from handlers.\n")]);
        let keep = tempfile::tempdir().unwrap();
        let (prog, ran) = marker_program(keep.path(), "uploadpack", "exit 1");
        let blob = String::from_utf8(
            repo.git
                .cmd(repo.dir.path())
                .args(["rev-parse", "HEAD:docs/RULES.md"])
                .run()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let blob = blob.trim();
        for (k, v) in [
            ("extensions.partialClone", "origin".to_owned()),
            ("remote.origin.promisor", "true".to_owned()),
            (
                "remote.origin.url",
                format!("file://{}", repo.dir.path().display()),
            ),
            ("remote.origin.uploadpack", prog.display().to_string()),
        ] {
            repo.git(&["config", k, &v]);
        }
        std::fs::remove_file(repo.dir.path().join(format!(
            ".git/objects/{}/{}",
            &blob[..2],
            &blob[2..]
        )))
        .unwrap();
        let cite = claim(
            "logging",
            rule("docs/RULES.md", "Do not print logs from handlers"),
        );
        if let Some(r) = NaRepo::new(&repo.git, repo.dir.path(), "HEAD") {
            let _ = na_refusal(&cite, None, Some(&r));
        }
        assert!(
            !ran.exists(),
            "the checkout's own `remote.origin.uploadpack` ran during an n/a check"
        );
    }

    /// [`dirty_files`] names a nested repository edited inside, and never runs its filter.
    #[cfg(unix)]
    #[test]
    fn dirty_files_names_an_edited_nested_repository_without_running_its_filter() {
        let repo = Repo::new(&[("a.txt", "a\n")]);
        let nested = repo.dir.path().join("n");
        std::fs::create_dir(&nested).unwrap();
        let g = |at: &Path, args: &[&str]| {
            let out = repo.git.cmd(at).checkpoint_identity().args(args).run();
            out.unwrap();
        };
        g(&nested, &["init", "-q"]);
        std::fs::write(nested.join(".gitattributes"), "*.x filter=own\n").unwrap();
        std::fs::write(nested.join("v.x"), "v\n").unwrap();
        g(&nested, &["add", "-A"]);
        g(&nested, &["commit", "-q", "-m", "nested"]);
        g(repo.dir.path(), &["add", "n"]);
        g(repo.dir.path(), &["commit", "-q", "-m", "track n"]);
        assert!(super::dirty_files(&repo.git, repo.dir.path()).is_empty());

        let keep = tempfile::tempdir().unwrap();
        let (prog, ran) = marker_program(keep.path(), "clean", "cat");
        g(
            &nested,
            &["config", "filter.own.clean", &prog.to_string_lossy()],
        );
        // As long as before, so git has to read it, through the filter, to see the edit.
        std::fs::write(nested.join("v.x"), "e\n").unwrap();
        assert_eq!(
            super::dirty_files(&repo.git, repo.dir.path()),
            [("n".to_owned(), "deleted".to_owned())]
        );
        assert!(!ran.exists(), "the nested repository's filter ran");
        // Control: plain git inside it does run it.
        let plain = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&nested)
            .output();
        assert!(plain.unwrap().status.success());
        assert!(ran.exists());
    }

    /// A repository the agent made inside the checkout (a gitlink once added) is dirty-checked by
    /// a `git status` that git starts with git's own `-c` options dropped, so that repository's
    /// own `core.fsmonitor` program and clean filter run during `git diff`.
    #[cfg(unix)]
    #[test]
    fn review2_a_nested_repository_cannot_run_its_own_settings() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let keep = tempfile::tempdir().unwrap();
        let (fsm, ran) = marker_program(keep.path(), "fsmonitor", "exit 1");
        let (clean, _) = marker_program(keep.path(), "clean", "cat");
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let g = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@example.invalid"]);
        g(&["config", "user.name", "T"]);
        std::fs::write(sub.join("f.txt"), "x\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "s"]);
        g(&["config", "core.fsmonitor", &fsm.display().to_string()]);
        g(&["config", "filter.x.clean", &clean.display().to_string()]);
        std::fs::write(sub.join(".git/info/attributes"), "* filter=x\n").unwrap();
        // Same size, a later time: git must hash the file again to know it changed.
        std::fs::write(sub.join("f.txt"), "y\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(sub.join("f.txt"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        let _ = repo.verdict(&untouched("data"));
        assert!(
            !ran.exists(),
            "a nested repository's own settings ran during an n/a check"
        );
    }

    /// `core.worktree` in the checkout's settings points git at another folder: `git diff` then
    /// compares the base with a clean copy, not with the files the run wrote.
    #[test]
    fn review2_core_worktree_cannot_point_the_checks_at_a_clean_copy() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let clean = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(clean.path().join("src")).unwrap();
        std::fs::write(clean.path().join("src/a.js"), "module.exports = 1;\n").unwrap();
        repo.write("src/a.js", "db.save(sheet);\n");
        repo.git(&[
            "config",
            "core.worktree",
            &clean.path().display().to_string(),
        ]);
        let accepted = NaRepo::new(&repo.git, repo.dir.path(), "HEAD")
            .is_some_and(|r| na_refusal(&untouched("data"), Some(&r.change()), Some(&r)).is_none());
        assert!(
            !accepted,
            "the n/a was accepted for a run that wrote `db.save(...)`"
        );
    }

    /// Lazy fetching is off for every command, not only refused through the settings check.
    /// The settings check (`repo_guard::for_checks`, the one partial-clone detector) refuses
    /// this partial clone outright. Past every settings check (the reader built on the
    /// checkout's own, unguarded git), the read of the missing base blob still runs no
    /// `uploadpack`: `GuardedRead` itself sets `GIT_NO_LAZY_FETCH`. The same read with plain git
    /// does run it, so the fixture is one that fetches. The read past the settings check needs a
    /// git confirmed to honour the variable
    /// ([`tamma_git::repo_guard::lazy_fetch_guard_available`]); on any other that part prints
    /// SKIPPED, and the refusal and the control still run.
    #[cfg(unix)]
    #[test]
    fn a_missing_object_is_never_fetched_even_past_the_settings_check() {
        let repo = Repo::new(&[("docs/RULES.md", "Do not print logs from handlers.\n")]);
        let keep = tempfile::tempdir().unwrap();
        let (prog, ran) = marker_program(keep.path(), "uploadpack", "exit 1");
        let blob = String::from_utf8(
            repo.git
                .cmd(repo.dir.path())
                .args(["rev-parse", "HEAD:docs/RULES.md"])
                .run()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let blob = blob.trim().to_owned();
        for (k, v) in [
            ("extensions.partialClone", "origin".to_owned()),
            ("remote.origin.promisor", "true".to_owned()),
            (
                "remote.origin.url",
                format!("file://{}", repo.dir.path().display()),
            ),
            ("remote.origin.uploadpack", prog.display().to_string()),
        ] {
            repo.git(&["config", k, &v]);
        }
        std::fs::remove_file(repo.dir.path().join(format!(
            ".git/objects/{}/{}",
            &blob[..2],
            &blob[2..]
        )))
        .unwrap();
        assert!(NaRepo::new(&repo.git, repo.dir.path(), "HEAD").is_none());
        let refused =
            tamma_git::repo_guard::for_checks(&repo.git, repo.dir.path(), false).unwrap_err();
        assert!(
            tamma_git::repo_guard::refused_as_partial_clone(&refused),
            "{refused:?}"
        );
        if tamma_git::repo_guard::lazy_fetch_guard_available(&repo.git, repo.dir.path()) {
            let r = NaRepo {
                read: GuardedRead {
                    git: repo.git.clone(),
                    root: repo.dir.path(),
                    scratch: tempfile::tempdir().unwrap(),
                },
                root: repo.dir.path(),
                base: "HEAD",
            };
            assert_eq!(r.base_file("docs/RULES.md"), None);
            assert!(!ran.exists(), "a missing object was fetched");
        } else {
            eprintln!(
                "SKIPPED (the read past the settings check): cannot confirm that {} honours GIT_NO_LAZY_FETCH",
                repo.git.version()
            );
        }

        // Control: plain git does fetch it, through the checkout's own `uploadpack`.
        let plain = repo
            .git
            .cmd(repo.dir.path())
            .args(["cat-file", "blob", &blob])
            .run_allow_fail()
            .unwrap();
        assert!(!plain.success());
        assert!(
            ran.exists(),
            "plain git did not fetch: the fixture tests nothing"
        );
    }

    /// A checkout that is not a partial clone but is missing an object (here the base blob) is
    /// read through the real `NaRepo::new` path: the read fails closed and nothing is fetched.
    #[test]
    fn a_missing_object_outside_a_partial_clone_reads_as_absent() {
        let repo = Repo::new(&[("docs/RULES.md", "Do not print logs from handlers.\n")]);
        let blob = String::from_utf8(
            repo.git
                .cmd(repo.dir.path())
                .args(["rev-parse", "HEAD:docs/RULES.md"])
                .run()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let blob = blob.trim().to_owned();
        std::fs::remove_file(repo.dir.path().join(format!(
            ".git/objects/{}/{}",
            &blob[..2],
            &blob[2..]
        )))
        .unwrap();
        let r = NaRepo::new(&repo.git, repo.dir.path(), "HEAD").expect("not a partial clone");
        assert_eq!(r.base_file("docs/RULES.md"), None);
    }

    /// Code written inside a nested repository shows in the run's change only as a new commit
    /// id: the change is not readable, so the n/a is refused.
    #[test]
    fn a_changed_nested_repository_makes_the_change_unreadable() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let g = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@example.invalid"]);
        g(&["config", "user.name", "T"]);
        std::fs::write(sub.join("store.js"), "db.save(sheet);\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "s"]);
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// A nested repository the base already tracks is status-checked by `git diff` when its
    /// files change (that `git status` runs with its own settings): never for these reads.
    #[cfg(unix)]
    #[test]
    fn a_tracked_nested_repository_is_not_status_checked() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let keep = tempfile::tempdir().unwrap();
        let (clean, ran) = marker_program(keep.path(), "clean", "cat");
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let g = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@example.invalid"]);
        g(&["config", "user.name", "T"]);
        std::fs::write(sub.join("f.txt"), "x\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "s"]);
        repo.git(&["add", "vendor/sub"]);
        repo.git(&["commit", "-q", "-m", "track the nested repository"]);
        // The nested repository's own clean filter (our `-c` options switch off only the
        // drivers the checkout itself names), and a file git must hash again: same size, a
        // later time.
        g(&["config", "filter.x.clean", &clean.display().to_string()]);
        std::fs::write(sub.join(".git/info/attributes"), "* filter=x\n").unwrap();
        std::fs::write(sub.join("f.txt"), "y\n").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(sub.join("f.txt"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        // A new file, so `git add` has something to add.
        repo.write("src/new.js", "module.exports = 2;\n");
        let _ = repo.verdict(&untouched("data"));
        assert!(
            !ran.exists(),
            "a nested repository's own settings ran during an n/a check"
        );
    }

    /// Ignored files (build output, logs) are not part of the change and do not make it
    /// unreadable: a write next to them is still found.
    #[test]
    fn ignored_files_are_left_out_of_the_change() {
        let repo = Repo::new(&[
            (".gitignore", "*.log\n"),
            ("src/a.js", "module.exports = 1;\n"),
        ]);
        repo.write("debug.log", "db.save(sheet);\n");
        assert_eq!(repo.verdict(&untouched("data")), None);
        repo.write("src/a.js", "db.save(sheet);\n");
        refused(
            repo.verdict(&untouched("data")),
            "`src/a.js` changes a line with a write call.",
        );
    }

    /// The edges of the verb rules: each line writes, or each does not.
    #[test]
    fn write_verbs_at_their_edges() {
        found(&[
            ("src/a.go", "q.Exec(ctx, id)"),
            ("src/a.js", "await s3.putObject(params);"),
            ("src/a.js", "await User.createAsync(row);"),
            ("src/a.js", "await Item.bulkCreate(rows);"),
            ("src/a.js", "await fs.remove(dir);"),
            ("src/a.js", "await redis.hset(key, field, value);"),
        ]);
        not_found(&[
            ("src/a.js", "app.post('/sheets', saveHandler);"),
            ("src/a.js", "this.cache.delete(key);"),
            ("src/a.js", "button.onclick = form.save"),
            (
                "src/a.js",
                "el.addEventListener('touchend', (e) => touchEnd(e));",
            ),
            ("src/A.java", "list.removeAll(items);"),
        ]);
    }

    /// A nested repository the base already tracks: a write left uncommitted inside it is
    /// never read, so the change is not readable.
    #[test]
    fn a_tracked_nested_repository_makes_the_change_unreadable() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let sub = repo.dir.path().join("vendor/sub");
        std::fs::create_dir_all(&sub).unwrap();
        let g = |args: &[&str]| {
            repo.git.cmd(&sub).args(args).run().unwrap();
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@example.invalid"]);
        g(&["config", "user.name", "T"]);
        std::fs::write(sub.join("store.js"), "module.exports = {};\n").unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "s"]);
        repo.git(&["add", "vendor/sub"]);
        repo.git(&["commit", "-q", "-m", "track the nested repository"]);
        std::fs::write(sub.join("store.js"), "db.save(sheet);\n").unwrap();
        refused(
            repo.verdict(&untouched("data")),
            "Tamma could not read the whole change from git",
        );
    }

    /// `create` on any receiver but a builtin type, and `update`/`delete`/`insert` on a
    /// repository or service; a test in a string is not a comparison.
    #[test]
    fn creates_repositories_and_quoted_brackets() {
        found(&[
            ("src/a.js", "const u = await users.create(row);"),
            ("src/a.js", "await userRepository.delete(id);"),
            ("src/a.ts", "await orderService.update(order);"),
            ("scripts/a.sh", "echo \"[[\" > out \"]]\""),
        ]);
        not_found(&[
            ("src/a.js", "const o = create(defaults);"),
            ("scripts/a.sh", "while [[ \"$a\" > \"$b\" ]]; do"),
            ("scripts/a.sh", "[[ -n \"$x\" ]] && (( n > 3 ))"),
        ]);
    }

    fn found(cases: &[(&str, &str)]) {
        let missed: Vec<String> = cases
            .iter()
            .filter(|(path, line)| write_or_fail_shape(path, line).is_none())
            .map(|(path, line)| format!("{path}: {line}"))
            .collect();
        assert!(missed.is_empty(), "writes not found: {missed:#?}");
    }

    fn not_found(cases: &[(&str, &str)]) {
        let flagged: Vec<String> = cases
            .iter()
            .filter_map(|(path, line)| {
                write_or_fail_shape(path, line).map(|s| format!("{path}: {line} => {s}"))
            })
            .collect();
        assert!(flagged.is_empty(), "read-only code flagged: {flagged:#?}");
    }

    /// Go and C# name their calls with capitals (`db.Exec`, `f.Write`, `File.WriteAllText`);
    /// every write pattern is lower case.
    #[test]
    fn review2_go_and_csharp_writes_are_found() {
        found(&[
            ("src/a.go", "res := db.ExecContext(ctx, q, id)"),
            ("src/a.go", "db.Exec(q, id)"),
            ("src/a.go", "ioutil.WriteFile(path, data, 0o644)"),
            ("src/a.go", "f.Write(buf)"),
            ("src/a.go", "tx.Commit()"),
            ("src/a.go", "db.Create(&user)"),
            ("src/a.go", "db.Save(&user)"),
            ("src/A.cs", "File.WriteAllText(path, text);"),
            ("src/A.cs", "await ctx.SaveChangesAsync();"),
            ("src/A.cs", "File.Delete(path);"),
        ]);
    }

    /// The commonest ORM writes after `create`: Prisma `update` and `delete`, Mongoose
    /// `findByIdAnd…`, Sequelize `destroy`.
    #[test]
    fn review2_orm_updates_and_deletes_are_writes() {
        found(&[
            (
                "src/a.js",
                "await prisma.user.update({ where: { id }, data });",
            ),
            ("src/a.js", "await prisma.user.delete({ where: { id } });"),
            ("src/a.js", "await Model.findByIdAndUpdate(id, patch);"),
            ("src/a.js", "await Model.findByIdAndDelete(id);"),
            ("src/a.js", "await user.destroy();"),
        ]);
    }

    /// Node's `fs.rm` and `fs.cp` (and the sync forms) write; only `rmSync` is listed.
    #[test]
    fn review2_node_fs_rm_and_cp_are_writes() {
        found(&[
            ("src/a.js", "await fs.rm(dir, { recursive: true });"),
            ("src/a.js", "await fsp.cp(from, to, { recursive: true });"),
            ("src/a.js", "fs.cpSync(from, to);"),
            ("src/a.js", "const d = await fs.mkdtemp(prefix);"),
        ]);
    }

    /// SQL in lower case, passed to a receiver the list does not name.
    #[test]
    fn review2_lower_case_sql_is_a_write() {
        found(&[
            (
                "src/a.js",
                "await sequelize.query(\"delete from sessions where expired < now()\");",
            ),
            (
                "src/a.js",
                "await sql`insert into logs (msg) values (${m})`;",
            ),
            (
                "src/a.ts",
                "await manager.query('update users set active = false');",
            ),
        ]);
    }

    /// A shell script's own file commands: only `>` and `tee` are looked for.
    #[test]
    fn review2_shell_file_commands_are_writes() {
        found(&[
            ("scripts/a.sh", "rm -rf \"$dir\""),
            ("scripts/a.sh", "cp \"$a\" \"$b\""),
            ("scripts/a.sh", "mv \"$a\" \"$b\""),
            ("scripts/a.sh", "mkdir -p \"$out\""),
            ("scripts/a.sh", "touch \"$stamp\""),
            ("scripts/a.sh", "sed -i 's/a/b/' \"$f\""),
        ]);
    }

    /// Rails and plain Ruby call writes without parentheses.
    #[test]
    fn review2_ruby_writes_without_parentheses_are_found() {
        found(&[
            ("app/a.rb", "user.save"),
            ("app/a.rb", "user.destroy"),
            ("app/a.rb", "File.write path, text"),
            ("app/a.rb", "FileUtils.rm_rf dir"),
        ]);
    }

    /// In-memory calls that the table flags: `list.append(x)`, `appendChild`, `StringBuilder
    /// .append`, `Map.put`, and Rust's read-only `fs::` calls and `use std::fs;`.
    #[test]
    fn review2_in_memory_calls_and_fs_reads_are_not_writes() {
        not_found(&[
            ("src/a.py", "rows.append(row)"),
            ("src/a.js", "parent.appendChild(node);"),
            ("src/A.java", "sb.append(name);"),
            ("src/A.java", "cache.put(key, value);"),
            ("src/a.rs", "use std::fs;"),
            (
                "src/a.rs",
                "let text = fs::read_to_string(path).unwrap_or_default();",
            ),
            ("src/a.rs", "let meta = fs::metadata(path);"),
        ]);
    }

    /// `(( n > 3 ))` and `[[ $a > $b ]]` compare; they do not redirect.
    #[test]
    fn review2_a_shell_comparison_is_not_a_redirect() {
        not_found(&[
            ("scripts/a.sh", "if (( n > 3 )); then"),
            ("scripts/a.sh", "if [[ \"$a\" > \"$b\" ]]; then"),
        ]);
    }

    // ---- Review round 3 (PR 575 @ f1f13c17): each test reproduces one finding. ----

    /// `git add -N` writes the index, and git then runs the checkout's `post-index-change` hook:
    /// a program the checkout names, started by an n/a read.
    #[cfg(unix)]
    #[test]
    fn review3_adding_new_files_to_the_index_runs_no_hook() {
        use std::os::unix::fs::PermissionsExt;
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let keep = tempfile::tempdir().unwrap();
        let ran = keep.path().join("ran");
        let hook = repo.dir.path().join(".git/hooks/post-index-change");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho post-index-change >> '{}'\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        repo.write("src/new.js", "module.exports = 2;\n");
        let _ = repo.verdict(&untouched("data"));
        assert!(
            !ran.exists(),
            "the checkout's own `post-index-change` hook ran during an n/a check"
        );
    }

    /// `for_checks` switches a filter off with `-c filter.<name>.clean=`; git cuts a `-c` option
    /// at its first `=`, so a driver whose name holds one (`[filter "a=b"]`) stays on.
    #[cfg(unix)]
    #[test]
    fn review3_a_filter_driver_with_an_equals_sign_in_its_name_is_switched_off() {
        let repo = Repo::new(&[("notes.txt", "one\n")]);
        let keep = tempfile::tempdir().unwrap();
        let (clean, ran) = marker_program(keep.path(), "clean", "cat");
        let cfg = repo.dir.path().join(".git/config");
        let mut text = std::fs::read_to_string(&cfg).unwrap();
        text.push_str(&format!(
            "[filter \"a=b\"]\n\tclean = {}\n",
            clean.display()
        ));
        std::fs::write(&cfg, text).unwrap();
        std::fs::write(
            repo.dir.path().join(".git/info/attributes"),
            "* filter=a=b\n",
        )
        .unwrap();
        repo.write("notes.txt", "two, and longer\n");
        let _ = repo.verdict(&untouched("data"));
        assert!(
            !ran.exists(),
            "a filter driver named `a=b` ran during an n/a check"
        );
    }

    /// `core.trustctime=false` and `core.checkStat=minimal` (settings the checkout may hold)
    /// make git trust an index entry whose size and mtime match, so a file rewritten to the same
    /// length with its old mtime reads as unchanged: `git diff <base>` shows nothing.
    #[test]
    fn review3_a_stat_cache_cannot_hide_a_rewritten_file() {
        let repo = Repo::new(&[("src/a.js", "module.exports = 1;\n")]);
        let path = repo.dir.path().join("src/a.js");
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let set_mtime = |t| {
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        set_mtime(old);
        repo.git(&["update-index", "--really-refresh"]);
        repo.git(&["config", "core.trustctime", "false"]);
        repo.git(&["config", "core.checkstat", "minimal"]);
        // Same 20 bytes, the old mtime.
        std::fs::write(&path, format!("{:<19}\n", "db.save(sheet);")).unwrap();
        set_mtime(old);
        assert!(
            repo.verdict(&untouched("data")).is_some(),
            "the n/a was accepted for a run that rewrote `src/a.js` to `db.save(sheet);`"
        );
    }

    /// A call on the result of another call (`knex('t').insert(row)`) has no receiver the
    /// verb rules can read.
    #[test]
    fn review3_a_write_called_on_the_result_of_a_call_is_found() {
        found(&[
            ("src/a.js", "await knex('t').insert(row);"),
            ("src/a.js", "await knex('t').where({ id }).update(row);"),
            ("src/a.js", "await knex('t').where({ id }).del();"),
            ("src/a.ts", "await supabase.from('t').insert(row);"),
            (
                "src/a.ts",
                "await supabase.from('t').update(row).eq('id', id);",
            ),
            (
                "src/a.ts",
                "await supabase.from('t').delete().eq('id', id);",
            ),
            ("src/a.py", "User.objects.filter(id=1).update(name=n)"),
            ("src/a.py", "Model.objects.filter(id=1).delete()"),
            ("src/a.go", "db.Where(\"id = ?\", 1).Delete(&User{})"),
            ("app/a.rb", "Session.where(expired: true).delete_all"),
        ]);
    }

    /// `post`, `put` and `patch` are HTTP writes; `delete` is not, and a request's method named
    /// in an options object, a string or a capitalised Go or C# name is not read.
    #[test]
    fn review3_http_deletes_and_posts_named_by_method_are_found() {
        found(&[
            ("src/a.js", "await axios.delete(`/users/${id}`);"),
            ("src/a.py", "requests.delete(url, timeout=5)"),
            ("src/a.py", "httpx.delete(url)"),
            ("src/a.js", "await fetch(url, { method: 'POST', body });"),
            ("src/a.js", "await fetch(url, { method: 'PUT', body });"),
            ("src/a.js", "await axios({ method: 'post', url, data });"),
            ("src/a.py", "requests.request('POST', url, json=body)"),
            ("src/a.go", "http.Post(url, \"application/json\", body)"),
            ("src/A.cs", "await client.PostAsync(url, content);"),
            ("src/A.cs", "await client.PutAsJsonAsync(url, body);"),
        ]);
    }

    /// Rails' bang methods with arguments (`create!(`), and an instance's `update` and
    /// `delete()`, are the commonest model writes.
    #[test]
    fn review3_model_instance_writes_are_found() {
        found(&[
            ("app/models/a.rb", "User.create!(name: name)"),
            ("app/models/a.rb", "user.update(name: name)"),
            ("app/models/a.rb", "@user.update!(name: name)"),
            ("src/a.py", "obj.delete()"),
            ("src/a.py", "queryset.delete()"),
            ("src/a.py", "session.add(obj)"),
            ("src/a.py", "session.add_all(objs)"),
            ("src/a.py", "session.flush()"),
            ("src/A.java", "em.merge(entity);"),
            ("src/A.java", "em.flush();"),
        ]);
    }

    /// The `data` item names migrations and data-shape changes; a schema change is not a write
    /// to the gate.
    #[test]
    fn review3_a_schema_change_is_a_write() {
        found(&[
            (
                "db/migrations/0002_add_email.sql",
                "ALTER TABLE users ADD COLUMN email text;",
            ),
            (
                "db/migrations/0003_sessions.sql",
                "CREATE TABLE sessions (id integer PRIMARY KEY);",
            ),
            ("db/migrations/0004_drop.sql", "DROP TABLE sessions;"),
            ("db/migrations/0005_trim.sql", "TRUNCATE sessions;"),
            (
                "migrations/versions/0006_add_email.py",
                "op.add_column('users', sa.Column('email', sa.String()))",
            ),
            (
                "migrations/versions/0007_users.py",
                "op.create_table('users', sa.Column('id', sa.Integer()))",
            ),
            (
                "db/migrate/0008_add_email.rb",
                "add_column :users, :email, :string",
            ),
            ("db/migrate/0009_users.rb", "create_table :users do |t|"),
            (
                "migrations/0010_users.js",
                "await knex.schema.createTable('users', (t) => {",
            ),
        ]);
    }

    /// Key-value and document stores: `setex` and `hset` are listed, `set`, `del` and the
    /// modular Firestore calls are not.
    #[test]
    fn review3_key_value_and_document_store_writes_are_found() {
        found(&[
            ("src/a.js", "await redis.set(key, value);"),
            ("src/a.js", "await redis.del(key);"),
            ("src/a.js", "await redis.incr(key);"),
            ("src/a.js", "await redis.expire(key, 60);"),
            ("src/a.ts", "await setDoc(doc(db, 'users', id), data);"),
            ("src/a.ts", "await addDoc(collection(db, 'users'), data);"),
            ("src/a.ts", "await updateDoc(ref, data);"),
            ("src/a.ts", "await deleteDoc(ref);"),
        ]);
    }

    /// File calls of the JVM and .NET: `File.WriteAllText` is found, its neighbours are not.
    #[test]
    fn review3_jvm_and_dotnet_file_calls_are_writes() {
        found(&[
            ("src/A.java", "Files.copy(from, to);"),
            ("src/A.java", "Files.move(from, to);"),
            ("src/A.java", "Files.createFile(path);"),
            ("src/A.java", "Files.createDirectories(dir);"),
            ("src/A.java", "Files.deleteIfExists(path);"),
            ("src/A.java", "var out = new FileWriter(path);"),
            ("src/A.java", "var out = new FileOutputStream(path);"),
            ("src/A.java", "file.mkdirs();"),
            ("src/A.cs", "File.AppendAllText(path, line);"),
            ("src/A.cs", "File.Copy(from, to);"),
            ("src/A.cs", "File.Move(from, to);"),
            ("src/A.cs", "Directory.CreateDirectory(dir);"),
            ("src/a.kt", "file.appendText(line)"),
        ]);
    }

    /// C's stdio, PHP's file functions and Rust's `OpenOptions` append.
    #[test]
    fn review3_c_php_and_rust_file_writes_are_found() {
        found(&[
            ("src/a.c", "FILE *f = fopen(path, \"w\");"),
            ("src/a.c", "fwrite(buf, 1, n, f);"),
            ("src/a.c", "fputs(line, f);"),
            ("src/a.c", "fprintf(f, \"%d\\n\", n);"),
            ("src/a.php", "file_put_contents($path, $data);"),
            ("src/a.php", "fwrite($handle, $data);"),
            (
                "src/a.rs",
                "let f = OpenOptions::new().create(true).append(true).open(path);",
            ),
        ]);
    }

    /// Redirect forms and file commands the shell patterns do not read.
    #[test]
    fn review3_more_shell_redirects_and_file_commands_are_writes() {
        found(&[
            ("scripts/a.sh", "echo \"$x\" >| \"$out\""),
            ("scripts/a.sh", "make &> build.log"),
            ("scripts/a.sh", "make &>> build.log"),
            ("scripts/a.sh", "make >& build.log"),
            ("scripts/a.sh", "echo x > /dev/shm/out"),
            ("scripts/a.sh", "dd if=/dev/zero of=\"$img\" bs=1M count=1"),
            ("scripts/a.sh", "sed -e 's/a/b/' -i \"$f\""),
            ("scripts/a.sh", "gsed -i 's/a/b/' \"$f\""),
            ("scripts/a.sh", "find \"$dir\" -type f -delete"),
            ("scripts/a.sh", "ls \"$dir\" | xargs rm"),
            ("scripts/a.sh", "trap 'rm -rf \"$tmp\"' EXIT"),
            ("scripts/a.sh", "rsync -a \"$src/\" \"$dst/\""),
            ("scripts/a.sh", "curl -X POST \"$url\""),
        ]);
    }

    /// `(( ))` and `[[ ]]` are read as a comparison at "command position" only after a
    /// fixed list of words; after `$(`, `{`, `else` and a `case` pattern's `)` they are not,
    /// and `$(( ))` arithmetic is not either.
    #[test]
    fn review3_a_comparison_after_a_substitution_brace_or_else_is_not_a_redirect() {
        not_found(&[
            ("scripts/a.sh", "x=$( [[ \"$a\" > \"$b\" ]] && echo y )"),
            ("scripts/a.sh", "bigger() { [[ \"$1\" > \"$2\" ]]; }"),
            ("scripts/a.sh", "else [[ \"$a\" > \"$b\" ]] && x=1"),
            ("scripts/a.sh", "case $x in a) (( n > m )) ;; esac"),
            (
                "scripts/a.sh",
                "case $x in a) [[ \"$a\" > \"$b\" ]] ;; esac",
            ),
            ("scripts/a.sh", "x=$(( a > b ? a : b ))"),
            ("scripts/a.sh", "echo $((n>3))"),
        ]);
    }

    /// A `>` inside quotes, escaped, or in an awk program is not a redirect.
    #[test]
    fn review3_a_quoted_or_escaped_greater_than_is_not_a_redirect() {
        not_found(&[
            ("scripts/a.sh", "echo \"usage: a > b\""),
            ("scripts/a.sh", "[ \"$a\" \\> \"$b\" ]"),
            ("scripts/a.sh", "awk '$3 > 100 { print $1 }' \"$f\""),
            ("scripts/a.sh", "echo 'usage: a > b'"),
        ]);
    }

    /// `replaceAll` is string work, and `Write` on a `bytes.Buffer` or `strings.Builder` is
    /// memory: the same kind of in-memory call the PR lists as not caught (`sb.append`).
    #[test]
    fn review3_string_replace_all_and_buffer_writes_are_not_data_writes() {
        not_found(&[
            ("src/a.js", "const slug = title.replaceAll(' ', '-');"),
            (
                "src/A.java",
                "String slug = title.replaceAll(\" \", \"-\");",
            ),
            ("src/a.go", "buf.Write(chunk)"),
            ("src/a.go", "sb.WriteString(name)"),
        ]);
    }

    /// Only `app`, `router`, `server` and `route` are exempt as a route's receiver.
    #[test]
    fn review3_a_route_defined_on_any_router_is_not_a_write() {
        not_found(&[
            ("src/a.js", "userRouter.post('/', createUser);"),
            ("src/a.js", "fastify.post('/users', handler);"),
            ("src/a.js", "adminRouter.patch('/:id', updateUser);"),
        ]);
    }

    /// Rows of `write_shapes.tsv` that no test reads (deleting each leaves every test green):
    /// Python's `raise`, `try:` and `except`, and Rust's `Err(`. These pass on f1f13c17; they
    /// fail when the row is deleted.
    #[test]
    fn review3_python_failure_paths_and_rust_err_are_found() {
        found(&[
            ("src/a.py", "raise ValueError(message)"),
            ("src/a.py", "    try:"),
            ("src/a.py", "except KeyError:"),
            ("src/a.rs", "return Err(Error::Missing);"),
        ]);
    }

    /// Entries that no test reads: a database call named for what it writes
    /// (`db.insertUser(`), the one-segment receivers `manager`, `orm`, `table` and `objects` (`dao` only for `put`; its `update`/`delete` are found by the name suffix) and
    /// `objects`, and the HTTP clients `superagent`, `https` and `request`. These pass on
    /// f1f13c17; each fails when its entry is deleted.
    #[test]
    fn review3_listed_receivers_and_named_database_calls_are_found() {
        found(&[
            ("src/a.js", "await db.insertUser(user);"),
            ("src/a.js", "await db.updateUser(user);"),
            ("src/a.js", "await db.deleteUser(id);"),
            ("src/a.js", "await db.createUser(user);"),
            ("src/a.java", "manager.update(entity);"),
            ("src/a.java", "orm.delete(entity);"),
            ("src/a.js", "table.insert(row);"),
            ("src/a.java", "dao.put(item);"),
            ("src/a.py", "objects.update(name=n)"),
            ("src/a.js", "superagent.put(url, body);"),
            ("src/a.js", "https.put(options, body);"),
            ("src/a.js", "request.put(url, body);"),
        ]);
    }

    /// The edges of this round's rules: each line writes, or each does not.
    #[test]
    fn review3_fix_edges() {
        found(&[
            ("scripts/a.sh", "curl -X PUT \"$url\""),
            ("scripts/a.sh", "curl -X PATCH \"$url\""),
            ("scripts/a.sh", "curl -X DELETE \"$url\""),
            (
                "db/migrations/1.sql",
                "alter table users add column email text;",
            ),
            ("db/migrations/2.sql", "create table sessions (id integer);"),
            ("db/migrations/3.sql", "drop table sessions;"),
            ("db/migrations/4.sql", "truncate sessions;"),
            ("db/migrate/5.rb", "drop_table :users"),
            ("db/migrate/6.rb", "rename_column :users, :a, :b"),
            ("db/migrate/7.rb", "remove_column :users, :email"),
            ("db/migrate/8.rb", "change_column :users, :email, :text"),
            ("db/migrate/9.rb", "add_index :users, :email"),
            ("src/a.js", "await fetch(url, { method: 'PATCH', body });"),
            ("src/a.js", "await fetch(url, { method: 'DELETE' });"),
            ("src/a.py", "requests.request('PUT', url, json=body)"),
            ("src/a.js", "await redis.decr(key);"),
            (
                "src/a.rs",
                "let f = OpenOptions::new().write(true).open(path);",
            ),
            ("src/a.js", "await axios.post('/api/users', body);"),
            ("src/a.js", "await queue.post('jobs', job);"),
            ("app/models/a.rb", "@user.update!(attrs)"),
            ("src/a.js", "await users.replaceOne({ id }, doc);"),
        ]);
        not_found(&[
            ("scripts/a.sh", "echo \"$msg\" >/dev/stderr"),
            ("scripts/a.sh", "echo \"$msg\" >/dev/stdout"),
            ("scripts/a.sh", "echo \"a \\\" > b\""),
            ("src/a.js", "const v = await redis.get(key);"),
            ("src/a.c", "fprintf(stderr, \"%s\\n\", msg);"),
            ("src/a.c", "fputs(msg, stdout);"),
            ("src/a.go", "outBuffer.Write(chunk)"),
            ("src/a.go", "nameBuilder.WriteString(name)"),
            ("src/a.js", "const s = fs.createReadStream(path);"),
            (
                "src/a.js",
                "const h = crypto.createHash('sha256').update(data).digest('hex');",
            ),
            ("src/a.js", "chart.update();"),
            ("src/a.ts", "  update(name: string): void {"),
            ("src/a.js", "window.postMessage(data, '*');"),
        ]);
    }

    #[test]
    fn declared_tests_parses_multiline_concatenated_and_const_js_titles() {
        let js = r#"
const LONG_TITLE =
  'We split a $0.05 tip by shares 1:1:1 and each of us was charged 2 cents, ' +
  'so the balances no longer add up to zero.';

test(
  'ac1_multiline_concat ' +
    'title wrapped for lint',
  () => {},
);

t.test(LONG_TITLE, () => {});
it("plain title", () => {});
test(`case ${currency}`, () => {});
test('dynamic ' + suffix, () => {});
"#;
        let d = declared_tests(js);
        assert!(
            d.names
                .contains("We split a $0.05 tip by shares 1:1:1 and each of us was charged 2 cents, so the balances no longer add up to zero."),
            "{d:?}"
        );
        assert!(
            d.names
                .contains("ac1_multiline_concat title wrapped for lint"),
            "{d:?}"
        );
        assert!(d.names.contains("plain title"), "{d:?}");
        assert!(d.templates.contains("case ${currency}"), "{d:?}");
        assert!(!d.names.contains("dynamic"), "{d:?}");
    }

    #[test]
    fn worktree_code_fingerprint_tracks_content_untracked_files_and_exec_bit() {
        let tmp = tempfile::tempdir().unwrap();
        let git = tamma_git::Git::system().unwrap();
        let run_git = |args: &[&str]| {
            let out = git.cmd(tmp.path()).args(args).run().unwrap();
            assert_eq!(out.code, Some(0), "git {args:?}: {:?}", out.stderr);
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        std::fs::write(tmp.path().join("run.sh"), "#!/bin/sh\necho v1\n").unwrap();
        run_git(&["add", "run.sh"]);
        run_git(&["commit", "-q", "-m", "init"]);

        let fp_clean = worktree_code_fingerprint(&git, tmp.path()).expect("clean fp");
        std::fs::write(tmp.path().join("run.sh"), "#!/bin/sh\necho v2\n").unwrap();
        let fp_mod = worktree_code_fingerprint(&git, tmp.path()).expect("modified fp");
        assert_ne!(fp_clean, fp_mod);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = tmp.path().join("run.sh");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let fp_exec = worktree_code_fingerprint(&git, tmp.path()).expect("exec fp");
            assert_ne!(
                fp_mod, fp_exec,
                "changing executable bit on an already-modified script must change fingerprint"
            );
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
            let fp_no_exec = worktree_code_fingerprint(&git, tmp.path()).expect("no-exec fp");
            assert_eq!(fp_no_exec, fp_mod);
        }

        std::fs::write(tmp.path().join("extra.txt"), "hello\n").unwrap();
        let fp_untracked = worktree_code_fingerprint(&git, tmp.path()).expect("untracked fp");
        assert_ne!(fp_mod, fp_untracked);
    }
}

#[cfg(test)]
#[path = "trusted_gridcalc_v0148_tests.rs"]
mod gridcalc_v0148_tests;

#[cfg(test)]
#[path = "trusted_roombook_v0148_tests.rs"]
mod roombook_v0148_tests;
