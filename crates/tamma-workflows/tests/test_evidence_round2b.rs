//! Red and its reviewer distinguish newly failing tests from failures already on the branch.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::json;
use tamma_workflows::{
    devruns::{
        coding, receipt::StepReceipt, test_report, trusted, DevBackend, DevDecision, Kind,
        LocalBackend,
    },
    ports::CommandOutcome,
};

fn output(text: &str, passed: bool) -> CommandOutcome {
    CommandOutcome {
        exit_code: Some(if passed { 0 } else { 1 }),
        timed_out: false,
        output_tail: text.into(),
        full_output: None,
        report: None,
    }
}

#[test]
fn red_only_counts_a_new_runner_failure_when_its_name_matches_the_added_test() {
    for (before,after,name,declaration) in [
        ("Tests  1 passed (1)","FAIL  src/invoice.test.ts > billing > applies_tax\nTests  1 failed | 1 passed (2)","src/invoice.test.ts > billing > applies_tax","it('applies_tax', () => {});"),
        ("Passed! - Failed: 0, Passed: 1, Skipped: 0, Total: 1","Failed Billing.Invoice.AppliesTax [12 ms]\nFailed! - Failed: 1, Passed: 1, Skipped: 0, Total: 2","Billing.Invoice.AppliesTax","public void AppliesTax() {}"),
    ]{
        let first=output(before,true);
        let last=output(after,false);
        let baseline=trusted::parse_counts(&first);
        let later=trusted::parse_counts(&last);
        let names=trusted::failing_tests(&last);
        assert_eq!(names.iter().map(String::as_str).collect::<Vec<_>>(),[name]);
        let baseline_failures=trusted::failing_tests(&first);
        let no_guards=std::collections::BTreeSet::new();
        let red=trusted::RedInput{baseline:&baseline,after:&later,baseline_failing:Some(&baseline_failures),baseline_ran:None,
            after_failing:&names,added_markers:1,added_text:declaration,before_text:"",after_text:declaration,only_tests_changed:true,output_names_red_file:true,baseline_rerun:None,guards:&no_guards,after_ran:None};
        let counted=trusted::red_counts(&red);
        assert_eq!(counted,trusted::RedCounts::Counted{written:1,failed:1,reason:trusted::Counted::Assertion},"{later:?}");
        // Not a test red declared: the old test is run again at baseline, where it passes.
        let rerun_needed=trusted::red_counts(&trusted::RedInput{added_text:"fn totals() {}",..red});
        assert_eq!(rerun_needed.reason(),"rerun_needed");
        let passes_at_baseline=trusted::BaselineRerun::Ran{failing:Default::default()};
        let wrong=trusted::red_counts(&trusted::RedInput{added_text:"fn totals() {}",baseline_rerun:Some(&passes_at_baseline),..red});
        assert_eq!(wrong.reason(),"old_test_broke");
        assert!(trusted::refusal_note(&wrong).unwrap().contains(&format!("there before red and now fail: `{name}`")));
    }
}

#[test]
fn a_formatted_failure_report_preserves_the_assertion_after_the_runner_divider() {
    let raw = "● Billing › invoice total\n  ━━━━━━\n  Expected: 15\nTests: 1 failed, 1 total\n";
    let failure = test_report::parse_failures(raw);
    assert_eq!(failure.len(), 1);
    assert_eq!(failure[0].test_name, "Billing › invoice total");
    assert_eq!(failure[0].detail.as_deref(), Some("Expected: 15"));
    let failures = test_report::parse_failures(
        "× billing > invoice total (123 µsec)\n  → Expected: 15\nTests  1 failed (1)",
    );
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].test_name, "billing > invoice total");
    assert_eq!(failures[0].detail.as_deref(), Some("Expected: 15"));
}

#[test]
fn the_local_backend_accepts_a_red_test_change_reason_only_within_the_review_limit() {
    let backend = LocalBackend {
        kind: Kind::Coding,
        wait_secs: 60,
        review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
    };
    let mut green = coding::State::initial(&[], 0);
    green.stage = coding::GREEN.into();
    green.red_tests_sha256 = Some("0".repeat(64));
    let token = serde_json::to_string(&green).unwrap();
    let checks: Vec<_> = coding::required_checks(coding::GREEN).iter().map(|id| json!({"id":id,"status":"done","evidence":"Ran invoice tests and checked the totals."})).collect();
    for count in [coding::MAX_REASON_CHARS, coding::MAX_REASON_CHARS + 1] {
        let reason = "é".repeat(count);
        let receipt: StepReceipt =
            serde_json::from_value(json!({"status":"succeeded","tests_passed":true,
            "coding":{"checks":checks,"red_tests_sha256":"1".repeat(64),"red_change_reason":reason}}))
            .unwrap();
        let response = backend
            .next_step(&token, green.steps + 1, coding::GREEN, &receipt, 0)
            .unwrap();
        let DevDecision::Execute {
            stage_id, brief, ..
        } = response.decision
        else {
            panic!("expected another coding step")
        };
        if count == coding::MAX_REASON_CHARS {
            assert_eq!(stage_id, coding::RED_REVIEW);
            assert!(brief.contains(&reason));
        } else {
            assert_eq!(stage_id, coding::GREEN);
            assert!(!brief.contains(&reason));
        }
    }
}

#[test]
fn a_large_check_log_retains_its_first_failure_locally_and_only_its_tail_in_the_receipt() {
    use std::time::Duration;
    use tamma_workflows::ports::{CommandRunner, ProcessRunner};
    let repo = tempfile::tempdir().unwrap();
    let log = format!(
        "first invoice failure\n{}last invoice summary\n",
        "ordinary log line\n".repeat(4500)
    );
    std::fs::write(repo.path().join("results.txt"), &log).unwrap();
    let runner = ProcessRunner::new(tamma_core::agent_pids::AgentPidRegistry::new());
    let argv = [
        "git",
        "--no-pager",
        "diff",
        "--no-index",
        "--",
        "empty.txt",
        "results.txt",
    ]
    .map(str::to_owned);
    std::fs::write(repo.path().join("empty.txt"), "").unwrap();
    let outcome = runner.run(repo.path(), &argv, Duration::from_secs(15));
    assert_eq!(outcome.exit_code, Some(1), "{outcome:?}");
    assert!(outcome.full_text().contains("+first invoice failure"));
    assert!(outcome.full_text().contains("+last invoice summary"));
    let receipt = serde_json::to_value(outcome).unwrap();
    assert!(receipt["output_tail"]
        .as_str()
        .unwrap()
        .contains("+last invoice summary"));
    assert!(!receipt.to_string().contains("first invoice failure"));
    assert!(receipt.get("full_output").is_none());
}

#[test]
fn an_unavailable_check_reports_the_requested_program_in_the_receipt() {
    use std::time::Duration;
    use tamma_workflows::ports::{CommandRunner, ProcessRunner};
    let repo = tempfile::tempdir().unwrap();
    let runner = ProcessRunner::new(tamma_core::agent_pids::AgentPidRegistry::new());
    let program = "tamma-test-invoice-check-not-installed";
    let result = runner.run(repo.path(), &[program.into()], Duration::from_secs(10));
    assert!(!result.passed());
    assert!(!result.timed_out);
    assert!(result.exit_code.is_none());
    assert!(result.full_text().contains(program), "{result:?}");
}
