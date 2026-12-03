//! The values the coding and debug flows trust, computed by Desktop from the real test run and
//! the files on disk, never taken from the model's reply: the test counts, whether the tests
//! and the linter pass, which files red wrote and their hash, and the signs that a fix masks
//! the symptom.

use std::collections::BTreeMap;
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

/// What red's test run shows against the run before it: how many tests red added and how many
/// of them fail, and why (`assertion`, `missing_code` when they do not build, `test_error`
/// when the output cannot be read). Counts come from the runner; when the tests do not build,
/// from the test markers red added to the files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedCounts {
    pub tests_written: Option<u32>,
    pub tests_failed: Option<u32>,
    pub fail_reason: &'static str,
}

pub fn red_counts(baseline: &RunCounts, after: &RunCounts, added_markers: u32) -> RedCounts {
    if let (Some(total), Some(failed)) = (after.total, after.failed) {
        let written = total.saturating_sub(baseline.total.unwrap_or(0));
        let failing = failed.saturating_sub(baseline.failed.unwrap_or(0));
        return RedCounts {
            tests_written: Some(written),
            tests_failed: Some(failing.min(written)),
            fail_reason: "assertion",
        };
    }
    if after.compile_error && added_markers > 0 {
        return RedCounts {
            tests_written: Some(added_markers),
            tests_failed: Some(added_markers),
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

/// The ways a diff hides the symptom instead of removing the cause, read from the diff itself
/// (`skipped_test`, `weakened_test`, `catch_all`). A deleted test file or a removed assertion
/// weakens the tests; an added skip marker skips one; an empty catch swallows the failure.
pub fn masking_in_diff(diff: &str) -> Vec<String> {
    let mut found: Vec<&str> = Vec::new();
    let mut file = String::new();
    let mut deleting_file = false;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            file = rest.split(" b/").next().unwrap_or_default().to_owned();
            deleting_file = false;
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
        let test_file = is_test_path(&file);
        if let Some(added) = line.strip_prefix('+') {
            let t = added.trim();
            let skip = t.starts_with("#[ignore")
                || t.contains(".skip(")
                || t.starts_with("xit(")
                || t.starts_with("xdescribe(")
                || t.contains("@pytest.mark.skip")
                || t.contains("@unittest.skip")
                || t.contains("t.Skip(")
                || t.starts_with("@Disabled")
                || t.contains("[Fact(Skip");
            if skip {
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
        } else if let Some(removed) = line.strip_prefix('-') {
            if test_file && !deleting_file {
                let t = removed.trim();
                let assertion = t.starts_with("assert")
                    || t.contains("expect(")
                    || t.contains("assert_eq!")
                    || t.contains("assert!(")
                    || t.contains("Assert.")
                    || t.contains("self.assert");
                if assertion {
                    found.push("weakened_test");
                }
            }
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
        let none = parse_counts(&out(1, "something went wrong"));
        assert_eq!((none.total, none.failed), (None, None));
    }

    #[test]
    fn red_counts_come_from_the_run_not_the_model() {
        let base = RunCounts {
            passed: true,
            total: Some(10),
            failed: Some(0),
            compile_error: false,
        };
        let after = RunCounts {
            passed: false,
            total: Some(13),
            failed: Some(3),
            compile_error: false,
        };
        assert_eq!(
            red_counts(&base, &after, 0),
            RedCounts {
                tests_written: Some(3),
                tests_failed: Some(3),
                fail_reason: "assertion"
            }
        );
        let broken = RunCounts {
            passed: false,
            total: None,
            failed: None,
            compile_error: true,
        };
        assert_eq!(red_counts(&base, &broken, 2).fail_reason, "missing_code");
        let unreadable = RunCounts {
            passed: false,
            ..RunCounts::default()
        };
        assert_eq!(red_counts(&base, &unreadable, 2).fail_reason, "test_error");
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
