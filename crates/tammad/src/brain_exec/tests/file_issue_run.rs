//! The daemon's `file_issue` step against the test forge: the issue lands in the run's own
//! repository, scrubbed, with this project's marker; the same filing sent again reuses it; a
//! different title files a new one.

use super::*;
use tamma_brain_client::protocol::{FileIssueCall, FileIssueCodeComment, ModelTier, StepDirective};
use tamma_workflows::deferred_issue::marker;
use tokio_util::sync::CancellationToken;

/// The project the test world's runs belong to.
const PROJECT: &str = "billing";

fn call(title: &str, body: &str) -> ExactCall {
    ExactCall::FileIssue(FileIssueCall {
        kind: "tech-debt".into(),
        title: title.into(),
        body: body.into(),
        labels: vec!["tech-debt".into(), "tamma:p2".into()],
        doc_location_hint: "none".into(),
        code_comment: FileIssueCodeComment {
            prefix: "TECH-DEBT".into(),
            sites: vec![],
        },
        when: "fix_next".into(),
        finding_ids: vec!["sum_order".into()],
    })
}

fn directive() -> StepDirective {
    StepDirective {
        step_id: "file_issue".into(),
        step_seq: 4,
        stage_id: "file_issue".into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        role: Role::Orchestrator,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: String::new(),
        acceptance_checks: vec![],
        exact_calls: vec![],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: String::new(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        accepts_action_outcomes: Vec::new(),
        prompt: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_issue_step_files_in_the_runs_repository_scrubbed_and_reuses_its_own_filing() {
    let w = super::triage_run::world().await;
    let forge = crate::workflow_issues::tests::fx_for(PROJECT);
    w.wf.set_issue_sources(crate::workflow_issues::issue_sources(
        crate::workflow_issues::ConnectorIssues {
            workspace: forge.issues.workspace.clone(),
            connectors: forge.issues.connectors.clone(),
        },
    ));
    let repo = forge.ctx.repo_path.clone().unwrap();
    w.wf.set_project_folder(Arc::new(move |_| Ok(Some(repo.clone()))));
    let exec = w.executor("acme/app#7");
    let directive = directive();
    let cancel = CancellationToken::new();
    let ctx = StepContext {
        run_id: "run-file-1",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };
    // Built at run time, so no secret scanner mistakes the test for a leak.
    let token = format!("ghp_{}", "x1".repeat(18));
    let title = format!("Tech debt: retry with {token}");
    let body = format!("## Findings\nSeen in /Users/{}/app/.env\n", "pat-example");

    let first = exec.execute(&ctx, &call(&title, &body));
    assert_eq!(first.status, CallStatus::Succeeded, "{first:?}");
    let filed = first.filed_issue.clone().unwrap();
    assert!(!filed.reused);
    // In the run's own repository, opened by the project's account, scrubbed.
    let issue = forge.fake.gh_issue("acme/app", filed.number).unwrap();
    assert_eq!(issue.author, "alice");
    for text in [&issue.title, &issue.body] {
        assert!(!text.contains(&token), "{text}");
        assert!(!text.contains("pat-example"), "{text}");
    }
    assert!(
        issue.body.ends_with(&marker(PROJECT, &issue.title)),
        "{}",
        issue.body
    );
    assert!(forge.fake.gh_issue("other/secret", filed.number).is_none());

    // The same step sent again in the same run (a retry before the server took the first
    // answer) files nothing new and lists the issue once.
    let replay = exec.execute(&ctx, &call(&title, &body));
    assert_eq!(
        replay.filed_issue.as_ref().map(|f| f.number),
        Some(filed.number)
    );

    // The same filing sent again (another run) reuses the open issue.
    let ctx2 = StepContext {
        run_id: "run-file-2",
        ..ctx
    };
    let again = exec.execute(&ctx2, &call(&title, &body));
    let reused = again.filed_issue.clone().unwrap();
    assert!(reused.reused, "{again:?}");
    assert_eq!(reused.number, filed.number);
    assert!(forge.fake.gh_issue("acme/app", filed.number + 1).is_none());

    // A different title is a different filing.
    let other = exec.execute(&ctx2, &call("Tech debt: another finding", &body));
    let other = other.filed_issue.unwrap();
    assert!(!other.reused);
    assert_ne!(other.number, filed.number);

    // Each run's result lists the issues it filed or reused, in order, and the step's local
    // result carries `data.filed_issue` for a later step that reads it.
    let wf_id = exec.workflow.as_ref().unwrap().workflow_id.clone();
    let row = w.wf.workflow_status(json!({"workflow_id": wf_id})).unwrap();
    let runs = &row["outputs"]["cloud_runs"];
    let numbers = |run: &str| -> Vec<(u64, bool)> {
        runs[run]["filed_issues"]
            .as_array()
            .unwrap_or_else(|| panic!("{run}: {runs}"))
            .iter()
            .map(|f| {
                (
                    f["number"].as_u64().unwrap(),
                    f["reused"].as_bool().unwrap(),
                )
            })
            .collect()
    };
    assert_eq!(numbers("run-file-1"), [(filed.number, false)]);
    assert_eq!(
        numbers("run-file-2"),
        [(filed.number, true), (other.number, false)]
    );
    let kept =
        w.wf.cloud_step_output_by_stage(&wf_id, "run-file-1", &directive.stage_id)
            .unwrap()
            .unwrap();
    let kept: serde_json::Value = serde_json::from_str(&kept.text).unwrap();
    assert_eq!(kept["status"], "done", "{kept}");
    assert_eq!(
        kept["data"]["filed_issue"]["number"], filed.number,
        "{kept}"
    );
}
