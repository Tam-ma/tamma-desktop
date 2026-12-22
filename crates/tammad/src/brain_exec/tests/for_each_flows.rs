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
