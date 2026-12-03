//! The values the coding and debug flows trust, computed by Desktop from the real test run and
//! the files on disk, never taken from the model's reply: the test counts, whether the tests
//! and the linter pass, which files red wrote and their hash, and the signs that a fix masks
//! the symptom.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::store::RunCounts;
use crate::ports::CommandOutcome;
use crate::requirements::stages::sha256_hex;

/// Reads a test runner's summary. Knows cargo/libtest, jest, vitest, mocha, pytest, go test,
/// dotnet test and JUnit-style summaries; `total`/`failed` stay `None` when none matches.
pub fn parse_counts(outcome: &CommandOutcome) -> RunCounts {
    let text = &outcome.output_tail;
    let mut counts = RunCounts {
        passed: outcome.passed(),
        total: None,
        failed: None,
        compile_error: compile_error(text),
    };
    fn sum(counts: &mut RunCounts, passed: u32, failed: u32, other: u32) {
        counts.total = Some(counts.total.unwrap_or(0) + passed + failed + other);
        counts.failed = Some(counts.failed.unwrap_or(0) + failed);
    }
    let mut matched = false;
    // cargo / libtest: "test result: FAILED. 3 passed; 2 failed; 1 ignored; ..."
    for line in text.lines().filter(|l| l.contains("test result:")) {
        let p = number_before(line, " passed");
        let f = number_before(line, " failed");
        let i = number_before(line, " ignored");
        if p.is_some() || f.is_some() {
            sum(&mut counts, p.unwrap_or(0), f.unwrap_or(0), i.unwrap_or(0));
            matched = true;
        }
    }
    if matched {
        return counts;
    }
    // jest / vitest: "Tests:       2 failed, 5 passed, 7 total" / "Tests  2 failed | 5 passed (7)"
    if let Some(line) = text
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with("Tests:") || l.trim_start().starts_with("Tests "))
    {
        let f = number_before(line, " failed").unwrap_or(0);
        let p = number_before(line, " passed").unwrap_or(0);
        let s = number_before(line, " skipped").unwrap_or(0)
            + number_before(line, " todo").unwrap_or(0);
        let total = number_before(line, " total").or_else(|| number_in_parens(line));
        if f + p > 0 || total.is_some() {
            counts.failed = Some(f);
            counts.total = Some(total.unwrap_or(f + p + s));
            return counts;
        }
    }
    // node --test (spec: "ℹ tests 7" / "ℹ fail 2"; tap: "# tests 7" / "# fail 2"). A
    // cancelled test (its file did not load) counts as failed.
    let node = |label: &str| {
        text.lines().rev().find_map(|l| {
            let t = l.trim_start();
            let rest = t
                .strip_prefix("ℹ ")
                .or_else(|| t.strip_prefix("# "))?
                .strip_prefix(label)?;
            rest.trim().parse::<u32>().ok()
        })
    };
    if let (Some(total), Some(failed)) = (node("tests "), node("fail ")) {
        counts.total = Some(total);
        counts.failed = Some(failed.saturating_add(node("cancelled ").unwrap_or(0)));
        return counts;
    }
    // pytest: "==== 2 failed, 5 passed in 0.12s ====" ; "1 error"
    if let Some(line) = text.lines().rev().find(|l| {
        l.contains(" in ")
            && (l.contains(" passed") || l.contains(" failed") || l.contains(" error"))
    }) {
        let f = number_before(line, " failed").unwrap_or(0)
            + number_before(line, " error").unwrap_or(0);
        let p = number_before(line, " passed").unwrap_or(0);
        let s = number_before(line, " skipped").unwrap_or(0);
        if f + p > 0 {
            sum(&mut counts, p, f, s);
            return counts;
        }
    }
    // mocha: "  5 passing (12ms)" / "  2 failing"
    let mocha_p = text.lines().find_map(|l| number_before(l, " passing"));
    let mocha_f = text.lines().find_map(|l| number_before(l, " failing"));
    if mocha_p.is_some() || mocha_f.is_some() {
        sum(&mut counts, mocha_p.unwrap_or(0), mocha_f.unwrap_or(0), 0);
        return counts;
    }
    // dotnet: "Failed!  - Failed:     2, Passed:     5, Skipped:     0, Total:     7"
    if let Some(line) = text
        .lines()
        .find(|l| l.contains("Total:") && l.contains("Failed:"))
    {
        counts.failed = number_after(line, "Failed:");
        counts.total = number_after(line, "Total:");
        if counts.total.is_some() {
            return counts;
        }
    }
    // JUnit / Maven / Gradle: "Tests run: 7, Failures: 1, Errors: 1, Skipped: 0"
    if let Some(line) = text.lines().rev().find(|l| l.contains("Tests run:")) {
        let total = number_after(line, "Tests run:");
        let f = number_after(line, "Failures:").unwrap_or(0)
            + number_after(line, "Errors:").unwrap_or(0);
        if total.is_some() {
            counts.total = total;
            counts.failed = Some(f);
            return counts;
        }
    }
    // go test -v: "--- PASS: TestX" / "--- FAIL: TestY"
    let go_p = text
        .lines()
        .filter(|l| l.trim_start().starts_with("--- PASS:"))
        .count();
    let go_f = text
        .lines()
        .filter(|l| l.trim_start().starts_with("--- FAIL:"))
        .count();
    if go_p + go_f > 0 {
        sum(
            &mut counts,
            u32::try_from(go_p).unwrap_or(u32::MAX),
            u32::try_from(go_f).unwrap_or(u32::MAX),
            0,
        );
    }
    counts
}

/// Whether the output shows the tests did not build (a missing symbol is red's "missing code").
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

/// The failing tests a run names (cargo/libtest, go, pytest, jest, vitest, node, dotnet). Empty when
/// it names none; compare the size with the run's failed count to know the list is complete.
pub fn failing_tests(outcome: &CommandOutcome) -> BTreeSet<String> {
    let text = &outcome.output_tail;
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
        } else if let Some(rest) = t.strip_prefix("✖ ") {
            // node --test, spec: "✖ rejects a zero rate (1.2ms)"
            let name = rest.rsplit_once(" (").map_or(rest, |(n, _)| n).trim();
            Some(name).filter(|n| !n.ends_with(':'))
        } else if let Some(rest) = t.strip_prefix("not ok ") {
            // node --test, tap: "not ok 3 - rejects a zero rate"
            rest.split_once(" - ")
                .map(|(_, n)| n.trim())
                .filter(|n| !n.contains("# TODO") && !n.contains("# SKIP"))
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

/// Whether a failing test's name points into the text red added: its last segment (the test
/// function or case title) appears there.
pub fn named_in(name: &str, added: &str) -> bool {
    let leaf = [" › ", " > ", "::"]
        .iter()
        .fold(name, |n, sep| n.rsplit(sep).next().unwrap_or(n));
    let leaf = leaf.split('[').next().unwrap_or(leaf).trim();
    let mut candidates = vec![leaf.to_owned()];
    for sep in ['/', '.'] {
        if let Some((_, tail)) = leaf.rsplit_once(sep) {
            candidates.push(tail.to_owned());
        }
    }
    let spaced: Vec<String> = candidates.iter().map(|c| c.replace('_', " ")).collect();
    candidates.extend(spaced);
    candidates
        .iter()
        .any(|c| c.chars().count() >= 3 && added.contains(c.as_str()))
}

/// What red's test run shows against the run before it: how many tests red added and how many
/// of them fail, and why (`assertion`, `missing_code` when they do not build, `test_error`
/// otherwise: the output cannot be read, or a failure cannot be tied to the tests red wrote).
/// Counts come from the runner; when the tests do not build, from the test markers red added
/// to the files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedCounts {
    pub tests_written: Option<u32>,
    pub tests_failed: Option<u32>,
    pub fail_reason: &'static str,
}

/// What red is judged on, all measured here.
#[derive(Debug, Clone, Copy)]
pub struct RedInput<'a> {
    pub baseline: &'a RunCounts,
    pub after: &'a RunCounts,
    /// The failing tests each run names.
    pub baseline_failing: Option<&'a BTreeSet<String>>,
    pub after_failing: &'a BTreeSet<String>,
    /// Test markers red added, and the lines it added, in the files it changed.
    pub added_markers: u32,
    pub added_text: &'a str,
    /// Red changed test files only (production code is as it was).
    pub only_tests_changed: bool,
    /// The failed build names a file red changed.
    pub output_names_red_file: bool,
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
    if let (Some(total), Some(failed)) = (after.total, after.failed) {
        let written = total.saturating_sub(baseline.total.unwrap_or(0));
        let failing = failed.saturating_sub(baseline.failed.unwrap_or(0));
        let named = (
            complete(inp.baseline_failing, baseline.failed),
            complete(Some(inp.after_failing), after.failed),
        );
        if let (Some(before), Some(now)) = named {
            // Compared by name: a test that fails now and did not before must be one red
            // wrote; an existing test red broke is the wrong reason.
            let new: Vec<&String> = now.difference(before).collect();
            let ours = new.iter().filter(|n| named_in(n, inp.added_text)).count();
            let reason = if ours == new.len() {
                "assertion"
            } else {
                "test_error"
            };
            let ours = u32::try_from(ours).unwrap_or(u32::MAX);
            return RedCounts {
                tests_written: Some(written),
                tests_failed: Some(ours.min(written)),
                fail_reason: reason,
            };
        }
        // No complete names: the counts alone can only be trusted when red left the
        // production code as it was.
        return RedCounts {
            tests_written: Some(written),
            tests_failed: Some(failing.min(written)),
            fail_reason: if failing == 0 || inp.only_tests_changed {
                "assertion"
            } else {
                "test_error"
            },
        };
    }
    // The tests do not build: missing code only when the build was fine before red and the
    // failure is red's (it changed only tests, or the build names a file it changed).
    if after.compile_error
        && inp.added_markers > 0
        && !baseline.compile_error
        && (inp.only_tests_changed || inp.output_names_red_file)
    {
        return RedCounts {
            tests_written: Some(inp.added_markers),
            tests_failed: Some(inp.added_markers),
            fail_reason: "missing_code",
        };
    }
    RedCounts {
        tests_written: None,
        tests_failed: None,
        fail_reason: "test_error",
    }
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
            RedCounts {
                tests_written: Some(3),
                tests_failed: Some(3),
                fail_reason: "assertion"
            }
        );
        // Without names, the counts count only when red left the production code alone.
        let unnamed = BTreeSet::new();
        let inp = input(&base, &after, None, &unnamed);
        assert_eq!(red_counts(&inp).fail_reason, "assertion");
        let inp = RedInput {
            only_tests_changed: false,
            ..input(&base, &after, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).fail_reason, "test_error");

        let broken = counts(None, None, true);
        let inp = RedInput {
            added_markers: 2,
            ..input(&base, &broken, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).fail_reason, "missing_code");
        let unreadable = counts(None, None, false);
        let inp = RedInput {
            added_markers: 2,
            ..input(&base, &unreadable, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).fail_reason, "test_error");
    }

    #[test]
    fn an_existing_test_red_broke_does_not_count_as_a_new_failing_test() {
        // Red adds one test that passes and breaks an existing one: the counts alone would
        // read as one new failing test.
        let base = counts(Some(10), Some(0), false);
        let after = counts(Some(11), Some(1), false);
        let failing = names(&["tests::existing_total"]);
        let inp = RedInput {
            added_text: "#[test]\nfn new_rounding() {}",
            ..input(&base, &after, None, &failing)
        };
        let rc = red_counts(&inp);
        assert_eq!(rc.fail_reason, "test_error");
        assert_eq!(rc.tests_failed, Some(0));
        // A test that already failed before red is not red's either way.
        let base = counts(Some(10), Some(1), false);
        let after = counts(Some(11), Some(2), false);
        let before = names(&["tests::flaky"]);
        let failing = names(&["tests::flaky", "tests::new_rounding"]);
        let inp = RedInput {
            added_text: "#[test]\nfn new_rounding() {}",
            ..input(&base, &after, Some(&before), &failing)
        };
        assert_eq!(red_counts(&inp).fail_reason, "assertion");
        assert_eq!(red_counts(&inp).tests_failed, Some(1));
    }

    #[test]
    fn a_build_failure_is_missing_code_only_when_it_is_reds() {
        let base = counts(Some(10), Some(0), false);
        let broken = counts(None, None, true);
        let unnamed = BTreeSet::new();
        // Red changed production code and the build does not name its files.
        let inp = RedInput {
            added_markers: 2,
            only_tests_changed: false,
            ..input(&base, &broken, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).fail_reason, "test_error");
        let inp = RedInput {
            output_names_red_file: true,
            ..inp
        };
        assert_eq!(red_counts(&inp).fail_reason, "missing_code");
        // The build was already broken before red.
        let base_broken = counts(None, None, true);
        let inp = RedInput {
            added_markers: 2,
            ..input(&base_broken, &broken, None, &unnamed)
        };
        assert_eq!(red_counts(&inp).fail_reason, "test_error");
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
            RedCounts {
                tests_written: Some(2),
                tests_failed: Some(2),
                fail_reason: "assertion"
            }
        );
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
        assert!(named_in(
            "totals › rounds half up",
            "it('rounds half up', () => {"
        ));
        assert!(named_in(
            "tests/test_a.py::test_add[1-2]",
            "def test_add(a, b):"
        ));
        assert!(!named_in("tests::existing_total", "fn new_rounding() {}"));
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
}
