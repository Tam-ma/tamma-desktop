//! #1021: a held call (outside the step's allowed tools) that writes a secret file is refused as
//! one, with or without a managed worktree, never put to a person as an ordinary edit outside
//! the worktree. The catalog has one secret-file action, `fs.read.secrets`, for reads and
//! writes alike.

use super::shell_approvals::watching_gates;
use super::triage_run::{world, World};
use super::*;
use tamma_providers::driver::{ApprovalGate, ApprovalHandler};
use tamma_providers::tool_allowlist::{AllowlistViolation, ToolCategory};

/// A run to hold the step's calls in, as its row.
fn run(w: &World) -> WorkflowRow {
    let started =
        w.wf.workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "project_id": "billing",
                "brief": "Fix the totals", "dry_run": true, "wait": false}),
            "desktop",
        )
        .unwrap();
    assert_eq!(started["status"], "running", "{started}");
    w.wf.workflow_row(started["workflow_id"].as_str().unwrap())
        .unwrap()
}

/// An implement step that may write, in `repo`, with a managed worktree or without one.
fn writing_step(w: &World, repo: &Path, row: WorkflowRow, in_worktree: bool) -> BrainStepApprovals {
    BrainStepApprovals {
        step: "implement".into(),
        role: Role::Implementer,
        in_worktree,
        workflows: Arc::downgrade(&w.wf),
        workflow: Some(row),
        policy: tamma_providers::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: true,
            ..Default::default()
        },
        scope: Some(repo.to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
    }
}

fn request(tool: &str, input: Value) -> ApprovalRequest {
    ApprovalRequest {
        request_id: "r-secret".into(),
        tool_name: tool.into(),
        input,
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Claude),
    }
}

/// The held `DECISION.MADE` rows so far.
fn held_decisions(w: &World) -> Vec<Value> {
    w.wf.flush();
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    let mut stmt = conn
        .prepare("SELECT payload FROM outbox WHERE event_type = ?1 ORDER BY id")
        .unwrap();
    stmt.query_map([tamma_workflows::decision::DECISION_MADE_EVENT], |r| {
        r.get::<_, String>(0)
    })
    .unwrap()
    .map(|raw| serde_json::from_str::<Value>(&raw.unwrap()).unwrap())
    .filter(|p| p["outsideAllowlist"] == true)
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_write_to_a_secret_file_is_refused_with_or_without_a_worktree() {
    let w = world().await;
    let repo = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(repo.path()).unwrap();
    std::fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    std::fs::write(repo.join("id_rsa"), "key\n").unwrap();
    let path = |name: &str| repo.join(name).to_string_lossy().into_owned();
    let calls = [
        (
            request(
                "Write",
                json!({"file_path": path(".env"), "content": "TOKEN=2\n"}),
            ),
            ToolCategory::Write,
        ),
        (
            request(
                "Edit",
                json!({"file_path": path(".env"), "old_string": "1", "new_string": "2"}),
            ),
            ToolCategory::Write,
        ),
        (
            request(
                "Write",
                json!({"file_path": path("id_rsa"), "content": "other\n"}),
            ),
            ToolCategory::Write,
        ),
        (
            request("Bash", json!({"command": "echo TOKEN=2 > .env"})),
            ToolCategory::Shell,
        ),
    ];
    let row = run(&w);
    for in_worktree in [false, true] {
        for (call, category) in &calls {
            let step = writing_step(&w, &repo, row.clone(), in_worktree);
            // The rules class it as a secret file: what the refusal reads.
            let classified = step.policy.classify("", "", Some(&repo), call);
            assert!(
                classified
                    .request
                    .action
                    .all_entries()
                    .any(|e| e.action_id == "fs.read.secrets"),
                "{:?} is not a secret file to the rules: {:?}",
                call.input,
                classified.request.action
            );
            let violation = AllowlistViolation {
                tool_name: call.tool_name.clone(),
                category: category.clone(),
                allowed_tools: vec!["Read".into()],
            };
            let before = held_decisions(&w).len();
            let gate = ApprovalGate::new();

            let ((decision, _), gated) = tokio::task::block_in_place(|| {
                watching_gates(&w.wf, &row.workflow_id, &step.cancel, || {
                    step.decide_outside_allowlist(call, &violation, &gate)
                })
            });
            let at = format!(
                "{} {:?} (worktree: {in_worktree})",
                call.tool_name, call.input
            );
            assert!(!gated, "{at}: a secret write was put to a person");
            match decision {
                ApprovalDecision::Deny { reason } => {
                    assert!(reason.contains("secret file"), "{at}: {reason}");
                }
                ApprovalDecision::AllowOnce => panic!("{at}: a secret write was allowed"),
            }
            let rows = held_decisions(&w);
            let new = &rows[before..];
            assert!(!new.is_empty(), "{at}: the refusal was not recorded");
            assert!(
                new.iter().all(|r| r["outcome"] == "refuse"),
                "{at}: {new:?}"
            );
            // Recorded as the secret it is, never as an edit outside the worktree.
            if *category == ToolCategory::Write {
                assert!(
                    new.iter().all(|r| r["actionKey"] == "fs.read.secrets"),
                    "{at}: {new:?}"
                );
            }
        }
    }
}
