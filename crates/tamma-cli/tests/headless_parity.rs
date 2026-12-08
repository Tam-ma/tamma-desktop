//! End-to-end tests for headless CLI parity issues #682, #683, and #684 against a real `tammad`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
#[allow(dead_code)]
#[path = "../../tammad/tests/common/fake_provider.rs"]
mod fake_provider;

use common::*;
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn definitions_lists_daemon_catalog_in_human_and_json_modes() {
    let home = Home::new();
    let daemon = home.start().await;
    let p = home.path();

    // `tamma definitions` and `tamma run --list-definitions` both return the catalog.
    let defs_json = tamma_async(p, &["definitions", "--json"]).await;
    assert_eq!(
        code(&defs_json),
        0,
        "stderr: {}",
        String::from_utf8_lossy(&defs_json.stderr)
    );
    let v = stdout_json(&defs_json);
    assert_eq!(v["ok"], true);
    assert_eq!(v["command"], "definitions");
    let defs = v["definitions"].as_array().unwrap();
    assert_eq!(v["count"].as_u64().unwrap() as usize, defs.len());
    for expected in ["adl.issue-to-pr", "adl.plan", "adl.triage"] {
        let entry = defs
            .iter()
            .find(|d| d["id"] == expected)
            .unwrap_or_else(|| panic!("missing definition {expected}: {defs:?}"));
        assert!(entry["title"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(entry["description"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(entry["stages"].as_array().is_some_and(|s| !s.is_empty()));
    }

    let alias_json = tamma_async(p, &["run", "--list-definitions", "--json"]).await;
    assert_eq!(code(&alias_json), 0);
    assert_eq!(stdout_json(&alias_json), v);

    let human = tamma_async(p, &["definitions"]).await;
    assert_eq!(code(&human), 0);
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("ID") && text.contains("TITLE") && text.contains("DESCRIPTION"));
    assert!(text.contains("adl.issue-to-pr"), "{text}");
    assert!(text.contains("adl.plan"), "{text}");

    // `tamma run` without `--definition` exits 2 with a discovery hint (no daemon hang).
    let missing = tamma_async(p, &["run", "--json"]).await;
    assert_eq!(code(&missing), 2);
    let err = stdout_json(&missing);
    assert_eq!(err["ok"], false);
    assert!(
        err["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("tamma definitions")),
        "{err}"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn threads_list_ids_work_with_tree_and_wait_for_workflows_and_durable_threads() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let p = home.path();

    // 1. Seed projected-only workflows (wf-1 running, wf-2 waiting).
    seed(&mut c).await;

    // 2. Start a real workflow run in workflows.sqlite (dry-run completes cleanly with stages).
    let started = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.plan",
                "title": "Plan parity fix",
                "brief": "Plan it",
                "dry_run": true,
            }),
        )
        .await
        .unwrap();
    let real_wf = started["workflow_id"].as_str().unwrap().to_owned();

    // 3. Create a real durable root thread and a delegated child thread in threads.sqlite.
    let created = c
        .call(
            "thread.create",
            json!({"title": "Durable root thread", "role": "orchestrator"}),
        )
        .await
        .unwrap();
    let root_th = created["thread_id"]
        .as_str()
        .or_else(|| created["thread"]["thread_id"].as_str())
        .unwrap_or_else(|| panic!("unexpected thread.create response: {created}"))
        .to_owned();
    let delegated = c
        .call(
            "thread.delegate",
            json!({
                "parent_thread_id": root_th,
                "role": "reviewer",
                "task": "Review changes",
                "title": "Child review thread",
            }),
        )
        .await
        .unwrap();
    let child_th = delegated["thread"]["thread_id"]
        .as_str()
        .or_else(|| delegated["child_thread_id"].as_str())
        .or_else(|| delegated["thread_id"].as_str())
        .unwrap_or_else(|| panic!("unexpected thread.delegate response: {delegated}"))
        .to_owned();

    // `tamma threads list` must expose BOTH workflows and durable threads.
    let listed = tamma_async(p, &["threads", "list", "--json"]).await;
    assert_eq!(
        code(&listed),
        0,
        "stderr: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let lv = stdout_json(&listed);
    let items = lv["threads"].as_array().unwrap();
    let ids: Vec<String> = items
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        ids.contains(&real_wf),
        "missing real workflow {real_wf}: {ids:?}"
    );
    assert!(ids.contains(&"wf-1".to_owned()), "missing wf-1: {ids:?}");
    assert!(ids.contains(&"wf-2".to_owned()), "missing wf-2: {ids:?}");
    assert!(
        ids.contains(&root_th),
        "missing root thread {root_th}: {ids:?}"
    );
    assert!(
        ids.contains(&child_th),
        "missing child thread {child_th}: {ids:?}"
    );

    let human_list = tamma_async(p, &["threads", "list"]).await;
    assert_eq!(code(&human_list), 0);
    let human_text = String::from_utf8_lossy(&human_list.stdout);
    assert!(human_text.contains("ID") && human_text.contains("KIND"));
    assert!(human_text.contains(&real_wf), "{human_text}");
    assert!(human_text.contains(&root_th), "{human_text}");

    // CRITICAL INVARIANT (#684): EVERY ID returned by `tamma threads list` succeeds in BOTH
    // `tamma threads tree <id>` AND `tamma threads wait <id> --timeout 1000`.
    for id in &ids {
        let tree = tamma_async(p, &["threads", "tree", id, "--json"]).await;
        assert_eq!(
            code(&tree),
            0,
            "threads tree {id} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&tree.stdout),
            String::from_utf8_lossy(&tree.stderr)
        );
        let tv = stdout_json(&tree);
        assert_eq!(tv["ok"], true, "tree {id}: {tv}");
        assert!(
            tv["tree"]["root"]["thread_id"].is_string(),
            "tree {id} missing root.thread_id: {tv}"
        );

        let tree_human = tamma_async(p, &["threads", "tree", id]).await;
        assert_eq!(code(&tree_human), 0, "human tree {id}");
        assert!(
            String::from_utf8_lossy(&tree_human.stdout).contains("●"),
            "human tree {id}: {}",
            String::from_utf8_lossy(&tree_human.stdout)
        );

        let waited = tamma_async(p, &["threads", "wait", id, "--timeout", "1000", "--json"]).await;
        assert_eq!(
            code(&waited),
            0,
            "threads wait {id} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&waited.stdout),
            String::from_utf8_lossy(&waited.stderr)
        );
        let wv = stdout_json(&waited);
        assert_eq!(wv["ok"], true, "wait {id}: {wv}");
        assert!(wv["work_state"].is_string(), "wait {id}: {wv}");
    }

    // Real workflow tree includes its stages (`research`, `ambiguity`, `plan`).
    let wf_tree = stdout_json(&tamma_async(p, &["threads", "tree", &real_wf, "--json"]).await);
    assert_eq!(wf_tree["tree"]["kind"], "workflow");
    assert_eq!(wf_tree["tree"]["root"]["workflow_id"], real_wf);
    let children = wf_tree["tree"]["root"]["children"].as_array().unwrap();
    assert!(
        children.iter().any(|ch| ch["stage_id"] == "plan"),
        "expected stage children in workflow tree: {wf_tree}"
    );

    // Real completed dry-run workflow settles immediately in `threads wait` without timing out.
    let wf_wait = stdout_json(
        &tamma_async(
            p,
            &["threads", "wait", &real_wf, "--timeout", "1000", "--json"],
        )
        .await,
    );
    assert_eq!(wf_wait["timed_out"], false);
    assert_eq!(wf_wait["kind"], "workflow");
    assert_eq!(wf_wait["workflow_id"], real_wf);
    assert_eq!(wf_wait["work_state"], "completed");

    // Human `threads wait` on a workflow prints a concise workflow status line.
    let wf_wait_human = tamma_async(p, &["threads", "wait", &real_wf, "--timeout", "1000"]).await;
    assert_eq!(code(&wf_wait_human), 0);
    let wait_line = String::from_utf8_lossy(&wf_wait_human.stdout);
    assert!(wait_line.contains(&real_wf), "{wait_line}");

    // Unknown IDs still fail cleanly with exit 6 (`not_found`).
    for sub in [
        vec!["threads", "tree", "wf-does-not-exist", "--json"],
        vec![
            "threads",
            "wait",
            "wf-does-not-exist",
            "--timeout",
            "1000",
            "--json",
        ],
    ] {
        let out = tamma_async(p, &sub).await;
        assert_eq!(code(&out), 6, "{sub:?}");
        assert_eq!(stdout_json(&out)["error"]["category"], "not_found");
    }

    daemon.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tamma_run_waiting_for_decision_exits_0_with_ok_true_and_supports_tree_and_wait() {
    use std::io::{BufRead, BufReader, Write as _};
    use std::process::{Child, Command, Stdio};

    struct DaemonGuard(Child);
    impl Drop for DaemonGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let home = Home::new();
    let plain = tamma_core::paths::simplified(home.path()).to_path_buf();
    let repo = plain.join("project");
    let global = plain.join("gitconfig");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(&global, "").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-qb", "main"]);
    git(&["config", "user.name", "Developer"]);
    git(&["config", "user.email", "developer@example.com"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "Baseline"]);

    let secret = "paritytestsessionsecret0123456789abcdef0";
    let mut daemon = DaemonGuard(
        tamma_cmd(home.path(), &["daemon", "run", "--user-session-stdin"])
            .env("HOME", &plain)
            .env("XDG_CONFIG_HOME", &plain)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    {
        let mut stdin = daemon.0.stdin.take().unwrap();
        stdin.write_all(secret.as_bytes()).unwrap();
    }
    let line = BufReader::new(daemon.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let ready: Value = serde_json::from_str(&line).unwrap();
    let mut c = tammad::Client::connect_with_user_session(
        std::path::Path::new(ready["endpoint"].as_str().unwrap()),
        "parity-test",
        tamma_core::UserSessionAuth::Capability {
            secret: secret.to_owned(),
        },
    )
    .await
    .unwrap();

    let added = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project_id = added["project_id"].as_str().unwrap();
    fake_provider::register_pair(
        &mut c,
        home.path(),
        project_id,
        json!({"rules":[{"match":"You are Tamma.","reply":{"message":"Ready."}}]}),
        "claude",
    )
    .await;
    // Dial 40 < doc.accept.plan (45) so `adl.plan` pauses at plan acceptance (`waiting_for_decision`).
    c.call("governance.dial.set", json!({"value": 40}))
        .await
        .unwrap();

    let out = tamma_async(
        home.path(),
        &[
            "run",
            "-d",
            "adl.plan",
            "--repo",
            repo.to_str().unwrap(),
            "--title",
            "Headless waiting run",
            "--brief",
            "Plan a small change",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        code(&out),
        0,
        "waiting_for_decision must exit 0 (not 9): stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let body = stdout_json(&out);
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["state"], "waiting_for_decision", "{body}");
    assert!(
        body["pending_tasks"]
            .as_array()
            .is_some_and(|tasks| !tasks.is_empty()),
        "{body}"
    );
    let wf_id = body["workflowId"].as_str().unwrap().to_owned();

    // The waiting workflow appears in `tamma threads list` and succeeds in `tree` and `wait`.
    let listed = stdout_json(&tamma_async(home.path(), &["threads", "list", "--json"]).await);
    assert!(
        listed["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == wf_id),
        "started run missing from threads list: {listed}"
    );
    let tree = tamma_async(home.path(), &["threads", "tree", &wf_id, "--json"]).await;
    assert_eq!(code(&tree), 0);
    assert_eq!(stdout_json(&tree)["tree"]["root"]["status"], "waiting");
    let wait = tamma_async(
        home.path(),
        &["threads", "wait", &wf_id, "--timeout", "1000", "--json"],
    )
    .await;
    assert_eq!(code(&wait), 0);
    let wv = stdout_json(&wait);
    assert_eq!(wv["timed_out"], false);
    assert_eq!(wv["status"], "waiting");
    assert_eq!(wv["work_state"], "waiting_for_approval");
    assert!(wv["pending_tasks"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));

    // Non-blocking start (`--no-wait`) returns immediately with exit 0 and `ok: true`.
    let bg = tamma_async(
        home.path(),
        &[
            "run",
            "-d",
            "adl.plan",
            "--repo",
            repo.to_str().unwrap(),
            "--title",
            "Detached run",
            "--brief",
            "Plan detached",
            "--no-wait",
            "--json",
        ],
    )
    .await;
    assert_eq!(
        code(&bg),
        0,
        "stderr: {}",
        String::from_utf8_lossy(&bg.stderr)
    );
    let bg_body = stdout_json(&bg);
    assert_eq!(bg_body["ok"], true, "{bg_body}");
    let bg_wf = bg_body["workflowId"].as_str().unwrap().to_owned();
    // Waiting on the detached run via `threads wait` settles once it reaches the plan gate.
    let bg_wait = tamma_async(
        home.path(),
        &["threads", "wait", &bg_wf, "--timeout", "30000", "--json"],
    )
    .await;
    assert_eq!(code(&bg_wait), 0);
    let bg_wv = stdout_json(&bg_wait);
    assert_eq!(bg_wv["timed_out"], false, "{bg_wv}");
    assert_eq!(bg_wv["status"], "waiting", "{bg_wv}");
}
