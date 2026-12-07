//! v0.1.48 benchmark run gridcalc-sort (wf-01a24d4b-4aee-7698-bc29-b2ab46fdf29b), defect 4:
//! red took 7.2 min (21:54:08-22:01:27) over 4 attempts with 3 refusals (DEVRUN.RUN.STEPPED
//! 7641, 7786, 7943): `old_test_broke` twice, then `tests_already_pass`.
//!
//! Not recorded in the store: Tamma's own test output, the failing names it read, the counts and
//! the refusal notes. Only the closed codes, the changed paths and red's own reports are. So
//! these inputs are rebuilt from what is recorded:
//! - Changed files (ACT.TOOL.COMPLETED `changed`): attempt 1 test/engine,cli,ops (modified),
//!   test/sort,page (created); attempt 2 test/page.test.js only; attempt 3 nothing; attempt 4
//!   test/ops,sort. Never src/, public/ or test/smoke.test.js.
//! - Red's reports (7632, 7777, 7939): 74 tests, 22 pass, 52 fail = 51 new tests + the old smoke
//!   test; 20 old tests; 54 new tests (8103); 3 new tests pass: the TC10 guard, ac19, ac20.
//! - Attempt 2's report: "the `\'` escape stopped Tamma from matching the title"
//!   (test/page.test.js:41), so note 1 named that title.
//! - Attempt 3's report: "In Tamma's run the same test failed with `TypeError: fetch failed`"
//!   (the old smoke test), so note 2 named the smoke test. Attempt 3 changed no file and was not
//!   refused for it: the smoke test passed in Tamma's attempt-3 run. The baseline is measured
//!   once (driver.rs, "measured once, before the first red turn"), so it passed there too.
//!
//! The 19 other old test names and the 50 other new test names are not recorded: they are
//! placeholders here.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use super::*;

/// A plan that marks no guards.
static NO_GUARDS: BTreeSet<String> = BTreeSet::new();
use crate::devruns::store::RunCounts;

const SMOKE: &str = "the server serves the page and refuses paths outside the project";
const PAGE_TITLE: &str = "the sort buttons have titles that name the active cell's column";
/// As written at test/page.test.js:41 in attempt 1 (red's attempt-2 report).
const PAGE_TITLE_ESCAPED: &str =
    r"the sort buttons have titles that name the active cell\'s column";
const PASSING_NEW: [&str; 3] = [
    "a range that is deleted completely still becomes #REF!",
    "ac19_lint_exits_zero",
    "ac20_package_json_unchanged_constraints",
];

fn old_tests() -> BTreeSet<String> {
    let mut s: BTreeSet<String> = (1..=19).map(|i| format!("old test {i}")).collect();
    s.insert(SMOKE.into());
    s
}

/// The 51 new tests that fail: the page title and 50 others.
fn new_failing() -> BTreeSet<String> {
    let mut s: BTreeSet<String> = (1..=50).map(|i| format!("new test {i}")).collect();
    s.insert(PAGE_TITLE.into());
    s
}

/// The lines red added: one `test('…', …)` per new test, the page title written `escaped`.
fn added_text(escaped: bool) -> String {
    let mut out = String::new();
    for n in (1..=50).map(|i| format!("new test {i}")) {
        out.push_str(&format!(
            "test('{n}', () => {{\n  assert.equal(1, 2);\n}});\n"
        ));
    }
    for n in PASSING_NEW {
        out.push_str(&format!("test('{n}', () => {{\n  assert.ok(true);\n}});\n"));
    }
    if escaped {
        out.push_str(&format!(
            "test('{PAGE_TITLE_ESCAPED}', () => {{\n  assert.match(html, /title=/);\n}});\n"
        ));
    } else {
        out.push_str(&format!(
            "test(\"{PAGE_TITLE}\", () => {{\n  assert.match(html, /title=/);\n}});\n"
        ));
    }
    out
}

struct Case {
    baseline: RunCounts,
    after: RunCounts,
    baseline_failing: BTreeSet<String>,
    baseline_ran: BTreeSet<String>,
    after_failing: BTreeSet<String>,
    added: String,
}

impl Case {
    /// `smoke_at_baseline` / `smoke_after`: whether the old smoke test failed in Tamma's run.
    fn new(escaped: bool, smoke_at_baseline: bool, smoke_after: bool) -> Self {
        let mut baseline_failing = BTreeSet::new();
        if smoke_at_baseline {
            baseline_failing.insert(SMOKE.to_owned());
        }
        let mut after_failing = new_failing();
        if smoke_after {
            after_failing.insert(SMOKE.to_owned());
        }
        Case {
            baseline: RunCounts {
                passed: !smoke_at_baseline,
                total: Some(20),
                failed: Some(u32::from(smoke_at_baseline)),
                ..RunCounts::default()
            },
            after: RunCounts {
                passed: false,
                total: Some(74),
                failed: Some(u32::try_from(after_failing.len()).unwrap()),
                ..RunCounts::default()
            },
            baseline_failing,
            baseline_ran: old_tests(),
            after_failing,
            added: added_text(escaped),
        }
    }

    fn counts(&self) -> RedCounts {
        red_counts(&RedInput {
            baseline: &self.baseline,
            after: &self.after,
            baseline_failing: Some(&self.baseline_failing),
            baseline_ran: Some(&self.baseline_ran),
            after_failing: &self.after_failing,
            added_markers: 54,
            added_text: &self.added,
            before_text: "",
            after_text: &self.added,
            only_tests_changed: true,
            output_names_red_file: false,
            baseline_rerun: None,
            guards: &NO_GUARDS,
            after_ran: None,
        })
    }
}

/// Refusal 1's cause, at the component: a single-quoted title with `\'` is the title the runner
/// prints with `'`.
#[test]
fn a1_escaped_quote_title_is_a_declared_test() {
    let declared = declared_tests(&added_text(true));
    assert!(
        declared.exact(PAGE_TITLE),
        "declared: {:?}",
        declared
            .names
            .iter()
            .filter(|n| n.starts_with("the sort"))
            .collect::<Vec<_>>()
    );
}

/// Refusal 1 with the smoke test out of the picture (failing in both runs): the escaped title is
/// red's own new test, so red is counted (and sent back only because 3 new tests pass).
#[test]
fn a1_escaped_title_is_counted_not_old_test_broke() {
    let rc = Case::new(true, true, true).counts();
    assert_eq!(
        rc,
        RedCounts::Counted {
            written: 54,
            failed: 51,
            reason: Counted::Assertion
        }
    );
    assert_eq!(
        red_refusal(&rc, true, true),
        Some(RedRefusal::TestsAlreadyPass {
            passing: 3,
            written: 54
        })
    );
}

/// Refusal 2 as recorded: red changed only its own test files (attempt 2: test/page.test.js),
/// and the old smoke test, whose file and code red never touched, failed in Tamma's run
/// (`fetch failed`) after passing at baseline. With the same files it passed again in attempt 3.
/// That failure is not red's: red must not be sent back as having broken it.
#[test]
fn a2_old_test_red_did_not_touch_failing_is_not_charged_to_red() {
    let rc = Case::new(false, false, true).counts();
    assert!(
        !matches!(
            rc,
            RedCounts::Refused {
                reason: Refusal::OldTestBroke { .. },
                ..
            }
        ),
        "{rc:?}"
    );
}

/// Refusal 3 as recorded (attempt 3: same files as attempt 2, smoke passing): 3 of the 54 new
/// tests pass. Correct under red's rule.
#[test]
fn a3_three_new_tests_passing_is_tests_already_pass() {
    let rc = Case::new(false, false, false).counts();
    assert_eq!(
        red_refusal(&rc, true, true),
        Some(RedRefusal::TestsAlreadyPass {
            passing: 3,
            written: 54
        })
    );
}
