//! D2-3 / D2-4 end-to-end tests through the daemon's JSON-RPC entry point.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_pty::b64;
use tammad::Client;

fn code(err: &tammad::ClientError) -> Option<ErrorCode> {
    err.rpc().and_then(|e| e.kind())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // Never let a test-side read (e.g. `status`) opportunistically refresh the real index.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository with `main` at one commit.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(dir.path())
        .unwrap()
        .join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    (dir, repo)
}

async fn event_types(c: &mut Client) -> Vec<String> {
    let page = c
        .call("events.replay", json!({"after_seq": "0", "limit": 128}))
        .await
        .unwrap();
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap().to_owned())
        .collect()
}

/// The person's own call follows the tool's rules: a run that is not finished keeps its working
/// copy, and `force` takes unsaved work only after an answer that named it.
#[tokio::test]
async fn worktree_remove_names_unsaved_work_before_it_goes() {
    let home = Home::new();
    let (_r, repo) = repo();
    std::fs::write(repo.join(".git/info/exclude"), ".env*\n").unwrap();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let created = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-1", "base_ref": "main"}),
        )
        .await
        .unwrap();
    let wt = &created["worktree"];
    let id = wt["worktree_id"].as_str().unwrap().to_owned();
    let branch = wt["branch"].as_str().unwrap().to_owned();
    let path = PathBuf::from(wt["worktree_path"].as_str().unwrap());
    std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
    std::fs::write(path.join(".env"), "KEY=\n").unwrap();

    let set = |status: &str| {
        let db = home.root.path().join("workflows/workflows.sqlite");
        rusqlite::Connection::open(db)
            .unwrap()
            .execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 VALUES ('wf-1', 'adl.plan', 1, 'I-1', 'proj', 'c-1', ?1, 0, 0, 0, '{}', '[]',
                    '{}', '{}', '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z')
                 ON CONFLICT (workflow_id) DO UPDATE SET status = excluded.status",
                [status],
            )
            .unwrap();
    };
    async fn refused(c: &mut Client, params: Value) -> Value {
        let err = c.call("worktree.remove", params).await.unwrap_err();
        assert_eq!(code(&err), Some(ErrorCode::Conflict));
        err.rpc().unwrap().data.clone().unwrap()
    }

    for status in ["waiting", "failed"] {
        set(status);
        let data = refused(&mut c, json!({"worktree_id": id, "force": true})).await;
        assert_eq!(data["code"], "WORKTREE.RUN_NOT_FINISHED", "{status}");
    }
    set("completed");
    let data = refused(&mut c, json!({"worktree_id": id, "force": true})).await;
    assert_eq!(data["code"], "WORKTREE.UNSAVED");
    assert_eq!(
        (&data["files"], &data["ignored"]),
        (&json!(1), &json!([".env"]))
    );

    // Something new since: that answer no longer counts.
    std::fs::write(path.join(".env.local"), "KEY=\n").unwrap();
    let again = json!({"worktree_id": id, "force": true, "seen": data["token"]});
    let data = refused(&mut c, again).await;
    assert_eq!(data["ignored"], json!([".env", ".env.local"]));
    assert!(path.join("draft.txt").exists());

    // Seen, but without `force`.
    let seen = data["token"].clone();
    refused(&mut c, json!({"worktree_id": id, "seen": seen})).await;
    c.call(
        "worktree.remove",
        json!({"worktree_id": id, "force": true, "seen": seen}),
    )
    .await
    .unwrap();
    assert!(!path.exists());
    git(&repo, &["rev-parse", "--verify", &branch]);

    // No event names a file.
    let page = c
        .call("events.replay", json!({"after_seq": "0", "limit": 128}))
        .await
        .unwrap();
    assert!(!page.to_string().contains(".env"));
}

/// What can't be read can't be named, so nothing makes the call remove it.
#[tokio::test]
async fn worktree_remove_keeps_a_copy_it_cannot_read() {
    let home = Home::new();
    let (_r, repo) = repo();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let created = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-1", "base_ref": "main"}),
        )
        .await
        .unwrap();
    let id = &created["worktree"]["worktree_id"];
    let path = PathBuf::from(created["worktree"]["worktree_path"].as_str().unwrap());
    std::fs::write(path.join("draft.txt"), "draft\n").unwrap();
    std::fs::write(path.join(".git"), "gitdir: /nowhere\n").unwrap();
    for seen in [Value::Null, json!(""), json!("unreadable")] {
        let err = c
            .call(
                "worktree.remove",
                json!({"worktree_id": id, "force": true, "seen": seen}),
            )
            .await
            .unwrap_err();
        let data = err.rpc().unwrap().data.clone().unwrap();
        assert_eq!(
            (&data["unreadable"], &data["token"]),
            (&json!(true), &Value::Null)
        );
        assert!(path.join("draft.txt").exists());
    }
}

#[tokio::test]
async fn worktree_rpc_lifecycle() {
    let home = Home::new();
    let (_r, repo) = repo();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let features = &c.ack.as_ref().unwrap().capabilities.features;
    assert!(features.iter().any(|f| f == "worktree"));
    assert!(features.iter().any(|f| f == "pty"));

    let created = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-1", "base_ref": "main"}),
        )
        .await
        .unwrap();
    let wt = &created["worktree"];
    let id = wt["worktree_id"].as_str().unwrap().to_owned();
    let path = PathBuf::from(wt["worktree_path"].as_str().unwrap());
    assert_eq!(wt["ownership_state"], "active");
    assert_eq!(wt["resolved_base_oid"], git(&repo, &["rev-parse", "HEAD"]));
    assert!(path.starts_with(home.root.path().join("worktrees")));
    assert!(path.join("README.md").exists());

    // Invalid and ambiguous refs are client errors.
    let err = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-2", "base_ref": "main~1"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));
    git(&repo, &["tag", "main"]);
    let err = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-2", "base_ref": "main"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));
    assert!(err.rpc().unwrap().data.as_ref().unwrap()["candidates"].is_array());

    let list = c
        .call("worktree.list", json!({"repo_path": repo}))
        .await
        .unwrap();
    assert_eq!(list["worktrees"].as_array().unwrap().len(), 1);

    // A turn: begin, edit, end, diff, guarded restore.
    let begin = c
        .call(
            "worktree.checkpoint",
            json!({"worktree_id": id, "phase": "begin", "run_id": "run-1", "turn_id": "turn-1"}),
        )
        .await
        .unwrap();
    let cp_id = begin["checkpoint"]["checkpoint_id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::write(path.join("agent.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(path.join("README.md"), "hello\nworld\n").unwrap();
    let end = c
        .call(
            "worktree.checkpoint",
            json!({"worktree_id": id, "phase": "end", "turn_id": "turn-1"}),
        )
        .await
        .unwrap();
    assert_eq!(end["checkpoint"]["state"], "sealed");
    assert_eq!(end["checkpoint"]["attribution"]["status"], "clean");

    let mut cursor = Value::Null;
    let mut rows = 0;
    let mut paths = Vec::new();
    for _ in 0..10 {
        let page = c
            .call(
                "worktree.diff",
                json!({"checkpoint_id": cp_id, "cursor": cursor, "max_rows": 2, "layout": "split"}),
            )
            .await
            .unwrap();
        assert_eq!(page["layout"], "split");
        for f in page["files"].as_array().unwrap() {
            let p = f["path"].as_str().unwrap().to_owned();
            if !paths.contains(&p) {
                paths.push(p);
            }
            for h in f["hunks"].as_array().unwrap() {
                rows += h["rows"].as_array().unwrap().len();
            }
        }
        cursor = page["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert!(cursor.is_null(), "paging terminates");
    assert_eq!(paths, vec!["README.md", "agent.txt"]);
    assert_eq!(rows, 2 + 3, "README context+add, agent.txt three adds");
    let by_turn = c
        .call(
            "worktree.diff",
            json!({"worktree_id": id, "turn_id": "turn-1"}),
        )
        .await
        .unwrap();
    assert_eq!(by_turn["checkpoint_id"], cp_id);

    let err = c
        .call(
            "worktree.restore",
            json!({"checkpoint_id": cp_id, "expected_generation": 42}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));
    assert_eq!(
        err.rpc().unwrap().data.as_ref().unwrap()["reason"],
        "generation_mismatch"
    );
    assert!(
        path.join("agent.txt").exists(),
        "refused restore wrote nothing"
    );
    let restored = c
        .call(
            "worktree.restore",
            json!({"checkpoint_id": cp_id, "expected_generation": 1}),
        )
        .await
        .unwrap();
    assert_eq!(restored["restored"]["generation"], 2);
    assert!(!path.join("agent.txt").exists());
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "hello\n"
    );

    let report = c.call("worktree.reconcile", json!({})).await.unwrap();
    assert!(report["report"]["promoted"].as_array().unwrap().is_empty());

    // No run by that id is stored, so nobody knows whether it is in use: the first call only
    // says so.
    let refused = c
        .call("worktree.remove", json!({"worktree_id": id}))
        .await
        .unwrap_err();
    let data = refused.rpc().unwrap().data.clone().unwrap();
    assert_eq!(data["code"], "WORKTREE.UNSAVED");
    assert_eq!(data["owner_known"], false);
    let removed = c
        .call(
            "worktree.remove",
            json!({"worktree_id": id, "force": true, "seen": data["token"], "expected_generation": 2}),
        )
        .await
        .unwrap();
    assert_eq!(removed["removed"]["worktree_id"], id);
    assert!(!path.exists());
    let err = c
        .call("worktree.remove", json!({"worktree_id": id}))
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::NotFound));

    let types = event_types(&mut c).await;
    for expected in [
        "WORKTREE.RECONCILE.SUCCEEDED",
        "WORKTREE.CREATE.REQUESTED",
        "WORKTREE.CREATE.SUCCEEDED",
        "WORKTREE.CREATE.FAILED",
        "CHECKPOINT.CAPTURE.SUCCEEDED",
        "CHECKPOINT.RESTORE.FAILED",
        "CHECKPOINT.RESTORE.SUCCEEDED",
        "WORKTREE.REMOVE.SUCCEEDED",
    ] {
        assert!(
            types.iter().any(|t| t == expected),
            "missing {expected}: {types:?}"
        );
    }
    daemon.shutdown().await;
}

/// Collects `pty.output` pages for `attachment` until the decoded text contains `needle`.
async fn output_until(c: &mut Client, attachment: u64, needle: &str) -> (String, Value) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut text = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let n = c.next_notification(left).await.unwrap_or_else(|_| {
            panic!(
                "timed out waiting for {needle:?}: {}",
                String::from_utf8_lossy(&text)
            )
        });
        if n.method != "pty.output" || n.params["attachment_id"] != attachment {
            continue;
        }
        let page = &n.params["page"];
        text.extend(b64::decode(page["data"].as_str().unwrap()).unwrap());
        let s = String::from_utf8_lossy(&text).into_owned();
        if s.contains(needle) {
            let cursor = json!({"epoch": page["epoch"], "offset": page["next"]});
            return (s, cursor);
        }
    }
}

async fn terminal_info(c: &mut Client, id: &str) -> Value {
    let list = c.call("pty.list", json!({})).await.unwrap();
    list["terminals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["terminal_id"] == id)
        .cloned()
        .unwrap()
}

#[tokio::test]
async fn pty_rpc_reattach_fencing_and_cleanup() {
    let home = Home::new();
    let (_r, repo) = repo();
    let daemon = home.start().await;
    let mut a = client(&daemon).await;
    let wt = a
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-term", "base_ref": "main"}),
        )
        .await
        .unwrap();
    let worktree_id = wt["worktree"]["worktree_id"].as_str().unwrap().to_owned();
    let wt_path = wt["worktree"]["worktree_path"].as_str().unwrap().to_owned();

    // Spawning outside every workspace is refused.
    let err = a
        .call(
            "pty.spawn",
            json!({"cwd": std::env::temp_dir(), "argv": ["/bin/sh"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));
    let err = a
        .call(
            "pty.spawn",
            json!({"worktree_id": worktree_id, "argv": ["/no/such/shell"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Internal));

    let spawned = a
        .call(
            "pty.spawn",
            json!({
                "worktree_id": worktree_id,
                "argv": ["/bin/sh"],
                "env": [["PS1", "$ "], ["ENV", ""]],
                "rows": 30, "cols": 100,
            }),
        )
        .await
        .unwrap();
    let term = spawned["terminal"].clone();
    let tid = term["terminal_id"].as_str().unwrap().to_owned();
    assert_eq!(term["cwd"], wt_path);
    assert_eq!(term["workflow_id"], "wf-term");
    let pid = term["pid"].clone();
    let telemetry = a.call("daemon.telemetry", json!({})).await.unwrap();
    assert_eq!(telemetry["pty"], json!({"total":1,"running":1}));

    // Client A writes; observer B reads without a lease.
    let lease_a = a
        .call("pty.lease.acquire", json!({"terminal_id": tid}))
        .await
        .unwrap();
    let fence_a = lease_a["fence"].as_u64().unwrap();
    let att_a = a
        .call("pty.attach", json!({"terminal_id": tid}))
        .await
        .unwrap();
    let att_a = att_a["attachment_id"].as_u64().unwrap();
    let mut b = client(&daemon).await;
    let att_b = b
        .call("pty.attach", json!({"terminal_id": tid}))
        .await
        .unwrap();
    let att_b = att_b["attachment_id"].as_u64().unwrap();

    a.call(
        "pty.write",
        json!({"terminal_id": tid, "fence": fence_a, "frame": 1, "data": "pwd; stty size; echo fir''st\n"}),
    )
    .await
    .unwrap();
    let (seen, _) = output_until(&mut a, att_a, "first").await;
    assert!(seen.contains(&wt_path) && seen.contains("30 100"), "{seen}");
    output_until(&mut b, att_b, "first").await;

    // A competing acquisition without takeover is refused.
    let err = b
        .call("pty.lease.acquire", json!({"terminal_id": tid}))
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));
    assert_eq!(err.rpc().unwrap().data.as_ref().unwrap()["reason"], "held");

    // Resume point after A's prefix settles, then A disconnects.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let settled = a
        .call(
            "pty.read",
            json!({"terminal_id": tid, "cursor": {"epoch": term["epoch"], "offset": 0}}),
        )
        .await
        .unwrap();
    let resume = json!({"epoch": settled["epoch"], "offset": settled["head"]});
    a.call("pty.detach", json!({"attachment_id": att_a}))
        .await
        .unwrap();
    drop(a);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let info = terminal_info(&mut b, &tid).await;
        if info["lease_holder"].is_null() {
            assert!(info["exit"].is_null(), "the shell outlives its client");
            assert_eq!(info["pid"], pid);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "lease not released on disconnect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Client C reattaches from the retained cursor and takes input ownership.
    let mut c = client(&daemon).await;
    let lease_c = c
        .call("pty.lease.acquire", json!({"terminal_id": tid}))
        .await
        .unwrap();
    let fence_c = lease_c["fence"].as_u64().unwrap();
    assert!(fence_c > fence_a);
    let err = c
        .call(
            "pty.write",
            json!({"terminal_id": tid, "fence": fence_a, "frame": 9, "data": "echo STALE\n"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));
    assert_eq!(
        err.rpc().unwrap().data.as_ref().unwrap()["reason"],
        "stale_fence"
    );
    let att_c = c
        .call("pty.attach", json!({"terminal_id": tid, "cursor": resume}))
        .await
        .unwrap();
    let att_c = att_c["attachment_id"].as_u64().unwrap();
    c.call(
        "pty.write",
        json!({"terminal_id": tid, "fence": fence_c, "frame": 1, "data_b64": b64::encode(b"echo sec''ond\n")}),
    )
    .await
    .unwrap();
    let (newer, _) = output_until(&mut c, att_c, "second").await;
    assert!(
        !newer.contains("first"),
        "only newer bytes after reattach: {newer:?}"
    );
    assert!(!newer.contains("STALE"));
    c.call(
        "pty.resize",
        json!({"terminal_id": tid, "fence": fence_c, "frame": 2, "rows": 40, "cols": 120}),
    )
    .await
    .unwrap();
    let err = c
        .call(
            "pty.resize",
            json!({"terminal_id": tid, "fence": fence_c, "frame": 2, "rows": 41, "cols": 120}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.rpc().unwrap().data.as_ref().unwrap()["reason"],
        "duplicate_frame"
    );

    // Expired / foreign cursors get reset metadata.
    let reset = c
        .call(
            "pty.read",
            json!({"terminal_id": tid, "cursor": {"epoch": "bogus", "offset": 1}}),
        )
        .await
        .unwrap();
    assert_eq!(reset["reset"]["reason"], "wrong_epoch");
    assert_eq!(reset["decoder_reset"], true);

    // Explicit kill: process tree cleaned, viewers told, input rejected afterwards.
    c.call(
        "pty.write",
        json!({"terminal_id": tid, "fence": fence_c, "frame": 3, "data": "sleep 3181 &\n"}),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let killed = c
        .call("pty.kill", json!({"terminal_id": tid}))
        .await
        .unwrap();
    assert_eq!(killed["exit"]["killed"], true);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let n = b.next_notification(Duration::from_secs(15)).await.unwrap();
        if n.method == "pty.exit" && n.params["attachment_id"] == att_b {
            assert_eq!(n.params["exit"]["killed"], true);
            break;
        }
        assert!(Instant::now() < deadline);
    }
    let ps = Command::new("ps")
        .args(["-A", "-o", "command="])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&ps.stdout).contains("sleep 3181"));
    let err = c
        .call(
            "pty.write",
            json!({"terminal_id": tid, "fence": fence_c, "frame": 4, "data": "echo late\n"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));

    // The exit is recorded through the store's writer, which may commit it just after the
    // viewers were told: wait for it.
    let deadline = Instant::now() + Duration::from_secs(15);
    let types = loop {
        let types = event_types(&mut c).await;
        if types.iter().any(|t| t == "TERMINAL.EXIT.RECORDED") || Instant::now() >= deadline {
            break types;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    for expected in [
        "TERMINAL.SPAWN.SUCCEEDED",
        "TERMINAL.SPAWN.FAILED",
        "TERMINAL.LEASE.CHANGED",
        "TERMINAL.EXIT.RECORDED",
    ] {
        assert!(
            types.iter().any(|t| t == expected),
            "missing {expected}: {types:?}"
        );
    }
    let exits = types
        .iter()
        .filter(|t| *t == "TERMINAL.EXIT.RECORDED")
        .count();
    assert_eq!(exits, 1, "exit recorded once");
    daemon.shutdown().await;
}

#[tokio::test]
async fn daemon_shutdown_stops_owned_terminals() {
    let home = Home::new();
    let (_r, _repo) = repo();
    let mut config = home.config();
    let scratch = tempfile::tempdir().unwrap();
    config.workspace_roots = vec![scratch.path().to_path_buf()];
    let daemon = tammad::start(config).await.unwrap();
    let mut c = client(&daemon).await;
    let t = c
        .call(
            "pty.spawn",
            json!({"cwd": scratch.path(), "argv": ["/bin/sh", "-c", "sleep 3182 & sleep 3183"]}),
        )
        .await
        .unwrap();
    assert!(t["terminal"]["pid"].is_u64());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ps = Command::new("ps")
            .args(["-A", "-o", "command="])
            .output()
            .unwrap();
        if String::from_utf8_lossy(&ps.stdout).contains("sleep 3182") {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    c.call("daemon.shutdown", json!({})).await.unwrap();
    daemon.wait().await;
    let ps = Command::new("ps")
        .args(["-A", "-o", "command="])
        .output()
        .unwrap();
    let table = String::from_utf8_lossy(&ps.stdout).into_owned();
    assert!(!table.contains("sleep 3182") && !table.contains("sleep 3183"));
}

#[tokio::test]
async fn worktree_setup_result_and_terminal_env() {
    // The daemon inherits this; a worktree terminal must not.
    std::env::set_var("PORT", "4242");
    let home = Home::new();
    let (_r, repo) = repo();
    // A committed `.tamma/local.toml` must not be able to run a command.
    std::fs::create_dir_all(repo.join(".tamma")).unwrap();
    std::fs::write(
        repo.join(".tamma/local.toml"),
        "[project]\nsetup = \"touch ran-from-repo\"\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "repo config"]);
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let wt = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-setup-env", "base_ref": "main"}),
        )
        .await
        .unwrap();
    let wt = &wt["worktree"];
    let id = wt["worktree_id"].as_str().unwrap().to_owned();
    let path = wt["worktree_path"].as_str().unwrap().to_owned();
    assert_eq!(wt["setup"], "no-script");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!Path::new(&path).join("ran-from-repo").exists());
    assert!(!repo.join("ran-from-repo").exists());

    // The event carries the result only.
    let page = c
        .call("events.replay", json!({"after_seq": "0", "limit": 128}))
        .await
        .unwrap();
    let setup = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "WORKTREE.SETUP.RESULT")
        .cloned()
        .unwrap();
    assert_eq!(
        setup["payload"],
        json!({
            "worktree_id": id,
            "status": "no-script",
            "deps": "none",
            "ecosystem": "none",
            "outcome": "not_needed",
        })
    );

    let t = c
        .call(
            "pty.spawn",
            json!({
                "worktree_id": id,
                "argv": ["/bin/sh", "-c", "echo \"P=$TAMMA_PORT_BASE W=$TAMMA_WORKTREE_PATH X=${PORT-unset} END\"; sleep 5"],
            }),
        )
        .await
        .unwrap();
    let tid = t["terminal"]["terminal_id"].as_str().unwrap().to_owned();
    let att = c
        .call("pty.attach", json!({"terminal_id": tid}))
        .await
        .unwrap();
    let att = att["attachment_id"].as_u64().unwrap();
    let (seen, _) = output_until(&mut c, att, "END").await;
    let want = format!("P={} W={path} X=unset END", tamma_git::port_base(&id));
    assert!(seen.contains(&want), "{seen}");
}

#[tokio::test]
async fn worktree_list_reports_status_and_project_links() {
    let home = Home::new();
    let (_r, repo) = repo();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;

    let added = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = added["project_id"].as_str().unwrap().to_owned();

    let clean_wt = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-clean", "base_ref": "main"}),
        )
        .await
        .unwrap()["worktree"]
        .clone();
    let ahead_wt = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-ahead", "base_ref": "main"}),
        )
        .await
        .unwrap()["worktree"]
        .clone();

    let clean_id = clean_wt["worktree_id"].as_str().unwrap().to_owned();
    let clean_path = PathBuf::from(clean_wt["worktree_path"].as_str().unwrap());
    let ahead_id = ahead_wt["worktree_id"].as_str().unwrap().to_owned();
    let ahead_path = PathBuf::from(ahead_wt["worktree_path"].as_str().unwrap());

    // Advance wf-ahead by 1 commit, then make it dirty with an untracked file.
    std::fs::write(ahead_path.join("feature.txt"), "1234567890").unwrap();
    git(&ahead_path, &["add", "feature.txt"]);
    git(&ahead_path, &["commit", "-q", "-m", "add feature"]);
    std::fs::write(ahead_path.join("untracked.txt"), "dirty").unwrap();

    // Without include_status the list stays cheap: links only, no status fields.
    let cheap = c.call("worktree.list", json!({})).await.unwrap();
    let cheap_items = cheap["worktrees"].as_array().unwrap();
    assert_eq!(cheap_items.len(), 2);
    for w in cheap_items {
        assert!(w["dirty"].is_null() && w["size_bytes"].is_null() && w["ahead"].is_null());
        assert_eq!(w["project_id"], project_id);
    }

    let list = c
        .call("worktree.list", json!({"include_status": true}))
        .await
        .unwrap();
    let items = list["worktrees"].as_array().unwrap();
    assert_eq!(items.len(), 2);

    let clean = items.iter().find(|w| w["worktree_id"] == clean_id).unwrap();
    assert_eq!(clean["dirty"], false);
    assert_eq!(clean["ahead"], 0);
    assert_eq!(clean["behind"], 0);
    assert_eq!(clean["size_bytes"], 6); // "hello\n" (excludes .git)
    assert_eq!(clean["size_approximate"], false);
    assert_eq!(clean["project_id"], project_id);
    assert!(clean["thread_id"].is_null());
    assert!(clean["run_id"].is_null());
    assert!(clean["pr_number"].is_null());
    assert!(clean["pr_url"].is_null());

    let ahead = items.iter().find(|w| w["worktree_id"] == ahead_id).unwrap();
    assert_eq!(ahead["dirty"], true);
    assert_eq!(ahead["ahead"], 1);
    assert_eq!(ahead["behind"], 0);
    assert_eq!(ahead["size_bytes"], 6 + 10 + 5);
    assert_eq!(ahead["size_approximate"], false);
    assert_eq!(ahead["project_id"], project_id);

    // If one worktree folder disappears, its status fields degrade to null without failing the list.
    std::fs::remove_dir_all(&clean_path).unwrap();
    let degraded = c
        .call("worktree.list", json!({"include_status": true}))
        .await
        .unwrap();
    let degraded_items = degraded["worktrees"].as_array().unwrap();
    assert_eq!(degraded_items.len(), 2);
    let missing = degraded_items
        .iter()
        .find(|w| w["worktree_id"] == clean_id)
        .unwrap();
    assert!(missing["dirty"].is_null());
    assert!(missing["ahead"].is_null());
    assert!(missing["behind"].is_null());
    assert!(missing["size_bytes"].is_null());
    assert!(missing["size_approximate"].is_null());
    let still_ok = degraded_items
        .iter()
        .find(|w| w["worktree_id"] == ahead_id)
        .unwrap();
    assert_eq!(still_ok["dirty"], true);
    assert_eq!(still_ok["ahead"], 1);

    let foreign = clean_path.parent().unwrap().join("unclaimed-folder");
    std::fs::create_dir(&foreign).unwrap();
    let marker = foreign.join("local-notes");
    std::fs::write(&marker, "keep").unwrap();
    let before = c
        .call("events.replay", json!({"after_seq":"0","limit":128}))
        .await
        .unwrap();
    daemon.shutdown().await;
    let restarted = home.start().await;
    let mut c = client(&restarted).await;
    let events = c
        .call(
            "events.replay",
            json!({"after_seq":before["next_after_seq"],"limit":128}),
        )
        .await
        .unwrap();
    let repair = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "WORKTREE.RECONCILE.SUCCEEDED")
        .unwrap_or_else(|| panic!("no reconciliation in {events}"));
    assert!(repair["payload"]["foreign_paths"]
        .as_array()
        .unwrap()
        .iter()
        .any(|path| path.as_str().is_some_and(
            |p| std::fs::canonicalize(p).unwrap() == std::fs::canonicalize(&foreign).unwrap()
        )));
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "keep");
    #[cfg(target_os = "linux")]
    {
        // A native path in the repair report may be impossible to express on the JSON wire.
        use std::os::unix::ffi::OsStringExt;
        let native = foreign.with_file_name(std::ffi::OsString::from_vec(vec![b'x', 0xff]));
        std::fs::rename(&foreign, &native).unwrap();
        let error = c.call("worktree.reconcile", json!({})).await.unwrap_err();
        assert_eq!(code(&error), Some(ErrorCode::Internal));
        assert!(native.join("local-notes").exists());
        std::fs::rename(native, &foreign).unwrap();
        let repaired = c.call("worktree.reconcile", json!({})).await.unwrap();
        assert_eq!(
            repaired["report"]["foreign_paths"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    restarted.shutdown().await;
}

#[tokio::test]
async fn worktree_setup_result_event_reports_deps_without_paths_or_package_names() {
    let home = Home::new();
    let (_r, repo) = repo();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"private-app-name"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{
            "lockfileVersion": 3,
            "packages": {
                "": {},
                "node_modules/super-secret-pkg-name": { "version": "1.0.0", "hasInstallScript": true }
            }
        }"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "add lockfile"]);

    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let wt = c
        .call(
            "worktree.create",
            json!({"repo_path": repo, "workflow_id": "wf-deps-event", "base_ref": "main"}),
        )
        .await
        .unwrap();
    let id = wt["worktree"]["worktree_id"].as_str().unwrap().to_owned();
    let wt_path = wt["worktree"]["worktree_path"].as_str().unwrap().to_owned();

    let page = c
        .call("events.replay", json!({"after_seq": "0", "limit": 128}))
        .await
        .unwrap();
    let setup = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "WORKTREE.SETUP.RESULT" && e["payload"]["worktree_id"] == id)
        .cloned()
        .unwrap();

    assert_eq!(setup["payload"]["deps"], "none");
    assert_eq!(setup["payload"]["ecosystem"], "npm");
    assert_eq!(setup["payload"]["outcome"], "pending");
    assert_eq!(setup["payload"]["action_id"], "deps.install.scripts");
    assert_eq!(setup["payload"]["action_level"], 85);
    assert_eq!(setup["payload"]["script_packages"], 1);

    let serialized = setup.to_string();
    assert!(
        !serialized.contains(&repo.to_string_lossy().to_string()),
        "event leaked repo path: {serialized}"
    );
    assert!(
        !serialized.contains(&wt_path),
        "event leaked worktree path: {serialized}"
    );
    assert!(
        !serialized.contains("package-lock.json"),
        "event leaked lockfile filename: {serialized}"
    );
    assert!(
        !serialized.contains("super-secret-pkg-name"),
        "event leaked package name: {serialized}"
    );
    assert!(
        !serialized.contains("private-app-name"),
        "event leaked app name: {serialized}"
    );

    daemon.shutdown().await;
}

#[path = "workspace_pty/integrate.rs"]
mod integrate;

#[path = "workspace_pty/lease_and_checkpoint.rs"]
mod lease_and_checkpoint;
