//! The implement stage's `commit-tree` goes through the staged-secret guard (PR 4): a secret
//! file in the reviewed tree ends the run `blocked-secret` before anything is committed,
//! reviewed or pushed, and no event names the file.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;
use tamma_workflows::ports::ImplementPhase;

const CANARY: &str = "canary-name-secret.env";

#[test]
fn a_secret_in_the_implemented_tree_is_never_committed() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/greeting.rs", "#[test] fn greets() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[
            ("src/greeting.rs", "pub fn greet() {}\n"),
            (CANARY, "TOKEN=canary-value\n"),
        ],
    );
    h.runner.outcomes(&[false, true]);
    let main = common::git(&repo, &["rev-parse", "HEAD"]);
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj",
                   "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                   "title": "Add greeting"}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let run = common::status(&wf, id);
    assert_eq!(run["status"], "failed", "{run}");
    let failure = &run["escalation"];
    assert_eq!(failure["code"], "REPO.BLOCKED_SECRET", "{failure}");
    assert_eq!(failure["details"]["outcome"], "blocked-secret");
    assert_eq!(failure["details"]["step_id"], "hygiene-check");
    assert_eq!(failure["details"]["counts"]["secret"], 1);
    assert!(run["outputs"]["implement"]["head"].is_null(), "{run}");
    assert!(h.forge.performed().is_empty(), "nothing pushed");
    assert_eq!(common::git(&repo, &["rev-parse", "HEAD"]), main);

    let failed = h.events_of("WORKFLOW.RUN.FAILED");
    assert_eq!(failed[0]["failure"]["code"], "REPO.BLOCKED_SECRET");
    for ty in h.event_types() {
        for event in h.events_of(&ty) {
            assert!(!event.to_string().contains(CANARY), "{ty}: {event}");
        }
    }
}

/// A forge whose push the staged-secret guard stops, as the real push's range check does.
#[derive(Debug, Default)]
struct GuardedForge {
    calls: std::sync::Mutex<Vec<String>>,
}

impl tamma_workflows::ports::Forge for GuardedForge {
    fn perform(
        &self,
        req: &tamma_workflows::ports::EffectRequest,
    ) -> Result<serde_json::Value, tamma_workflows::ports::PortError> {
        use tamma_git::hygiene::{guard, ChangeSet, ChangedPath, Guarded};
        self.calls.lock().unwrap().push(req.action_key.clone());
        let range = ChangeSet {
            entries: vec![ChangedPath {
                path: CANARY.into(),
                mode: "100644".into(),
                blob: "0".repeat(40),
                deleted: false,
            }],
        };
        let Err(tamma_git::GitError::SecretBlocked(b)) = guard(&range, Guarded::Push) else {
            panic!("the guard must stop a secret");
        };
        Err(tamma_workflows::ports::PortError {
            reason: Some(tamma_git::hygiene::BLOCKED_SECRET_CODE.into()),
            message: "blocked-secret: a secret file would be committed or pushed, so nothing was"
                .into(),
            retryable: false,
            outcome_unknown: false,
            data: Some(b.data()),
        })
    }

    fn reconcile(&self, _effect_key: &str) -> Option<serde_json::Value> {
        None
    }
}

#[test]
fn a_push_the_guard_stops_ends_the_run_blocked_secret() {
    let (h, repo) = Harness::new().with_git();
    let forge = std::sync::Arc::new(GuardedForge::default());
    let mut cfg = h.config();
    cfg.ports.forge = forge.clone();
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        std::sync::Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[("tests/greeting.rs", "#[test] fn greets() {}\n")],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/greeting.rs", "pub fn greet() {}\n")],
    );
    h.runner.outcomes(&[false, true]);
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-8", "project_id": "proj",
                   "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"],
                   "title": "Add greeting"}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let run = common::status(&wf, id);
    assert_eq!(run["status"], "failed", "{run}");
    assert_eq!(run["escalation"]["code"], "REPO.BLOCKED_SECRET", "{run}");
    assert_eq!(run["escalation"]["details"]["step_id"], "push");
    assert_eq!(
        *forge.calls.lock().unwrap(),
        ["effect:git.push"],
        "no pull request after a blocked push"
    );
    for ty in h.event_types() {
        for event in h.events_of(&ty) {
            assert!(!event.to_string().contains(CANARY), "{ty}: {event}");
        }
    }
}

/// Keeps the run row the cloud stage started with, so the test can call Brain's commit.
#[derive(Debug, Default)]
struct Cloud(std::sync::Mutex<Option<tamma_workflows::engine::WorkflowRow>>);

impl tamma_workflows::service::CloudPlanner for Cloud {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
    fn start(
        &self,
        workflow: &tamma_workflows::engine::WorkflowRow,
        _playbook: &str,
    ) -> tamma_workflows::Result<String> {
        *self.0.lock().unwrap() = Some(workflow.clone());
        Ok("cell-run-1".into())
    }
    fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
        Ok("completed".into())
    }
    fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
}

#[test]
fn brain_commit_never_records_a_secret_the_agent_committed_itself() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let cloud = std::sync::Arc::new(Cloud::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.workflow_start(
        json!({"definition_id": "tamma-ai.issue-to-pr", "project_id": "proj",
               "repo_path": repo.to_string_lossy(), "brief": "Add a greeting.",
               "title": "Add greeting"}),
        "local:test",
    )
    .unwrap();
    let row = cloud
        .0
        .lock()
        .unwrap()
        .clone()
        .expect("the cloud stage started");
    let ws = h.workspace.clone().unwrap();
    let rec = match ws
        .list(None)
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == row.workflow_id)
    {
        Some(rec) => rec,
        None => ws
            .create(&tamma_git::CreateRequest {
                repo_path: repo.clone(),
                workflow_id: row.workflow_id.clone(),
                base_ref: "refs/heads/main".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap(),
    };
    let wt = &rec.worktree_path;
    // The agent commits a secret file itself, then leaves clean edits for Brain's commit.
    std::fs::write(wt.join(".env"), "TOKEN=canary-value\n").unwrap();
    common::git(wt, &["add", "-A"]);
    common::git(wt, &["commit", "-q", "--no-verify", "-m", "agent"]);
    let agent_head = common::git(wt, &["rev-parse", "HEAD"]);
    std::fs::write(wt.join("greeting.rs"), "pub fn greet() {}\n").unwrap();
    let main = common::git(&repo, &["rev-parse", "main"]);

    let err = wf.cloud_commit(&row, "turn-1").unwrap_err();
    assert!(err.is_blocked_secret(), "{err}");
    let data = err.data.clone().unwrap();
    assert_eq!(data["step_id"], "hygiene-check");
    assert_eq!(data["counts"]["secret"], 1);
    assert!(!format!("{err} {data}").contains(".env"), "{err} {data}");
    assert_eq!(common::git(wt, &["rev-parse", "HEAD"]), agent_head);
    assert_eq!(common::git(&repo, &["rev-parse", "main"]), main);
    // Nothing was recorded for the run: no head to push or land.
    let run = common::status(&wf, &row.workflow_id);
    assert!(run["outputs"]["implement"]["head"].is_null(), "{run}");
    // A local landing of the agent's commit is stopped as well.
    let landed = ws.land_local_into_root(&repo, "refs/heads/main", &agent_head);
    assert!(
        matches!(landed, Err(tamma_git::GitError::SecretBlocked(_))),
        "{landed:?}"
    );
    assert_eq!(common::git(&repo, &["rev-parse", "main"]), main);
}

/// Brain's commit checks the worktree's branch as the merge step does: an agent that moved
/// `HEAD` to another local branch (`git checkout other`, `git.switch.ref`) gets no commit, so
/// nothing is recorded for the run on top of that branch.
#[test]
fn brain_commit_refuses_a_worktree_moved_off_the_runs_branch() {
    let (h, repo) = Harness::new().with_git();
    common::git(&repo, &["branch", "other"]);
    let wf = h.open();
    let cloud = std::sync::Arc::new(Cloud::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.workflow_start(
        json!({"definition_id": "tamma-ai.issue-to-pr", "project_id": "proj",
               "repo_path": repo.to_string_lossy(), "brief": "Add a greeting.",
               "title": "Add greeting"}),
        "local:test",
    )
    .unwrap();
    let row = cloud
        .0
        .lock()
        .unwrap()
        .clone()
        .expect("the cloud stage started");
    let ws = h.workspace.clone().unwrap();
    let rec = match ws
        .list(None)
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == row.workflow_id)
    {
        Some(rec) => rec,
        None => ws
            .create(&tamma_git::CreateRequest {
                repo_path: repo.clone(),
                workflow_id: row.workflow_id.clone(),
                base_ref: "refs/heads/main".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap(),
    };
    let wt = &rec.worktree_path;
    common::git(wt, &["checkout", "-q", "other"]);
    std::fs::write(wt.join("greeting.rs"), "pub fn greet() {}\n").unwrap();
    let other = common::git(&repo, &["rev-parse", "other"]);

    let err = wf.cloud_commit(&row, "turn-1").unwrap_err();
    assert!(format!("{err}").contains("switched branches"), "{err}");
    assert_eq!(common::git(&repo, &["rev-parse", "other"]), other);
    let run = common::status(&wf, &row.workflow_id);
    assert!(run["outputs"]["implement"]["head"].is_null(), "{run}");

    // A detached HEAD is named as such.
    common::git(wt, &["checkout", "-q", "--detach", "other"]);
    let err = wf.cloud_commit(&row, "turn-1").unwrap_err();
    assert!(format!("{err}").contains("detached HEAD"), "{err}");
    assert_eq!(common::git(&repo, &["rev-parse", "other"]), other);

    // Back on the run's branch, the commit goes ahead.
    let branch = rec.branch.clone().unwrap();
    common::git(
        wt,
        &["checkout", "-q", branch.trim_start_matches("refs/heads/")],
    );
    let change = wf.cloud_commit(&row, "turn-2").unwrap();
    assert!(change["head"].is_string(), "{change}");
}
