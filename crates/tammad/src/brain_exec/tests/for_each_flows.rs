//! Engine 11 daemon-level tests with a real Git repository verifying:
//! - isolated per-child Git worktrees and branches (`prepare_for_each_child`),
//! - clean merges in ascending target order + automatic conflict detection & `git merge --abort`
//!   leaving the parent worktree clean (`merge_for_each_child`),
//! - per-part local output persistence (`<stage_id>.<target_id>`),
//! - `count_local_targets` copying a listing child flow's output under the parent stage.

use super::*;
use serde_json::json;
use std::process::Command;
use tamma_brain_client::driver::{ExactCallExecutor, ForEachTargetSource, MergeChildResult};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Tamma",
            "-c",
            "user.email=tamma@local",
        ])
        .args(args)
        .output()
        .expect("git command");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_git_for_each_children_merge_in_order_abort_conflicts_cleanly_and_keep_part_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    cfg.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();

    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("shared.txt"), "base line\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);

    let wf =
        Arc::new(Workflows::open(cfg.workflows, super::shell_approvals::gate_events()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj-e11",
                "brief": "Engine 11 git merge test",
                "dry_run": true,
                "wait": false
            }),
            "desktop",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.issue-to-pr".into(),
        definition_version: 1,
        project_id: "proj-e11".into(),
        issue_id: String::new(),
        correlation_id: wf_id,
        status: "running".into(),
        generation: started["generation"].as_i64().unwrap(),
        dry_run: true,
        graph: Vec::new(),
        stage_index: 0,
        params: json!({"brief": "Engine 11 git merge test"}),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: tamma_core::now_rfc3339(),
        updated_at: tamma_core::now_rfc3339(),
    };

    let exec = DaemonExecutor::new(
        None,
        Some(repo.clone()),
        Arc::downgrade(&wf),
        Some(row.clone()),
        pids,
    );

    // 1. `count_local_targets` reads a listing child's saved output and copies it to `(parent, "list")`.
    wf.keep_cloud_output(
        &row,
        "child-lister",
        "planner",
        "find",
        1,
        r#"["alpha", "beta", "gamma"]"#,
    )
    .unwrap();
    match exec.count_local_targets("parent-run", "list", &["child-lister".into()]) {
        ForEachTargetSource::Targets(list) => {
            assert_eq!(list, vec!["alpha", "beta", "gamma"]);
        }
        other => panic!("expected Targets, got {other:?}"),
    }
    // Subsequent `for_each_targets("parent-run", "list")` reads the copied parent stage output.
    match exec.for_each_targets("parent-run", "list") {
        ForEachTargetSource::Targets(list) => assert_eq!(list, vec!["alpha", "beta", "gamma"]),
        other => panic!("expected copied Targets, got {other:?}"),
    }

    // 2. Prepare 3 isolated child worktrees off the same base commit (simulating parallel children).
    exec.prepare_for_each_child("parent-run", "each_part", "child-0", "target-0", "alpha")
        .unwrap();
    exec.prepare_for_each_child("parent-run", "each_part", "child-1", "target-1", "beta")
        .unwrap();
    exec.prepare_for_each_child("parent-run", "each_part", "child-2", "target-2", "gamma")
        .unwrap();

    let wt0 = exec.root_for("child-0").unwrap();
    let wt1 = exec.root_for("child-1").unwrap();
    let wt2 = exec.root_for("child-2").unwrap();
    assert_ne!(wt0, repo);
    assert_ne!(wt0, wt1);
    assert_ne!(wt1, wt2);

    // Child 0 writes `a.txt` and updates `shared.txt`.
    std::fs::write(wt0.join("a.txt"), "part 0\n").unwrap();
    std::fs::write(wt0.join("shared.txt"), "from child 0\n").unwrap();
    wf.keep_cloud_output(&row, "child-0", "developer", "work", 1, "completed part 0")
        .unwrap();

    // Child 1 edits the same line in `shared.txt` (guaranteed conflict with child 0).
    std::fs::write(wt1.join("shared.txt"), "from child 1\n").unwrap();
    wf.keep_cloud_output(&row, "child-1", "developer", "work", 1, "completed part 1")
        .unwrap();

    // Child 2 writes a disjoint file `c.txt` (merges cleanly even after child 1's aborted conflict).
    std::fs::write(wt2.join("c.txt"), "part 2\n").unwrap();
    wf.keep_cloud_output(&row, "child-2", "developer", "work", 1, "completed part 2")
        .unwrap();

    // 3. Merge strictly in ascending target order: 0 -> Merged, 1 -> Conflict (aborted), 2 -> Merged.
    assert_eq!(
        exec.merge_for_each_child("parent-run", "each_part", "child-0", "target-0"),
        MergeChildResult::Merged
    );
    assert_eq!(
        exec.merge_for_each_child("parent-run", "each_part", "child-1", "target-1"),
        MergeChildResult::Conflict
    );
    assert_eq!(
        exec.merge_for_each_child("parent-run", "each_part", "child-2", "target-2"),
        MergeChildResult::Merged
    );

    // Parent worktree has clean git status, contains child-0 and child-2 changes, and no conflict markers.
    let status_out = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        status_out.stdout.is_empty(),
        "parent repo must be clean after conflict abort: {}",
        String::from_utf8_lossy(&status_out.stdout)
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "part 0\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "from child 0\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("c.txt")).unwrap(),
        "part 2\n"
    );

    // Child worktrees were cleaned up.
    assert!(!wt0.exists());
    assert!(!wt1.exists());
    assert!(!wt2.exists());

    // Per-part local outputs were persisted under `each_part.target-{0,1,2}`.
    for (idx, expected) in [
        (0, "completed part 0"),
        (1, "completed part 1"),
        (2, "completed part 2"),
    ] {
        let saved = wf
            .cloud_step_output_by_stage(
                &row.workflow_id,
                "parent-run",
                &format!("each_part.target-{idx}"),
            )
            .unwrap()
            .expect("part output");
        assert_eq!(saved.text, expected);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn for_each_child_preparation_and_merge_fail_closed_and_enforce_secret_and_isolation_guards()
{
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    cfg.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();

    // 1. Non-git directory fails closed on `prepare_for_each_child` and unknown child fails closed
    //    on `merge_for_each_child` (never falling back to parent or claiming `Merged`).
    let non_git = dir.path().join("plain-dir");
    std::fs::create_dir_all(&non_git).unwrap();
    let exec_non_git = DaemonExecutor::new(None, Some(non_git), Weak::new(), None, pids.clone());
    assert!(exec_non_git
        .prepare_for_each_child("p", "each", "c-missing", "target-0", "x")
        .is_err());
    assert_eq!(
        exec_non_git.merge_for_each_child("p", "each", "c-missing", "target-0"),
        MergeChildResult::Failed("failed")
    );

    // 2. Real git repo: verify child isolation (delivery mutex, blocked parent git_actions,
    //    secret-file guard blocking `.env`, and failed `git status` failing closed).
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);

    let wf =
        Arc::new(Workflows::open(cfg.workflows, super::shell_approvals::gate_events()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value": 100}), "desktop")
        .unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj-e11-guards",
                "brief": "Engine 11 guards test",
                "dry_run": true,
                "wait": false
            }),
            "desktop",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.issue-to-pr".into(),
        definition_version: 1,
        project_id: "proj-e11-guards".into(),
        issue_id: String::new(),
        correlation_id: wf_id,
        status: "running".into(),
        generation: started["generation"].as_i64().unwrap(),
        dry_run: true,
        graph: Vec::new(),
        stage_index: 0,
        params: json!({"brief": "Engine 11 guards test", "repo_path": repo.to_string_lossy()}),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: tamma_core::now_rfc3339(),
        updated_at: tamma_core::now_rfc3339(),
    };
    let exec = DaemonExecutor::new(
        None,
        Some(repo.clone()),
        Arc::downgrade(&wf),
        Some(row),
        pids,
    );

    exec.prepare_for_each_child("parent-g", "each", "c-secret", "target-0", "secret target")
        .unwrap();
    exec.prepare_for_each_child(
        "parent-g",
        "each",
        "c-corrupt",
        "target-1",
        "corrupt target",
    )
    .unwrap();
    exec.prepare_for_each_child("parent-g", "each", "c-iso", "target-2", "isolated target")
        .unwrap();

    // Per-child Delivery instances are distinct from each other and from the parent's Delivery.
    assert!(!Arc::ptr_eq(
        &exec.delivery_for("c-secret"),
        &exec.delivery_for("parent-g")
    ));
    assert!(!Arc::ptr_eq(
        &exec.delivery_for("c-secret"),
        &exec.delivery_for("c-iso")
    ));

    // A child cannot execute parent delivery actions (`push`/`merge`/`sync`/`open_pull_request`).
    let dir_stub = tamma_brain_client::protocol::StepDirective {
        step_id: "step-deliver-1".into(),
        pack_version: "p@1".into(),
        workflow_version: "1".into(),
        stage_id: "deliver".into(),
        step_seq: 1,
        role: tamma_brain_client::protocol::Role::Developer,
        recommended_tier: tamma_brain_client::protocol::ModelTier::Fast,
        compiled_brief: "deliver".into(),
        acceptance_checks: Vec::new(),
        exact_calls: Vec::new(),
        max_retries: 0,
        directive_hash: "a".repeat(64),
        expires_at_ms: u64::MAX,
        watermark_id: "wm-e11".into(),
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
    };
    let cancel = tokio_util::sync::CancellationToken::new();
    let child_ctx = tamma_brain_client::driver::StepContext {
        run_id: "c-iso",
        depth: 1,
        directive: &dir_stub,
        cancel: &cancel,
    };
    for forbidden in ["push", "merge", "sync", "open_pull_request"] {
        let out = exec.execute(
            &child_ctx,
            &tamma_brain_client::protocol::ExactCall::GitAction {
                action_key: forbidden.into(),
                base_ref: None,
                allow_detached: None,
            },
        );
        assert_eq!(out.note.as_deref(), Some("for_each.unsupported_call"));
    }
    // A `ProviderTurn` on stage_id == "sync" MUST ALSO be blocked for a for_each child!
    let mut sync_dir = dir_stub.clone();
    sync_dir.stage_id = "sync".into();
    let sync_ctx = tamma_brain_client::driver::StepContext {
        run_id: "c-iso",
        depth: 1,
        directive: &sync_dir,
        cancel: &cancel,
    };
    let sync_turn_out = exec.execute(
        &sync_ctx,
        &tamma_brain_client::protocol::ExactCall::ProviderTurn {
            role: tamma_brain_client::protocol::Role::Developer,
            tier: tamma_brain_client::protocol::ModelTier::Fast,
            allowed_tools: Vec::new(),
            max_turns: None,
            timeout_ms: None,
            skill: None,
        },
    );
    assert_eq!(
        sync_turn_out.note.as_deref(),
        Some("for_each.unsupported_call")
    );

    // Child commit writes to child worktree only; parent repo stays at base commit.
    let wt_iso = exec.root_for("c-iso").unwrap();
    std::fs::write(wt_iso.join("iso.txt"), "isolated commit\n").unwrap();
    let commit_out = exec.execute(
        &child_ctx,
        &tamma_brain_client::protocol::ExactCall::GitAction {
            action_key: "commit".into(),
            base_ref: None,
            allow_detached: None,
        },
    );
    assert_eq!(
        commit_out.status,
        tamma_brain_client::driver::CallStatus::Succeeded
    );
    assert!(!repo.join("iso.txt").exists(), "parent checkout untouched");
    // Child's isolated delivery recorded `change`, parent's did not.
    assert!(exec.delivery_for("c-iso").lock().unwrap().change.is_some());
    assert!(exec
        .delivery_for("parent-g")
        .lock()
        .unwrap()
        .change
        .is_none());
    // `review_diff` reads from child worktree, not parent!
    let diff = exec
        .review_diff(&child_ctx, &exec.delivery_for("c-iso").lock().unwrap())
        .expect("child review diff");
    assert!(String::from_utf8_lossy(&diff).contains("isolated commit"));
    assert_eq!(
        exec.merge_for_each_child("parent-g", "each", "c-iso", "target-2"),
        MergeChildResult::Merged
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("iso.txt")).unwrap(),
        "isolated commit\n"
    );

    // Secret guard: writing `.env` in a child worktree MUST be rejected and NEVER merged.
    let wt_secret = exec.root_for("c-secret").unwrap();
    std::fs::write(wt_secret.join(".env"), "SECRET_TOKEN=dummy\n").unwrap();
    assert_eq!(
        exec.merge_for_each_child("parent-g", "each", "c-secret", "target-0"),
        MergeChildResult::Failed("failed")
    );
    assert!(
        !repo.join(".env").exists(),
        ".env secret must never reach parent repo"
    );

    // Failed `git status --porcelain` (corrupted child `.git` pointer) MUST fail closed, never `Merged`.
    let wt_corrupt = exec.root_for("c-corrupt").unwrap();
    std::fs::write(wt_corrupt.join("work.txt"), "uncommitted\n").unwrap();
    std::fs::write(
        wt_corrupt.join(".git"),
        "gitdir: /nonexistent/broken/gitdir\n",
    )
    .unwrap();
    assert_eq!(
        exec.merge_for_each_child("parent-g", "each", "c-corrupt", "target-1"),
        MergeChildResult::Failed("failed")
    );
    assert!(!repo.join("work.txt").exists());

    // Post-abort cleanliness check: if the parent checkout has dirty/untracked leftovers after a
    // merge conflict abort, `merge_for_each_child` MUST fail closed (`Failed("failed")`) instead
    // of claiming a cleanly aborted `Conflict`.
    exec.prepare_for_each_child("parent-g", "each", "c-dirty-parent", "target-3", "dirty")
        .unwrap();
    let wt_dirty = exec.root_for("c-dirty-parent").unwrap();
    std::fs::write(wt_dirty.join("base.txt"), "child edits base\n").unwrap();
    // Advance parent on `base.txt` and leave an untracked dirty file in parent.
    std::fs::write(repo.join("base.txt"), "parent edits base\n").unwrap();
    git(&repo, &["add", "base.txt"]);
    git(&repo, &["commit", "-m", "parent diverge"]);
    std::fs::write(repo.join("dirty_leftover.txt"), "dirty\n").unwrap();
    assert_eq!(
        exec.merge_for_each_child("parent-g", "each", "c-dirty-parent", "target-3"),
        MergeChildResult::Failed("failed")
    );
}
