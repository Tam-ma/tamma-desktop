//! v0.1.48 benchmark run roombook-move (wf-01a24d75-86dc-7570-bc92-32ac5bc1bf15): red was refused
//! twice, both in `DEVRUN.RUN.STEPPED` of the coding runs:
//!
//! - seq 2153 (22:57:54, cycle 1, red attempt 1): `redRefused: old_test_broke`,
//!   `rerunReason: wrong_fail_reason`. Red had written 73 new tests in 9 new files and changed no
//!   existing test file. Red's own run (report seq 2139): 95 tests, 16 pass, 79 fail; "79 minus the
//!   6 existing HTTP tests that fail with EPERM on listen leaves 73". The 6 old tests are in
//!   test/api.test.js and test/series-api.test.js, files red never touched; the sandbox refuses
//!   `listen` (`EPERM`) in every test run of this machine, Tamma's included.
//! - seq 3367 (23:27:55, cycle 2, red attempt 1): `redRefused: tests_already_pass`. Red wrote 7
//!   tests (report seq 3362): 3 fail on assertions (ac32 gap, ac31 message, ac30 reload) and 4 pass:
//!   an ac32 boundary test (an ambiguous fall-back time is still sent) and three tests for the
//!   plan's constraint criteria, test/acceptance.test.js: ac27 (the old test files are unchanged),
//!   ac33 (the required scenarios are covered) and ac34 (`npm run lint` exits 0).
//!
//! Not recorded in the store: Tamma's own test output, the names it read, its counts and the
//! refusal notes. The inputs below are rebuilt from the agents' reports; the old tests' names are
//! placeholders (`old test N`, `old http test N`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use super::*;
use crate::devruns::store::RunCounts;

/// A plan that marks no guards.
static NO_GUARDS: BTreeSet<String> = BTreeSet::new();

const OLD_PASSING: u32 = 16;
const OLD_HTTP: u32 = 6;
const NEW: u32 = 73;

fn old_ran() -> BTreeSet<String> {
    let mut s: BTreeSet<String> = (1..=OLD_PASSING).map(|i| format!("old test {i}")).collect();
    s.extend((1..=OLD_HTTP).map(|i| format!("old http test {i}")));
    s
}

fn old_http() -> BTreeSet<String> {
    (1..=OLD_HTTP)
        .map(|i| format!("old http test {i}"))
        .collect()
}

fn new_failing() -> BTreeSet<String> {
    (1..=NEW).map(|i| format!("new test {i}")).collect()
}

fn added_text() -> String {
    (1..=NEW)
        .map(|i| format!("test('new test {i}', () => {{\n  assert.equal(1, 2);\n}});\n"))
        .collect()
}

/// Red's test run against the run before it. `http_at_baseline`: whether the 6 old HTTP tests
/// (`listen EPERM`) already failed in the run before red; `rerun`: the old tests' re-run at
/// baseline, once red's counts asked for it.
fn counts(http_at_baseline: bool, rerun: Option<&BaselineRerun>) -> RedCounts {
    let baseline_failing = if http_at_baseline {
        old_http()
    } else {
        BTreeSet::new()
    };
    let mut after_failing = new_failing();
    after_failing.extend(old_http());
    let text = added_text();
    red_counts(&RedInput {
        baseline: &RunCounts {
            passed: !http_at_baseline,
            total: Some(OLD_PASSING + OLD_HTTP),
            failed: Some(u32::from(http_at_baseline) * OLD_HTTP),
            ..RunCounts::default()
        },
        after: &RunCounts {
            passed: false,
            total: Some(OLD_PASSING + OLD_HTTP + NEW),
            failed: Some(OLD_HTTP + NEW),
            ..RunCounts::default()
        },
        baseline_failing: Some(&baseline_failing),
        baseline_ran: Some(&old_ran()),
        after_failing: &after_failing,
        added_markers: NEW,
        added_text: &text,
        before_text: "",
        after_text: &text,
        only_tests_changed: true,
        output_names_red_file: false,
        baseline_rerun: rerun,
        guards: &NO_GUARDS,
        after_ran: None,
    })
}

/// Refusal 1, the case the run's own machine allows: the 6 old HTTP tests fail with `listen EPERM`
/// in the run before red as well, so they are not newly failing. Red is counted: 73 written, 73
/// failing. (Holds today; it keeps the fix for the case below from breaking it.)
#[test]
fn r1_old_tests_that_fail_in_the_environment_before_red_too_are_not_red_s() {
    assert!(
        matches!(
            counts(true, None),
            RedCounts::Counted {
                written: 73,
                failed: 73,
                ..
            }
        ),
        "{:?}",
        counts(true, None)
    );
}

/// Refusal 1 as the store shows it: 6 old tests in files red never touched (api.test.js,
/// series-api.test.js: "No existing test file was changed") fail with `listen EPERM` in red's run
/// and passed in the run before it. Red's counts ask for the old tests to run once more at
/// baseline instead of refusing red.
#[test]
fn r1_old_tests_in_untouched_files_failing_ask_for_a_rerun_at_baseline() {
    assert_eq!(
        counts(false, None),
        RedCounts::RerunNeeded {
            written: NEW,
            old_failing: old_http().into_iter().collect(),
        }
    );
    assert_eq!(counts(false, None).reason(), "rerun_needed");
}

/// The re-run at baseline fails the same 6 tests (`listen EPERM` there too): they are the
/// environment's (`environment_failure`), and red is counted, 73 written and 73 failing.
#[test]
fn r1_old_tests_failing_at_baseline_too_are_the_environment_s() {
    let rerun = BaselineRerun::Ran {
        failing: old_http(),
    };
    assert_eq!(
        counts(false, Some(&rerun)),
        RedCounts::Counted {
            written: NEW,
            failed: NEW,
            reason: Counted::Assertion,
        }
    );
}

/// The re-run at baseline passes them: red broke them (`old_test_broke`), naming the 6.
#[test]
fn r1_old_tests_passing_at_baseline_are_old_test_broke() {
    let rerun = BaselineRerun::Ran {
        failing: BTreeSet::new(),
    };
    let rc = counts(false, Some(&rerun));
    assert_eq!(rc.reason(), "old_test_broke");
    assert_eq!(rc.undeclared().len(), 6, "{rc:?}");
}

/// The re-run could not be made (no scratch checkout, no dependency folders): red is judged as
/// before, `old_test_broke`.
#[test]
fn r1_a_skipped_rerun_is_old_test_broke() {
    let rerun = BaselineRerun::Skipped {
        reason: "checkout_failed",
        detail: "the scratch checkout could not be made".into(),
    };
    let rc = counts(false, Some(&rerun));
    assert_eq!(rc.reason(), "old_test_broke");
    assert_eq!(rc.undeclared().len(), 6, "{rc:?}");
}

/// A re-run whose failing list does not match its own count is not trusted: skipped.
#[test]
fn an_incomplete_baseline_rerun_is_skipped() {
    let out = crate::ports::CommandOutcome {
        exit_code: Some(1),
        timed_out: false,
        output_tail: "test result: FAILED. 3 passed; 2 failed; 0 ignored\n".into(),
        full_output: None,
        report: None,
    };
    assert!(matches!(
        BaselineRerun::from_outcome(&out),
        BaselineRerun::Skipped { .. }
    ));
}

/// Refusal 2 as the store shows it: 7 tests written, 3 fail on assertions, 4 pass. Three of the
/// four are tests for the plan's constraint criteria (ac27, ac33, ac34, test/acceptance.test.js),
/// which pass before and after the change because they check what must not change. The plan
/// marks them `"constraint": true`, so they are guards: not written failing tests, and not named
/// as already passing. Red is refused for 1 of 4 (the ac32 boundary test), not 4 of 7.
#[test]
fn r2_guards_the_plan_marks_are_not_counted_as_already_passing() {
    const GUARDS: [&str; 3] = [
        "ac27_existing_tests_unchanged",
        "ac33_required_scenarios_covered",
        "ac34_npm_test_and_lint_pass",
    ];
    const FAILING: [&str; 3] = [
        "ac30_reload_keeps_the_move",
        "ac31_message_names_the_clash",
        "ac32_gap_is_refused",
    ];
    const BOUNDARY: &str = "ac32_ambiguous_fall_back_time_is_sent";
    let plan = serde_json::json!({"acceptanceTests": [
        {"criterion": "AC-27", "test": GUARDS[0], "constraint": true},
        {"criterion": "AC-30", "test": FAILING[0]},
        {"criterion": "AC-31", "test": FAILING[1]},
        {"criterion": "AC-32", "test": FAILING[2]},
        {"criterion": "AC-33", "test": GUARDS[1], "constraint": true},
        {"criterion": "AC-34", "test": GUARDS[2], "constraint": true},
    ]});
    let guards = plan_guards(&plan);
    assert_eq!(guards.len(), 3);
    let text: String = FAILING
        .iter()
        .chain(GUARDS.iter())
        .chain([BOUNDARY].iter())
        .map(|n| format!("test('{n}', () => {{\n  assert.ok(check());\n}});\n"))
        .collect();
    let after_failing: BTreeSet<String> = FAILING.iter().map(|n| (*n).to_owned()).collect();
    let baseline_failing = BTreeSet::new();
    let ran = old_ran();
    let inp = RedInput {
        baseline: &RunCounts {
            passed: true,
            total: Some(22),
            failed: Some(0),
            ..RunCounts::default()
        },
        after: &RunCounts {
            passed: false,
            total: Some(29),
            failed: Some(3),
            ..RunCounts::default()
        },
        baseline_failing: Some(&baseline_failing),
        baseline_ran: Some(&ran),
        after_failing: &after_failing,
        added_markers: 7,
        added_text: &text,
        before_text: "",
        after_text: &text,
        only_tests_changed: true,
        output_names_red_file: false,
        baseline_rerun: None,
        guards: &guards,
        after_ran: None,
    };
    let rc = red_counts(&inp);
    assert_eq!(
        rc,
        RedCounts::Counted {
            written: 4,
            failed: 3,
            reason: Counted::Assertion,
        }
    );
    assert_eq!(
        red_refusal(&rc, true, true),
        Some(RedRefusal::TestsAlreadyPass {
            passing: 1,
            written: 4
        })
    );
    assert_eq!(passing_new_tests(&inp), vec![BOUNDARY.to_owned()]);
}

/// After green, a guard that fails is named in the note green's next attempt gets.
#[test]
fn a_guard_failing_after_green_is_named() {
    let guards = BTreeSet::from(["ac34_npm_test_and_lint_pass".to_owned()]);
    let failing = BTreeSet::from([
        "test/acceptance.test.js > ac34_npm_test_and_lint_pass".to_owned(),
        "ac30_reload_keeps_the_move".to_owned(),
    ]);
    let names = failing_guards(&guards, &failing);
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(failing_guards_note(&names).contains("ac34_npm_test_and_lint_pass"));
    assert!(failing_guards(&BTreeSet::new(), &failing).is_empty());
}

/// Red's counts for 2 new tests (`ac1_sorts` failing, `ac2_keeps_order` passing) and the guard
/// `ac27_files_unchanged`, written as `guard_text` (and named as `baseline_ran` and `after_ran`
/// give). The runner counts only the 2 real new tests.
fn guard_case(
    guard_text: &str,
    baseline_ran: &BTreeSet<String>,
    after_ran: Option<&BTreeSet<String>>,
) -> (RedCounts, Option<RedRefusal>) {
    let guards = BTreeSet::from(["ac27_files_unchanged".to_owned()]);
    let text = format!(
        "test('ac1_sorts', () => {{\n  assert.ok(sort());\n}});\ntest('ac2_keeps_order', () => {{\n  assert.ok(true);\n}});\n{guard_text}"
    );
    let failing = BTreeSet::from(["ac1_sorts".to_owned()]);
    let none = BTreeSet::new();
    let total_before = u32::try_from(baseline_ran.len()).unwrap();
    let rc = red_counts(&RedInput {
        baseline: &RunCounts {
            passed: true,
            total: Some(total_before),
            failed: Some(0),
            ..RunCounts::default()
        },
        after: &RunCounts {
            passed: false,
            total: Some(total_before + 2),
            failed: Some(1),
            ..RunCounts::default()
        },
        baseline_failing: Some(&none),
        baseline_ran: Some(baseline_ran),
        after_failing: &failing,
        added_markers: 3,
        added_text: &text,
        before_text: "",
        after_text: &text,
        only_tests_changed: true,
        output_names_red_file: false,
        baseline_rerun: None,
        guards: &guards,
        after_ran,
    });
    let refusal = red_refusal(&rc, true, true);
    (rc, refusal)
}

fn ten_old() -> BTreeSet<String> {
    (1..=10).map(|i| format!("old test {i}")).collect()
}

const ONE_OF_TWO_PASS: Option<RedRefusal> = Some(RedRefusal::TestsAlreadyPass {
    passing: 1,
    written: 2,
});

/// A guard only in a comment is not a test the run counted: it must not hide `ac2_keeps_order`,
/// a new test that already passes.
#[test]
fn a_commented_guard_does_not_hide_a_passing_test() {
    let (rc, refusal) = guard_case(
        "// test('ac27_files_unchanged', () => {});\n",
        &ten_old(),
        None,
    );
    assert_eq!(refusal, ONE_OF_TWO_PASS, "{rc:?}");
}

/// A helper function named like the guard is not a test.
#[test]
fn a_helper_named_like_a_guard_does_not_hide_a_passing_test() {
    let (rc, refusal) = guard_case("fn ac27_files_unchanged() {}\n", &ten_old(), None);
    assert_eq!(refusal, ONE_OF_TWO_PASS, "{rc:?}");
}

/// A guard that ran before red, under its suite's name, is an old test red declared again: it
/// is not one red wrote.
#[test]
fn a_guard_that_ran_before_red_under_a_suite_name_is_not_written_by_red() {
    let mut ran = ten_old();
    ran.insert("acceptance > ac27_files_unchanged".to_owned());
    let (rc, refusal) = guard_case(
        "test('ac27_files_unchanged', () => {\n  assert.ok(same());\n});\n",
        &ran,
        None,
    );
    assert_eq!(refusal, ONE_OF_TWO_PASS, "{rc:?}");
}

/// When red's run names each test it ran, a declared guard it did not run is not written.
#[test]
fn a_guard_red_s_run_did_not_run_is_not_written() {
    let after: BTreeSet<String> = ten_old()
        .into_iter()
        .chain(["ac1_sorts".to_owned(), "ac2_keeps_order".to_owned()])
        .collect();
    let (rc, refusal) = guard_case(
        "test('ac27_files_unchanged', () => {\n  assert.ok(same());\n});\n",
        &ten_old(),
        Some(&after),
    );
    assert_eq!(refusal, ONE_OF_TWO_PASS, "{rc:?}");
}

/// A guard red wrote that its run ran is taken out of the tests red wrote: 2 written, 1 passing.
#[test]
fn a_guard_red_wrote_and_ran_is_not_counted() {
    let text = "test('ac27_files_unchanged', () => {\n  assert.ok(same());\n});\n";
    let guards = BTreeSet::from(["ac27_files_unchanged".to_owned()]);
    let full = format!(
        "test('ac1_sorts', () => {{\n  assert.ok(sort());\n}});\ntest('ac2_keeps_order', () => {{\n  assert.ok(true);\n}});\n{text}"
    );
    let failing = BTreeSet::from(["ac1_sorts".to_owned()]);
    let none = BTreeSet::new();
    let old = ten_old();
    let after: BTreeSet<String> = old
        .iter()
        .cloned()
        .chain(
            [
                "ac1_sorts",
                "ac2_keeps_order",
                "acceptance > ac27_files_unchanged",
            ]
            .map(str::to_owned),
        )
        .collect();
    let rc = red_counts(&RedInput {
        baseline: &RunCounts {
            passed: true,
            total: Some(10),
            failed: Some(0),
            ..RunCounts::default()
        },
        after: &RunCounts {
            passed: false,
            total: Some(13),
            failed: Some(1),
            ..RunCounts::default()
        },
        baseline_failing: Some(&none),
        baseline_ran: Some(&old),
        after_failing: &failing,
        added_markers: 3,
        added_text: &full,
        before_text: "",
        after_text: &full,
        only_tests_changed: true,
        output_names_red_file: false,
        baseline_rerun: None,
        guards: &guards,
        after_ran: Some(&after),
    });
    assert_eq!(red_refusal(&rc, true, true), ONE_OF_TWO_PASS, "{rc:?}");
}

/// A re-run that hit its time limit did not finish: skipped, not read as passing.
#[test]
fn a_timed_out_baseline_rerun_is_skipped() {
    let out = crate::ports::CommandOutcome {
        exit_code: None,
        timed_out: true,
        output_tail: "test result: ok. 3 passed; 0 failed; 0 ignored\n".into(),
        full_output: None,
        report: None,
    };
    assert_eq!(
        BaselineRerun::from_outcome(&out),
        BaselineRerun::Skipped {
            reason: "timed_out",
            detail: "the run at baseline hit its time limit".into(),
        }
    );
}
