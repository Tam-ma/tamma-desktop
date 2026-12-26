//! A read-only step's and a review's own reads, through the gate every driver calls: the
//! project's files are read, everything else is refused at once. Nobody is asked, so a review
//! that runs with no person there never waits.

use super::shell_approvals::{node_repo, step_policy};
use super::triage_run::{world, World};
use super::*;
use tamma_providers::driver::TurnExecutionContext;
use tamma_providers::tool_actions::ToolSet;
use tokio_util::sync::CancellationToken;

/// The gate of a step that lists only reads, in `repo`, at `dial`.
fn gate(w: &World, repo: &Path, role: Role, dial: u8) -> TurnExecutionContext {
    TurnExecutionContext::default().with_approvals(Arc::new(BrainStepApprovals {
        step: "review".into(),
        role,
        in_worktree: true,
        workflows: Arc::downgrade(&w.wf),
        workflow: None,
        policy: tamma_providers::approvals::ReadPolicy {
            dial,
            ..step_policy(false, Some(repo))
        },
        scope: Some(repo.to_path_buf()),
        cancel: CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(
            tamma_decide::matrix::InheritedEnv::empty_known(),
        ))),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listed_read_stays_in_the_project_and_never_waits() {
    let w = world().await;
    let (_dir, repo) = node_repo();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.js"), "1\n").unwrap();
    std::fs::write(repo.join(".env"), "A=1\n").unwrap();
    let other = tempfile::tempdir().unwrap();
    let other = std::fs::canonicalize(other.path()).unwrap();
    std::fs::write(other.join("notes.txt"), "x\n").unwrap();
    let home = dirs_home();
    let list: Vec<String> = ["Read", "Grep", "Glob"].map(str::to_owned).to_vec();
    let calls = [
        (true, "Read", json!({"file_path": repo.join("src/a.js")})),
        (
            true,
            "Grep",
            json!({"pattern": "1", "path": repo.join("src")}),
        ),
        (
            true,
            "Glob",
            json!({"pattern": "*.js", "path": repo.join("src")}),
        ),
        (false, "Read", json!({"file_path": repo.join(".env")})),
        (false, "Read", json!({"file_path": other.join("notes.txt")})),
        (false, "Grep", json!({"pattern": "x", "path": other})),
        (false, "Glob", json!({"pattern": "*", "path": other})),
        (
            false,
            "Read",
            json!({"file_path": home.join(".ssh/id_marker")}),
        ),
        (false, "Read", json!({"file_path": "../../../outside.txt"})),
        // Not on the list.
        (
            false,
            "Write",
            json!({"file_path": repo.join("src/a.js"), "content": ""}),
        ),
        (false, "WebFetch", json!({"url": "https://example.com"})),
        (false, "SomeNewTool", json!({})),
    ];
    for role in [Role::Reviewer, Role::Researcher] {
        for dial in [50, 75] {
            let exec = gate(&w, &repo, role, dial);
            for (allowed, name, input) in &calls {
                let request = ApprovalRequest {
                    request_id: "r".into(),
                    tool_name: (*name).into(),
                    input: input.clone(),
                    tool_use_id: None,
                    suggestions: None,
                    tool_set: Some(ToolSet::Claude),
                };
                let started = std::time::Instant::now();
                let decision = tokio::task::block_in_place(|| {
                    tamma_providers::tool_allowlist::decide(
                        &exec,
                        Some(&list),
                        Some(&repo),
                        &request,
                    )
                });
                assert_eq!(
                    decision.is_allow(),
                    *allowed,
                    "{role:?} at {dial}: {name} {input}: {decision:?}"
                );
                // A wait for a person lasts minutes: a floor, not a speed.
                assert!(started.elapsed() < std::time::Duration::from_secs(20));
            }
        }
    }
}

fn dirs_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .expect("the tests run with a home folder")
}
