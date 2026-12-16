//! Filing deferred review findings (Tam-ma/tamma #745): once per project and title (reused by
//! its hidden marker), scrubbed of credentials and local paths, and `unsupported` where the
//! project's tracker cannot file from this computer.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use tamma_workflows::deferred_issue::{
    command_id, marker, DeferredIssue, Filing, FIX_NEXT, TECH_DEBT,
};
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
fn a_title_is_filed_once_with_its_marker_and_reused_after() {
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
    // The title and body as sent, then the project's hidden marker for the title.
    assert_eq!(filed.title, issue().title);
    assert_eq!(
        filed.body,
        format!(
            "{}\n\n{}",
            issue().body.trim_end(),
            marker("proj", &issue().title)
        )
    );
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
        Filing::Failed { .. }
    ));
    assert!(issues.creates().is_empty());
}

/// Someone else's open issue with the same title and label is not this project's filing: a new
/// one is filed. Another project's filing of the same title is not reused either.
#[test]
fn only_this_projects_marked_filing_is_reused() {
    let h = common::Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    issues.set_serves(Tracker::Linear, false);
    wf.set_issue_tracker(issues.clone());
    let lookalike = tamma_workflows::issues::Issue {
        tracker: Tracker::Github,
        reference: "acme/app#90".into(),
        title: issue().title,
        body: issue().body,
        state: "open".into(),
        labels: issue().labels,
        comments: vec![],
        linked_prs: vec![],
        url: String::new(),
        updated_at: String::new(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    };
    issues.add(lookalike);
    let first = wf.file_deferred_issue("proj", &issue(), "c1", false);
    assert!(
        matches!(first, Filing::Done { reused: false, .. }),
        "{first:?}"
    );
    let other = wf.file_deferred_issue("other-proj", &issue(), "c2", false);
    assert!(
        matches!(other, Filing::Done { reused: false, .. }),
        "{other:?}"
    );
    assert_eq!(issues.creates().len(), 2);
}

/// Title and body are scrubbed before they are posted, whoever called.
#[test]
fn a_filing_posts_no_credential_or_home_path() {
    let h = common::Harness::new();
    let wf = h.open();
    let issues = RecordingIssues::new();
    issues.set_serves(Tracker::Linear, false);
    wf.set_issue_tracker(issues.clone());
    let token = format!("ghp_{}", "x1".repeat(18));
    let raw = DeferredIssue {
        title: format!("Tech debt: retry with {token}"),
        body: format!("Seen in /Users/{}/app/.env\n", "pat-example"),
        ..issue()
    };
    let Filing::Done { number, .. } = wf.file_deferred_issue("proj", &raw, "c1", false) else {
        panic!()
    };
    let filed = issues.issue(&format!("acme/app#{number}")).unwrap();
    for text in [&filed.title, &filed.body] {
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains("pat-example"), "{text}");
    }
}
