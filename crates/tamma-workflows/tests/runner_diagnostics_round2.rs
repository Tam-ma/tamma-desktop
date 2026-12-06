//! The repair agent reads the bounded failure summary after a noisy runner exits.
#![allow(clippy::disallowed_types)]
use tamma_workflows::devruns::test_report::{format_report, MAX_REPORT_BYTES};

#[test]
fn runner_specific_diagnostics_survive_truncation_without_losing_the_test_name() {
    let cases = [
        (
            "test checks::total ... FAILED\n---- checks::total stderr ----\n\ninvoice total was zero\nfailures:\n    checks::total\ntest result: FAILED",
            "checks::total: invoice total was zero",
        ),
        (
            "___ test_totals ___\nE   invoice total was zero\n=== short test summary info ===\nFAILED invoices.py::test_totals",
            "invoices.py::test_totals: invoice total was zero",
        ),
        (
            "TAP version 13\nnot ok 1 - invoice total\n  ---\n  name: \"AssertionError\"\n  error: \"invoice total was zero\"\n  ...\n1..1",
            "invoice total: AssertionError: invoice total was zero",
        ),
    ];
    let passing = "passing test\n".repeat(600);
    for (diagnostic, expected) in cases {
        let log = format!("{passing}{diagnostic}\n{passing}");
        let report = format_report(&log, None);
        let (summary, _) = report
            .split_once("## Output head")
            .expect("truncated report");
        assert!(summary.contains("## Failed tests (1)"));
        assert!(summary.contains(expected), "{summary}");
        assert!(report.len() <= MAX_REPORT_BYTES);
    }
}
