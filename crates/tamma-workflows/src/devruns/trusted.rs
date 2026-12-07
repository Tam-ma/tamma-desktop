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
            | \b(?:test|it)(?:\.(?:only|concurrent|failing))?\s*\(\s*
              (?:'((?:[^'\\\n]|\\.)*)'|"((?:[^"\\\n]|\\.)*)"|`((?:[^`\\\n]|\\.)*)`)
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
            declared.templates.insert(unescape(t));
        } else if let Some(n) = (1..=4)
            .find_map(|i| c.get(i))
            .map(|m| unescape(m.as_str().trim()))
            .filter(|n| !n.is_empty())
        {
            declared.names.insert(n);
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
/// passing tests by name and count, where the names came from (`runner_report`: the
/// runner's own summary and per-test results; `parsed_output`: lines read from its output),
/// and the end of the output, redacted for secrets, with paths under `root` made relative.
pub fn measured_inputs(outcome: &CommandOutcome, root: &Path) -> serde_json::Value {
    let counts = parse_counts(outcome);
    let failing = failing_tests(outcome);
    let ran = ran_tests(outcome);
    let passing: Vec<&String> = ran.iter().filter(|n| !failing.contains(*n)).collect();
    let source = match summary_of(outcome.full_text()) {
        Summary::Node(_) => "runner_report",
        _ => "parsed_output",
    };
    let first = |names: Vec<&String>| -> Vec<String> {
        names
            .into_iter()
            .take(MAX_MEASURED_NAMES)
            .map(|n| tamma_core::redact::redact(n))
            .collect()
    };
    serde_json::json!({
        "source": source,
        "total": counts.total,
        "failedCount": counts.failed,
        "failing": first(failing.iter().collect()),
        "failingNamed": failing.len(),
        "passing": first(passing.clone()),
        "passingNamed": passing.len(),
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
        "total",
        "failedCount",
        "failingNamed",
        "passingNamed",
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

/// How many undeclared failing tests a note names before it says how many more there are.
const NAMED_IN_NOTE: usize = 10;

/// Why red was refused, for the next attempt (the receipt says `test_error`).
pub fn refusal_note(rc: &RedCounts) -> Option<String> {
    let RedCounts::Refused { reason, .. } = rc else {
        return None;
    };
    Some(match reason {
        Refusal::OldTestBroke { undeclared } => {
            let mut names: Vec<String> = undeclared
                .iter()
                .take(NAMED_IN_NOTE)
                .map(|n| format!("`{n}`"))
                .collect();
            let more = undeclared.len().saturating_sub(NAMED_IN_NOTE);
            if more > 0 {
                names.push(format!("and {more} more"));
            }
            format!("These failing tests are not titles the new tests declare, so Tamma counts them as tests that were there before red and now fail: {}. Red adds failing tests only: leave the existing tests and the code as they were. If one of these is a new test, declare it with a title that gives exactly this name; a title an existing test already has names that test, not a new one.", names.join(", "))
        }
        Refusal::OldTestMissing => "Fewer of the existing tests ran after red than before. Red adds tests only: do not remove, rename or skip existing ones.".into(),
        Refusal::Unnamed => "Tamma could not name every failing test from the test run, so it cannot tell new tests from old ones. Keep each new test a plain named test case (no nested subtests).".into(),
    })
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
        let undeclared: Vec<String> = new
            .iter()
            .filter(|n| !(named_in(n, &declared) && !ran_before(n)))
            .map(|n| (*n).clone())
            .collect();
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

pub fn passing_new_tests(inp: &RedInput) -> Vec<String> {
    let declared = declared_tests(inp.added_text);
    let existing = declared_tests(inp.before_text);
    let failing: Vec<&str> = inp.after_failing.iter().map(|n| leaf_of(n)).collect();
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
            && !ran_before(d)
            && declared_as_test(inp.after_text, d)
    });
    let templates = declared
        .templates
        .iter()
        .filter(|t| !failing.iter().any(|leaf| fits_template(t, leaf)));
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

/// The red tests' hash: the files sorted by path, each one's path, then `1` and its test part
/// with LF line ends, or `0` alone for a missing file (so deleting an empty file is a change),
/// each part ended by a NUL byte.
pub fn red_tests_sha256(root: &Path, files: &[String]) -> String {
    hash_files(root, files, |path, bytes| match bytes {
        Some(bytes) => [&b"1"[..], &test_part(path, &lf_only(bytes))].concat(),
        None => b"0".to_vec(),
    })
}

/// The red tests' hash as builds before the guarded files recorded it: each whole file as read.
/// A run recorded then is checked this way (`Facts::whole_file_red_hash`).
pub fn whole_file_red_tests_sha256(root: &Path, files: &[String]) -> String {
    hash_files(root, files, |_, bytes| bytes.unwrap_or_default().to_vec())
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

/// The part of a file that holds its tests: all of a test file; in another file (inline Rust
/// tests), its [`test_code`], or the whole file when it has none.
fn test_part(path: &str, bytes: &[u8]) -> Vec<u8> {
    if is_test_path(path) {
        return bytes.to_vec();
    }
    test_code(bytes).unwrap_or_else(|| bytes.to_vec())
}

/// The most lines one attribute is read over: one that runs longer is read as never closing,
/// so a stray `#[cfg(` costs a bounded scan, not one to the end of the file.
const MAX_ATTRIBUTE_LINES: usize = 200;

/// The test code in a source file, if it has any: all of it under an inner `#![cfg(test)]`;
/// otherwise each `#[cfg(test)]` item above its tests (a helper, a `use`, a field) and, from
/// its test module or its first test line, the rest of the file, so code above them that green
/// must change is not guarded. A test module is a `mod` under a `#[cfg(…)]` whose predicate
/// names `test` outside any `not(…)` (`test`, `all(test, unix)`, `any(test, …)`; not
/// `not(test)` or `not(any(test, …))`), the attribute on one line or several, with other
/// attributes and comments between it and the `mod`. Each line is read once: lines inside an
/// item already taken are not read again.
fn test_code(bytes: &[u8]) -> Option<Vec<u8>> {
    // Offsets count the raw bytes; the lossy text (where invalid UTF-8 grows) is only read.
    let raw: Vec<&[u8]> = bytes.split_inclusive(|b| *b == b'\n').collect();
    let lines: Vec<String> = raw
        .iter()
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect();
    if inner_cfg_test(&lines) {
        return Some(bytes.to_vec());
    }
    let mut items = Vec::new();
    let mut at = 0;
    let mut covered = 0;
    for (i, line) in lines.iter().enumerate() {
        let outside = at >= covered;
        if (outside && test_module_at(&lines, i)) || test_markers(line.trim_start()) > 0 {
            items.extend_from_slice(&bytes[at.max(covered)..]);
            return Some(items);
        }
        if outside && cfg_names_test_at(&lines, i) {
            covered = item_end(bytes, at);
            items.extend_from_slice(&bytes[at..covered]);
        }
        at += raw[i].len();
    }
    None
}

/// Whether the file opens with an inner `#![cfg(…)]` naming `test`, before its first item
/// (past blank lines, comments and other inner attributes): then all of it is test code.
fn inner_cfg_test(lines: &[String]) -> bool {
    let mut i = 0;
    let mut in_comment = false;
    while let Some(line) = lines.get(i) {
        i += 1;
        let mut t = line.trim();
        // Block comments, with the text after one that closes on the line read on.
        loop {
            if in_comment {
                match t.find("*/") {
                    Some(end) => {
                        in_comment = false;
                        t = t[end + 2..].trim_start();
                    }
                    None => break,
                }
            } else if let Some(rest) = t.strip_prefix("/*") {
                in_comment = true;
                t = rest;
            } else {
                break;
            }
        }
        if in_comment || t.is_empty() || t.starts_with("//") {
            continue;
        }
        if !t.starts_with("#![") {
            return false;
        }
        let Some((attr, _, last)) = attribute_from(t, lines, i - 1) else {
            return false;
        };
        if attr.starts_with("#![cfg(") && names_test(&attr) {
            return true;
        }
        i = last + 1;
    }
    false
}

/// Reads an attribute in pieces, past brackets inside strings (`"…"`, with escapes).
#[derive(Default)]
struct AttrScan {
    depth: i32,
    quoted: bool,
    escaped: bool,
}

impl AttrScan {
    /// The byte just past the `]` in `chunk` that closes the attribute, if it closes there.
    fn feed(&mut self, chunk: &[u8]) -> Option<usize> {
        for (at, &c) in chunk.iter().enumerate() {
            if self.quoted {
                match c {
                    _ if self.escaped => self.escaped = false,
                    b'\\' => self.escaped = true,
                    b'"' => self.quoted = false,
                    _ => {}
                }
                continue;
            }
            match c {
                b'"' => self.quoted = true,
                b'[' => self.depth += 1,
                b']' => {
                    self.depth -= 1;
                    if self.depth == 0 {
                        return Some(at + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

/// The attribute that starts line `i`, read over as many lines as it takes, up to
/// [`MAX_ATTRIBUTE_LINES`]: its text, the text after it on its last line, and that line.
fn attribute_at(lines: &[String], i: usize) -> Option<(String, String, usize)> {
    attribute_from(lines[i].trim_start(), lines, i)
}

/// [`attribute_at`] with the attribute starting at `first`, the text of line `i` it opens on.
fn attribute_from(first: &str, lines: &[String], i: usize) -> Option<(String, String, usize)> {
    let mut scan = AttrScan::default();
    let mut attr = String::new();
    let later = lines.iter().map(String::as_str).enumerate().skip(i + 1);
    for (k, chunk) in std::iter::once((i, first))
        .chain(later)
        .take(MAX_ATTRIBUTE_LINES)
    {
        if let Some(end) = scan.feed(chunk.as_bytes()) {
            attr.push_str(&chunk[..end]);
            return Some((attr, chunk[end..].to_owned(), k));
        }
        attr.push_str(chunk);
    }
    None
}

/// Whether line `i` starts a `#[cfg(…)]` whose predicate names `test`.
fn cfg_names_test_at(lines: &[String], i: usize) -> bool {
    lines[i].trim_start().starts_with("#[cfg(")
        && attribute_at(lines, i).is_some_and(|(attr, _, _)| names_test(&attr))
}

/// Whether the item at `from`, read past its attributes, comments and visibility, is a block
/// item: one whose head names `fn`, `struct`, `enum`, `union`, `impl`, `mod`, `trait` or
/// `extern` (`const fn` and `unsafe impl` too), or a macro call or definition. It ends at its
/// `;` or the `}` that closes its body. Any other item (a field or variant, a `const`,
/// `static`, `use`, `type` or `let`) ends at its `;` or its `,` outside `<…>`, past any block in
/// its value.
fn is_block_item(bytes: &[u8], from: usize) -> bool {
    const BLOCK: &[&str] = &[
        "fn", "struct", "enum", "union", "impl", "mod", "trait", "extern",
    ];
    let mut i = from;
    loop {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let rest = &bytes[i..];
        if rest.starts_with(b"#[") {
            // One that never closes leaves no word: not a block item.
            i += AttrScan::default().feed(rest).unwrap_or(rest.len());
        } else if rest.starts_with(b"//") {
            i = line_end(bytes, i);
        } else if rest.starts_with(b"/*") {
            i = block_comment_end(bytes, i);
        } else {
            break;
        }
    }
    loop {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let start = i;
        while bytes
            .get(i)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            i += 1;
        }
        let word = &bytes[start..i];
        if word.is_empty() {
            return false;
        }
        if BLOCK.iter().any(|k| k.as_bytes() == word) {
            return true;
        }
        match bytes.get(i) {
            // A macro call (`thread_local! { … }`) or definition (`macro_rules!`).
            Some(b'!') => return true,
            Some(b'(') if word == b"pub" => {
                i = bytes[i..]
                    .iter()
                    .position(|b| *b == b')')
                    .map_or(bytes.len(), |n| i + n + 1);
            }
            _ => {}
        }
    }
}

/// The byte at the end of the line `i` is on (its `\n`), or the end of `bytes`.
fn line_end(bytes: &[u8], i: usize) -> usize {
    bytes[i..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |n| i + n)
}

/// The byte just past the block comment that opens at `i`, with the comments nested in it, or
/// the end of `bytes`.
fn block_comment_end(bytes: &[u8], i: usize) -> usize {
    let mut depth = 0u32;
    let mut j = i;
    while j + 1 < bytes.len() {
        match [bytes[j], bytes[j + 1]] {
            [b'/', b'*'] => {
                depth += 1;
                j += 2;
            }
            [b'*', b'/'] => {
                depth -= 1;
                j += 2;
                if depth == 0 {
                    return j;
                }
            }
            _ => j += 1,
        }
    }
    bytes.len()
}

/// The byte just past the item that starts at `from` with its attributes, as
/// [`is_block_item`] says it ends; or where its enclosing block closes. Strings, characters and comments
/// are skipped. An item that never ends runs to the end of the file.
fn item_end(bytes: &[u8], from: usize) -> usize {
    let block = is_block_item(bytes, from);
    let mut depth = 0i32;
    let mut angle = 0u32;
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = line_end(bytes, i);
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = block_comment_end(bytes, i);
                continue;
            }
            // A raw string (`r"…"`, `r#"…"#`, `br"…"`), not a raw identifier (`r#match`).
            b'r' if matches!(bytes.get(i + 1), Some(b'"' | b'#')) => {
                let hashes = bytes[i + 1..].iter().take_while(|b| **b == b'#').count();
                let open = i + 1 + hashes;
                if bytes.get(open) == Some(&b'"') {
                    let close: Vec<u8> = std::iter::once(b'"')
                        .chain(std::iter::repeat_n(b'#', hashes))
                        .collect();
                    i = bytes[open + 1..]
                        .windows(close.len())
                        .position(|w| w == close.as_slice())
                        .map_or(bytes.len(), |n| open + 1 + n + close.len());
                    continue;
                }
            }
            b'"' => {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] != b'"' {
                    j += if bytes[j] == b'\\' { 2 } else { 1 };
                }
                i = j + 1;
                continue;
            }
            // A character literal (`'{'`, `'\''`), not a lifetime (`'a`).
            b'\'' if bytes.get(i + 1) == Some(&b'\\') => {
                i = bytes
                    .get(i + 3..)
                    .and_then(|rest| rest.iter().position(|b| *b == b'\''))
                    .map_or(bytes.len(), |n| i + 3 + n + 1);
                continue;
            }
            b'\'' if bytes.get(i + 2) == Some(&b'\'') => {
                i += 3;
                continue;
            }
            b'<' if !block => angle += 1,
            // Not the `>` of `->` or `=>`.
            b'>' if !block && !matches!(bytes[i - 1], b'-' | b'=') => {
                angle = angle.saturating_sub(1);
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' => depth -= 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
                if depth == 0 && block {
                    return i + 1;
                }
            }
            b';' if depth == 0 => return i + 1,
            b',' if depth == 0 && angle == 0 && !block => return i + 1,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// Whether line `i` starts a `#[cfg(…)]` naming `test` that applies to a `mod`.
fn test_module_at(lines: &[String], i: usize) -> bool {
    if !lines[i].trim_start().starts_with("#[cfg(") {
        return false;
    }
    let Some((attr, after, last)) = attribute_at(lines, i) else {
        return false;
    };
    if !names_test(&attr) {
        return false;
    }
    // The item the attribute applies to: the next text, on its line or the ones after, that is
    // not blank, another attribute or a comment.
    let mut in_comment = false;
    // An attribute over several lines (`#[allow(\n  a,\n  b\n)]`, as rustfmt wraps one), read
    // until it closes.
    let mut open: Option<AttrScan> = None;
    for l in std::iter::once(&after).chain(&lines[last + 1..]) {
        let mut t = l.trim().to_owned();
        if let Some(scan) = open.as_mut() {
            match scan.feed(t.as_bytes()) {
                Some(end) => {
                    t = t[end..].trim().to_owned();
                    open = None;
                }
                None => continue,
            }
        }
        if in_comment {
            match t.find("*/") {
                Some(end) => {
                    in_comment = false;
                    t = t[end + 2..].trim().to_owned();
                }
                None => continue,
            }
        }
        let t = strip_attributes_and_comments(&t);
        if t.starts_with("#[") {
            let mut scan = AttrScan::default();
            scan.feed(t.as_bytes());
            open = Some(scan);
        } else if t.starts_with("/*") {
            in_comment = true;
        } else if !t.is_empty() {
            return is_mod(&t);
        }
    }
    // An attribute after the test cfg that never closes: read as a test module, so what
    // follows stays guarded (and the file is read past it once).
    open.is_some()
}

/// The byte just past the `]` that closes the attribute `text` starts with, if it closes.
/// Brackets inside a string (`"…"`, with escapes) do not count.
fn attribute_end(text: &str) -> Option<usize> {
    AttrScan::default().feed(text.as_bytes())
}

/// Whether a `#[cfg(…)]` predicate names `test` outside a string under an even number of
/// `not(…)`: `all(test, not(windows))` and `any(test, …)` are test code; `not(test)`,
/// `not(any(test, …))` and `not(all(test, …))` are production code.
fn names_test(attr: &str) -> bool {
    let mut plain = String::new();
    let mut quoted = false;
    for c in attr.chars() {
        if c == '"' {
            quoted = !quoted;
        } else if !quoted && !c.is_whitespace() {
            plain.push(c);
        }
    }
    // For each open `(`, whether it is a `not(`.
    let mut nots: Vec<bool> = Vec::new();
    let mut word = String::new();
    for c in plain.chars() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if word == "test" && nots.iter().filter(|n| **n).count() % 2 == 0 {
            return true;
        }
        match c {
            '(' => nots.push(word == "not"),
            ')' => {
                nots.pop();
            }
            _ => {}
        }
        word.clear();
    }
    false
}

/// `text` without leading `#[…]` attributes, `/* … */` comments and a `//` comment; from an
/// attribute or comment that does not close in it, the rest as it is.
fn strip_attributes_and_comments(text: &str) -> String {
    let mut t = text.trim_start();
    loop {
        if t.starts_with("#[") {
            match attribute_end(t) {
                Some(end) => t = t[end..].trim_start(),
                None => return t.to_owned(),
            }
        } else if let Some(rest) = t.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => t = rest[end + 2..].trim_start(),
                None => return t.to_owned(),
            }
        } else if t.starts_with("//") {
            return String::new();
        } else {
            return t.to_owned();
        }
    }
}

/// Whether an item is a `mod`, with any visibility (`pub`, `pub(crate)`, `pub(super)`,
/// `pub(in path)`).
fn is_mod(t: &str) -> bool {
    let t = t.trim_start();
    let t = match t.strip_prefix("pub") {
        Some(rest) if rest.starts_with('(') => rest.find(')').map_or(rest, |at| &rest[at + 1..]),
        Some(rest) => rest,
        None => t,
    };
    t.trim_start().starts_with("mod ")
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

/// Source extensions whose files [`holds_tests`] reads for test lines.
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "py", "js", "jsx", "mjs", "cjs", "ts", "tsx", "go", "cs", "java", "kt", "swift", "rb",
    "php", "ex", "exs",
];

/// Whether the file at `path` in `root` holds tests: [`is_test_path`] names it, or it is a
/// source file with [`test_code`] in it (a test line, a test module whatever attribute its
/// tests use, an inner `#![cfg(test)]`), read whatever its size and encoding.
pub fn holds_tests(root: &Path, path: &str) -> bool {
    let source = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SOURCE_EXTENSIONS.contains(&e));
    is_test_path(path)
        || (source && std::fs::read(root.join(path)).is_ok_and(|b| test_code(&b).is_some()))
}

/// The test files git tracks in `root`, sorted: each one [`holds_tests`].
pub fn tracked_test_files(git: &tamma_git::Git, root: &Path) -> Vec<String> {
    let Ok(out) = git.cmd(root).args(["ls-files", "-z"]).run() else {
        return Vec::new();
    };
    let mut files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| !p.is_empty() && holds_tests(root, p))
        .collect();
    files.sort();
    files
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
        // Production code under `not(test)` or a test-named feature is not a test module: the
        // guarded part starts at the first test.
        for attr in ["#[cfg(not(test))]", "#[cfg(feature = \"test\")]"] {
            let text = format!("{attr}\nmod real {{ pub fn b() {{}} }}\n#[test]\nfn a() {{}}\n");
            assert_eq!(
                test_part("src/lib.rs", text.as_bytes()),
                b"#[test]\nfn a() {}\n",
                "{attr}"
            );
        }
    }

    /// Invalid UTF-8 above the tests does not shift where the guarded part starts.
    #[test]
    fn invalid_utf8_above_the_tests_keeps_the_start_exact() {
        let mut text = b"pub fn a() -> &'static [u8] { b\"\xff\xfe\xfd\xfc\" }\n".to_vec();
        let tests = b"#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n";
        text.extend_from_slice(tests);
        assert_eq!(test_part("src/lib.rs", &text), &tests[..]);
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

    /// A bracket inside a string in a wrapped attribute does not end it early, and an
    /// attribute after the test cfg that never closes keeps the rest guarded.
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
        let unclosed = "pub fn a() -> u8 { 1 }\n#[cfg(test)]\n#[allow(\n    dead_code,\nfn helper() -> u8 { 1 }\n";
        assert!(test_module_at(
            &unclosed
                .split_inclusive('\n')
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            1
        ));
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

    #[test]
    fn a_source_file_is_guarded_from_its_first_test_line() {
        let code =
            b"pub fn a() -> u8 { 1 }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n";
        assert_eq!(
            test_part("src/lib.rs", code),
            &b"#[cfg(test)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n"[..]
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
            "#[cfg(test)] use std::fmt::Debug;#[cfg(test)]\nstruct Probe;#[cfg(test)]\n#[allow(dead_code)]\nmod tests {\n    #[test]\n    fn a() {}\n}\n"
        );
        // Whatever the module's visibility.
        for vis in ["pub ", "pub(crate) ", "pub(super) ", "pub(in crate::a) "] {
            let code = format!("pub fn a() {{}}\n#[cfg(test)]\n{vis}mod tests {{}}\n");
            assert_eq!(
                test_part("src/lib.rs", code.as_bytes()),
                format!("#[cfg(test)]\n{vis}mod tests {{}}\n").as_bytes()
            );
        }
        // On the same line too.
        assert_eq!(
            test_part("src/lib.rs", b"pub fn a() {}\n#[cfg(test)] mod tests;\n"),
            &b"#[cfg(test)] mod tests;\n"[..]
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
    /// the hash; an item that never ends guards the rest of the file.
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
        // `#[rstest]`, not a test line: only the module makes this file's tests start there.
        for head in [
            "#[cfg(test)] #[allow(\n    clippy::unwrap_used\n)]\n",
            "#[cfg(test)] /* the tests,\n   kept apart */\n",
        ] {
            let code = |body: &str| {
                format!("pub fn a() -> u8 {{ 1 }}\n{head}mod tests {{\n    fn setup() -> u8 {{ {body} }}\n    #[rstest]\n    fn a() {{ assert_eq!(setup(), 1); }}\n}}\npub fn b() -> u8 {{ 2 }}\n")
            };
            let part = test_part("src/lib.rs", code("1").as_bytes());
            assert_eq!(
                String::from_utf8_lossy(&part),
                &code("1")["pub fn a() -> u8 { 1 }\n".len()..],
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

    /// an attribute that never closes must not make the hash quadratic in the
    /// file (each line re-joins and rescans the whole attribute read so far: 256 KB takes
    /// 14 s in a debug build, 512 KB 65 s). A 256 KB file with one open `#[cfg(` line is
    /// hashed in well under 3 s.
    #[test]
    fn an_unclosed_cfg_attribute_in_a_big_file_hashes_in_linear_time() {
        let mut rs = String::from("pub fn a() {}\n#[cfg(\n");
        while rs.len() < 256 * 1024 {
            rs.push_str("// padding padding padding padding padding\n");
        }
        let started = std::time::Instant::now();
        let _ = test_part("src/lib.rs", rs.as_bytes());
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(3), "took {took:?}");
    }

    /// Thousands of `#[cfg(test)]` items, a long stack of them on one item, and many `#[cfg(`
    /// lines that never close are each read a bounded number of times.
    #[test]
    fn many_cfg_test_items_and_open_attributes_hash_in_linear_time() {
        let mut rs = String::from("pub fn a() {}\n");
        for n in 0..5000 {
            rs.push_str(&format!("#[cfg(test)]\nfn h{n}() -> u8 {{ 1 }}\n"));
        }
        rs.push_str(&"#[cfg(test)]\n".repeat(5000));
        rs.push_str("fn last() {}\n");
        rs.push_str(&"#[cfg(\n".repeat(5000));
        rs.push_str(&"// padding padding padding padding\n".repeat(50_000));
        let started = std::time::Instant::now();
        let part = test_part("src/lib.rs", rs.as_bytes());
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(3), "took {took:?}");
        assert!(String::from_utf8_lossy(&part).contains("fn h4999()"));
    }

    /// An inner `#![cfg(test)]` counts past blank lines, `//` and `/* … */` comments and other
    /// inner attributes, the attribute on one line or several; `#![cfg(not(test))]`, one after
    /// the first item, or one that never closes is not test code.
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
        for head in [
            "#![cfg(not(test))]\n",
            "fn first() {}\n#![cfg(test)]\n",
            "#[allow(unused)]\n#![cfg(test)]\n",
            "#![cfg(test\n",
        ] {
            assert_eq!(part(head, "1"), part(head, "2"), "{head}");
        }
    }
}

#[cfg(test)]
#[path = "trusted_gridcalc_v0148_tests.rs"]
mod gridcalc_v0148_tests;

#[cfg(test)]
#[path = "trusted_roombook_v0148_tests.rs"]
mod roombook_v0148_tests;
