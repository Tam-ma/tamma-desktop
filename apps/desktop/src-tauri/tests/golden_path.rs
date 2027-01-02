//! The socket-level contract used by Composer and Task View.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
#[path = "../../../../crates/tammad/tests/common/mod.rs"]
mod common;
#[allow(dead_code)]
#[path = "../../../../crates/tammad/tests/common/fake_provider.rs"]
mod fake_provider;

use common::{client, Home};
use serde_json::{json, Value};
use std::{path::Path, process::Command, time::Duration};
use tamma_desktop_lib::{
    daemon_client::{discover_endpoint, DaemonClient},
    daemon_ops::execute_with_client,
};
use tammad::Client;

/// How long one whole golden path may take. It only stops a hung test: the tests in this file
/// run in parallel, each with its own daemon and fake providers, and on a loaded Windows runner
/// a healthy run has taken close to a minute (#237).
const RUN_LIMIT: Duration = Duration::from_secs(240);

async fn host(client: &DaemonClient, op: Value) -> Value {
    execute_with_client(client, &serde_json::from_value(op).unwrap())
        .await
        .unwrap()
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn composer_request_to_reviewed_local_merge() {
    tokio::time::timeout(RUN_LIMIT, golden_path(true, false, None))
        .await
        .expect("chat-to-merge timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn four_decisions_for_a_local_change() {
    tokio::time::timeout(RUN_LIMIT, golden_path(false, false, None))
        .await
        .expect("local workflow timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bound_account_publishes_the_reviewed_commit() {
    tokio::time::timeout(RUN_LIMIT, golden_path(false, true, None))
        .await
        .expect("publish timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_autonomy_merges_without_a_human_decision() {
    tokio::time::timeout(RUN_LIMIT, golden_path(false, false, Some(100)))
        .await
        .expect("autonomous local workflow timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dial_94_asks_only_for_merge() {
    tokio::time::timeout(RUN_LIMIT, golden_path(false, false, Some(94)))
        .await
        .expect("merge approval timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dial_75_an_approved_merge_lands_in_a_clean_root() {
    tokio::time::timeout(
        RUN_LIMIT,
        verify_completion(false, false, Some(75), None, false),
    )
    .await
    .expect("approved merge timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dial_75_an_approved_merge_into_a_dirty_root_waits() {
    tokio::time::timeout(
        RUN_LIMIT,
        verify_completion(false, false, Some(75), None, true),
    )
    .await
    .expect("approved merge into a dirty root timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_requires_consent_for_registration_and_previously_registered_runs() {
    use tamma_brain_client::{mock::MockBrain, store::BrainStore};
    let home = Home::new();
    let mock = MockBrain::start("h.e30.s", "test-only").await.unwrap();
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let brain_dir = cfg.brain.dir.clone();
    let daemon = tammad::start(cfg).await.unwrap();
    let mut ipc = client(&daemon).await;
    let (desktop, _events) = DaemonClient::connect_with_user_session(
        &discover_endpoint(home.dir.path()).unwrap(),
        "0.1.5",
        Duration::from_secs(10),
        Some(daemon.user_session_secret()),
    )
    .await
    .unwrap();
    host(
        &desktop,
        json!({"op":"brain_configure","tamma_ai_enabled":true}),
    )
    .await;
    call(
        &mut ipc,
        "brain.auth.set_session",
        json!({"seat_jwt":"h.e30.s","auto_register_device":true}),
    )
    .await;
    BrainStore::open(&brain_dir)
        .unwrap()
        .set_device_registered(true)
        .unwrap();
    let register = json!({"op":"brain_device_register","label":"Test computer"});
    let start =
        json!({"op":"brain_run_start","workflow_id":"bugfix-fast","title":"Fix the counter"});
    for raw in [register.clone(), start.clone()] {
        let op = serde_json::from_value(raw).unwrap();
        assert_eq!(
            execute_with_client(&desktop, &op).await.unwrap_err().code,
            "BRAIN.CONSENT_REQUIRED"
        );
    }
    assert_eq!(mock.request_count(), 0);
    host(&desktop, json!({"op":"brain_workflow_consent"})).await;
    host(&desktop, register).await;
    // A paid run never starts on nothing: with no account it refuses before calling out.
    let before = mock.request_count();
    let refused = execute_with_client(&desktop, &serde_json::from_value(start.clone()).unwrap())
        .await
        .unwrap_err();
    assert!(
        refused.message.contains("No AI provider is ready"),
        "{refused:?}"
    );
    assert_eq!(mock.request_count(), before);
    host(
        &desktop,
        json!({"op":"provider_account_register","instance_id":"work","driver":"claude","models":["claude-opus-5-5"]}),
    )
    .await;
    let every_role: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .map(|r| json!({"role": r.as_str(), "entries": [{"instance_id": "work", "model": ""}]}))
        .collect();
    host(&desktop, json!({"op":"roles_set","roles":every_role})).await;
    host(&desktop, start).await;
    assert_eq!(mock.count("/v1/workflows/start"), 1);
    drop(desktop);
    daemon.shutdown().await;
}

#[derive(Debug)]
struct TestForge {
    repo: std::path::PathBuf,
    bare: std::path::PathBuf,
    github: tamma_connectors::testing::FakeProviders,
}

impl tamma_connectors::http::HttpTransport for TestForge {
    fn send(
        &self,
        req: &tamma_connectors::http::HttpRequest,
    ) -> Result<tamma_connectors::http::HttpResponse, tamma_connectors::http::TransportError> {
        use std::io::Write;
        use std::process::Stdio;
        if !req.url.starts_with("https://github.com/example/repo.git/") {
            let mut resp = self.github.send(req)?;
            if req.method == "PUT"
                && req.url.contains("/repos/example/repo/pulls/")
                && req.url.ends_with("/merge")
                && resp.status == 200
            {
                let pr_num: u64 = req
                    .url
                    .trim_end_matches("/merge")
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1);
                if let Some(pr) = self.github.gh_pr("example/repo", pr_num) {
                    let base_oid = git(&self.bare, &["rev-parse", "refs/heads/main"]);
                    let tree = git(
                        &self.bare,
                        &["rev-parse", &format!("{}^{{tree}}", pr.head_sha)],
                    );
                    let merge_oid = git(
                        &self.bare,
                        &[
                            "-c",
                            "user.name=GitHub",
                            "-c",
                            "user.email=merge@example.invalid",
                            "-c",
                            "commit.gpgsign=false",
                            "commit-tree",
                            &tree,
                            "-p",
                            &base_oid,
                            "-p",
                            &pr.head_sha,
                            "-m",
                            &format!("Merge pull request #{pr_num}"),
                        ],
                    );
                    git(&self.bare, &["update-ref", "refs/heads/main", &merge_oid]);
                    git(
                        &self.repo,
                        &[
                            "fetch",
                            "--no-tags",
                            self.bare.to_str().unwrap(),
                            "refs/heads/main:refs/remotes/origin/main",
                        ],
                    );
                    self.github
                        .gh_set_pr_merge_sha("example/repo", pr_num, &merge_oid);
                    if let Ok(mut parsed) = serde_json::from_slice::<Value>(&resp.body) {
                        parsed["sha"] = json!(merge_oid);
                        resp.body = serde_json::to_vec(&parsed).unwrap();
                    }
                }
            }
            return Ok(resp);
        }
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.bare)
            .args(["receive-pack", "--stateless-rpc"]);
        if req.method == "GET" {
            cmd.arg("--advertise-refs");
        }
        let mut child = cmd
            .arg(".")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(bytes) = &req.body {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        for line in git(
            &self.bare,
            &[
                "for-each-ref",
                "--format=%(refname:short) %(objectname)",
                "refs/heads",
            ],
        )
        .lines()
        {
            let (branch, oid) = line.split_once(' ').unwrap();
            self.github.gh_set_branch("example/repo", branch, oid);
        }
        Ok(tamma_connectors::http::HttpResponse::new(
            200,
            output.stdout,
        ))
    }
}

async fn golden_path(revise: bool, remote: bool, dial: Option<u8>) {
    verify_completion(revise, remote, dial, None, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn green_worktree_with_failing_base_test_is_unfinished() {
    tokio::time::timeout(
        RUN_LIMIT,
        verify_completion(false, false, Some(100), Some("tests_on_base"), false),
    )
    .await
    .expect("base test failure check timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partially_fulfilled_request_is_unfinished() {
    tokio::time::timeout(
        RUN_LIMIT,
        verify_completion(false, false, Some(100), Some("ask_completed"), false),
    )
    .await
    .expect("partial request check timed out");
}

/// `dirty_root` leaves an uncommitted edit to a tracked file the work does not touch in the
/// person's checkout, so the root cannot be fast-forwarded (#217).
async fn verify_completion(
    revise: bool,
    remote: bool,
    dial: Option<u8>,
    failure: Option<&str>,
    dirty_root: bool,
) {
    let start = std::time::Instant::now();
    let progress = |step: &str| eprintln!("[{:?}] {step}", start.elapsed());
    let home = Home::new();
    let repo = home.dir.path().join("example");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // This helper skips the system config, but Tamma's git reads it (on Windows it sets
    // `core.autocrlf=true`). The repo's own setting keeps both sides reading files the same
    // way, so a racily clean file Tamma checked out does not look modified here.
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(
        repo.join("page.js"),
        "module.exports = (n,s) => Math.floor(n/s);",
    )
    .unwrap();
    std::fs::write(repo.join("lint.js"), "if (require('fs').readFileSync('page.js','utf8').includes('FIXME')) throw Error('Remove FIXME');").unwrap();
    // The project's test command runs every `*.test.js` file, as a real project's runner does:
    // the change adds a test file, never edits the command Tamma's own check runs.
    std::fs::write(
        repo.join("test.js"),
        "global.test = (name, fn) => fn();\nfor (const f of require('fs').readdirSync('.').filter((f) => f.endsWith('.test.js'))) require('./' + f);\n",
    )
    .unwrap();
    let mut regression_test = String::from(
        "test('pageCount(25,10) returns three pages', () => {\n  require('node:assert/strict').equal(require('./page')(25,10),3);\n});\n",
    );
    if failure == Some("tests_on_base") {
        regression_test.push_str("if(require('child_process').execSync('git rev-parse --abbrev-ref HEAD').toString().trim()==='HEAD') process.exit(1);");
    }
    git(&repo, &["add", "."]);
    git(
        &repo,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "baseline"],
    );
    git(&repo, &["config", "user.name", "Local Developer"]);
    git(&repo, &["config", "user.email", "local@example.invalid"]);
    let dirty_lint = "if (require('fs').readFileSync('page.js','utf8').includes('FIXME')) throw Error('Remove FIXME');\n";
    if dirty_root {
        std::fs::write(repo.join("lint.js"), dirty_lint).unwrap();
    }
    progress("starting daemon");
    let forge = std::sync::Arc::new(TestForge {
        repo: repo.clone(),
        bare: home.dir.path().join("remote.git"),
        github: Default::default(),
    });
    let mut config = home.config();
    if remote {
        forge.github.add_token("fixture-token", "123", "fixture");
        git(
            &repo,
            &["clone", "--bare", ".", forge.bare.to_str().unwrap()],
        );
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example/repo.git",
            ],
        );
        config.connectors.transport = forge.clone();
    }
    let daemon = tammad::start(config).await.unwrap();
    let mut c = client(&daemon).await;
    // Explicit test-fixture opt-in ONLY when the daemon has no verified OS sandbox (Windows,
    // Linux CI without user namespaces) AND the run's dial is below the unsandboxed shell level
    // (85). Strictly accepts `shell.run.local` check cards only.
    let unconfined_threshold = tamma_decide::matrix::shipped_matrix().unsandboxed_shell_level();
    let allow_unconfined_checks = !daemon.sandbox_verified()
        && match dial {
            None => true,
            Some(d) => d < unconfined_threshold,
        };
    let _unconfined_check_approver = if allow_unconfined_checks {
        let mut bg = client(&daemon).await;
        let h = tokio::spawn(async move {
            loop {
                if let Ok(tasks) = bg.call("task.inbox", json!({"state": "pending"})).await {
                    if let Some(arr) = tasks["tasks"].as_array() {
                        for task in arr {
                            if task["subject"]["computer_only"] == true
                                && task["action_key"] == "shell.run.local"
                            {
                                let tid = task["task_id"].as_str().unwrap_or_default();
                                let _ = bg
                                    .call(
                                        "task.respond",
                                        json!({
                                            "task_id": tid,
                                            "expected_revision": task["revision"],
                                            "command_id": format!("accept-win-check-{tid}"),
                                            "response": "accept",
                                            "wait": false,
                                        }),
                                    )
                                    .await;
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        });
        struct AbortOnDrop(tokio::task::JoinHandle<()>);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        Some(AbortOnDrop(h))
    } else {
        None
    };
    let (desktop, _events) = DaemonClient::connect_with_user_session(
        &discover_endpoint(home.dir.path()).unwrap(),
        "0.1.5",
        Duration::from_secs(10),
        Some(daemon.user_session_secret()),
    )
    .await
    .unwrap();
    let request = if failure == Some("ask_completed") {
        "Fix pageCount(25,10) to return three pages. Keep the RangeError."
    } else {
        "Fix pageCount(25,10) to return three pages."
    };
    let comment = "Document rounding for partial pages.";
    let corrected = "module.exports = (n,s) => Math.ceil(n/s);";
    let project = call(&mut c, "project.add", json!({"path":repo})).await;
    let project_id = project["project_id"].as_str().unwrap();
    if remote {
        call(&mut c,"connector.account.bind",json!({"account_id":"fixture","kind":"github","credential":{"secret":"fixture-token"},"scopes":["repo"],"bindings":[{"project_id":project_id,"purpose":"forge"}]})).await;
        host(
            &desktop,
            json!({
                "op": "connector_project_repo_confirm",
                "project_id": project_id,
                "host": "github.com",
                "repo": "example/repo"
            }),
        )
        .await;
    }
    if let Some(value) = dial {
        // Below 94 the chat's `workflow.start` would ask first: start at 94, then lower the
        // dial once the run has started.
        call(
            &mut c,
            "governance.dial.set",
            json!({"value": value.max(94)}),
        )
        .await;
    } else {
        // Dial 24 < workflow.start (25) so the initial chat proposes start approval.
        call(&mut c, "governance.dial.set", json!({"value": 24})).await;
    }
    for (path, file) in [
        ("project.test_command", "test.js"),
        ("project.lint_command", "lint.js"),
    ] {
        call(
            &mut c,
            "config.set_local",
            json!({"repo_path":repo,"scope":"runtime","path":path,"value":["node",file]}),
        )
        .await;
    }
    progress("registering provider fixtures");
    fake_provider::register_pair(&mut c, home.dir.path(), project_id, json!({"missing_request": failure == Some("ask_completed"), "diff_review":{"file":"page.js","required_text":if revise {"// Round up partial pages."} else {corrected},"issue":{"id":"rounding","severity":"blocking","category":"documentation","description":comment,"proposedAction":comment}}, "rules":[
        // The Orchestrator, woken because a run is being fixed or is not done, tells the person.
        {"match":"Tell the person in one","reply":{"message":"Tamma's own checks failed; the run waits for you."}},
        // The one automatic fix round before merge: this fixture's failure is the checkout's.
        {"match":"Fix only these checks.","reply":{"changed_files":[],"summary":"check-tests_on_head - Nothing in the change causes it."}},
        {"match":"Use the tool results above","reply":{"message":if dial.is_some() {"Work started."} else {"Ready for approval."}}},
        {"match":"You are Tamma.","reply":{"tool":"workflow.start","args":{"definition_id":"adl.issue-to-pr","project":project_id,"request":request,"requires_approval":false,"test_command":["node","test.js"],"lint_command":["node","lint.js"]}}},
        {"match":"Write a failing regression test","approval":if revise {"Write"} else {"Bash"},"wait_for_steer":revise,"files":{"regression.test.js":regression_test}},
        {"match":"Implement the plan and make","approval":"Bash","command":"node test.js","files":{"page.js":format!("// FIXME\n{corrected}")}},
        // The review fix, matched on the implementer's own instruction: the re-review also
        // carries the comment (its earlier issue), and must not take this rule.
        {"match":"Address the review comments","approval":"Write","reply":{"changed_files":["page.js"],"summary":"rounding - Documented how partial pages round up."},"files":{"page.js":format!("// Round up partial pages.\n{corrected}")}},
        {"match":"Fix the diagnosed verification failure","files":{"page.js":corrected}}
    ]}),"codex").await;

    progress("submitting Composer request");
    let chat = host(
        &desktop,
        json!({"op":"orc_chat","project_id":project_id,"text":request}),
    )
    .await;
    let proposal = &chat["tool_results"][0];
    assert_eq!(chat["tool_results"].as_array().unwrap().len(), 1);
    let started = if dial.is_some() {
        assert_eq!(proposal["status"], "completed", "{chat}");
        proposal["result"].clone()
    } else {
        assert_eq!(proposal["flow_title"], "Fix and merge");
        assert_eq!(proposal["status"], "approval_required", "{chat}");
        // Raise to dial 44 before starting: findings/ambiguity (35), test_spec (40),
        // implement (25), and project file writes (25) auto-run, while plan (45),
        // diff review (45), push (60), PR (65), and merge (95) pause for approval.
        call(&mut c, "governance.dial.set", json!({"value": 44})).await;
        progress("approving start proposal");
        host(
            &desktop,
            json!({
                "op":"orc_approve_start",
                "proposal_id":proposal["proposal_id"],
                "project_id":project_id
            }),
        )
        .await
    };
    if let Some(value) = dial.filter(|d| *d < 94) {
        call(&mut c, "governance.dial.set", json!({"value": value})).await;
    }
    let id = &started["workflow_id"];
    let steer_id = if dial.is_none() {
        progress("waiting for plan acceptance");
        let task = pending_task(&mut c, id, allow_unconfined_checks).await;
        assert_eq!(task["action_key"], "document-type:plan", "{task}");
        assert_eq!(task["title"], "Accept the plan");
        let mut operator = client(&daemon).await;
        let mut approver = client(&daemon).await;
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
        let approve_shell = async {
            loop {
                tokio::select! {
                    _ = &mut done_rx => break,
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {
                        let turns = call(&mut approver, "provider.turn.list", json!({})).await;
                        if let Some(list) = turns["turns"].as_array() {
                            for t in list {
                                if t["workflow_id"] == *id
                                    && t["pending_approvals"].as_u64().unwrap_or(0) > 0
                                {
                                    let turn_id = t["turn_id"].as_str().unwrap();
                                    let page = call(
                                        &mut approver,
                                        "provider.turn.events",
                                        json!({"turn_id": turn_id, "after_seq": 0}),
                                    )
                                    .await;
                                    if let Some(pending) = page["pending_approvals"].as_array() {
                                        for p in pending {
                                            // While v2 shell classification is shadow-only, legacy
                                            // `tool:shell_execute` requires dial >= 75 and pauses at dial 44.
                                            assert_eq!(
                                                p["request"]["tool_name"], "Bash",
                                                "unexpected non-Bash tool approval at dial 44: {p}"
                                            );
                                            let req_id = p["request"]["request_id"].as_str().unwrap();
                                            host(
                                                &desktop,
                                                json!({
                                                    "op": "provider_approval_respond",
                                                    "turn_id": turn_id,
                                                    "request_id": req_id,
                                                    "decision": "allow_once"
                                                }),
                                            )
                                            .await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
        progress("accepting plan and steering implementation");
        let (steer_id, _, _) = tokio::join!(
            async {
                if revise {
                    steer_implementation(&mut operator, &desktop, id, home.dir.path()).await
                } else {
                    Value::Null
                }
            },
            async {
                let res = call(
                    &mut c,
                    "task.respond",
                    json!({"task_id":task["task_id"],"expected_revision":task["revision"],"command_id":"accept-plan","response":"accept"})
                )
                .await;
                let _ = done_tx.send(());
                res
            },
            approve_shell,
        );
        steer_id
    } else {
        Value::Null
    };
    progress("waiting for independent reviews");

    if dial.is_none() {
        let approved_round = usize::from(revise);
        let task = pending_task(&mut c, id, allow_unconfined_checks).await;
        assert_eq!(task["action_key"], "document-type:review");
        assert_eq!(
            task["title"],
            if revise {
                "Review 2 of the change"
            } else {
                "Review 1 of the change"
            }
        );
        let status = host(&desktop, json!({"op":"workflow_status","workflow_id":id})).await;
        let reviews: Vec<_> = status["review_history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["kind"] == "diff")
            .collect();
        assert_eq!(reviews.len(), approved_round + 1);
        assert_eq!(
            reviews[approved_round]["reviewers"][0]["account"],
            "fixture-reviewer"
        );
        assert_eq!(reviews[approved_round]["verdict"], "approve");
        if revise {
            // The first pending review card belongs to the second round. The engine
            // sent the first round's findings to implementation without asking us.
            assert_eq!(reviews[0]["verdict"], "request_changes");
            assert_eq!(reviews[0]["revision_requested"], true);
            assert_eq!(reviews[0]["issues"][0]["description"], comment);
            assert_eq!(reviews[0]["responses"][0]["issueId"], "rounding");
            assert_eq!(
                reviews[0]["responses"][0]["response"],
                "Documented how partial pages round up."
            );
            assert!(status["outputs"]["implement"]["fixes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|fix| {
                    fix["review_id"] == reviews[0]["document_id"] && fix["passed"] == true
                }));
        }
        let state = &status["outputs"]["implement"];
        let mut cursor = 0;
        let checkpoint = loop {
            let page = desktop.replay(cursor, 256).await.unwrap();
            if let Some(capture) = page.events.iter().find(|e| {
                e["type"] == "CHECKPOINT.CAPTURE.SUCCEEDED"
                    && e["payload"]["projectId"] == project_id
                    && e["payload"]["checkpoint_id"] == state["checkpoint_id"]
            }) {
                assert_eq!(capture["payload"]["reviewed_commit"], state["head"]);
                break capture["payload"]["checkpoint_id"].clone();
            }
            assert!(page.has_more, "missing checkpoint during review");
            cursor = page.next_after_seq;
        };
        let diff = host(
            &desktop,
            json!({"op":"diff_page","checkpoint_id":checkpoint}),
        )
        .await;
        assert!(diff.to_string().contains("regression.test.js"), "{diff}");
        assert_eq!(diff.to_string().contains("Round up partial pages"), revise);
        assert_eq!(git(&repo, &["rev-parse", "main"]), state["base_oid"]);
        progress(&format!("accepting review round {}", approved_round + 1));
        let accept = call(
            &mut c,
            "task.respond",
            json!({"task_id":task["task_id"],"expected_revision":task["revision"],"command_id":format!("accept-review-{approved_round}"),"response":"accept"}),
        );
        accept.await;
    }

    if remote {
        for (stage, title) in [
            ("push", "Push the reviewed branch?"),
            ("pr", "Open a pull request?"),
        ] {
            let task = pending_task(&mut c, id, allow_unconfined_checks).await;
            assert_eq!(task["title"], title);
            call(&mut c,"task.respond",json!({"task_id":task["task_id"],"expected_revision":task["revision"],"command_id":format!("accept-{stage}"),"response":"accept"})).await;
        }
    }
    let mut expected_cards = Vec::new();
    if dial != Some(100) {
        progress("waiting for local merge");
        let task = pending_task(&mut c, id, allow_unconfined_checks).await;
        assert_eq!(task["title"], "Merge the reviewed change into main?");
        assert_eq!(
            task["action_key"],
            if remote {
                "effect:forge.pr.merge"
            } else {
                "effect:git.merge.base"
            }
        );
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%s", "main"]),
            "baseline"
        );
        call(&mut c,"task.respond",json!({"task_id":task["task_id"],"expected_revision":task["revision"],"command_id":"accept-merge","response":"accept"})).await;
        expected_cards.push(task["task_id"].clone());
    }
    let mut result = loop {
        // Explicit test-fixture opt-in ONLY when the daemon has no verified OS sandbox.
        if allow_unconfined_checks {
            let tasks = call(&mut c, "task.inbox", json!({"workflow_id": id})).await;
            if let Some(arr) = tasks["tasks"].as_array() {
                for task in arr {
                    if task["subject"]["computer_only"] == true
                        && task["action_key"] == "shell.run.local"
                    {
                        let tid = task["task_id"].as_str().unwrap_or_default();
                        let _ = c
                            .call(
                                "task.respond",
                                json!({
                                    "task_id": tid,
                                    "expected_revision": task["revision"],
                                    "command_id": format!("accept-win-check-{tid}"),
                                    "response": "accept",
                                    "wait": false,
                                }),
                            )
                            .await;
                    }
                }
            }
        }
        let s = call(&mut c, "workflow.status", json!({"workflow_id":id})).await;
        if s["status"] != "running" {
            break s;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    if failure == Some("tests_on_base") {
        // The test passes in the run's worktree but fails in Tamma's clean checkout of the
        // change: Tamma's own check before merge catches it, one automatic fix round cannot
        // fix it, and nothing is merged (checked below).
        assert!(result["outputs"]["merge"].is_null(), "{result}");
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%s", "main"]),
            "baseline"
        );
        assert_eq!(result["outputs"]["fix_rounds"], 1, "{result}");
    } else if !remote && !dirty_root {
        // The merge is allowed (by the dial, or by the person's approval) and the person's
        // checkout is clean and on `main`: Tamma fast-forwards it with `git merge --ff-only`
        // (#217). A run whose own checks then fail is held as not done (checked below).
        if failure.is_none() {
            assert_eq!(result["status"], "completed", "{result}");
        }
        assert_eq!(
            result["outputs"]["merge"]["root_fast_forward"],
            json!({"fast_forwarded": true}),
            "{result}"
        );
        assert_eq!(result["outputs"]["merge"]["merged"], true, "{result}");
        assert_eq!(
            git(&repo, &["rev-parse", "HEAD"]),
            result["outputs"]["implement"]["head"].as_str().unwrap()
        );
        assert_eq!(git(&repo, &["status", "--porcelain=v1", "-uno"]), "");
    } else if !remote {
        // The person's checkout has uncommitted changes, so Tamma does not write it: the run is
        // ready to merge, says why, and the checkout is untouched. Its work has not landed, so
        // it is held as not done (never `completed`) until the person merges it.
        assert_eq!(result["status"], "escalated", "{result}");
        assert_eq!(result["escalation"]["code"], "not_done", "{result}");
        // Its not-done question is the person's second card, after the merge approval.
        expected_cards.push(result["escalation"]["task_id"].clone());
        let check = &result["completion_check"];
        assert_eq!(check["verdict"], "ready_to_merge", "{check}");
        assert_eq!(
            result["outputs"]["merge"]["root_fast_forward"]["blocked_by"], "uncommitted_changes",
            "{result}"
        );
        assert!(
            check["ready_to_merge"]["message"]
                .as_str()
                .unwrap()
                .ends_with(
                    "(Not merged automatically: the project folder has uncommitted changes.)"
                ),
            "{check}"
        );
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%s", "main"]),
            "baseline"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("lint.js")).unwrap(),
            dirty_lint
        );
        let branch = check["ready_to_merge"]["branch"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            check["ready_to_merge"]["command"],
            format!("git merge {branch}")
        );
        progress("merging the branch as the person, then checking again");
        git(&repo, &["merge", "-q", "--ff-only", &branch]);
        call(&mut c, "workflow.resume", json!({"workflow_id":id})).await;
        result = loop {
            let s = call(&mut c, "workflow.status", json!({"workflow_id":id})).await;
            if s["status"] != "running" {
                break s;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
    }
    let check = &result["completion_check"];
    if let Some(failed) = failure {
        // A test failing outside the run's worktree fails Tamma's check before merge.
        let failed = if failed == "tests_on_base" {
            assert_eq!(check["stage"], "before_merge", "{check}");
            "tests_on_head"
        } else {
            failed
        };
        // Not done: held for the person with the failed checks, never `completed`.
        assert_eq!(result["status"], "escalated", "{result}");
        assert_eq!(result["escalation"]["code"], "not_done", "{result}");
        let expected_message = if failed == "ask_completed" {
            "Not done: Keep the RangeError".to_owned()
        } else {
            format!("Not done: {failed}")
        };
        assert_eq!(
            result["escalation"]["message"], expected_message,
            "{result}"
        );
        assert_eq!(check["verdict"], "not_finished", "{check}");
        let failures: Vec<_> = check["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["ok"] == false)
            .map(|c| &c["id"])
            .collect();
        assert_eq!(failures, vec![&json!(failed)], "{check}");
        if failed == "ask_completed" {
            assert!(check["asked_items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|i| i["done"] == false && i["text"] == "Keep the RangeError"));
            assert_eq!(check["missing_items"], json!(["Keep the RangeError"]));
        } else {
            assert_eq!(check["next_step"]["action"], "rerun_tests");
            assert_eq!(check["next_step"]["label"], "Re-run tests");
        }
        daemon.shutdown().await;
        return;
    }
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(check["verdict"], "all_done", "{check}");
    // The seven landing checks and the five done gates (tests kept, test count, acceptance
    // criteria, exact strings, named run commands).
    assert_eq!(check["checks"].as_array().unwrap().len(), 12);
    assert!(result["escalation"].is_null());
    let state = &result["outputs"]["implement"];
    assert_eq!(state["red"]["passed"], false);
    assert!(state["red"]["output_tail"]
        .as_str()
        .unwrap()
        .contains("2 !== 3"));
    assert_eq!(state["green"]["test"]["exit_code"], 0);
    assert!(state["green"]["lint"]["output_tail"]
        .as_str()
        .unwrap()
        .contains("Remove FIXME"));
    let fixes = state["fixes"].as_array().unwrap();
    assert_eq!(fixes.len(), if revise { 2 } else { 1 });
    for fix in fixes {
        assert_eq!(fix["verification"]["test"]["exit_code"], 0);
        assert_eq!(fix["verification"]["lint"]["exit_code"], 0);
    }
    // No run checkout is left once the run lands. Only the project's reusable orch worktree
    // (`orc-…`, detached, where the project thread works too) stays.
    let trees = call(&mut c, "worktree.list", json!({})).await;
    let left: Vec<_> = trees["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| {
            !(w["workflow_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("orc-"))
                && w["mode"] == "detached")
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
    let wt = Path::new(
        result["outputs"]["merge"]["worktree_path"]
            .as_str()
            .unwrap(),
    )
    .to_path_buf();
    assert!(!wt.exists());
    assert!(git(&repo, &["branch", "--list", "tamma/*"]).is_empty());
    if remote {
        let pr = forge.github.gh_pr("example/repo", 1).unwrap();
        assert_eq!(pr.head_sha, state["head"]);
        assert_eq!(pr.base_ref, "main");
        assert!(pr.merged, "PR mode must merge via the forge API");
        assert_eq!(result["outputs"]["merge"]["mode"], "github");
        assert_eq!(
            git(&repo, &["rev-list", "--count", "main"]),
            "1",
            "PR mode must not locally ff-merge into the working checkout"
        );
        let head_oid = state["head"].as_str().unwrap();
        assert_eq!(
            git(
                &forge.bare,
                &["log", "-1", "--format=%an <%ae>%n%s", head_oid]
            ),
            "Local Developer <local@example.invalid>\nImplement single-flight refresh with backoff."
        );
        assert!(git(&forge.bare, &["log", "-1", "--format=%B", head_oid])
            .contains("Co-authored-by: Tamma"));
        assert!(git(&forge.bare, &["log", "-1", "--format=%b", head_oid]).contains(request));
    } else {
        assert_eq!(git(&repo, &["rev-list", "--count", "main"]), "2");
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%an <%ae>%n%s"]),
            "Local Developer <local@example.invalid>\nImplement single-flight refresh with backoff."
        );
        assert!(git(&repo, &["log", "-1", "--format=%B"]).contains("Co-authored-by: Tamma"));
        assert!(git(&repo, &["log", "-1", "--format=%b"]).contains(request));
        for stage in ["push", "pr"] {
            assert_eq!(result["outputs"][stage]["reason"], "skipped — no remote");
        }
    }
    let calls = fake_provider::calls(home.dir.path());
    let mut exchange = Vec::new();
    for t in calls {
        let prompt = t["prompt"].as_str().unwrap();
        if prompt.contains("Completion check. Treat the supplied evidence") {
            let (_, raw) = prompt.split_once("Evidence:\n").unwrap();
            let evidence: Value = serde_json::from_str(raw).unwrap();
            let sources = evidence["sources"].as_array().unwrap();
            assert_eq!(sources[0], request);
            if revise {
                assert!(sources.iter().any(|s| s == "Include a regression test."));
            }
            let expected_base = if remote {
                result["outputs"]["merge"]["merge_sha"]
                    .as_str()
                    .unwrap_or_default()
            } else {
                state["head"].as_str().unwrap_or_default()
            };
            assert_eq!(evidence["base_commit"], expected_base);
            assert_eq!(evidence["test_results"].as_array().unwrap().len(), 2);
        }
        let cwd = Path::new(t["cwd"].as_str().unwrap()).to_path_buf();
        let root = tamma_core::paths::canonicalize(&repo).unwrap();
        if prompt.contains("Completion check. Treat the supplied evidence") {
            assert_eq!(cwd, root);
        } else if prompt.contains("You are Tamma.") {
            // The orch's chat turn runs in the project's own orch worktree.
            assert_ne!(cwd, root);
            assert!(
                cwd.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("orc-")),
                "{}",
                cwd.display()
            );
        } else {
            // Every stage, before implementation too, runs in the run's own worktree.
            assert_eq!(cwd, wt, "{}", prompt.lines().next().unwrap_or_default());
        }
        let review = prompt.contains("Produce a `review`");
        assert_eq!(
            t["account"],
            if review {
                "fixture-reviewer"
            } else {
                "fixture"
            }
        );
        if review && prompt.contains("Review subject: diff:") {
            exchange.push("review");
        }
        if prompt.contains("Leave committing to Tamma") && prompt.contains(comment) {
            exchange.push("revision");
        }
    }
    assert_eq!(
        exchange,
        if revise {
            vec!["review", "revision", "review"]
        } else {
            vec!["review"]
        }
    );
    if !remote {
        assert_eq!(git(&repo, &["rev-parse", "main"]), state["head"]);
        assert!(Command::new("node")
            .arg("test.js")
            .current_dir(&repo)
            .status()
            .unwrap()
            .success());
    }
    let mut after = json!("0");
    let mut checkpoints = std::collections::BTreeSet::new();
    let mut gates = Vec::new();
    let mut cards: Vec<(Value, bool)> = Vec::new();
    let mut delivered = false;
    let mut replied = false;
    let mut billed = std::collections::BTreeSet::new();
    loop {
        let page = call(
            &mut c,
            "events.replay",
            json!({"after_seq":after,"limit":256}),
        )
        .await;
        let events = page["events"].as_array().unwrap();
        for e in events {
            let p = &e["payload"];
            if dial.is_some() {
                assert_ne!(e["type"], "ORC.TOOL.APPROVAL_REQUIRED", "{e}");
            }
            if e["type"] == "TASK.GATE.OPENED" {
                gates.push(p["task_id"].clone());
            }
            if e["type"] == "LAWH.DECISION.PUBLISHED" {
                cards.push((
                    p["decisionId"].clone(),
                    p["subject"]["computer_only"] == true,
                ));
            }
            if e["type"] == "CHECKPOINT.CAPTURE.SUCCEEDED" && p["projectId"] == project_id {
                assert_eq!(p["state"], "sealed");
                checkpoints.insert(p["checkpoint_id"].as_str().unwrap().to_owned());
            }
            if p["event"]["type"] == "steer_delivered" && p["event"]["message_id"] == steer_id {
                delivered = true;
            }
            if p["event"]["consumed_steers"]
                .as_array()
                .is_some_and(|ids| ids.contains(&steer_id))
            {
                replied = p["event"]["result"]["output"]
                    .as_str()
                    .is_some_and(|output| output.contains("Applied fixture edits"));
            }
            if e["type"] == tamma_providers::events::TURN_COMPLETED
                && p["workflowId"] == *id
                && p["usage"]["output_tokens"].as_u64().unwrap_or(0) > 0
            {
                billed.insert(p["accountId"].as_str().unwrap().to_owned());
            }
        }
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    assert_eq!(
        billed.into_iter().collect::<Vec<_>>(),
        ["fixture", "fixture-reviewer"]
    );
    if let Some(effective_dial) = dial {
        let all_tasks = call(
            &mut c,
            "task.inbox",
            json!({"workflow_id": id, "state": "all", "limit": 200}),
        )
        .await;
        let tasks = all_tasks["tasks"].as_array().unwrap();
        assert!(
            tasks.len() < 200,
            "unexpectedly many tasks: {}",
            tasks.len()
        );
        let tasks_by_id: std::collections::HashMap<String, &Value> = tasks
            .iter()
            .filter_map(|t| Some((t["task_id"].as_str()?.to_owned(), t)))
            .collect();
        let mut computer_only_gates = std::collections::HashSet::new();
        let mut regular_gates = Vec::new();
        for task_id in &gates {
            let tid = task_id.as_str().expect("TASK.GATE.OPENED task_id string");
            let task = tasks_by_id
                .get(tid)
                .unwrap_or_else(|| panic!("task {tid} missing from task.inbox"));
            if task["subject"]["computer_only"] == true {
                assert_eq!(
                    task["action_key"], "shell.run.local",
                    "unexpected computer_only gate: {task}"
                );
                computer_only_gates.insert(tid.to_owned());
            } else {
                regular_gates.push(task_id.clone());
            }
        }
        if daemon.sandbox_verified() || effective_dial >= unconfined_threshold {
            assert!(
                computer_only_gates.is_empty(),
                "verified sandbox or dial {effective_dial} >= {unconfined_threshold} must not open computer_only check gates: {computer_only_gates:?}"
            );
        } else {
            let mut commands: Vec<String> = computer_only_gates
                .iter()
                .map(|tid| {
                    tasks_by_id[tid]["subject"]["command"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect();
            commands.sort();
            assert_eq!(
                commands,
                vec!["node lint.js", "node test.js"],
                "unverified sandbox at dial {effective_dial} < {unconfined_threshold} must open exactly one computer_only check card per command in the run: {computer_only_gates:?}"
            );
        }
        assert_eq!(regular_gates, expected_cards);
        // `LAWH.DECISION.PUBLISHED` is Desktop's local decision-inbox projection event (not remote
        // Lawh publication): every computer-only check card carries `subject.computer_only == true`
        // for Desktop's local UI, and excluding only those leaves `expected_cards`.
        let mut regular_cards = Vec::new();
        for (decision_id, is_computer_only) in &cards {
            let did = decision_id
                .as_str()
                .expect("LAWH.DECISION.PUBLISHED decisionId string");
            if computer_only_gates.contains(did) {
                assert!(
                    *is_computer_only,
                    "computer_only gate {did} published without subject.computer_only == true"
                );
            } else {
                assert!(
                    !*is_computer_only,
                    "unexpected computer_only LAWH.DECISION.PUBLISHED card {did} not in gates"
                );
                regular_cards.push(decision_id.clone());
            }
        }
        assert_eq!(regular_cards, expected_cards);
    }
    if revise {
        assert!(replied, "missing correlated final reply");
        assert!(delivered, "missing driver acknowledgement");
    }
    assert_eq!(checkpoints.len(), if revise { 2 } else { 1 });
    for checkpoint in &checkpoints {
        let page = host(
            &desktop,
            json!({"op":"diff_page","checkpoint_id":checkpoint}),
        )
        .await;
        assert!(page["files"].as_array().unwrap().iter().any(|f| f["path"]
            == "regression.test.js"
            && !f["hunks"].as_array().unwrap().is_empty()));
        assert_eq!(
            page.to_string().contains("Round up partial pages"),
            revise && checkpoint == state["checkpoint_id"].as_str().unwrap()
        );
    }
    assert!(checkpoints.contains(state["checkpoint_id"].as_str().unwrap()));
    progress("shutting down daemon");
    daemon.shutdown().await;
}

async fn pending_task(c: &mut Client, id: &Value, allow_unconfined_checks: bool) -> Value {
    loop {
        let tasks = call(c, "task.inbox", json!({"workflow_id":id})).await;
        if let Some(task) = tasks["tasks"].as_array().unwrap().first() {
            // Explicit test-fixture opt-in ONLY when the daemon has no verified OS sandbox, and
            // strictly for expected `shell.run.local` check cards.
            if allow_unconfined_checks
                && task["subject"]["computer_only"] == true
                && task["action_key"] == "shell.run.local"
            {
                let tid = task["task_id"].as_str().unwrap_or_default();
                let _ = c
                    .call(
                        "task.respond",
                        json!({
                            "task_id": tid,
                            "expected_revision": task["revision"],
                            "command_id": format!("accept-win-check-{tid}"),
                            "response": "accept",
                            "wait": false,
                        }),
                    )
                    .await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            break task.clone();
        }
        let status = call(c, "workflow.status", json!({"workflow_id":id})).await;
        assert!(
            matches!(status["status"].as_str(), Some("running" | "waiting")),
            "{status}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn steer_implementation(
    operator: &mut Client,
    desktop: &DaemonClient,
    id: &Value,
    dir: &Path,
) -> Value {
    while !dir.join("ready-to-steer").exists() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let turns = call(operator, "provider.turn.list", json!({})).await;
    let sub = format!("{}:implement", id.as_str().unwrap());
    let turn = turns["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["sub_thread_id"] == sub && t["status"] == "running")
        .unwrap();
    assert_eq!(turn["pending_approvals"], 0);
    let sent = host(desktop, json!({"op":"provider_turn_steer","turn_id":turn["turn_id"],"input":"Include a regression test."})).await;
    sent["message_id"].clone()
}
