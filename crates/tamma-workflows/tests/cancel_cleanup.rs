//! Cancelling a run cleans up its worktree the way a merge does, keeping a checkpoint to
//! look at first, and never touching the main checkout or another run's worktree.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{git, pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_git::WorktreeRecord;
use tamma_workflows::ports::ImplementPhase;
use tamma_workflows::Workflows;

const GREETING_TEST: &str = "#[test] fn greets() { assert_eq!(greet(), \"hi\"); }\n";
const GREETING: &str = "pub fn greet() -> &'static str { \"hi\" }\n";

fn start(wf: &Workflows, repo: &std::path::Path) -> String {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-7",
            "project_id": "proj",
            "repo_path": repo,
            "test_command": ["cargo", "test"],
            "title": "Add greeting",
        }),
        "local:test",
    )
    .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn script_implementation(h: &Harness) {
    h.implementer
        .on(ImplementPhase::Red, &[("tests/greeting.rs", GREETING_TEST)]);
    h.implementer
        .on(ImplementPhase::Green, &[("src/greeting.rs", GREETING)]);
    h.runner.outcomes(&[false, true]);
}

fn accept_plan(wf: &Workflows, id: &str) {
    let task = pending_task(wf, id);
    assert_eq!(task["action_key"], "document-type:plan", "{task}");
    respond(wf, &task, "accept", json!({}));
}

fn run_worktree(h: &Harness, id: &str) -> WorktreeRecord {
    h.workspace
        .as_ref()
        .unwrap()
        .list(None)
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == id)
        .unwrap()
}

fn short_branch(rec: &WorktreeRecord) -> String {
    rec.branch
        .as_deref()
        .unwrap()
        .trim_start_matches("refs/heads/")
        .to_owned()
}

fn oid(repo: &std::path::Path, r#ref: &str) -> String {
    git(repo, &["rev-parse", "--verify", r#ref])
}

fn cancelled_checkpoints(h: &Harness) -> Vec<Value> {
    h.events_of("CHECKPOINT.CAPTURE.SUCCEEDED")
        .into_iter()
        .filter(|p| p["label"] == "Cancelled run")
        .collect()
}

fn cleanups(h: &Harness) -> Vec<Value> {
    h.events_of("WORKFLOW.CLEANUP.RECORDED")
}

fn assert_main_checkout_untouched(repo: &std::path::Path, head_before: &str, worktrees: usize) {
    assert_eq!(oid(repo, "HEAD"), head_before);
    assert_eq!(git(repo, &["symbolic-ref", "HEAD"]), "refs/heads/main");
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
    assert!(!repo.join("src").exists(), "source checkout untouched");
    let listed = git(repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(listed.matches("worktree ").count(), worktrees);
}

#[test]
fn cancel_removes_the_worktree_and_branch_and_keeps_a_checkpoint() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Dial 44: implementation (25) and test_spec (40) are automated; plan and diff review (45) wait for a person.
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    let other = start(&wf, &repo);
    accept_plan(&wf, &other);
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let (run, other_run) = (run_worktree(&h, &id), run_worktree(&h, &other));
    assert_eq!(pending_task(&wf, &id)["action_key"], "document-type:review");
    let head_before = oid(&repo, "HEAD");
    assert_eq!(cancelled_checkpoints(&h).len(), 0);

    let c = wf
        .workflow_cancel(
            json!({"workflow_id": id, "reason": "superseded"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(c["status"], "cancelled", "{c}");

    // The worktree and its branch are gone.
    let ws = h.workspace.as_ref().unwrap();
    assert!(ws.get(&run.worktree_id).is_err());
    assert!(!run.worktree_path.exists());
    let branches = git(
        &repo,
        &["branch", "--list", "--format=%(refname:short)", "tamma/*"],
    );
    assert!(!branches.contains(&short_branch(&run)), "{branches}");

    // What was done stays viewable as a checkpoint.
    let checkpoints = cancelled_checkpoints(&h);
    assert_eq!(checkpoints.len(), 1, "{checkpoints:?}");
    let cp = &checkpoints[0];
    assert_eq!(cp["run_id"], id);
    assert_eq!(cp["projectId"], "proj");
    let after = format!(
        "refs/tamma/cp/{}/after",
        cp["checkpoint_id"].as_str().unwrap()
    );
    assert_eq!(oid(&repo, &after).len(), 40, "the snapshot stays pinned");
    assert_eq!(
        git(
            &repo,
            &[
                "show",
                &format!(
                    "{}:src/greeting.rs",
                    cp["after"]["commit"].as_str().unwrap()
                )
            ]
        ),
        GREETING.trim()
    );

    // The run history says what happened.
    let history = cleanups(&h);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["cleanup"]["outcome"], "removed", "{history:?}");
    assert_eq!(history[0]["cleanup"]["checkpoint_id"], cp["checkpoint_id"]);
    assert_eq!(history[0]["cleanup"]["worktree_id"], run.worktree_id);
    assert!(history[0]["cleanup"]["branch_kept"].is_null());
    assert_eq!(
        history[0]["message"],
        "Removed the run's worktree and branch."
    );
    assert!(
        !serde_json::to_string(&history[0])
            .unwrap()
            .contains(&h.base.to_string_lossy().to_string()),
        "no local paths in events"
    );
    let st = status(&wf, &id);
    assert_eq!(st["status"], "cancelled");
    assert_eq!(st["escalation"]["checkpoint_id"], cp["checkpoint_id"]);
    assert_eq!(st["escalation"]["cleanup"]["outcome"], "removed");

    // Another run's worktree and the main checkout are untouched.
    assert!(ws.get(&other_run.worktree_id).is_ok());
    assert!(other_run.worktree_path.exists());
    assert_eq!(oid(&repo, &short_branch(&other_run)).len(), 40);
    assert_eq!(status(&wf, &other)["status"], "waiting");
    assert_main_checkout_untouched(&repo, &head_before, 2);
}

#[test]
fn cancelling_again_is_a_no_op() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    let run = run_worktree(&h, &id);
    let head_before = oid(&repo, "HEAD");
    let first = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(first["tasks_cancelled"], 1);
    let before = h.events.lock().unwrap().len();
    let checkpoint = oid(
        &repo,
        &format!(
            "refs/tamma/cp/{}/after",
            cancelled_checkpoints(&h)[0]["checkpoint_id"]
                .as_str()
                .unwrap()
        ),
    );

    let again = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(again["status"], "cancelled", "{again}");
    assert_eq!(again["tasks_cancelled"], 0);
    // Nothing runs a second time: no new event, the first cleanup record is preserved.
    assert_eq!(
        h.events.lock().unwrap().len(),
        before,
        "no event on a repeated cancel"
    );
    assert_eq!(h.events_of("WORKFLOW.RUN.CANCELLED").len(), 1);
    assert_eq!(cleanups(&h).len(), 1);
    assert_eq!(
        cleanups(&h)[0]["message"],
        "Removed the run's worktree and branch."
    );
    let escalation = status(&wf, &id)["escalation"].clone();
    assert_eq!(escalation["cleanup"]["outcome"], "removed");
    assert_eq!(
        escalation["cleanup"]["message"],
        "Removed the run's worktree and branch."
    );
    assert_eq!(
        escalation["checkpoint_id"],
        cancelled_checkpoints(&h)[0]["checkpoint_id"],
        "the first checkpoint stays recorded"
    );
    let ws = h.workspace.as_ref().unwrap();
    assert!(ws.get(&run.worktree_id).is_err());
    assert!(git(&repo, &["branch", "--list", "tamma/*"]).is_empty());
    assert_eq!(
        oid(
            &repo,
            &format!(
                "refs/tamma/cp/{}/after",
                cancelled_checkpoints(&h)[0]["checkpoint_id"]
                    .as_str()
                    .unwrap()
            )
        ),
        checkpoint
    );
    assert_main_checkout_untouched(&repo, &head_before, 1);
}

#[test]
fn a_pushed_branch_is_kept() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Dial 60: push (60) is automated; opening the pull request (65) waits for a person.
    wf.governance_dial_set(json!({"value": 60}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    assert_eq!(
        pending_task(&wf, &id)["action_key"],
        "effect:forge.pr.create"
    );
    let run = run_worktree(&h, &id);
    let head_before = oid(&repo, "HEAD");

    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();

    let ws = h.workspace.as_ref().unwrap();
    assert!(ws.get(&run.worktree_id).is_err(), "worktree removed");
    assert!(!run.worktree_path.exists());
    assert_eq!(oid(&repo, &short_branch(&run)).len(), 40, "branch kept");
    let history = cleanups(&h);
    assert_eq!(history[0]["cleanup"]["outcome"], "removed");
    assert_eq!(history[0]["cleanup"]["branch_kept"], "pushed");
    assert_eq!(
        history[0]["message"],
        format!(
            "Removed the run's worktree. Branch {} was kept because it was pushed.",
            short_branch(&run)
        )
    );
    assert_eq!(cancelled_checkpoints(&h).len(), 1);
    assert_main_checkout_untouched(&repo, &head_before, 1);
}

#[test]
fn a_branch_with_a_pull_request_is_kept() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    // Dial 90: push and pull request are automated, the merge waits for a person.
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    assert_eq!(
        pending_task(&wf, &id)["action_key"],
        "effect:forge.pr.merge"
    );
    let run = run_worktree(&h, &id);
    let head_before = oid(&repo, "HEAD");

    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();

    assert!(!run.worktree_path.exists());
    assert_eq!(oid(&repo, &short_branch(&run)).len(), 40, "branch kept");
    let history = cleanups(&h);
    assert_eq!(history[0]["cleanup"]["outcome"], "removed");
    assert_eq!(history[0]["cleanup"]["branch_kept"], "pull_request");
    assert_eq!(
        history[0]["message"],
        format!(
            "Removed the run's worktree. Branch {} was kept because it has an open pull request.",
            short_branch(&run)
        )
    );
    assert_main_checkout_untouched(&repo, &head_before, 1);
}

#[test]
fn a_branch_on_a_remote_is_kept() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    let run = run_worktree(&h, &id);
    // Pushed by hand from the main checkout, outside the run's ledger.
    git(
        &repo,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{}", short_branch(&run)),
            &run.resolved_base_oid,
        ],
    );

    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();

    assert!(!run.worktree_path.exists());
    assert_eq!(oid(&repo, &short_branch(&run)).len(), 40, "branch kept");
    assert_eq!(cleanups(&h)[0]["cleanup"]["branch_kept"], "pushed");
}

#[test]
fn a_remote_that_cannot_be_checked_keeps_the_branch_and_still_cancels() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    let run = run_worktree(&h, &id);
    let head_before = oid(&repo, "HEAD");
    h.faults.arm("cancel.remote_check", 1);

    let c = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(c["status"], "cancelled");

    // The worktree goes; the branch stays because it could not be confirmed unpushed.
    assert!(h.workspace.as_ref().unwrap().get(&run.worktree_id).is_err());
    assert!(!run.worktree_path.exists());
    assert_eq!(oid(&repo, &short_branch(&run)).len(), 40, "branch kept");
    let history = cleanups(&h);
    assert_eq!(history[0]["cleanup"]["outcome"], "removed", "{history:?}");
    assert_eq!(history[0]["cleanup"]["branch_kept"], "unverified");
    assert_eq!(
        history[0]["message"],
        format!(
            "Removed the run's worktree. Branch {} was kept because the remote could not be checked.",
            short_branch(&run)
        )
    );
    assert_eq!(cancelled_checkpoints(&h).len(), 1);
    assert_main_checkout_untouched(&repo, &head_before, 1);
}

#[test]
fn a_run_without_a_worktree_has_nothing_to_clean_up() {
    let (h, _repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap();

    let c = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(c["status"], "cancelled");
    let history = cleanups(&h);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["cleanup"]["outcome"], "nothing_to_remove");
    assert_eq!(history[0]["message"], "Nothing to clean up.");
    assert!(cancelled_checkpoints(&h).is_empty());
}

#[test]
fn the_checkpoint_is_added_to_what_the_run_already_recorded() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    run_worktree(&h, &id);
    // Whatever the run had recorded before (a question, an earlier stop) stays on it.
    rusqlite::Connection::open(
        h.base
            .join("state")
            .join("workflows")
            .join("workflows.sqlite"),
    )
    .unwrap()
    .execute(
        "UPDATE workflows SET escalation = '{\"note\":\"kept\"}' WHERE workflow_id = ?1",
        [&id],
    )
    .unwrap();

    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();

    let escalation = status(&wf, &id)["escalation"].clone();
    assert_eq!(escalation["note"], "kept", "{escalation}");
    assert_eq!(
        escalation["checkpoint_id"],
        cancelled_checkpoints(&h)[0]["checkpoint_id"]
    );
    assert_eq!(escalation["cleanup"]["outcome"], "removed");
}

#[test]
fn a_checkout_removed_behind_the_runtime_is_reported_not_fatal() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    let run = run_worktree(&h, &id);
    let head_before = oid(&repo, "HEAD");
    git(
        &repo,
        &["worktree", "unlock", run.worktree_path.to_str().unwrap()],
    );
    git(
        &repo,
        &[
            "worktree",
            "remove",
            "--force",
            run.worktree_path.to_str().unwrap(),
        ],
    );

    let c = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(c["status"], "cancelled");

    // Nothing could be captured, so the record is kept and the run history says why.
    let history = cleanups(&h);
    assert_eq!(history[0]["cleanup"]["outcome"], "kept", "{history:?}");
    assert_eq!(history[0]["cleanup"]["worktree_id"], run.worktree_id);
    assert_eq!(
        history[0]["cleanup"]["error"],
        "the worktree directory is already gone"
    );
    assert_eq!(
        history[0]["message"],
        "Nothing was removed: the worktree directory is already gone"
    );
    assert!(cancelled_checkpoints(&h).is_empty());
    assert!(h.workspace.as_ref().unwrap().get(&run.worktree_id).is_ok());
    assert_eq!(oid(&repo, &short_branch(&run)).len(), 40);
    assert_main_checkout_untouched(&repo, &head_before, 1);
}

/// The run's record, which events, the Orchestrator's prompt and MCP clients read, never says
/// which nested repository holds it back. `workflow.nested_changes` (Desktop only) does, and
/// only while one does.
#[test]
fn nested_repositories_that_hold_a_run_back_are_named_by_the_local_read_only() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    script_implementation(&h);
    let id = start(&wf, &repo);
    accept_plan(&wf, &id);
    let run = run_worktree(&h, &id);
    let add_nested = |checkout: &std::path::Path, name: &str| {
        let nested = checkout.join(name);
        std::fs::create_dir(&nested).unwrap();
        git(&nested, &["init", "-q"]);
        std::fs::write(nested.join("f"), "f\n").unwrap();
        git(&nested, &["add", "-A"]);
        git(&nested, &["commit", "-q", "-m", "nested"]);
        git(checkout, &["add", name]);
        git(checkout, &["commit", "-q", "--no-verify", "-m", "track it"]);
        std::fs::write(nested.join("f"), "edited\n").unwrap();
        nested
    };
    let in_root = add_nested(&repo, "root-lib");
    add_nested(&run.worktree_path, "run-lib");
    let merge = |receipt: Value| {
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        db.execute(
            "UPDATE workflows SET outputs = json_set(outputs, '$.merge', json(?2)) WHERE workflow_id = ?1",
            [id.as_str(), &receipt.to_string()],
        )
        .unwrap();
    };
    let read = || {
        wf.workflow_nested_changes(json!({"workflow_id": id}))
            .unwrap()
    };
    assert_eq!(read(), json!({"project": null, "checkout": null}));

    merge(
        json!({"mode": "local", "merged": false, "ready_to_merge": true,
        "root_fast_forward": {"fast_forwarded": false, "blocked_by": "uncommitted_changes"}}),
    );
    assert_eq!(read(), json!({"project": "\"root-lib\"", "checkout": null}));
    std::fs::write(in_root.join("f"), "f\n").unwrap();
    assert_eq!(read(), json!({"project": null, "checkout": null}));

    merge(json!({"mode": "local", "merged": true}));
    assert_eq!(read(), json!({"project": null, "checkout": "\"run-lib\""}));

    let removal = h
        .workspace
        .as_ref()
        .unwrap()
        .remove(&run.worktree_id, &tamma_git::RemoveOptions::default())
        .unwrap_err();
    assert!(!removal.to_string().contains("run-lib"), "{removal}");
}
