//! #1021: a step's call that writes a secret file is refused as one, held (outside the step's
//! allowed tools) or the step's own, with or without a managed worktree: never put to a person
//! as an ordinary edit, nor allowed as a worktree edit. That covers each write tool, a shell
//! redirect and the patches (Codex's `apply_patch`, and the multi-file edits read as one), a
//! file in a secret folder, and a link that lands on a secret. The catalog has one secret-file
//! action, `fs.read.secrets`, for reads and writes alike.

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
            inherited_env: Some(tamma_decide::matrix::InheritedEnv::empty_known()),
            ..Default::default()
        },
        scope: Some(repo.to_path_buf()),
        cancel: tokio_util::sync::CancellationToken::new(),
        confined_turn: Arc::new(tamma_providers::sandbox::TurnSandboxController::new()),
        inherited_env: Arc::new(std::sync::Mutex::new(Some(
            tamma_decide::matrix::InheritedEnv::empty_known(),
        ))),
        step_scope: StepToolScope::legacy_unscoped_for_tests(),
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

/// The calls that write a secret file in `repo`, each with the category its tool has:
/// each write tool, a shell redirect, and the patches (Codex's `apply_patch`, and an ACP
/// agent's multi-file edit, which the gate reads as one).
fn guarded_writes(repo: &Path) -> Vec<(ApprovalRequest, ToolCategory)> {
    let path = |name: &str| repo.join(name).to_string_lossy().into_owned();
    let acp = |tool: &str, input: Value| ApprovalRequest {
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Acp),
        ..request(tool, input)
    };
    let codex = |input: Value| ApprovalRequest {
        tool_set: Some(tamma_providers::tool_actions::ToolSet::Codex),
        ..request("apply_patch", input)
    };
    #[allow(unused_mut)]
    let mut calls = vec![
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
        (
            codex(json!({"changes": [{"path": path(".env"), "kind": {"type": "add"}}]})),
            ToolCategory::Write,
        ),
        (
            codex(json!({"changes": [{"path": path("notes.txt"),
                "kind": {"type": "update", "move_path": path(".env")}}]})),
            ToolCategory::Write,
        ),
        // The secret is one of two files: never only the winning entry's to see.
        (
            codex(
                json!({"changes": [{"path": path("src/a.rs"), "kind": {"type": "update"}},
                {"path": path(".env"), "kind": {"type": "update"}}]}),
            ),
            ToolCategory::Write,
        ),
        (
            acp(
                "edit: Update files",
                json!({"paths": [path("src/a.rs"), path(".env")]}),
            ),
            ToolCategory::Write,
        ),
        // Outside the project: the rules class these as edits outside it (101) first.
        (
            request(
                "Write",
                json!({"file_path": path("../other/.env"), "content": "TOKEN=2\n"}),
            ),
            ToolCategory::Write,
        ),
        (
            request(
                "Write",
                json!({"file_path": path("../other/id_rsa"), "content": "other\n"}),
            ),
            ToolCategory::Write,
        ),
        // A patch whose other file the rules class at 101, the secret first and second.
        (
            codex(
                json!({"changes": [{"path": path(".env"), "kind": {"type": "update"}},
                {"path": path("../other/x.txt"), "kind": {"type": "add"}}]}),
            ),
            ToolCategory::Write,
        ),
        (
            codex(
                json!({"changes": [{"path": path("../other/x.txt"), "kind": {"type": "add"}},
                {"path": path(".env"), "kind": {"type": "update"}}]}),
            ),
            ToolCategory::Write,
        ),
        (
            codex(
                json!({"changes": [{"path": path(".claude/settings.json"), "kind": {"type": "add"}},
                {"path": path(".env"), "kind": {"type": "update"}}]}),
            ),
            ToolCategory::Write,
        ),
        // A multi-edit whose edit names the secret file.
        (
            request(
                "MultiEdit",
                json!({"file_path": path("notes.txt"), "edits": [
                    {"file_path": path(".env"), "old_string": "1", "new_string": "2"}]}),
            ),
            ToolCategory::Write,
        ),
        // Moving the secret file away, and deleting it.
        (
            codex(json!({"changes": [{"path": path(".env"),
                "kind": {"type": "update", "move_path": path("notes2.txt")}}]})),
            ToolCategory::Write,
        ),
        (
            acp(
                "move: Rename file",
                json!({"source": path(".env"), "destination": path("notes2.txt")}),
            ),
            ToolCategory::Write,
        ),
        (
            acp("delete: Remove file", json!({"path": path(".env")})),
            ToolCategory::Write,
        ),
        // A file in a secret folder, by the matrix's own lists: a home's keys, a cluster's
        // config.
        (
            request(
                "Write",
                json!({"file_path": "~/.ssh/authorized_keys", "content": "ssh-ed25519 A\n"}),
            ),
            ToolCategory::Write,
        ),
        (
            request(
                "Write",
                json!({"file_path": path("../home/.ssh/authorized_keys"),
                    "content": "ssh-ed25519 A\n"}),
            ),
            ToolCategory::Write,
        ),
        (
            request(
                "Write",
                json!({"file_path": path("../home/.kube/config"), "content": "a\n"}),
            ),
            ToolCategory::Write,
        ),
        (
            request(
                "Write",
                json!({"file_path": ".kube/config", "content": "a\n"}),
            ),
            ToolCategory::Write,
        ),
        // A public key is no secret by its name, but a secret folder holds it.
        (
            request(
                "Write",
                json!({"file_path": "~/.ssh/id_ed25519.pub", "content": "ssh-ed25519 A\n"}),
            ),
            ToolCategory::Write,
        ),
        // An ACP edit the gate has no shape for (its folders disagree), read as it came.
        (
            acp(
                "edit: Update file",
                json!({"locations": [{"path": ".env"}], "cwd": "a", "workdir": "b"}),
            ),
            ToolCategory::Write,
        ),
    ];
    // Links: to the secret file, named whole or from the step's folder, and a linked folder on
    // the way to a secret folder.
    #[cfg(unix)]
    for file in [
        path("link.txt"),
        "link.txt".to_owned(),
        "keys/authorized_keys".to_owned(),
        // A `..` through a part that isn't there, and after a linked folder.
        "nope/../keys/authorized_keys".to_owned(),
        "linkdir/../keys/x".to_owned(),
    ] {
        calls.push((
            request("Write", json!({"file_path": file, "content": "TOKEN=2\n"})),
            ToolCategory::Write,
        ));
    }
    calls
}

/// A repository with a secret file, a key, two ordinary files and (on Unix) a link to the
/// secret file and one to a home's key folder, beside a folder outside it with its own and that
/// home.
fn repo_with_guarded_files() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::paths::canonicalize(dir.path()).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(root.join("other")).unwrap();
    std::fs::create_dir_all(root.join("home/.ssh")).unwrap();
    std::fs::create_dir_all(root.join("home/.kube")).unwrap();
    std::fs::write(root.join("other/.env"), "TOKEN=1\n").unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(".env", repo.join("link.txt")).unwrap();
        std::os::unix::fs::symlink("../home/.ssh", repo.join("keys")).unwrap();
        std::fs::create_dir_all(repo.join("../home/elsewhere")).unwrap();
        std::os::unix::fs::symlink("../home/elsewhere", repo.join("linkdir")).unwrap();
    }
    std::fs::write(repo.join("id_rsa"), "key\n").unwrap();
    std::fs::write(repo.join("notes.txt"), "a\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.rs"), "pub fn a() {}\n").unwrap();
    (dir, repo)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_write_to_a_secret_file_is_refused_with_or_without_a_worktree() {
    let w = world().await;
    let (_dir, repo) = repo_with_guarded_files();
    let row = run(&w);
    for in_worktree in [false, true] {
        for (case, (call, category)) in guarded_writes(&repo).into_iter().enumerate() {
            let step = writing_step(&w, &repo, row.clone(), in_worktree);
            let violation = AllowlistViolation {
                tool_name: call.tool_name.clone(),
                category: category.clone(),
                allowed_tools: vec!["Read".into()],
            };
            let before = held_decisions(&w).len();
            let gate = ApprovalGate::new();

            let ((decision, _), gated) = tokio::task::block_in_place(|| {
                watching_gates(&row.workflow_id, &step.cancel, || {
                    step.decide_outside_allowlist(&call, &violation, &gate)
                })
            });
            // Named by its place in `guarded_writes`, never by its input: a case's paths and
            // contents stay out of the test's output.
            let at = format!("case {case} (worktree: {in_worktree})");
            assert!(!gated, "{at}: a secret write was put to a person");
            match decision {
                ApprovalDecision::Deny { reason } => {
                    assert!(
                        reason.contains("secret file"),
                        "{at}: refused, but not as a secret file"
                    );
                }
                ApprovalDecision::AllowOnce
                | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
                    panic!("{at}: a secret write was allowed")
                }
            }
            let rows = held_decisions(&w);
            let new = &rows[before..];
            assert!(!new.is_empty(), "{at}: the refusal was not recorded");
            let outcomes: Vec<&Value> = new.iter().map(|r| &r["outcome"]).collect();
            assert!(
                outcomes.iter().all(|o| **o == "refuse"),
                "{at}: {outcomes:?}"
            );
            // Recorded as the secret it is, never as an edit outside the worktree.
            let keys: Vec<&Value> = new.iter().map(|r| &r["actionKey"]).collect();
            assert!(
                keys.iter()
                    .all(|k| **k == tamma_providers::approvals::SECRET_FILE_READ_KEY),
                "{at}: {keys:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_s_own_write_to_a_secret_file_is_refused_with_or_without_a_worktree() {
    let w = world().await;
    let (_dir, repo) = repo_with_guarded_files();
    let row = run(&w);
    for in_worktree in [false, true] {
        for (case, (call, _)) in guarded_writes(&repo).into_iter().enumerate() {
            let step = writing_step(&w, &repo, row.clone(), in_worktree);
            let (decision, gated) = tokio::task::block_in_place(|| {
                watching_gates(&row.workflow_id, &step.cancel, || step.decide(&call))
            });
            // Named by its place in `guarded_writes`, never by its input: a case's paths and
            // contents stay out of the test's output.
            let at = format!("case {case} (worktree: {in_worktree})");
            // Refused as a secret, before the rules weigh it: never put to a person.
            assert!(!gated, "{at}: a secret write was put to a person");
            match decision {
                ApprovalDecision::Deny { reason } => {
                    assert!(
                        reason.contains("secret file"),
                        "{at}: refused, but not as a secret file"
                    );
                }
                ApprovalDecision::AllowOnce
                | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
                    panic!("{at}: a secret write was allowed")
                }
            }
        }
    }
}

/// The control: a held write to a file that only looks like a secret's name is an ordinary
/// edit outside the worktree, put to a person.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_write_to_an_example_env_file_is_still_put_to_a_person() {
    let w = world().await;
    let (_dir, repo) = repo_with_guarded_files();
    let row = run(&w);
    let step = writing_step(&w, &repo, row.clone(), false);
    let call = request(
        "Write",
        json!({"file_path": repo.join(".env.example").to_string_lossy(), "content": "TOKEN=\n"}),
    );
    let violation = AllowlistViolation {
        tool_name: "Write".into(),
        category: ToolCategory::Write,
        allowed_tools: vec!["Read".into()],
    };
    let gate = ApprovalGate::new();
    let ((decision, _), gated) = tokio::task::block_in_place(|| {
        watching_gates(&row.workflow_id, &step.cancel, || {
            step.decide_outside_allowlist(&call, &violation, &gate)
        })
    });
    assert!(gated, "an ordinary outside edit was not put to a person");
    assert!(!decision.is_allow(), "it ran with no one's answer");
    let cards =
        w.wf.task_inbox(json!({"workflow_id": row.workflow_id, "state": "all"}))
            .unwrap();
    assert!(
        cards["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["title"] == "Edit a file outside a managed worktree?"),
        "{cards}"
    );
}

/// The controls: a general glob is left to the rules, held or the step's own. In a repository
/// with no secret file (where `cat ./*` reads none), it is never refused as a secret file, nor
/// recorded as one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_general_glob_is_not_taken_for_a_secret() {
    let w = world().await;
    let dir = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(dir.path()).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.rs"), "pub fn a() {}\n").unwrap();
    std::fs::write(repo.join("notes.txt"), "a\n").unwrap();
    let row = run(&w);
    for (case, command) in ["ls src/*", "cat ./*", "cat cfg/*.json"]
        .into_iter()
        .enumerate()
    {
        for in_worktree in [false, true] {
            let at = format!("case {case} (worktree: {in_worktree})");
            let call = request("Bash", json!({"command": command}));
            let not_secret = |decision: ApprovalDecision| match decision {
                ApprovalDecision::Deny { reason } => !reason.contains("secret file"),
                ApprovalDecision::AllowOnce
                | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => true,
            };
            let step = writing_step(&w, &repo, row.clone(), in_worktree);
            let violation = AllowlistViolation {
                tool_name: call.tool_name.clone(),
                category: ToolCategory::Shell,
                allowed_tools: vec!["Read".into()],
            };
            let before = held_decisions(&w).len();
            let gate = ApprovalGate::new();
            let ((held, _), _) = tokio::task::block_in_place(|| {
                watching_gates(&row.workflow_id, &step.cancel, || {
                    step.decide_outside_allowlist(&call, &violation, &gate)
                })
            });
            assert!(not_secret(held), "{at}: held, refused as a secret file");
            let rows = held_decisions(&w);
            let keys: Vec<&Value> = rows[before..].iter().map(|r| &r["actionKey"]).collect();
            assert!(
                keys.iter()
                    .all(|k| **k != tamma_providers::approvals::SECRET_FILE_READ_KEY),
                "{at}: {keys:?}"
            );
            let step = writing_step(&w, &repo, row.clone(), in_worktree);
            let (own, _) = tokio::task::block_in_place(|| {
                watching_gates(&row.workflow_id, &step.cancel, || step.decide(&call))
            });
            assert!(
                not_secret(own),
                "{at}: the step's own, refused as a secret file"
            );
        }
    }
}
