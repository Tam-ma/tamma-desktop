//! #1008: a step's call refused because one of its checks ran out of time says so, from the
//! classification that refused it, instead of "outside the approved project worktree". The
//! deadline is already past when the call is decided: no sleep, no load.

use super::shell_approvals::{bash, node_repo, step_policy};
use super::*;
use tokio_util::sync::CancellationToken;

/// `policy` with its walk deadline already past: every check that looks at the clock stops.
fn out_of_time(
    policy: &tamma_providers::approvals::ReadPolicy,
) -> tamma_providers::approvals::ReadPolicy {
    tamma_providers::approvals::ReadPolicy {
        walk_deadline: Some(std::time::Instant::now()),
        ..policy.clone()
    }
}

#[test]
fn a_read_whose_check_ran_out_of_time_is_refused_as_that() {
    let (_dir, repo) = node_repo();
    let quiet = step_policy(true, Some(&repo));
    let call = bash("git diff --check");

    // With time, the read is in the step's bounds and nothing ran out of time.
    let with_time = quiet.classify("", "", Some(&repo), &call);
    assert!(
        with_time.out_of_time.is_none(),
        "a check ran out of time with no deadline set"
    );
    assert!(
        super::super::bounded_classification(&quiet, Some(&repo), &call).is_some(),
        "`git diff --check` in the run's repository is not in the step's bounds"
    );

    // Past its deadline, a check stops and fails closed, and the classification says which.
    let late = out_of_time(&quiet);
    let classified = late.classify("", "", Some(&repo), &call);
    let check = classified
        .out_of_time
        .expect("a check past its deadline did not say it ran out of time");

    let reason = match decide_tool_call(
        &Weak::new(),
        None,
        &late,
        Some(&repo),
        &CancellationToken::new(),
        &call,
        CheckConfinement::Sandboxed,
    ) {
        ApprovalDecision::Deny { reason } => reason,
        ApprovalDecision::AllowOnce => panic!("a call whose check ran out of time was allowed"),
    };
    assert!(
        reason.starts_with("Refused: Tamma could not check this call in time"),
        "the refusal does not say time ran out: {reason}"
    );

    // The reason is the refusing classification's, never a second one's.
    assert_eq!(
        refusal_reason(&late, Some(&repo), &call, Some(&classified)),
        out_of_time_refusal(check),
    );
}

#[test]
fn a_held_call_whose_check_ran_out_of_time_is_refused_as_that() {
    let (_dir, repo) = node_repo();
    let late = out_of_time(&step_policy(true, Some(&repo)));
    let classified = late.classify("", "", Some(&repo), &bash("git diff --check"));
    let check = classified
        .out_of_time
        .expect("a check past its deadline did not say it ran out of time");
    let winning =
        tamma_decide::decision::DecisionModule::with_rules(late.dial).preview(&classified.request);
    assert_eq!(
        held_refusal_message(
            &classified.request,
            &winning,
            classified.reason,
            classified.out_of_time,
        ),
        out_of_time_refusal(check),
    );
}
