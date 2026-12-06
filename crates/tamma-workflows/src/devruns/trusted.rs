//! The values the coding and debug flows trust, computed by Desktop from the real test run and
//! the files on disk, never taken from the model's reply: the test counts, whether the tests
//! and the linter pass, which files red wrote and their hash, and the signs that a fix masks
//! the symptom.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::store::RunCounts;
use crate::ports::CommandOutcome;
use crate::requirements::stages::sha256_hex;

/// Reads a test runner's summary. Knows cargo/libtest, jest, vitest, pytest, mocha, dotnet
/// test, JUnit-style, go test and `node --test` (spec and TAP) summaries; `total`/`failed`
/// stay `None` when none matches. Node's summary is read last, so it never outranks another
/// runner's.
pub fn parse_counts(outcome: &CommandOutcome) -> RunCounts {
    let text = outcome.full_text();
    let mut counts = RunCounts {
        passed: outcome.passed(),
        total: None,
        failed: None,
        compile_error: compile_error(text),
        missing_code: missing_code(text),
    };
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

/// Every test a run names, passing or failing, for the runners that print each test they ran
/// (`node --test`, `cargo test`). Empty for the others.
pub fn ran_tests(outcome: &CommandOutcome) -> BTreeSet<String> {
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

/// The leaf tests a `node --test` run names.
struct NodeResults {
    failing: BTreeSet<String>,
    ran: BTreeSet<String>,
}

/// The leaf tests `node --test` reports, read above its summary block, with the failing ones
/// supplemented by Node's `ℹ failing tests:` / `✖ failing tests:` recap section (excluding
/// known suite names) so truncated middle output never drops failing leaf names.
fn node_results(text: &str, summary: &NodeSummary) -> NodeResults {
    let all_lines: Vec<&str> = text.lines().collect();
    let lines = &all_lines[..summary.start.min(all_lines.len())];
    // (indent, failed, name) of each result line.
    let mut results: Vec<(usize, bool, String)> = Vec::new();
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
    }
}

/// Whether the output shows the tests did not build.
pub fn compile_error(text: &str) -> bool {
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
    SIGNS.iter().any(|s| text.contains(s))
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
    let broken_syntax = text.lines().any(|l| {
        (l.contains("SyntaxError") && !l.contains("does not provide an export named"))
            || l.contains("IndentationError")
            || l.contains("error: expected")
            || l.contains("error TS1005")
            || l.contains("syntax error")
    });
    !broken_syntax && MISSING_CODE_MARKERS.iter().any(|s| text.contains(s))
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

/// The failing tests a run names (cargo/libtest, go, pytest, jest, vitest, node, dotnet).
/// Empty when it names none; compare the size with the run's failed count to know the list
/// is complete.
pub fn failing_tests(outcome: &CommandOutcome) -> BTreeSet<String> {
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

/// The tests the added lines declare (see [`Declared`]).
pub fn declared_tests(added: &str) -> Declared {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r#"(?x)
            \b(?:fn|def|func|void|fun)\s+([A-Za-z_][A-Za-z0-9_]*)
            | \b(?:test|it)(?:\.(?:only|concurrent|failing))?\s*\(\s*(?:'([^'\n]*)'|"([^"\n]*)"|`([^`\n]*)`)
            "#,
        )
        .ok()
    });
    let mut declared = Declared::default();
    let Some(re) = re else {
        return declared;
    };
    for c in re.captures_iter(added) {
        // Only a backtick title is a template literal; in quotes `${x}` is plain text.
        if let Some(t) = c
            .get(4)
            .map(|m| m.as_str().trim())
            .filter(|t| t.contains("${"))
        {
            declared.templates.insert(t.to_owned());
        } else if let Some(n) = (1..=4)
            .find_map(|i| c.get(i))
            .map(|m| m.as_str().trim())
            .filter(|n| !n.is_empty())
        {
            declared.names.insert(n.to_owned());
        }
    }
    declared
}

/// The name a failing test has in its file: after the last `::`, ` › ` or ` > `.
fn leaf_of(name: &str) -> &str {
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
}

impl RedCounts {
    pub fn tests_written(&self) -> Option<u32> {
        match self {
            RedCounts::Unread => None,
            RedCounts::Counted { written, .. } | RedCounts::Refused { written, .. } => {
                Some(*written)
            }
        }
    }

    pub fn tests_failed(&self) -> Option<u32> {
        match self {
            RedCounts::Unread => None,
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
            RedCounts::Unread | RedCounts::Refused { .. } => "test_error",
        }
    }

    /// The reason as a label (for logs and tests).
    pub fn reason(&self) -> &'static str {
        match self {
            RedCounts::Unread => "test_error",
            RedCounts::Counted { .. } => self.receipt_reason(),
            RedCounts::Refused { reason, .. } => match reason {
                Refusal::OldTestBroke { .. } => "old_test_broke",
                Refusal::OldTestMissing => "old_test_missing",
                Refusal::Unnamed => "unnamed",
            },
        }
    }

    /// The newly failing tests red did not declare (for an old test it broke).
    #[cfg(test)]
    pub fn undeclared(&self) -> &[String] {
        match self {
            RedCounts::Refused {
                reason: Refusal::OldTestBroke { undeclared },
                ..
            } => undeclared,
            RedCounts::Unread
            | RedCounts::Counted { .. }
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
    /// Red changed test files only (production code is as it was).
    pub only_tests_changed: bool,
    /// The failed build names a file red changed.
    pub output_names_red_file: bool,
}

/// How many tests a note names before it says how many more there are.
const NAMED_IN_NOTE: usize = 10;
/// How many characters of one test name a note keeps.
const NAME_CHARS_IN_NOTE: usize = 120;

/// A test name as a note shows it: one line, no backticks, at most [`NAME_CHARS_IN_NOTE`]
/// characters. A note carries test names only, never the output around them.
fn note_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() || c == '`' { ' ' } else { c })
        .collect();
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
            format!("These failing tests are not titles the new tests declare, so Tamma counts them as tests that were there before red and now fail: {}. Red adds failing tests only: leave the existing tests and the code as they were. If one of these is a new test, declare it with a title that gives exactly this name.", name_list(names))
        }
        Refusal::OldTestMissing => "Fewer of the existing tests ran after red than before. Red adds tests only: do not remove, rename or skip existing ones.".into(),
        Refusal::Unnamed => "Tamma could not name every failing test from the test run, so it cannot tell new tests from old ones. Keep each new test a plain named test case (no nested subtests).".into(),
    })
}

/// The note for red's next attempt, naming the tests Tamma's own runs name: for a refusal,
/// [`refusal_note`], with the existing tests that no longer ran when fewer did; for new tests
/// that already pass, each passing test red's run names, as a new test that passes without the
/// change or an old test. `after_ran` is [`ran_tests`] of the run after red. Nothing is run
/// again, and a runner that does not print the tests it ran leaves only the counts.
pub fn red_note(rc: &RedCounts, inp: &RedInput, after_ran: &BTreeSet<String>) -> Option<String> {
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
            let passing: Vec<&String> = after_ran
                .iter()
                .filter(|n| !inp.after_failing.contains(*n))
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
        RedCounts::Unread | RedCounts::Counted { .. } => None,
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
        RedCounts::Unread => RedRefusal::TestError,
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
        // A template may fit an old test's name: one that ran before red is never red's.
        let ran_before = |n: &str| inp.baseline_ran.is_some_and(|r| r.contains(n));
        let undeclared: Vec<String> = new
            .iter()
            .filter(|n| !(declared.exact(n) || (declared.template(n) && !ran_before(n))))
            .map(|n| (*n).clone())
            .collect();
        if !undeclared.is_empty() {
            return refuse(Refusal::OldTestBroke { undeclared });
        }
        let ours = u32::try_from(new.len()).unwrap_or(u32::MAX);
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
/// files included, paths relative to the worktree). A deleted file hashes as `deleted`.
pub fn dirty_files(git: &tamma_git::Git, root: &Path) -> Vec<(String, String)> {
    let Ok(out) = git
        .cmd(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ])
        .run()
    else {
        return Vec::new();
    };
    let mut files = BTreeMap::new();
    for entry in out.stdout.split(|b| *b == 0).filter(|e| e.len() > 3) {
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        let hash = match std::fs::read(root.join(&path)) {
            Ok(bytes) => sha256_hex(&bytes),
            Err(_) => "deleted".to_owned(),
        };
        files.insert(path, hash);
    }
    files.into_iter().collect()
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

/// The red tests' hash: the files sorted by path, each one's path then its content (a missing
/// file hashes as its path alone), each part ended by a NUL byte.
pub fn red_tests_sha256(root: &Path, files: &[String]) -> String {
    let mut sorted: Vec<&String> = files.iter().collect();
    sorted.sort();
    sorted.dedup();
    let mut buf = Vec::new();
    for path in sorted {
        buf.extend_from_slice(path.as_bytes());
        buf.push(0);
        if let Ok(bytes) = std::fs::read(root.join(path)) {
            buf.extend_from_slice(&bytes);
        }
        buf.push(0);
    }
    sha256_hex(&buf)
}

/// The worktree's full diff against `base` (tracked and new files).
pub fn diff_against(git: &tamma_git::Git, root: &Path, base: &str) -> String {
    // New files show in the diff once they are known to the index (intent to add only).
    let _ = git
        .cmd(root)
        .args(["add", "-N", "--", "."])
        .run_allow_fail();
    git.cmd(root)
        .args(["diff", "--no-color", "--no-ext-diff", base, "--"])
        .run()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The largest repository file Tamma reads to check an `n/a` reason.
const MAX_NA_FILE_BYTES: u64 = 1_000_000;
/// How long a quoted repository rule may be, in characters.
const NA_QUOTE_CHARS: std::ops::RangeInclusive<usize> = 4..=300;

/// A file of the repository at `rel` (a relative path that stays inside `root`, symbolic
/// links included), as text, when it is a file Tamma may read to check a reason.
fn repo_text(root: &Path, rel: &str) -> Option<String> {
    use std::path::Component;
    let p = Path::new(rel);
    if rel.is_empty()
        || rel.len() > 512
        || rel.contains(':')
        || rel.starts_with('\\')
        || p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let full = root.join(p).canonicalize().ok()?;
    let meta = std::fs::metadata(&full).ok()?;
    if !full.starts_with(&root) || !meta.is_file() || meta.len() > MAX_NA_FILE_BYTES {
        return None;
    }
    std::fs::read(&full)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Whether a path names a document (prose, not code).
fn is_doc_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [".md", ".markdown", ".txt", ".rst", ".adoc"]
        .iter()
        .any(|ext| p.ends_with(ext))
}

/// The code files a diff changes (not tests, not documents), each with its added and removed
/// lines.
fn changed_code(diff: &str) -> Vec<(String, Vec<&str>)> {
    let mut files: Vec<(String, Vec<&str>)> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map_or(rest, |(_, b)| b);
            files.push((path.to_owned(), Vec::new()));
        } else if let Some(changed) = line.strip_prefix('+').or_else(|| line.strip_prefix('-')) {
            if let Some((_, lines)) = files.last_mut() {
                lines.push(changed);
            }
        }
    }
    files.retain(|(p, _)| !is_test_path(p) && !is_doc_path(p));
    files
}

/// A word that marks code that writes or fails (one of a closed list), in a changed line.
fn write_or_fail_word(line: &str) -> Option<String> {
    use regex::Regex;
    use std::sync::OnceLock;
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)\b(throw|catch|try|raise|except|panic|reject|unwrap|expect|err|fail|write|save|insert|delete|remove|update|persist|commit|fetch|open|fs)\w*")
            .ok()
    });
    re.as_ref()?
        .captures(line)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

/// Logging or output already in a file (one of a closed list of markers).
fn logging_marker(text: &str) -> Option<&'static str> {
    [
        "console.",
        "process.stdout",
        "process.stderr",
        "logger.",
        "log::",
        "tracing::",
        "println!",
        "eprintln!",
        "logging.",
        "System.out",
        "System.err",
        "fmt.Print",
        "print(",
    ]
    .into_iter()
    .find(|m| text.contains(m))
}

/// Why an `n/a` on error handling, logging or data is not accepted, as the note for the next
/// attempt; `None` when Tamma checked its reason and it holds. `diff` is the run's change
/// against its base, `None` when there is none to check (at design, or with no repository). The note names only the
/// item, a path and a word from a closed list: never the file's text.
pub fn na_refusal(
    claim: &super::coding::NaClaim,
    diff: Option<&str>,
    root: &Path,
) -> Option<String> {
    use super::coding::NaReason;
    let id = &claim.id;
    let refuse = |why: String| {
        Some(format!(
            "`{id}` n/a was not accepted: {why} Otherwise mark `{id}` done and say what the change does."
        ))
    };
    match &claim.reason {
        None => refuse(format!(
            "it has no reason Tamma can check. Give `na`: {{\"kind\": \"{}\"}} when the change touches no code that writes or fails, or {{\"kind\": \"{}\", \"file\": \"...\", \"quote\": \"...\"}} citing the repository rule.",
            super::coding::NA_NO_WRITE_OR_FAIL_PATH,
            super::coding::NA_REPO_RULE
        )),
        Some(NaReason::NoWriteOrFailPath) => {
            let Some(diff) = diff else {
                return refuse("Tamma has no change to check \"no code that writes or fails is touched\" against (design changes no files).".into());
            };
            let hit = changed_code(diff).into_iter().find_map(|(path, lines)| {
                lines
                    .iter()
                    .find_map(|l| write_or_fail_word(l))
                    .map(|w| (path, w))
            });
            match hit {
                None => None,
                Some((path, word)) => refuse(format!(
                    "the change touches code that writes or fails: `{}` changes a line with `{word}`.",
                    note_name(&path)
                )),
            }
        }
        Some(NaReason::RepoRule { file, quote }) => {
            let file = file.trim();
            let Some(text) = repo_text(root, file) else {
                return refuse(format!(
                    "`{}` is not a file in the repository Tamma can read.",
                    note_name(file)
                ));
            };
            let words = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
            let quote = words(quote);
            if !NA_QUOTE_CHARS.contains(&quote.chars().count()) || !words(&text).contains(&quote)
            {
                return refuse(format!(
                    "`{}` does not hold the quoted rule word for word.",
                    note_name(file)
                ));
            }
            if matches!(id.as_str(), "logging" | "logs") {
                let logged = diff.into_iter().flat_map(changed_code).find_map(|(path, _)| {
                    repo_text(root, &path)
                        .and_then(|t| logging_marker(&t))
                        .map(|m| (path, m))
                });
                if let Some((path, marker)) = logged {
                    return refuse(format!(
                        "`{}`, which the change touches, already logs or writes output (`{marker}`), so the rule does not rule logging out there. Report failures the same way.",
                        note_name(&path)
                    ));
                }
            }
            None
        }
    }
}

/// Whether a path names a test file (by the common layouts and names).
pub fn is_test_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    p.contains("/tests/")
        || p.starts_with("tests/")
        || p.contains("/test/")
        || p.starts_with("test/")
        || p.contains("__tests__")
        || p.contains(".test.")
        || p.contains(".spec.")
        || p.contains("_test.")
        || p.rsplit('/').next().is_some_and(|f| f.starts_with("test_"))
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

    fn out(code: i32, text: &str) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text.into(),
            full_output: None,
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
            only_tests_changed: true,
            output_names_red_file: false,
        }
    }

    fn counts(total: Option<u32>, failed: Option<u32>, compile_error: bool) -> RunCounts {
        RunCounts {
            passed: failed == Some(0),
            total,
            failed,
            compile_error,
            missing_code: false,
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
        let note = red_note(&rc, &inp, &after_ran).unwrap();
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
        assert_eq!(red_note(&rc, &inp, &BTreeSet::new()), None);
        let unnamed_before = RedInput {
            baseline_ran: Some(&none),
            ..inp
        };
        assert_eq!(red_note(&rc, &unnamed_before, &after_ran), None);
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
        let note = red_note(&rc, &inp, &after_ran).unwrap();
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
        let note = red_note(&rc, &inp, &after_ran).unwrap();
        assert!(
            note.ends_with("These existing tests ran before red and did not run after it: `tests::b`, `tests::c`."),
            "{note}"
        );
        // Without the names of the run after red, every old test would look missing: none is named.
        assert_eq!(red_note(&rc, &inp, &BTreeSet::new()), refusal_note(&rc));
        // Other refusals keep their own note.
        let broke = RedCounts::Refused {
            written: 1,
            reason: Refusal::Unnamed,
        };
        assert_eq!(red_note(&broke, &inp, &after_ran), refusal_note(&broke));
    }

    fn claim(
        id: &str,
        reason: Option<super::super::coding::NaReason>,
    ) -> super::super::coding::NaClaim {
        super::super::coding::NaClaim {
            id: id.into(),
            reason,
        }
    }

    fn diff_of(path: &str, added: &str) -> String {
        format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-old line\n+{added}\n")
    }

    /// An n/a with no reason Tamma can check, or "nothing that writes or fails is touched"
    /// with no change to check it against, is not accepted.
    #[test]
    fn an_na_needs_a_reason_tamma_can_check() {
        use super::super::coding::NaReason;
        let dir = tempfile::tempdir().unwrap();
        let note = na_refusal(&claim("logging", None), Some(""), dir.path()).unwrap();
        assert!(
            note.starts_with("`logging` n/a was not accepted: it has no reason Tamma can check."),
            "{note}"
        );
        assert!(
            note.contains("no_write_or_fail_path") && note.contains("repo_rule"),
            "{note}"
        );
        let untouched = claim("data", Some(NaReason::NoWriteOrFailPath));
        let note = na_refusal(&untouched, None, dir.path()).unwrap();
        assert!(note.contains("design changes no files"), "{note}");
    }

    /// "No code that writes or fails is touched" is checked against the run's diff: a changed
    /// code line that writes or fails refuses it, by path and word only; tests and documents
    /// do not count.
    #[test]
    fn no_write_or_fail_path_is_checked_against_the_diff() {
        use super::super::coding::NaReason;
        let dir = tempfile::tempdir().unwrap();
        let untouched = claim("data", Some(NaReason::NoWriteOrFailPath));
        let style = diff_of("src/app.css", ".total { color: red; }");
        assert_eq!(na_refusal(&untouched, Some(&style), dir.path()), None);
        let mixed = format!(
            "{}{}",
            diff_of("test/store.test.js", "assert.throws(() => store.save(x));"),
            diff_of("README.md", "Save the sheet to update it.")
        );
        assert_eq!(na_refusal(&untouched, Some(&mixed), dir.path()), None);
        let write = diff_of(
            "src/store.js",
            "  store.change(id, value); writeFileSync(path, secretValue);",
        );
        let note = na_refusal(&untouched, Some(&write), dir.path()).unwrap();
        assert!(
            note.contains("`src/store.js` changes a line with `write`"),
            "{note}"
        );
        assert!(
            !note.contains("secretValue") && !note.contains("store.change"),
            "{note}"
        );
        let removed = "diff --git a/src/load.js b/src/load.js\n--- a/src/load.js\n+++ b/src/load.js\n@@ -1 +1 @@\n-  } catch { return {}; }\n+  }\n";
        let note = na_refusal(
            &claim("error_handling", Some(NaReason::NoWriteOrFailPath)),
            Some(removed),
            dir.path(),
        )
        .unwrap();
        assert!(
            note.contains("`src/load.js` changes a line with `catch`"),
            "{note}"
        );
    }

    /// A repository rule is checked against the repository: the file must hold the quoted rule,
    /// and for logging, no file the change touches may already log or write output.
    #[test]
    fn a_repo_rule_is_read_from_the_repository() {
        use super::super::coding::NaReason;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(".eslintrc.json"),
            "{\n  \"rules\": {\n    \"no-console\":   \"error\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("server.js"),
            "const http = require('http');\nprocess.stdout.write('listening\\n');\n",
        )
        .unwrap();
        std::fs::write(root.join("quiet.js"), "module.exports = 1;\n").unwrap();
        let rule = |file: &str, quote: &str| {
            Some(NaReason::RepoRule {
                file: file.into(),
                quote: quote.into(),
            })
        };
        // The rule is there, word for word (whitespace aside).
        let held = rule(".eslintrc.json", "\"no-console\": \"error\"");
        assert_eq!(na_refusal(&claim("data", held.clone()), None, root), None);
        assert_eq!(
            na_refusal(
                &claim("logging", held.clone()),
                Some(&diff_of("quiet.js", "module.exports = 2;")),
                root
            ),
            None
        );
        // The benchmark's case: lint forbids console, but the touched file already writes to
        // stdout.
        let note = na_refusal(
            &claim("logging", held.clone()),
            Some(&diff_of("server.js", "const port = 3000;")),
            root,
        )
        .unwrap();
        assert!(note.contains("`server.js`, which the change touches, already logs or writes output (`process.stdout`)"), "{note}");
        // A rule the file does not hold, a file that is not there, a path outside the repo.
        let note = na_refusal(
            &claim("logging", rule(".eslintrc.json", "lint forbids console")),
            None,
            root,
        )
        .unwrap();
        assert!(
            note.contains("`.eslintrc.json` does not hold the quoted rule"),
            "{note}"
        );
        let note = na_refusal(&claim("logging", rule(".eslintrc.json", "no")), None, root).unwrap();
        assert!(note.contains("does not hold the quoted rule"), "{note}");
        for file in [
            "missing.json",
            "../outside.json",
            "/etc/hosts",
            "C:\\x.json",
        ] {
            let note = na_refusal(&claim("data", rule(file, "a rule here")), None, root).unwrap();
            assert!(
                note.contains("is not a file in the repository Tamma can read"),
                "{file}: {note}"
            );
        }
    }

    /// A link inside the repository that leads out of it is not read.
    #[cfg(unix)]
    #[test]
    fn a_repo_rule_never_follows_a_link_out_of_the_repository() {
        use super::super::coding::NaReason;
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("rules.txt"), "no logging anywhere").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("rules.txt"),
            dir.path().join("rules.txt"),
        )
        .unwrap();
        let c = claim(
            "logging",
            Some(NaReason::RepoRule {
                file: "rules.txt".into(),
                quote: "no logging anywhere".into(),
            }),
        );
        let note = na_refusal(&c, None, dir.path()).unwrap();
        assert!(
            note.contains("is not a file in the repository Tamma can read"),
            "{note}"
        );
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
}
