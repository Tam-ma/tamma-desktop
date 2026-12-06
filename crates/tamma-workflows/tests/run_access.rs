//! What a run's agents may read: the run's worktree, the run's evidence folder under Tamma's
//! data home (the checks Tamma ran, the reports, the done evidence), and for reviewers the
//! diff against the base. Nothing else outside the worktree: not another run's folder, not
//! Tamma's store, and never a write into the evidence folder.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};

use common::{pending_task, Harness};
use serde_json::json;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::ImplementPhase;

/// The flags every git diff, log and show must carry.
const G: &str = "--no-ext-diff --no-textconv";
fn req(tool: &str, input: serde_json::Value) -> ApprovalRequest {
    serde_json::from_value(json!({"request_id": "r", "tool_name": tool, "input": input})).unwrap()
}

fn read(p: &Path) -> ApprovalRequest {
    req("Read", json!({"file_path": p.to_string_lossy()}))
}

fn shell(command: String) -> ApprovalRequest {
    req("Bash", json!({ "command": command }))
}

#[test]
fn reviewers_and_implementers_read_the_runs_records_and_diff_but_nothing_else() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[(
            "tests/greeting.rs",
            "#[test] fn greets() { assert_eq!(greet(), \"hi\"); }\n",
        )],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    // Red fails, green passes.
    h.runner.outcomes(&[false, true]);
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"], "title": "Add greeting"}),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    // Merge waits for a person: every agent turn has run.
    assert_eq!(
        pending_task(&wf, &id)["action_key"],
        "effect:forge.pr.merge"
    );
    let st = wf.workflow_status(json!({ "workflow_id": id })).unwrap();
    let implement = &st["outputs"]["implement"];
    let (base, head) = (
        implement["base_oid"].as_str().unwrap().to_owned(),
        implement["head"].as_str().unwrap().to_owned(),
    );
    let wt = h
        .workspace
        .as_ref()
        .unwrap()
        .get(implement["worktree_id"].as_str().unwrap())
        .unwrap()
        .worktree_path;
    let workflows_dir = h.base.join("state").join("workflows");
    let dir = workflows_dir.join("runs").join(&id).join("evidence");
    let canonical_repo = tamma_core::paths::canonicalize(&repo).unwrap();

    // The reviewer's turn: the evidence folder, the project's original checkout (read only),
    // and the run's commits, and its brief says where the evidence folder is.
    let calls = h.agent.calls();
    let reviewer = calls
        .iter()
        .find(|c| c.document_type == K::Review && c.brief.contains("Review the exact commit"))
        .unwrap();
    let policy = &reviewer.approval_policy;
    let expected_roots = vec![dir.clone(), canonical_repo.clone()];
    assert_eq!(policy.read_roots, expected_roots);
    assert!(policy.revisions.contains(&base) && policy.revisions.contains(&head));
    assert!(reviewer.brief.contains(&dir.display().to_string()));
    // Every other stage turn has the same read roots.
    for c in &calls {
        assert_eq!(
            c.approval_policy.read_roots, expected_roots,
            "{:?}",
            c.document_type
        );
    }
    let implementer = h.implementer.calls();
    assert!(implementer
        .iter()
        .all(|c| c.approval_policy.read_roots == expected_roots));
    assert!(implementer[0]
        .render_prompt()
        .contains(&dir.display().to_string()));

    // What Tamma ran itself is there.
    let checks: Vec<PathBuf> = std::fs::read_dir(dir.join("checks"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let file = checks
        .iter()
        .find(|p| {
            std::fs::read_to_string(p)
                .unwrap()
                .contains("test result: ok")
        })
        .unwrap_or_else(|| panic!("{checks:?}"))
        .clone();

    // Both directions, at the dial a run usually works at.
    let at = |p: &ReadPolicy, edits: bool| ReadPolicy {
        dial: 75,
        worktree_edits: edits,
        ..p.clone()
    };
    let reviewer_at_75 = at(policy, false);
    for r in [
        read(&file),
        // Spelled with `/`: an unquoted Windows path is never a read in scope (#315).
        shell(format!("cat {}", file.to_string_lossy().replace('\\', "/"))),
        shell(format!("ls {}", dir.to_string_lossy().replace('\\', "/"))),
        shell(format!("git diff {G} {base} {head}")),
        shell(format!("git diff {G} --stat {base}..{head}")),
        shell(format!("git log {G} --oneline {base}..{head}")),
        // With no diff program configured the flags turn nothing off.
        shell(format!("git diff {base} {head}")),
        shell(format!("git log {base}..{head}")),
    ] {
        assert!(reviewer_at_75.allows(Some(&wt), &r), "{:?}", r.input);
    }
    // Where git would start a diff program, the diff must turn it off.
    let git_config = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("config")
            .args(args)
            .current_dir(&wt)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git_config(&["diff.external", "false"]);
    for c in [
        format!("git diff {base} {head}"),
        format!("git diff --no-ext-diff {base} {head}"),
        format!("git diff --no-textconv {base} {head}"),
    ] {
        assert!(!reviewer_at_75.allows(Some(&wt), &shell(c.clone())), "{c}");
    }
    assert!(reviewer_at_75.allows(Some(&wt), &shell(format!("git diff {G} {base} {head}"))));
    git_config(&["--unset", "diff.external"]);
    let other = workflows_dir.join("runs").join("wf-other").join("evidence");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("README.txt"), "another run").unwrap();
    let store = std::fs::read_dir(&workflows_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_file())
        .expect("the workflow store");
    for r in [
        read(&other.join("README.txt")),
        shell(format!("cat {}", other.join("README.txt").display())),
        read(&store),
        shell(format!("cat {}", store.display())),
        shell(format!("git diff {G} {base} main")),
        shell(format!(
            "git diff {G} 1234567890abcdef1234567890abcdef12345678"
        )),
    ] {
        assert!(!reviewer_at_75.allows(Some(&wt), &r), "{:?}", r.input);
        assert!(
            !reviewer_at_75.in_scope(Some(&wt), &r) || r.tool_name == "Read",
            "{:?}",
            r.input
        );
    }
    // The implementer writes in its worktree, never in the evidence folder or the original
    // checkout; it can read the original checkout, but cannot execute or read secrets there.
    std::fs::write(canonical_repo.join(".env"), "API_KEY=secret\n").unwrap();
    std::fs::create_dir_all(canonical_repo.join("node_modules/.bin")).unwrap();
    std::fs::write(
        canonical_repo.join("node_modules/.bin/tool"),
        "#!/bin/sh\necho hi\n",
    )
    .unwrap();
    let repo_readme = canonical_repo.join("README.md");
    let implementer_at_75 = at(&implementer[0].approval_policy, true);
    let write = |p: &Path| {
        req(
            "Write",
            json!({"file_path": p.to_string_lossy(), "content": "x"}),
        )
    };
    assert!(implementer_at_75.in_scope(Some(&wt), &write(&wt.join("src/new.rs"))));
    assert!(!implementer_at_75.in_scope(Some(&wt), &write(&file)));
    assert!(!implementer_at_75.allows(Some(&wt), &write(&file)));
    assert!(!implementer_at_75.in_scope(Some(&wt), &write(&repo_readme)));
    assert!(!implementer_at_75.allows(Some(&wt), &write(&repo_readme)));
    assert!(reviewer_at_75.allows(Some(&wt), &read(&repo_readme)));
    assert!(reviewer_at_75.allows(
        Some(&wt),
        &shell(format!("cat '{}'", repo_readme.display()))
    ));
    assert!(reviewer_at_75.allows(
        Some(&wt),
        &shell(format!(
            "git -C '{}' log --oneline -n 5",
            canonical_repo.display()
        ))
    ));
    assert!(!implementer_at_75.allows(Some(&wt), &read(&canonical_repo.join(".env"))));
    assert!(!implementer_at_75.allows(
        Some(&wt),
        &shell(format!(
            "'{}'",
            canonical_repo.join("node_modules/.bin/tool").display()
        ))
    ));

    // Nothing that leaves this computer names the evidence folder or original checkout path.
    for e in h.events.lock().unwrap().iter() {
        let raw = serde_json::to_string(&e.payload).unwrap();
        assert!(
            !raw.contains(&dir.display().to_string()),
            "{}: {raw}",
            e.event_type
        );
        assert!(
            !raw.contains(&canonical_repo.display().to_string()),
            "{}: {raw}",
            e.event_type
        );
        assert!(!raw.contains("/runs/"), "{}: {raw}", e.event_type);
    }
}

#[test]
fn in_place_runs_do_not_add_original_checkout_read_root() {
    let h = Harness::new();
    let repo = h.base.join("in-place-repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    // No workspace port -> runs in-place in `repo`, not in a managed worktree.
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.triage",
                "issue_id": "ISSUE-8",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "title": "Triage in place"
            }),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let dir = h
        .base
        .join("state/workflows/runs")
        .join(&id)
        .join("evidence");
    let calls = h.agent.calls();
    assert!(!calls.is_empty());
    for c in &calls {
        assert_eq!(c.cwd.as_deref(), Some(repo.as_path()));
        assert_eq!(c.approval_policy.read_roots, std::slice::from_ref(&dir));
    }
}

#[test]
fn original_checkout_inside_state_root_is_not_added_as_read_root() {
    let mut h = Harness::new();
    let nested_repo = h.base.join("state").join("nested-repo");
    std::fs::create_dir_all(&nested_repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(&nested_repo)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(nested_repo.join("README.md"), "nested\n").unwrap();
    for args in [
        &["add", "-A"][..],
        &["commit", "-q", "--no-verify", "-m", "init"],
    ] {
        assert!(std::process::Command::new("git")
            .args(args)
            .current_dir(&nested_repo)
            .status()
            .unwrap()
            .success());
    }
    h.workspace = Some(std::sync::Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(
            h.base.join("state").join("worktrees"),
        ))
        .unwrap(),
    ));
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.triage",
                "issue_id": "ISSUE-9",
                "project_id": "proj",
                "repo_path": nested_repo.to_string_lossy(),
                "title": "Nested repo in state root"
            }),
            "local:test",
        )
        .unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let dir = h
        .base
        .join("state/workflows/runs")
        .join(&id)
        .join("evidence");
    let calls = h.agent.calls();
    assert!(!calls.is_empty());
    // Fail closed: original checkout inside state_root is never added to read_roots.
    for c in &calls {
        assert_eq!(c.approval_policy.read_roots, std::slice::from_ref(&dir));
    }
}
