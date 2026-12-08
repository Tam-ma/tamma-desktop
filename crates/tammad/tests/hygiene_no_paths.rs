//! The repository check never lets a path or file name out: canary names planted in a project
//! are absent from store events, every workflows table but the two local file lists
//! (the outbox, tasks with their titles, summaries and subjects, bookmarks), every other file
//! under the state root, Brain request bodies, IPC answers and the agent-facing workflow status
//! tool. Only the local-only `repo.hygiene.proposal` and `repo.hygiene.keep` answers name files.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::mock::MockBrain;
use tammad::Client;

const CANARIES: &[&str] = &["CANARY_HYG_7Q", "canary_dir_7Q"];

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    // Name only the git subcommand: the other arguments can be secret file names.
    assert!(
        out.status.success(),
        "git {} failed (exit {:?})",
        args.first().copied().unwrap_or_default(),
        out.status.code()
    );
}

/// A repository with a tracked secret, an untracked secret and a new folder of build output,
/// all named with canaries.
fn planted_repo(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    git(dir, &["config", "core.excludesFile", "/dev/null"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    std::fs::write(dir.join("CANARY_HYG_7Q.env"), "x").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
    std::fs::write(dir.join("CANARY_HYG_7Q.pem"), "x").unwrap();
    std::fs::create_dir_all(dir.join("canary_dir_7Q/node_modules/m")).unwrap();
    std::fs::write(dir.join("canary_dir_7Q/node_modules/m/i.js"), "x").unwrap();
    std::fs::write(dir.join("canary_dir_7Q/CANARY_HYG_7Q.key"), "x").unwrap();
    dir.to_path_buf()
}

/// Every file under `dir` holding `needle`, except the workflows database: its
/// `repo_hygiene_*` tables keep file names on purpose, so its other tables are checked by query.
fn files_containing(dir: &std::path::Path, needle: &[u8]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let workflows_db = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("workflows.sqlite"));
            if path.is_dir() {
                stack.push(path);
            } else if workflows_db {
                continue;
            } else if std::fs::read(&path)
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle))
            {
                hits.push(path.display().to_string());
            }
        }
    }
    hits
}

fn find_named(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                return Some(path);
            }
        }
    }
    None
}

/// The two tables that keep file names on purpose (the others hold digests or counts).
const FILE_LISTS: &[&str] = &["repo_hygiene_findings", "repo_hygiene_proposals"];

/// Every row of every workflows table except [`FILE_LISTS`], as text.
fn workflows_tables_text(db: &std::path::Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut out = Vec::new();
    assert!(
        tables.iter().any(|t| t == "repo_hygiene_keep"),
        "{tables:?}"
    );
    for table in tables
        .into_iter()
        .filter(|t| !FILE_LISTS.contains(&t.as_str()))
    {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
        let cols = stmt.column_count();
        let mut text = String::new();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..cols {
                match row.get_ref(i).unwrap() {
                    rusqlite::types::ValueRef::Text(b) | rusqlite::types::ValueRef::Blob(b) => {
                        text.push_str(&String::from_utf8_lossy(b));
                        text.push('\n');
                    }
                    _ => {}
                }
            }
        }
        out.push((table, text));
    }
    out
}

async fn wait_for_state(c: &mut Client, project: &str, want: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let st = c
            .call("repo.hygiene.status", json!({"project_id": project}))
            .await
            .unwrap();
        if st["state"] == want {
            return st;
        }
        assert!(
            Instant::now() < deadline,
            "check never reached {want}: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn open_task(c: &mut Client, workflow_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let inbox = c
            .call("task.inbox", json!({"workflow_id": workflow_id}))
            .await
            .unwrap();
        if let Some(t) = inbox["tasks"].as_array().and_then(|t| t.first()) {
            return t.clone();
        }
        assert!(Instant::now() < deadline, "no approval task: {inbox}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn tracked(repo: &std::path::Path) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(["ls-files"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_clean(what: &str, text: &str) {
    for c in CANARIES {
        assert!(!text.contains(c), "{what} leaks {c}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_repository_check_never_lets_a_file_name_out() {
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", "SENTINEL-hygiene")
        .await
        .unwrap();
    let home = Home::new();
    let elsewhere = tempfile::Builder::new().prefix("hy").tempdir().unwrap();
    let repo = planted_repo(&elsewhere.path().join("shop"));
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    // Tamma AI on, so anything that would go to Brain does.
    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", "auto_register_device": true}),
    )
    .await
    .unwrap();

    // The file list and the changes are for this computer's own app only: remote devices and
    // callers without the app's session are refused.
    const LOCAL_ONLY: &[&str] = &[
        "repo.hygiene.run",
        "repo.hygiene.proposal",
        "repo.hygiene.keep",
        "repo.hygiene.replaced",
    ];
    let mut stranger = Client::connect_and_hello(d.endpoint(), "untrusted-local")
        .await
        .unwrap();
    for method in LOCAL_ONLY {
        assert!(
            tamma_saqr::allowlist::check_live(method).is_err(),
            "{method}"
        );
        assert!(
            tamma_saqr::allowlist::check_offline(method).is_err(),
            "{method}"
        );
        let err = stranger
            .call(
                method,
                json!({"project_id": "p", "workflow_id": "w", "path": "x"}),
            )
            .await
            .unwrap_err();
        let code = err
            .rpc()
            .and_then(|e| e.data.as_ref())
            .map(|d| d["code"].clone());
        assert_eq!(
            code,
            Some(json!("GOVERNANCE.USER_SESSION_REQUIRED")),
            "{method}: {err:?}"
        );
    }
    drop(stranger);

    // project-added: the daemon starts the check by itself and asks before changing anything.
    let added = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project = added["project_id"].as_str().unwrap().to_owned();
    let waiting = wait_for_state(&mut c, &project, "waiting").await;
    assert_eq!(waiting["counts"]["secret"], 3, "{waiting}");
    assert_eq!(waiting["counts"]["generated"], 1);
    assert_eq!(waiting["tracked_secret"], 1);
    let wf_id = waiting["workflow_id"].as_str().unwrap().to_owned();

    // ...and sets up the weekly check once.
    let schedules = c.call("schedule.list", json!({})).await.unwrap();
    let weekly = schedules["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["schedule_id"] == format!("repo-hygiene:{project}"))
        .collect::<Vec<_>>();
    assert_eq!(weekly.len(), 1, "{schedules}");
    assert_eq!(weekly[0]["trigger"]["expr"], "0 9 * * 1", "{schedules}");

    // The local-only file list names the files; nothing else does.
    let proposal = c
        .call("repo.hygiene.proposal", json!({"workflow_id": wf_id}))
        .await
        .unwrap();
    assert_eq!(
        proposal["untrack"],
        json!(["CANARY_HYG_7Q.env"]),
        "{proposal}"
    );
    assert_eq!(proposal["secret_warning"], true);
    let key = proposal["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["path"].as_str())
        .find(|p| p.ends_with(".key"))
        .unwrap()
        .to_owned();
    let first_task = open_task(&mut c, &wf_id).await;
    assert_clean("approval task", &first_task.to_string());

    // Keep tracked changes the question: the open one is replaced by a new one.
    let kept = c
        .call(
            "repo.hygiene.keep",
            json!({"workflow_id": wf_id, "path": key}),
        )
        .await
        .unwrap();
    assert!(
        !kept["gitignore_added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "*.key"),
        "{kept}"
    );
    let task = open_task(&mut c, &wf_id).await;
    assert_ne!(task["task_id"], first_task["task_id"], "{task}");
    assert_clean("second approval task", &task.to_string());
    c.call(
        "task.respond",
        json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "hyg-accept", "response": "accept"}),
    )
    .await
    .unwrap();
    let status = wait_for_state(&mut c, &project, "done").await;
    assert_eq!(status["outcome"], "secret-tracked-rotate", "{status}");
    assert_eq!(status["secret_to_replace"], 1);
    assert_eq!(status["files_untracked"], 1);
    assert!(
        !tracked(&repo).contains("CANARY_HYG_7Q.env"),
        "still tracked"
    );
    assert!(
        repo.join("CANARY_HYG_7Q.env").exists(),
        "working copy removed"
    );

    // "I replaced it" clears the warning; the .key kept out of the rules still shows.
    let replaced = c
        .call(
            "repo.hygiene.replaced",
            json!({"project_id": project, "wait": true}),
        )
        .await
        .unwrap();
    assert_eq!(replaced["secret_to_replace"], 0, "{replaced}");

    // project-opened right after is skipped; chat-request runs again.
    let opened = c
        .call(
            "repo.hygiene.run",
            json!({"project_id": project, "trigger": "project-opened"}),
        )
        .await
        .unwrap();
    assert_eq!(opened["skipped"], true);
    let asked = c
        .call(
            "repo.hygiene.run",
            json!({"project_id": project, "trigger": "chat-request", "wait": true}),
        )
        .await
        .unwrap();
    assert_eq!(asked["skipped"], false);
    let run = asked["workflow_id"].as_str().unwrap().to_owned();

    let mut answers: Vec<(&str, Value)> = vec![
        ("waiting", waiting),
        ("schedules", schedules),
        ("status", status),
        ("replaced", replaced),
        ("opened", opened),
        ("asked", asked),
    ];
    for (name, method, params) in [
        (
            "workflow.status",
            "workflow.status",
            json!({"workflow_id": run}),
        ),
        ("workflow.list", "workflow.list", json!({})),
        ("task.inbox", "task.inbox", json!({})),
        ("orc.status", "orc.status", json!({"project_id": project})),
    ] {
        answers.push((name, c.call(method, params).await.unwrap()));
    }
    // The agent-facing `tamma_workflow_status` tool routes to these same methods.
    for (name, answer) in &answers {
        assert_clean(name, &answer.to_string());
    }

    let mut events = String::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        events.push_str(&page["events"].to_string());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    assert!(events.contains("REPO.HYGIENE.RECORDED"), "no hygiene event");
    assert_clean("store events", &events);

    // Removing the project stops its weekly check, and a later ask ends quietly.
    c.call("project.remove", json!({"project_id": project}))
        .await
        .unwrap();
    let schedules = c.call("schedule.list", json!({})).await.unwrap();
    let weekly = schedules["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["schedule_id"] == format!("repo-hygiene:{project}"))
        .cloned()
        .unwrap();
    assert_eq!(weekly["enabled"], false, "{schedules}");
    let after = c
        .call(
            "repo.hygiene.run",
            json!({"project_id": project, "trigger": "chat-request", "wait": true}),
        )
        .await
        .unwrap();
    assert_eq!(after["skipped"], true, "{after}");
    assert_clean("after removal", &after.to_string());

    for body in mock.request_bodies() {
        assert_clean("Brain request", &body.to_string());
    }
    d.shutdown().await;

    // Outbox, tasks, bookmarks and every other workflows table but the local file lists.
    let db = find_named(home.dir.path(), "workflows.sqlite").expect("workflows database");
    for (table, text) in workflows_tables_text(&db) {
        assert_clean(&format!("workflows table {table}"), &text);
    }
    // Logs and every other file the daemon keeps.
    for c in CANARIES {
        let hits = files_containing(home.dir.path(), c.as_bytes());
        assert!(hits.is_empty(), "{c} found in {hits:?}");
    }
}

/// Mints an agent token for `thread_id` the way a running turn does, straight into the threads
/// database (the test has no provider turn to mint one).
fn mint_agent_token(home: &std::path::Path, thread_id: &str, project: &str) -> String {
    use sha2::{Digest, Sha256};
    let token = format!("tamma_agent_{}", hex::encode(Sha256::digest(thread_id)));
    let db = find_named(home, "threads.sqlite").expect("threads database");
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute(
        "INSERT INTO agent_tokens (token_hash, thread_id, attempt_id, project_id, hop, expires_at)
         VALUES (?1, ?2, 'attempt-' || ?2, ?3, 0, unixepoch() + 3600)",
        rusqlite::params![
            hex::encode(Sha256::digest(token.as_bytes())),
            thread_id,
            project
        ],
    )
    .unwrap();
    token
}

fn git_out(repo: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The commit message canary: it stays in the local run record and the repository only.
const MESSAGE_CANARY: &str = "MSG_CANARY_9Z";

fn assert_private(what: &str, text: &str) {
    assert_clean(what, text);
    assert!(
        !text.contains(MESSAGE_CANARY),
        "{what} leaks the message: {text}"
    );
}

async fn wait_for_commit(c: &mut Client, workflow_id: &str, want: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let st = c
            .call(
                "repo.commit_push.status",
                json!({"workflow_id": workflow_id}),
            )
            .await
            .unwrap();
        if st["outcome"] == want {
            return st;
        }
        assert!(
            Instant::now() < deadline,
            "commit never reached {want}: {st}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_commit_never_lets_a_file_name_or_its_message_out() {
    let mock = MockBrain::start("h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", "SENTINEL-commit")
        .await
        .unwrap();
    let home = Home::new();
    let elsewhere = tempfile::Builder::new().prefix("cp").tempdir().unwrap();
    let repo = elsewhere.path().join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["config", "core.excludesFile", "/dev/null"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let mut cfg = home.config();
    cfg.brain.url_override = Some(mock.url());
    let d = tammad::start(cfg).await.unwrap();
    let mut c = client(&d).await;
    c.call("brain.configure", json!({"tamma_ai_enabled": true}))
        .await
        .unwrap();
    c.call("brain.workflow_consent", json!({})).await.unwrap();
    c.call(
        "brain.auth.set_session",
        json!({"seat_jwt": "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.s", "auto_register_device": true}),
    )
    .await
    .unwrap();
    let added = c.call("project.add", json!({"path": repo})).await.unwrap();
    let project = added["project_id"].as_str().unwrap().to_owned();
    let thread = c
        .call(
            "thread.create",
            json!({"title": "Agent", "project_id": project, "repo_path": repo, "workspace_mode": "shared"}),
        )
        .await
        .unwrap()["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = mint_agent_token(home.dir.path(), &thread, &project);
    let own = c
        .call(
            "thread.get",
            json!({"thread_id": thread, "agent_token":token}),
        )
        .await
        .unwrap();
    assert_eq!(own["thread"]["project_id"], project);
    assert_eq!(own["thread"]["thread_id"], thread);
    let other_project = c
        .call(
            "orc.tool.git.commit",
            json!({"agent_token":token,"project_id":"elsewhere","message":"Add notes"}),
        )
        .await
        .unwrap_err();
    assert!(other_project.rpc().unwrap().message.contains("own project"));
    let database =
        rusqlite::Connection::open(find_named(home.dir.path(), "threads.sqlite").unwrap()).unwrap();
    database
        .execute_batch("ALTER TABLE thread_hook_baselines RENAME TO offline_baselines")
        .unwrap();
    let unavailable = c
        .call(
            "orc.tool.git.commit",
            json!({"agent_token":token,"message":"Add notes"}),
        )
        .await
        .unwrap_err();
    assert!(unavailable
        .rpc()
        .unwrap()
        .message
        .contains("invalid or expired agent token"));
    database
        .execute_batch("ALTER TABLE offline_baselines RENAME TO thread_hook_baselines")
        .unwrap();
    let scratch = c
        .call(
            "thread.create",
            json!({"title":"Notes","project_id":"notes-only"}),
        )
        .await
        .unwrap();
    let scratch_token = mint_agent_token(
        home.dir.path(),
        scratch["thread_id"].as_str().unwrap(),
        "notes-only",
    );
    let no_checkout = c
        .call(
            "orc.tool.git.commit",
            json!({"agent_token":scratch_token,"message":"Add notes"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        no_checkout.rpc().unwrap().message,
        "This agent is not working in a repository."
    );
    let checkout = c.call("thread.create",json!({"title":"Separate checkout","project_id":project,"workspace_mode":"worktree","repo_path":repo,"base_ref":"HEAD"})).await.unwrap();
    let id = checkout["thread_id"].as_str().unwrap();
    let work_token = mint_agent_token(home.dir.path(), id, &project);
    let empty = c
        .call(
            "orc.tool.git.commit",
            json!({"agent_token":work_token,"message":"Add notes"}),
        )
        .await
        .unwrap();
    assert_eq!(empty["outcome"], "nothing-to-commit", "{empty}");
    let mut answers: Vec<(String, Value)> = Vec::new();

    // Only an agent's token commits through the tool.
    let err = c
        .call(
            "orc.tool.git.commit",
            json!({"message": "x", "project_id": project}),
        )
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains("Only an agent"), "{err:?}");

    // A staged secret: blocked, nothing committed, and the answer names nothing.
    std::fs::write(repo.join("CANARY_HYG_7Q.env"), "x").unwrap();
    std::fs::create_dir_all(repo.join("canary_dir_7Q")).unwrap();
    std::fs::write(repo.join("canary_dir_7Q/notes.txt"), "x").unwrap();
    git(&repo, &["add", "-A"]);
    let head = git_out(&repo, &["rev-parse", "HEAD"]);
    let message = format!("Add notes {MESSAGE_CANARY}");
    let blocked = c
        .call(
            "orc.tool.git.commit",
            json!({"agent_token": token, "message": message}),
        )
        .await
        .unwrap();
    assert_eq!(blocked["outcome"], "blocked-secret", "{blocked}");
    assert_eq!(blocked["status"], "denied");
    assert_eq!(git_out(&repo, &["rev-parse", "HEAD"]), head);
    answers.push(("blocked".into(), blocked));

    // Without it, the commit waits for the person when the dial is below its level (40).
    c.call("governance.dial.set", json!({"value": 20}))
        .await
        .unwrap();
    git(&repo, &["reset", "-q", "--", "CANARY_HYG_7Q.env"]);
    let waiting = c
        .call(
            "orc.tool.git.commit",
            json!({"agent_token": token, "message": message}),
        )
        .await
        .unwrap();
    assert_eq!(waiting["outcome"], "waiting-approval", "{waiting}");
    assert_eq!(waiting["status"], "needs_you");
    let run = waiting["workflow_id"].as_str().unwrap().to_owned();
    answers.push(("waiting".into(), waiting));
    let task = open_task(&mut c, &run).await;
    assert_eq!(task["subject"]["kind"], "git-commit-push", "{task}");
    answers.push(("task".into(), task.clone()));

    // An agent cannot answer it: answering needs Tamma Desktop's session.
    let mut agent_side = Client::connect_and_hello(d.endpoint(), "agent-mcp")
        .await
        .unwrap();
    let err = agent_side
        .call(
            "task.respond",
            json!({"task_id": task["task_id"], "expected_revision": task["revision"],
                   "command_id": "agent-self-accept", "response": "accept", "agent_token": token}),
        )
        .await
        .unwrap_err();
    let code = err
        .rpc()
        .and_then(|e| e.data.as_ref())
        .map(|d| d["code"].clone());
    assert_eq!(
        code,
        Some(json!("GOVERNANCE.USER_SESSION_REQUIRED")),
        "{err:?}"
    );
    drop(agent_side);

    c.call(
        "task.respond",
        json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "commit-accept", "response": "accept"}),
    )
    .await
    .unwrap();
    let done = wait_for_commit(&mut c, &run, "committed").await;
    assert_ne!(git_out(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git_out(&repo, &["log", "-1", "--format=%s"]),
        message,
        "the message reaches the commit"
    );
    assert!(git_out(&repo, &["show", "--name-only", "--format=", "HEAD"]).contains("notes.txt"));
    answers.push(("done".into(), done));

    // A push with no remote ends quietly.
    let pushed = c
        .call("orc.tool.git.push", json!({"agent_token": token}))
        .await
        .unwrap();
    answers.push(("push".into(), pushed));

    // M-1: a hooks question. The agent added a hook file (with a canary name) in its run:
    // only Tamma Desktop's own inbox on this computer names it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hooks = repo.join(".git/hooks");
        for (name, script) in [
            ("pre-commit", "#!/bin/sh\neslint .\n"),
            ("CANARY_HYG_7Q-helper", "#!/bin/sh\nexit 0\n"),
        ] {
            std::fs::write(hooks.join(name), script).unwrap();
            std::fs::set_permissions(hooks.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        c.call("governance.dial.set", json!({"value": 75}))
            .await
            .unwrap();
        std::fs::write(repo.join("more.txt"), "x").unwrap();
        git(&repo, &["add", "more.txt"]);
        let asked = c
            .call(
                "orc.tool.git.commit",
                json!({"agent_token": token, "message": message}),
            )
            .await
            .unwrap();
        assert_eq!(asked["outcome"], "waiting-approval", "{asked}");
        let hooks_run = asked["workflow_id"].as_str().unwrap().to_owned();
        answers.push(("hooks asked".into(), asked));
        let task = open_task(&mut c, &hooks_run).await;
        assert_eq!(
            task["action_key"], "effect:repo.commit.hooks_changed",
            "{task}"
        );
        assert!(
            task["subject"]["hook_files"]
                .to_string()
                .contains("CANARY_HYG_7Q-helper"),
            "Desktop's own inbox names the changed hook: {task}"
        );
        assert!(
            task["subject"]["hook_commands"]
                .to_string()
                .contains("eslint ."),
            "Desktop's own inbox shows the classified command: {task}"
        );
        // Anyone else asking (an agent's connection, the orchestrator): no names or commands.
        let mut agent_side = Client::connect_and_hello(d.endpoint(), "agent-mcp")
            .await
            .unwrap();
        let theirs = agent_side
            .call("task.inbox", json!({"workflow_id": hooks_run}))
            .await
            .unwrap();
        assert!(
            theirs.to_string().contains("hooks_changed"),
            "the question is there: {theirs}"
        );
        assert!(!theirs.to_string().contains("eslint ."), "{theirs}");
        answers.push(("agent's task.inbox".into(), theirs));
        drop(agent_side);
        c.call(
            "task.respond",
            json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "hooks-decline", "response": "reject"}),
        )
        .await
        .unwrap();
        let done = wait_for_commit(&mut c, &hooks_run, "committed").await;
        answers.push(("hooks done".into(), done));
    }

    for (name, method, params) in [
        (
            "workflow.status",
            "workflow.status",
            json!({"workflow_id": run}),
        ),
        ("workflow.list", "workflow.list", json!({})),
        ("task.inbox", "task.inbox", json!({})),
        ("orc.status", "orc.status", json!({"project_id": project})),
    ] {
        answers.push((name.into(), c.call(method, params).await.unwrap()));
    }
    for (name, answer) in &answers {
        assert_private(name, &answer.to_string());
    }
    let mut events = String::new();
    let mut after = json!("0");
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        events.push_str(&page["events"].to_string());
        if page["has_more"] != true {
            break;
        }
        after = page["next_after_seq"].clone();
    }
    assert!(
        events.contains("REPO.COMMIT_PUSH.RECORDED"),
        "no commit event"
    );
    assert_private("store events", &events);
    for body in mock.request_bodies() {
        assert_private("Brain request", &body.to_string());
    }
    d.shutdown().await;

    // The message lives only in the local run record; file names in no table but the lists.
    let db = find_named(home.dir.path(), "workflows.sqlite").expect("workflows database");
    for (table, text) in workflows_tables_text(&db) {
        assert_clean(&format!("workflows table {table}"), &text);
        if table != "git_commit_push_runs" {
            assert_private(&format!("workflows table {table}"), &text);
        }
    }
    for needle in CANARIES.iter().chain([&MESSAGE_CANARY]) {
        let hits = files_containing(home.dir.path(), needle.as_bytes());
        assert!(hits.is_empty(), "{needle} found in {hits:?}");
    }
}
