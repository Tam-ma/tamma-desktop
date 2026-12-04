//! Agents never work in the person's own checkout: stages before implementation run in the
//! run's managed worktree, and the orchestrator's chat turn runs in the project's orch worktree.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{git, pending_task, Harness};
use serde_json::json;

#[test]
fn stages_before_implementation_run_in_the_runs_worktree() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 44}), "local:test")
        .unwrap();
    let id = wf
        .workflow_start(
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj",
                "repo_path": repo, "test_command": ["cargo", "test"], "title": "Add greeting"}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Research, ambiguity and the plan ran; the plan now waits for a person.
    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], "document-type:plan", "{task}");

    let rec = h
        .workspace
        .as_ref()
        .unwrap()
        .list(None)
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == id)
        .expect("the first stage made the run's checkout");
    let calls = h.agent.calls();
    assert!(calls.len() >= 3, "{calls:?}");
    for call in calls {
        let cwd = call.cwd.expect("a stage runs in a folder");
        assert_eq!(cwd, rec.worktree_path, "{:?}", call.document_type);
        assert_ne!(cwd, repo);
    }
    // The person's checkout is untouched.
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
}

#[test]
fn the_orch_chat_turn_runs_in_its_own_reusable_worktree() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let root = Some(("proj".to_owned(), repo.to_string_lossy().into_owned()));
    for text in ["What is in this project?", "And the README?"] {
        wf.orc_project_chat(
            json!({"project_id": "proj", "text": text}),
            "local:test",
            root.clone(),
        )
        .unwrap();
    }
    let calls = h.chat.calls();
    assert_eq!(calls.len(), 2);
    let ws = h.workspace.as_ref().unwrap();
    let rec = ws
        .list(Some(&repo))
        .unwrap()
        .into_iter()
        .find(|r| r.workflow_id == tamma_workflows::orc::workdir::checkout_id("proj"))
        .expect("one managed orch worktree");
    assert_eq!(rec.mode, tamma_git::CheckoutMode::Detached);
    assert!(rec.branch.is_none(), "no branch for the orch");
    for call in &calls {
        let cwd = call.cwd.as_ref().expect("the turn has a folder");
        assert_ne!(cwd, &repo, "never the person's checkout");
        assert_eq!(cwd, &rec.worktree_path, "made once and reused");
    }
    assert_eq!(
        ws.list(Some(&repo)).unwrap().len(),
        1,
        "one orch worktree per project"
    );
}

#[test]
fn the_orch_worktree_moves_to_the_remote_default_only_while_clean() {
    let (h, repo) = Harness::new().with_git();
    git(
        &h.base,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    let origin = h.base.join("origin.git");
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    let ws = h.workspace.as_ref().unwrap();
    let path = {
        let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
        held.path.clone().unwrap()
    };
    let head = |p: &std::path::Path| git(p, &["rev-parse", "HEAD"]);
    assert_eq!(head(&path), head(&repo));

    // Someone lands a commit on the remote default.
    std::fs::write(repo.join("new.txt"), "new\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "new"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let landed = head(&repo);

    // A stray edit in the orch worktree is kept: no refresh while it is dirty.
    std::fs::write(path.join("stray.txt"), "stray\n").unwrap();
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
    assert_eq!(held.path.as_deref(), Some(path.as_path()));
    assert_ne!(head(&path), landed);
    drop(held);

    // Clean and idle: the next turn starts from the fetched remote default.
    std::fs::remove_file(path.join("stray.txt")).unwrap();
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
    assert_eq!(head(&path), landed);

    // One turn at a time: a second turn waits for the first, then starts from the commit that
    // landed meanwhile.
    std::fs::write(repo.join("later.txt"), "later\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "later"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let later = head(&repo);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let second = tamma_workflows::orc::workdir::acquire(Some(ws), "proj", &repo);
            tx.send((second.path.clone(), head(&path))).unwrap();
        });
        let waited = rx.recv_timeout(std::time::Duration::from_millis(500));
        assert!(waited.is_err(), "the second turn waits: {waited:?}");
        assert_eq!(head(&path), landed, "not moved under the running turn");
        drop(held);
        let (second, at) = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        assert_eq!(second.as_deref(), Some(path.as_path()));
        assert_eq!(at, later);
    });

    // A turn committed in it: it is left as it is from then on.
    std::fs::write(path.join("orch.txt"), "orch\n").unwrap();
    git(&path, &["add", "-A"]);
    git(&path, &["commit", "-q", "--no-verify", "-m", "orch commit"]);
    let committed = head(&path);
    std::fs::write(repo.join("last.txt"), "last\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "last"]);
    git(&repo, &["push", "-q", "origin", "main"]);
    drop(tamma_workflows::orc::workdir::acquire(
        Some(ws),
        "proj",
        &repo,
    ));
    assert_eq!(head(&path), committed);
    let rec = ws
        .list(Some(&repo))
        .unwrap()
        .into_iter()
        .find(|r| r.worktree_path == path)
        .unwrap();
    assert!(rec.note.is_some(), "{rec:?}");
}

#[test]
fn a_turn_in_another_repositorys_orch_worktree_does_not_block_a_refresh() {
    let with_origin = || {
        let (h, repo) = Harness::new().with_git();
        git(
            &h.base,
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        let origin = h.base.join("origin.git");
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        (h, repo)
    };
    // The same project id in two workspaces (two daemons' state, or two test harnesses).
    let (a, repo_a) = with_origin();
    let (b, repo_b) = with_origin();
    let ws_a = a.workspace.as_ref().unwrap();
    let ws_b = b.workspace.as_ref().unwrap();
    let first = tamma_workflows::orc::workdir::acquire(Some(ws_b), "shared-id", &repo_b);
    let path_b = first.path.clone().unwrap();
    drop(first);
    let busy = tamma_workflows::orc::workdir::acquire(Some(ws_a), "shared-id", &repo_a);
    assert!(busy.path.is_some());

    std::fs::write(repo_b.join("new.txt"), "new\n").unwrap();
    git(&repo_b, &["add", "-A"]);
    git(&repo_b, &["commit", "-q", "--no-verify", "-m", "new"]);
    git(&repo_b, &["push", "-q", "origin", "main"]);
    let landed = git(&repo_b, &["rev-parse", "HEAD"]);
    drop(tamma_workflows::orc::workdir::acquire(
        Some(ws_b),
        "shared-id",
        &repo_b,
    ));
    assert_eq!(git(&path_b, &["rev-parse", "HEAD"]), landed);
}

#[test]
fn orch_workdir_creates_private_temp_dir_and_removes_it_on_drop() {
    let (h, repo) = Harness::new().with_git();
    let ws = h.workspace.as_ref().unwrap();
    let held = tamma_workflows::orc::workdir::acquire(Some(ws), "proj-temp", &repo);
    let temp = held
        .scratch_dir
        .clone()
        .expect("orch workdir creates per-turn private temp dir");
    assert!(temp.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&temp)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
    }
    std::fs::write(temp.join("note.txt"), "hi").unwrap();
    drop(held);
    assert!(
        !temp.exists(),
        "per-turn temp dir must be cleaned up on drop"
    );
}
