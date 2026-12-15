//! Filing deferred review findings (Tam-ma/tamma #745): once per title, posted as given, and
//! `unsupported` where the project's tracker cannot file from this computer.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use tamma_workflows::deferred_issue::{command_id, DeferredIssue, Filing, FIX_NEXT, TECH_DEBT};
use tamma_workflows::issues::{RecordingIssues, Tracker};

fn issue() -> DeferredIssue {
    DeferredIssue {
        kind: TECH_DEBT.into(),
        title: "Tech debt: self-review findings sum_order in \"Add CSV export\"".into(),
        body: "## Findings\n- `sum_order` (minor, plan)\n\n@someone <b>as given</b>\n".into(),
        labels: vec![TECH_DEBT.into(), "tamma:p2".into()],
        when: FIX_NEXT.into(),
        finding_ids: vec!["sum_order".into()],
    }
}

#[test]
fn a_title_is_filed_once_as_given_and_reused_after() {
    let h = common::Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    issues.set_serves(Tracker::Linear, false);
    wf.set_issue_tracker(issues.clone());
    let cmd = command_id("run-1", &issue().title);
    let first = wf.file_deferred_issue("proj", &issue(), &cmd, false);
    let Filing::Done {
        number,
        reused,
        doc_location,
        ..
    } = first
    else {
        panic!("{first:?}")
    };
    assert!(!reused);
    assert_eq!(doc_location, "none");
    let creates = issues.creates();
    assert_eq!(creates.len(), 1);
    let filed = issues.issue(&format!("acme/app#{number}")).unwrap();
    // Posted as given: nothing added to the title or the body.
    assert_eq!(filed.title, issue().title);
    assert_eq!(filed.body, issue().body);
    assert_eq!(filed.labels, ["tech-debt", "tamma:p2"]);
    // Another run's deferral with the same title reuses the open issue.
    let again = wf.file_deferred_issue(
        "proj",
        &issue(),
        &command_id("run-2", &issue().title),
        false,
    );
    assert_eq!(
        again,
        Filing::Done {
            number,
            url: None,
            reused: true,
            doc_location: "none"
        }
    );
    assert_eq!(issues.creates().len(), 1);
}

#[test]
fn a_tracker_that_cannot_file_from_here_is_unsupported() {
    let h = common::Harness::new();
    let wf = h.open();
    // A Linear tracker is the create target; filing there is not offered yet.
    let linear = RecordingIssues::new();
    wf.set_issue_tracker(linear.clone());
    assert_eq!(
        wf.file_deferred_issue("proj", &issue(), "c1", false),
        Filing::Unsupported
    );
    // No tracker at all.
    let none = RecordingIssues::new();
    none.set_serves(Tracker::Linear, false);
    none.set_serves(Tracker::Github, false);
    wf.set_issue_tracker(none.clone());
    assert_eq!(
        wf.file_deferred_issue("proj", &issue(), "c2", false),
        Filing::Unsupported
    );
    assert!(linear.creates().is_empty() && none.creates().is_empty());
}

#[test]
fn a_call_outside_the_closed_values_is_never_filed() {
    let h = common::Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    issues.set_serves(Tracker::Linear, false);
    wf.set_issue_tracker(issues.clone());
    let bad = DeferredIssue {
        labels: vec![TECH_DEBT.into(), "urgent".into()],
        ..issue()
    };
    assert!(matches!(
        wf.file_deferred_issue("proj", &bad, "c", false),
        Filing::Failed(_)
    ));
    assert!(issues.creates().is_empty());
}
