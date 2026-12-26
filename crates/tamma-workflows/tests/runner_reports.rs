//! #593: red, green and verify read which tests exist, ran, failed, passed or were skipped from
//! the test runner's own machine-readable report, and fall back to the output heuristics only
//! for a runner with no reporter. Each fixture project has one passing, one failing, one
//! skipped test and one test inside a disabled block (which a source scan counts and the
//! runner never runs).
//!
//! Each runner is played by a fixture runner that receives the exact argv Tamma builds, checks
//! the reporter flags it was given, and writes the runner's report where those flags say (or
//! prints it, for runners that report on their output). `node --test` and `go test` also run
//! for real when they are installed.

// Checking whether a runner is installed spawns it directly, outside a run.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tamma_workflows::devruns::runner_report::{self, Runner};
use tamma_workflows::devruns::trusted;
use tamma_workflows::ports::{CommandOutcome, CommandRunner, ProcessRunner};

type Respond = dyn Fn(&Path, &[String]) -> (i32, String) + Send + Sync;

/// Plays a runner: answers the argv it is given with an exit code and its output.
struct Fixture {
    respond: Box<Respond>,
    calls: std::sync::Mutex<Vec<Vec<String>>>,
}

impl fmt::Debug for Fixture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Fixture")
    }
}

impl Fixture {
    fn new(respond: impl Fn(&Path, &[String]) -> (i32, String) + Send + Sync + 'static) -> Self {
        Fixture {
            respond: Box::new(respond),
            calls: Default::default(),
        }
    }
}

impl CommandRunner for Fixture {
    fn run(&self, cwd: &Path, argv: &[String], _timeout: Duration) -> CommandOutcome {
        self.calls.lock().unwrap().push(argv.to_vec());
        let (code, out) = (self.respond)(cwd, argv);
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: out,
            full_output: None,
            report: None,
        }
    }
}

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

fn names(a: &[&str]) -> BTreeSet<String> {
    a.iter().map(|s| (*s).to_owned()).collect()
}

/// The value of `--flag=value` (or `--flag value`) in `argv`.
fn flag(argv: &[String], name: &str) -> PathBuf {
    for (i, a) in argv.iter().enumerate() {
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return PathBuf::from(v);
        }
        if a == name {
            return PathBuf::from(&argv[i + 1]);
        }
    }
    panic!("{name} not in {argv:?}");
}

/// Every file under `root`, relative, so a test can show the run left the worktree as it was.
fn tree(root: &Path) -> BTreeSet<PathBuf> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeSet<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            out.insert(p.strip_prefix(root).unwrap().to_path_buf());
            if p.is_dir() {
                walk(&p, root, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

/// A fixture project: `files` written under a fresh folder.
fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let p = dir.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

struct Expect<'a> {
    runner: &'a str,
    passed: &'a [&'a str],
    failed: &'a [&'a str],
    skipped: &'a [&'a str],
}

/// The run's counts, names and pass, fail and skip state come from the report, match the
/// runner, and every record says so.
fn assert_from_report(out: &CommandOutcome, root: &Path, e: &Expect) {
    assert_eq!(
        runner_report::source_of(out),
        ("report", Some(e.runner)),
        "{}",
        out.output_tail
    );
    let counts = trusted::parse_counts(out);
    let total = e.passed.len() + e.failed.len() + e.skipped.len();
    assert_eq!(counts.total, Some(total as u32));
    assert_eq!(counts.failed, Some(e.failed.len() as u32));
    assert_eq!(counts.source.as_deref(), Some("report"));
    assert_eq!(trusted::failing_tests(out), names(e.failed));
    assert_eq!(trusted::skipped_tests(out), names(e.skipped));
    let mut all = names(e.passed);
    all.extend(names(e.failed));
    all.extend(names(e.skipped));
    assert_eq!(trusted::ran_tests(out), all);
    let m = trusted::measured_inputs(out, root);
    assert_eq!(m["source"], "report");
    assert_eq!(m["runner"], e.runner);
    assert_eq!(m["passing"], serde_json::json!(e.passed));
    assert_eq!(m["skipped"], serde_json::json!(e.skipped));
    let event = trusted::measured_counts(&m);
    assert_eq!(event["source"], "report");
    assert_eq!(event["runner"], e.runner);
    // No test from the disabled block, whatever its name.
    assert!(!trusted::ran_tests(out)
        .iter()
        .any(|n| n.contains("disabled")));
}

/// The source-line count a scan of the test file gives: it counts the disabled test too.
fn scanned(root: &Path, file: &str) -> u32 {
    trusted::test_markers(&std::fs::read_to_string(root.join(file)).unwrap())
}

const VITEST_SRC: &str = r#"import { describe, it, expect } from 'vitest'

describe('totals', () => {
  it('passes', () => expect(1).toBe(1))
  it('fails', () => expect(1).toBe(2))
  it.skip('skipped', () => {})
  if (false) {
    it('disabled', () => {})
  }
})
"#;

fn jest_style_report(skip_status: &str) -> String {
    serde_json::json!({
        "numTotalTests": 3,
        "numFailedTests": 1,
        "testResults": [{
            "name": "/abs/src/totals.test.ts",
            "status": "failed",
            "assertionResults": [
                {"ancestorTitles": ["totals"], "title": "passes", "fullName": "totals passes", "status": "passed"},
                {"ancestorTitles": ["totals"], "title": "fails", "fullName": "totals fails", "status": "failed"},
                {"ancestorTitles": ["totals"], "title": "skipped", "fullName": "totals skipped", "status": skip_status}
            ]
        }]
    })
    .to_string()
}

#[test]
fn vitest_counts_come_from_its_json_report() {
    let root = project(&[
        ("package.json", r#"{"scripts":{"test":"vitest run"}}"#),
        ("src/totals.test.ts", VITEST_SRC),
    ]);
    let before = tree(root.path());
    let runner = Fixture::new(|cwd, argv| {
        assert_eq!(&argv[..3], &["npm", "test", "--"]);
        assert!(argv.contains(&"--reporter=default".to_owned()));
        assert!(argv.contains(&"--reporter=json".to_owned()));
        let file = flag(argv, "--outputFile.json");
        assert!(
            !file.starts_with(cwd),
            "the report goes outside the worktree"
        );
        std::fs::write(file, jest_style_report("skipped")).unwrap();
        (1, " ✓ src/totals.test.ts > totals > passes\n × src/totals.test.ts > totals > fails\n Test Files  1 failed (1)\n      Tests  1 failed | 1 passed | 1 skipped (3)\n".into())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["npm", "test"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "vitest",
            passed: &["totals › passes"],
            failed: &["totals › fails"],
            skipped: &["totals › skipped"],
        },
    );
    // The scan counts `passes`, `fails` and the disabled test; the runner ran no disabled test.
    assert_eq!(scanned(root.path(), "src/totals.test.ts"), 3);
    assert_eq!(tree(root.path()), before, "the worktree is as it was");
    assert_eq!(runner.calls.lock().unwrap().len(), 1);
}

#[test]
fn jest_counts_come_from_its_json_report() {
    let root = project(&[(
        "src/totals.test.js",
        &VITEST_SRC.replace("from 'vitest'", "from '@jest/globals'"),
    )]);
    let before = tree(root.path());
    let runner = Fixture::new(|cwd, argv| {
        assert_eq!(&argv[..2], &["npx", "jest"]);
        assert!(argv.contains(&"--json".to_owned()));
        let file = flag(argv, "--outputFile");
        assert!(!file.starts_with(cwd));
        std::fs::write(file, jest_style_report("pending")).unwrap();
        (
            1,
            "Tests:       1 failed, 1 skipped, 1 passed, 3 total\n".into(),
        )
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["npx", "jest"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "jest",
            passed: &["totals › passes"],
            failed: &["totals › fails"],
            skipped: &["totals › skipped"],
        },
    );
    assert_eq!(scanned(root.path(), "src/totals.test.js"), 3);
    assert_eq!(tree(root.path()), before);
}

const PYTEST_SRC: &str = r#"import pytest


def test_passes():
    assert 1 == 1


def test_fails():
    assert 1 == 2


@pytest.mark.skip(reason="later")
def test_skipped():
    pass


if False:
    def test_disabled():
        pass
"#;

#[test]
fn pytest_counts_come_from_its_junit_xml() {
    let root = project(&[("tests/test_totals.py", PYTEST_SRC)]);
    let before = tree(root.path());
    let runner = Fixture::new(|cwd, argv| {
        assert_eq!(&argv[..3], &["python3", "-m", "pytest"]);
        assert!(argv.windows(2).any(|w| w == ["-o", "junit_family=xunit1"]));
        let file = flag(argv, "--junitxml");
        assert!(!file.starts_with(cwd));
        std::fs::write(
            file,
            r#"<?xml version="1.0" encoding="utf-8"?><testsuites><testsuite name="pytest" errors="0" failures="1" skipped="1" tests="3"><testcase classname="tests.test_totals" name="test_passes" file="tests/test_totals.py" line="3" time="0.001" /><testcase classname="tests.test_totals" name="test_fails" file="tests/test_totals.py" line="7" time="0.001"><failure message="assert 1 == 2">def test_fails():
&gt;       assert 1 == 2</failure></testcase><testcase classname="tests.test_totals" name="test_skipped" file="tests/test_totals.py" line="11" time="0.000"><skipped type="pytest.skip" message="later">tests/test_totals.py:11: later</skipped></testcase></testsuite></testsuites>"#,
        )
        .unwrap();
        (1, "FAILED tests/test_totals.py::test_fails - assert 1 == 2\n==== 1 failed, 1 passed, 1 skipped in 0.02s ====\n".into())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["python3", "-m", "pytest"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "pytest",
            passed: &["tests/test_totals.py::test_passes"],
            failed: &["tests/test_totals.py::test_fails"],
            skipped: &["tests/test_totals.py::test_skipped"],
        },
    );
    // The scan counts all four `def test_` lines, the disabled one included.
    assert_eq!(scanned(root.path(), "tests/test_totals.py"), 4);
    assert_eq!(tree(root.path()), before);
}

const NODE_SRC: &str = r#"const test = require('node:test');
const assert = require('node:assert');

test('passes', () => {});
test('fails', () => { assert.equal(1, 2); });
test.skip('skipped', () => {});
if (false) {
  test('disabled', () => {});
}
"#;

#[test]
fn node_test_counts_come_from_its_junit_report() {
    let root = project(&[("totals.test.js", NODE_SRC)]);
    let before = tree(root.path());
    let runner = Fixture::new(|cwd, argv| {
        // Node's options go before its test files.
        assert_eq!(argv[1], "--test");
        assert_eq!(argv.last().unwrap(), "totals.test.js");
        let file = argv
            .iter()
            .filter_map(|a| a.strip_prefix("--test-reporter-destination="))
            .find(|d| *d != "stdout")
            .map(PathBuf::from)
            .unwrap();
        assert!(!file.starts_with(cwd));
        std::fs::write(
            file,
            r#"<?xml version="1.0" encoding="utf-8"?>
<testsuites>
	<testcase name="passes" time="0.000463" classname="test" file="/abs/totals.test.js"/>
	<testcase name="fails" time="0.000507" classname="test" file="/abs/totals.test.js" failure="1 == 2">
		<failure type="testCodeFailure" message="1 == 2">AssertionError</failure>
	</testcase>
	<testcase name="skipped" time="0.000045" classname="test" file="/abs/totals.test.js">
		<skipped type="skipped" message="true"/>
	</testcase>
	<!-- tests 3 -->
</testsuites>"#,
        )
        .unwrap();
        (1, "✔ passes (0.3ms)\n✖ fails (0.4ms)\n﹣ skipped (0.1ms) # SKIP\nℹ tests 3\nℹ suites 0\nℹ pass 1\nℹ fail 1\nℹ cancelled 0\nℹ skipped 1\nℹ todo 0\nℹ duration_ms 9\n".into())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["node", "--test", "totals.test.js"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "node",
            passed: &["passes"],
            failed: &["fails"],
            skipped: &["skipped"],
        },
    );
    assert_eq!(scanned(root.path(), "totals.test.js"), 3);
    assert_eq!(tree(root.path()), before);
}

const GO_SRC: &str = r#"package totals

import "testing"

func TestPasses(t *testing.T) {}

func TestFails(t *testing.T) { t.Fatal("1 != 2") }

func TestSkipped(t *testing.T) { t.Skip("later") }

/*
func TestDisabled(t *testing.T) {}
*/
"#;

#[test]
fn go_counts_come_from_its_json_events() {
    let root = project(&[
        ("go.mod", "module example.com/totals\n\ngo 1.21\n"),
        ("totals_test.go", GO_SRC),
    ]);
    let before = tree(root.path());
    let runner = Fixture::new(|_, argv| {
        assert_eq!(argv, ["go", "test", "-json", "./..."]);
        let ev = |action: &str, test: &str, output: &str| {
            serde_json::json!({"Action": action, "Package": "example.com/totals", "Test": test, "Output": output}).to_string()
        };
        let lines = [
            ev("run", "TestPasses", "=== RUN   TestPasses\n"),
            ev("pass", "TestPasses", "--- PASS: TestPasses (0.00s)\n"),
            ev("run", "TestFails", "=== RUN   TestFails\n"),
            ev("fail", "TestFails", "--- FAIL: TestFails (0.00s)\n"),
            ev("run", "TestSkipped", "=== RUN   TestSkipped\n"),
            ev("skip", "TestSkipped", "--- SKIP: TestSkipped (0.00s)\n"),
            serde_json::json!({"Action": "fail", "Package": "example.com/totals", "Output": "FAIL\texample.com/totals\t0.01s\n"}).to_string(),
        ];
        (1, lines.join("\n") + "\n")
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["go", "test", "./..."]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "go",
            passed: &["TestPasses"],
            failed: &["TestFails"],
            skipped: &["TestSkipped"],
        },
    );
    // The output reads as `go test -v` prints it, not as the events.
    assert!(
        out.output_tail.contains("--- FAIL: TestFails"),
        "{}",
        out.output_tail
    );
    assert!(!out.output_tail.contains("\"Action\""));
    assert_eq!(scanned(root.path(), "totals_test.go"), 4);
    assert_eq!(tree(root.path()), before);
}

const DOTNET_SRC: &str = r#"using Xunit;

public class TotalsTests
{
    [Fact]
    public void Passes() { }

    [Fact]
    public void Fails() { Assert.Equal(1, 2); }

    [Fact(Skip = "later")]
    public void Skipped() { }

#if false
    [Fact]
    public void Disabled() { }
#endif
}
"#;

#[test]
fn dotnet_counts_come_from_its_trx_report() {
    let root = project(&[("Totals.Tests/TotalsTests.cs", DOTNET_SRC)]);
    let before = tree(root.path());
    let runner = Fixture::new(|cwd, argv| {
        assert!(argv.windows(2).any(|w| w == ["--logger", "trx"]));
        let folder = flag(argv, "--results-directory");
        assert!(!folder.starts_with(cwd));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("me_host_2026-12-07_10_00_00.trx"),
            r#"<?xml version="1.0" encoding="utf-8"?>
<TestRun id="1" name="run" xmlns="http://microsoft.com/schemas/VisualStudio/TeamTest/2010">
  <Results>
    <UnitTestResult testId="a" testName="TotalsTests.Passes" outcome="Passed" />
    <UnitTestResult testId="b" testName="TotalsTests.Fails" outcome="Failed"><Output><ErrorInfo><Message>Assert.Equal() Failure</Message></ErrorInfo></Output></UnitTestResult>
    <UnitTestResult testId="c" testName="TotalsTests.Skipped" outcome="NotExecuted" />
  </Results>
</TestRun>"#,
        )
        .unwrap();
        (
            1,
            "Failed!  - Failed:     1, Passed:     1, Skipped:     1, Total:     3\n".into(),
        )
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["dotnet", "test"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "dotnet",
            passed: &["TotalsTests.Passes"],
            failed: &["TotalsTests.Fails"],
            skipped: &["TotalsTests.Skipped"],
        },
    );
    assert_eq!(scanned(root.path(), "Totals.Tests/TotalsTests.cs"), 4);
    assert_eq!(tree(root.path()), before);
}

const RUST_SRC: &str = r#"#[cfg(test)]
mod tests {
    #[test]
    fn passes() {}

    #[test]
    fn fails() {
        assert_eq!(1, 2);
    }

    #[test]
    #[ignore = "later"]
    fn skipped() {}

    #[cfg(any())]
    mod disabled {
        #[test]
        fn disabled() {}
    }
}
"#;

#[test]
fn cargo_test_counts_come_from_libtest_results() {
    let root = project(&[("src/lib.rs", RUST_SRC)]);
    let before = tree(root.path());
    let runner = Fixture::new(|_, argv| {
        // Stable cargo has no JSON reporter: the command runs as given.
        assert_eq!(argv, ["cargo", "test"]);
        (101, "running 3 tests\ntest tests::passes ... ok\ntest tests::skipped ... ignored, later\ntest tests::fails ... FAILED\n\nfailures:\n\n---- tests::fails stdout ----\nassertion failed\n\nfailures:\n    tests::fails\n\ntest result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n".into())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["cargo", "test"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "cargo",
            passed: &["tests::passes"],
            failed: &["tests::fails"],
            skipped: &["tests::skipped"],
        },
    );
    assert_eq!(scanned(root.path(), "src/lib.rs"), 4);
    assert_eq!(tree(root.path()), before);
}

#[test]
fn nextest_counts_come_from_its_status_lines() {
    let root = project(&[("src/lib.rs", RUST_SRC)]);
    let runner = Fixture::new(|_, argv| {
        assert_eq!(argv, ["cargo", "nextest", "run", "--status-level=all"]);
        (100, "    Starting 2 tests across 1 binary (1 test skipped)\n        PASS [   0.004s] totals tests::passes\n        FAIL [   0.005s] totals tests::fails\n        SKIP [         ] totals tests::skipped\n------------\n     Summary [   0.010s] 2 tests run: 1 passed, 1 failed, 1 skipped\n".into())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["cargo", "nextest", "run"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "nextest",
            passed: &["tests::passes"],
            failed: &["tests::fails"],
            skipped: &["tests::skipped"],
        },
    );
}

const JAVA_SRC: &str = r#"import org.junit.jupiter.api.*;

class TotalsTest {
    @Test
    void passes() {}

    @Test
    void fails() { Assertions.assertEquals(1, 2); }

    @Disabled("later")
    @Test
    void skipped() {}

    /*
    @Test
    void disabled() {}
    */
}
"#;

#[test]
fn maven_counts_come_from_the_junit_xml_it_writes() {
    let root = project(&[
        ("pom.xml", "<project/>"),
        ("src/test/java/TotalsTest.java", JAVA_SRC),
    ]);
    let runner = Fixture::new(|cwd, argv| {
        assert_eq!(argv, ["mvn", "-q", "test"]);
        // Maven writes its own JUnit XML under target/ (Tamma adds nothing).
        let dir = cwd.join("target/surefire-reports");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("TEST-TotalsTest.xml"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="TotalsTest" tests="3" failures="1" errors="0" skipped="1">
  <testcase name="passes" classname="TotalsTest" time="0.001"/>
  <testcase name="fails" classname="TotalsTest" time="0.002"><failure message="expected: &lt;1&gt; but was: &lt;2&gt;" type="org.opentest4j.AssertionFailedError"/></testcase>
  <testcase name="skipped" classname="TotalsTest" time="0"><skipped message="later"/></testcase>
</testsuite>"#,
        )
        .unwrap();
        (
            1,
            "[ERROR] Tests run: 3, Failures: 1, Errors: 0, Skipped: 1\n".into(),
        )
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["mvn", "-q", "test"]),
        Duration::from_secs(5),
    );
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "junit",
            passed: &["TotalsTest.passes"],
            failed: &["TotalsTest.fails"],
            skipped: &["TotalsTest.skipped"],
        },
    );
    assert_eq!(scanned(root.path(), "src/test/java/TotalsTest.java"), 4);
}

#[test]
fn a_runner_with_no_reporter_falls_back_to_the_heuristic_and_says_so() {
    let root = project(&[(
        "run-tests.sh",
        "#!/bin/sh\necho '  1 passing'\necho '  1 failing'\nexit 1\n",
    )]);
    let runner = Fixture::new(|_, argv| {
        assert_eq!(argv, ["sh", "run-tests.sh"], "nothing is added");
        (1, "  1 passing (3ms)\n  1 failing\n".into())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["sh", "run-tests.sh"]),
        Duration::from_secs(5),
    );
    assert!(out.report.is_none());
    assert_eq!(runner_report::source_of(&out), ("heuristic", None));
    let counts = trusted::parse_counts(&out);
    assert_eq!((counts.total, counts.failed), (Some(2), Some(1)));
    assert_eq!(counts.source.as_deref(), Some("heuristic"));
    let m = trusted::measured_inputs(&out, root.path());
    assert_eq!(m["source"], "heuristic");
    assert_eq!(m["runner"], serde_json::Value::Null);
    assert_eq!(trusted::measured_counts(&m)["source"], "heuristic");
}

#[test]
fn a_runner_that_rejects_the_reporter_flag_runs_again_as_given() {
    let root = project(&[("tests/test_totals.py", PYTEST_SRC)]);
    let runner = Fixture::new(|_, argv| {
        if argv.iter().any(|a| a.starts_with("--junitxml")) {
            (4, "ERROR: usage: pytest [options]\npytest: error: unrecognized arguments: --junitxml\n".into())
        } else {
            (1, "FAILED tests/test_totals.py::test_fails - assert 1 == 2\n==== 1 failed, 1 passed, 1 skipped in 0.02s ====\n".into())
        }
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["pytest"]),
        Duration::from_secs(5),
    );
    let calls = runner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1], ["pytest"]);
    assert_eq!(runner_report::source_of(&out), ("heuristic", None));
    assert_eq!(trusted::parse_counts(&out).failed, Some(1));
    assert_eq!(
        trusted::failing_tests(&out),
        names(&["tests/test_totals.py::test_fails"])
    );
}

/// A run's report feeds red's verdict: the counts, the new test that already passes and the
/// skipped one (never named as passing).
#[test]
fn red_is_judged_on_the_reports() {
    let root = project(&[("package.json", r#"{"scripts":{"test":"vitest run"}}"#)]);
    let report = |tests: &[(&str, &str)]| {
        serde_json::json!({"testResults": [{"name": "a.test.ts", "status": "passed", "assertionResults":
            tests.iter().map(|(t, s)| serde_json::json!({"ancestorTitles": ["totals"], "title": t, "status": s})).collect::<Vec<_>>()
        }]})
        .to_string()
    };
    let run = |tests: Vec<(&'static str, &'static str)>| {
        let body = report(&tests);
        let failed = tests.iter().any(|(_, s)| *s == "failed");
        let runner = Fixture::new(move |_, argv| {
            std::fs::write(flag(argv, "--outputFile.json"), &body).unwrap();
            (i32::from(failed), String::new())
        });
        runner_report::run_with_report(
            &runner,
            root.path(),
            &argv(&["npm", "test"]),
            Duration::from_secs(5),
        )
    };
    let before = run(vec![("old", "passed")]);
    let after = run(vec![
        ("old", "passed"),
        ("fails", "failed"),
        ("passes", "passed"),
        ("skipped", "skipped"),
    ]);
    let baseline = trusted::parse_counts(&before);
    let now = trusted::parse_counts(&after);
    let baseline_failing = trusted::failing_tests(&before);
    let baseline_ran = trusted::ran_tests(&before);
    let after_failing = trusted::failing_tests(&after);
    let after_ran = trusted::ran_tests(&after);
    let guards = BTreeSet::new();
    let inp = trusted::RedInput {
        baseline: &baseline,
        after: &now,
        baseline_failing: Some(&baseline_failing),
        baseline_ran: Some(&baseline_ran),
        after_failing: &after_failing,
        added_markers: 0,
        added_text: "",
        before_text: "",
        after_text: "",
        only_tests_changed: true,
        output_names_red_file: false,
        baseline_rerun: None,
        guards: &guards,
        after_ran: Some(&after_ran),
    };
    let rc = trusted::red_counts(&inp);
    assert_eq!(rc.tests_written(), Some(3));
    assert_eq!(rc.tests_failed(), Some(1));
    assert_eq!(
        trusted::report_passing_new(&after, &baseline, Some(&baseline_ran), &guards),
        Some(vec!["totals › passes".to_owned()])
    );
    let note = trusted::red_note(&rc, &inp, &after_ran, &trusted::skipped_tests(&after)).unwrap();
    assert!(note.contains("totals › passes"), "{note}");
    assert!(
        !note.contains("skipped"),
        "a skipped test never passed: {note}"
    );
}

fn installed(program: &str, arg: &str) -> bool {
    std::process::Command::new(program)
        .arg(arg)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// `node --test` for real, when node is installed.
#[test]
fn real_node_test_run_reports_through_junit() {
    if !installed("node", "--version") {
        eprintln!("node is not installed; skipped");
        return;
    }
    let root = project(&[("totals.test.js", NODE_SRC)]);
    let before = tree(root.path());
    let runner = ProcessRunner::new(tamma_core::agent_pids::AgentPidRegistry::new());
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["node", "--test", "totals.test.js"]),
        Duration::from_secs(60),
    );
    if out.report.is_none() {
        // A node too old for the junit reporter: read by heuristics, and said so.
        eprintln!("this node has no junit reporter; read by heuristics");
        assert_eq!(runner_report::source_of(&out), ("heuristic", None));
        return;
    }
    assert_eq!(out.report.as_ref().unwrap().runner, Runner::Node);
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "node",
            passed: &["passes"],
            failed: &["fails"],
            skipped: &["skipped"],
        },
    );
    assert_eq!(tree(root.path()), before);
}

/// `go test` for real, when go is installed.
#[test]
fn real_go_test_run_reports_through_json() {
    if !installed("go", "version") {
        eprintln!("go is not installed; skipped");
        return;
    }
    let root = project(&[
        ("go.mod", "module example.com/totals\n\ngo 1.21\n"),
        ("totals_test.go", GO_SRC),
    ]);
    let before = tree(root.path());
    let runner = ProcessRunner::new(tamma_core::agent_pids::AgentPidRegistry::new());
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["go", "test", "./..."]),
        Duration::from_secs(120),
    );
    if runner_report::source_of(&out).0 != "report" {
        // A sandbox with no Go build cache: nothing to read the runner with here.
        eprintln!("go could not run here: {}", out.output_tail);
        return;
    }
    assert_from_report(
        &out,
        root.path(),
        &Expect {
            runner: "go",
            passed: &["TestPasses"],
            failed: &["TestFails"],
            skipped: &["TestSkipped"],
        },
    );
    assert_eq!(tree(root.path()), before);
}

/// JUnit XML an earlier maven run left behind is not this run's report.
#[test]
fn a_stale_maven_report_is_never_read_as_this_runs() {
    let stale = r#"<testsuite name="OldTest"><testcase name="old" classname="OldTest"><failure message="x"/></testcase></testsuite>"#;
    let root = project(&[
        ("pom.xml", "<project/>"),
        ("target/surefire-reports/TEST-OldTest.xml", stale),
    ]);
    // This run wrote nothing new: no report, read by heuristics.
    let runner = Fixture::new(|_, _| (1, "[ERROR] COMPILATION ERROR\n".into()));
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["mvn", "test"]),
        Duration::from_secs(5),
    );
    assert_eq!(runner_report::source_of(&out), ("heuristic", None));
    assert!(trusted::failing_tests(&out).is_empty());
    // This run wrote its own file: only that one is read.
    let runner = Fixture::new(|cwd, _| {
        std::fs::write(
            cwd.join("target/surefire-reports/TEST-NewTest.xml"),
            r#"<testsuite name="NewTest"><testcase name="fresh" classname="NewTest"><failure message="x"/></testcase></testsuite>"#,
        )
        .unwrap();
        (1, String::new())
    });
    let out = runner_report::run_with_report(
        &runner,
        root.path(),
        &argv(&["mvn", "test"]),
        Duration::from_secs(5),
    );
    assert_eq!(runner_report::source_of(&out), ("report", Some("junit")));
    assert_eq!(trusted::failing_tests(&out), names(&["NewTest.fresh"]));
}

/// Only the named test files run, and only where Tamma can tell the command names none itself.
#[test]
fn a_command_is_narrowed_to_test_files_only_when_it_names_nothing_itself() {
    use tamma_workflows::devruns::runner_report::only_files;
    let dir = tempfile::tempdir().unwrap();
    let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
    let files = ["tests/a.test.js".to_owned()];
    let narrowed = |line: &str| only_files(dir.path(), &words(line), &files).map(|v| v.join(" "));
    let script = |line: &str| {
        let text = serde_json::json!({"scripts": {"test": line}}).to_string();
        std::fs::write(dir.path().join("package.json"), text).unwrap();
    };
    for (given, expected) in [
        ("node --test", "node --test tests/a.test.js"),
        ("npx vitest run", "npx vitest run tests/a.test.js"),
        (
            "npx jest --ci",
            "npx jest --ci --runTestsByPath tests/a.test.js",
        ),
        (
            "python3 -m pytest -q",
            "python3 -m pytest -q tests/a.test.js",
        ),
    ] {
        assert_eq!(narrowed(given).as_deref(), Some(expected));
    }
    for whole in [
        "node --test tests/b.test.js",
        "npx vitest run --config v.ts",
        "pytest tests",
        "cargo test",
        "go test ./...",
        "make test",
    ] {
        assert_eq!(narrowed(whole), None, "{whole}");
    }
    script("node --test");
    assert_eq!(
        narrowed("npm test").as_deref(),
        Some("npm test -- tests/a.test.js")
    );
    assert_eq!(narrowed("npm test -- --watch"), None);
    script("tsc && node --test");
    assert_eq!(narrowed("npm test"), None);
    // A file named like a flag is never passed on.
    let flag = ["--eval=1".to_owned()];
    assert_eq!(only_files(dir.path(), &words("node --test"), &flag), None);
}

/// One test alone, by a pattern in which every character that is not plain stands for any one.
#[test]
fn a_command_is_narrowed_to_one_test_by_a_plain_pattern() {
    use tamma_workflows::devruns::runner_report::only_test;
    let dir = tempfile::tempdir().unwrap();
    let (file, title) = ("tests/a.test.js", "it's \"5 > 4\" & $HOME");
    let one = |command: &str| {
        only_test(dir.path(), &argv(&[command, "--test"]), file, title, title)
            .and_then(|v| v.into_iter().nth(2))
    };
    assert_eq!(
        one("node").as_deref(),
        Some("--test-name-pattern=it.s .5 . 4. . .HOME")
    );
    let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
    let run = |line: &str, file: &str, name: &str, title: &str| {
        only_test(dir.path(), &words(line), file, name, title).map(|v| v.join(" "))
    };
    assert_eq!(
        run("npx vitest run", file, "sum › adds", "adds").as_deref(),
        Some("npx vitest run --testNamePattern=adds tests/a.test.js")
    );
    assert_eq!(
        run("npx jest", file, "adds", "adds").as_deref(),
        Some("npx jest --testNamePattern=adds --runTestsByPath tests/a.test.js")
    );
    assert_eq!(
        run(
            "pytest -q",
            "tests/test_a.py",
            "tests/test_a.py::TestX::test_b[1]",
            "test_b"
        )
        .as_deref(),
        Some("pytest -q tests/test_a.py::TestX::test_b")
    );
    // Its file is not known, its text only at run time, or the runner takes no file.
    assert_eq!(run("pytest", "tests/test_a.py", "test_b", "test_b"), None);
    assert_eq!(run("npx jest", file, "adds 1", "adds ${n}"), None);
    assert_eq!(run("cargo test", "tests/a.rs", "adds", "adds"), None);
}

/// A runner that rejects the reporter's flags is run again: with the whole limit as ever, or,
/// for a caller with one limit for both, in what is left of it.
#[test]
fn the_run_without_the_reporter_stays_within_one_limit_only_when_asked() {
    #[derive(Debug, Default)]
    struct Rejects(std::sync::Mutex<Vec<Duration>>);
    impl CommandRunner for Rejects {
        fn run(&self, _: &Path, _: &[String], timeout: Duration) -> CommandOutcome {
            self.0.lock().unwrap().push(timeout);
            std::thread::sleep(Duration::from_millis(200));
            CommandOutcome {
                exit_code: Some(4),
                timed_out: false,
                output_tail: "error: unrecognized arguments: --junitxml".into(),
                full_output: None,
                report: None,
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    let limit = Duration::from_secs(5);
    let command = argv(&["pytest"]);
    let runner = Rejects::default();
    runner_report::run_with_report(&runner, root.path(), &command, limit);
    assert_eq!(*runner.0.lock().unwrap(), [limit, limit]);

    let runner = Rejects::default();
    runner_report::run_with_report_within(&runner, root.path(), &command, limit, &|| false);
    let given = runner.0.lock().unwrap().clone();
    assert_eq!((given.len(), given[0]), (2, limit));
    // The first run took 200 ms, give or take a tick of the system's timer.
    assert!(given[1] <= limit - Duration::from_millis(100), "{given:?}");
}
