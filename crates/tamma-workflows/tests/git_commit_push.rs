//! `git-commit-push` v1: an agent's commit and push through the staged-secret guard. Every
//! answer, event, task and receipt carries enums and counts only.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_workflows::git_commit_push::{STEP_OUTCOMES, WORKFLOW_OUTCOMES};
use tamma_workflows::Workflows;

const CANARY: &str = "CANARY_HYG_7Q";
const MESSAGE: &str = "Add the parser MSG_CANARY_9Z";

fn start(wf: &Workflows, repo: &Path, trigger: &str, push: bool) -> Value {
    let extra = if push || trigger == "agent-push" {
        json!({"hook_baseline": baseline(repo)})
    } else {
        json!({})
    };
    start_with(wf, repo, trigger, push, extra)
}

/// [`start`] with more of the tool call's input (`hook_baseline`, `original_path`).
fn start_with(wf: &Workflows, repo: &Path, trigger: &str, push: bool, extra: Value) -> Value {
    let mut raw = json!({
        "project_id": "proj",
        "repo_path": repo,
        "trigger": trigger,
        "source": "agent-tool",
        "message": MESSAGE,
        "push": push,
        "wait": true,
    });
    if let (Some(o), Value::Object(e)) = (raw.as_object_mut(), extra) {
        o.extend(e);
    }
    wf.git_commit_push_start(raw, "agent:thread-1").unwrap()
}

fn db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap()
}

/// The hook setup as it is now, as the agent's thread would have recorded it.
fn baseline(repo: &Path) -> Value {
    let g = tamma_git::Git::system().unwrap();
    serde_json::to_value(tamma_git::hook_setup::baseline(&g, repo).unwrap()).unwrap()
}

#[cfg(unix)]
fn hook(repo: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = repo.join(".git/hooks").join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn pending(wf: &Workflows, run: &str) -> Vec<Value> {
    wf.task_inbox(json!({"workflow_id": run})).unwrap()["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Tamma Desktop's own inbox on this computer (the only one with hook file names).
fn local_pending(wf: &Workflows, run: &str) -> Vec<Value> {
    wf.task_inbox_local(json!({"workflow_id": run})).unwrap()["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn message_of(h: &Harness, run: &str) -> Option<String> {
    db(h)
        .query_row(
            "SELECT message FROM git_commit_push_runs WHERE workflow_id = ?1",
            [run],
            |r| r.get(0),
        )
        .unwrap()
}

fn id(out: &Value) -> String {
    out["workflow_id"].as_str().unwrap().to_owned()
}

fn outcomes(wf: &Workflows, id: &str) -> Vec<String> {
    let st = common::status(wf, id);
    [
        "stage",
        "hygiene-check",
        "approve",
        "commit",
        "push",
        "report",
    ]
    .iter()
    .map(|s| {
        st["outputs"][s]["outcome"]
            .as_str()
            .unwrap_or("-")
            .to_owned()
    })
    .collect()
}

fn dial(wf: &Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

fn head(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"])
}

/// Every answer and event a run produced: none may name a file or carry the message.
fn assert_private(h: &Harness, wf: &Workflows, id: &str, repo: &Path) {
    let mut texts: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| serde_json::to_string(&e.payload).unwrap())
        .collect();
    texts.push(common::status(wf, id).to_string());
    texts.push(wf.task_inbox(json!({})).unwrap().to_string());
    texts.push(
        wf.git_commit_push_status(json!({"workflow_id": id}))
            .unwrap()
            .to_string(),
    );
    texts.push(json!(wf.git_commit_push_receipts(id).unwrap()).to_string());
    for text in texts {
        let text = text.replace(&repo.to_string_lossy().to_string(), "");
        for needle in [CANARY, "MSG_CANARY_9Z", "notes.txt", ".env", "config.pem"] {
            assert!(!text.contains(needle), "{needle} leaked: {text}");
        }
    }
}

/// Receipts carry exactly the contract's fields, with the contract's strings.
fn assert_receipts(wf: &Workflows, id: &str) -> Vec<Value> {
    let receipts = wf.git_commit_push_receipts(id).unwrap();
    for r in &receipts {
        let keys: Vec<&str> = r.as_object().unwrap().keys().map(String::as_str).collect();
        let mut keys = keys.clone();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "counts",
                "files_untracked",
                "outcome",
                "rules_added",
                "run_id",
                "step_id",
                "workflow_id"
            ]
        );
        assert_eq!(r["workflow_id"], "git-commit-push");
        assert_eq!(r["run_id"], id);
        let allowed = STEP_OUTCOMES
            .iter()
            .find(|(s, _)| *s == r["step_id"])
            .unwrap()
            .1;
        assert!(allowed.contains(&r["outcome"].as_str().unwrap()), "{r}");
        let counts: Vec<&str> = r["counts"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(counts, ["generated", "local", "secret"]);
    }
    receipts
}

#[test]
fn definition_is_in_the_catalog_with_the_contract_step_ids() {
    let def = tamma_workflows::engine::definition("git-commit-push").unwrap();
    assert_eq!(def.version, 1);
    let ids: Vec<&str> = def.stages.iter().map(|s| s.id()).collect();
    assert_eq!(
        ids,
        [
            "stage",
            "hygiene-check",
            "approve",
            "commit",
            "push",
            "report"
        ]
    );
    assert!(def.local_only());
    let keys: Vec<String> = def.stages.iter().map(|s| s.action_key()).collect();
    assert_eq!(
        keys,
        [
            "tool:git_status",
            "platform-task:repo.hygiene.check",
            "effect:repo.commit",
            "effect:repo.commit",
            "effect:repo.push",
            "platform-task:repo.hygiene.check"
        ]
    );
    let catalog = tamma_workflows::governance::shipped_catalog();
    for key in keys
        .iter()
        .map(String::as_str)
        .chain(["effect:repo.push.default"])
    {
        assert!(catalog.get(key).is_some(), "{key} is not governed");
    }
    assert_eq!(STEP_OUTCOMES.len(), ids.len());
    assert_eq!(WORKFLOW_OUTCOMES.len(), 7);
}

#[test]
fn a_clean_commit_runs_at_the_dial_and_records_the_message() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["state"], "done", "{out}");
    assert_eq!(out["outcome"], "committed");
    let run = id(&out);
    assert_eq!(
        outcomes(&wf, &run),
        [
            "staged",
            "clean",
            "approved",
            "committed",
            "not-requested",
            "reported"
        ]
    );
    assert_ne!(head(&repo), before);
    assert_eq!(git(&repo, &["log", "-1", "--format=%s"]), MESSAGE);
    let e = h.events_of("REPO.COMMIT_PUSH.RECORDED").pop().unwrap();
    assert_eq!(e["outcome"], "committed");
    assert_eq!(e["files"], 1);
    assert_receipts(&wf, &run);
    assert_private(&h, &wf, &run, &repo);
}

#[cfg(unix)]
#[test]
fn a_staged_secret_blocks_the_commit_without_opening_it() {
    use std::os::unix::fs::PermissionsExt;
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    let secret = format!("{CANARY}.env");
    std::fs::write(repo.join(&secret), "x").unwrap();
    git(&repo, &["add", "-A"]);
    std::fs::set_permissions(repo.join(&secret), std::fs::Permissions::from_mode(0o000)).unwrap();
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", true);
    std::fs::set_permissions(repo.join(&secret), std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(out["outcome"], "blocked-secret", "{out}");
    assert_eq!(out["counts"]["secret"], 1);
    let run = id(&out);
    assert_eq!(
        outcomes(&wf, &run),
        [
            "staged",
            "secret-staged",
            "not-needed",
            "-",
            "blocked-secret",
            "reported"
        ]
    );
    assert_eq!(head(&repo), before, "nothing was committed");
    assert!(common::pending_task(&wf, &run).is_null(), "nothing to ask");
    let receipts = assert_receipts(&wf, &run);
    assert!(receipts.iter().any(|r| r["step_id"] == "hygiene-check"
        && r["outcome"] == "secret-staged"
        && r["counts"]["secret"] == 1));
    assert_private(&h, &wf, &run, &repo);
}

#[test]
fn before_the_tutorial_it_waits_survives_a_restart_and_commits_on_yes() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["state"], "waiting", "{out}");
    assert_eq!(out["outcome"], "waiting-approval");
    let run = id(&out);
    let task = common::pending_task(&wf, &run);
    assert_eq!(task["action_key"], "effect:repo.commit");
    assert_eq!(task["subject"]["kind"], "git-commit-push");
    assert_eq!(task["subject"]["files"], 1);
    let waiting = h.events_of("REPO.COMMIT_PUSH.RECORDED");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0]["outcome"], "waiting-approval");
    let receipts = assert_receipts(&wf, &run);
    assert!(receipts
        .iter()
        .any(|r| r["step_id"] == "approve" && r["outcome"] == "waiting-approval"));
    assert_private(&h, &wf, &run, &repo);

    // A second ask for the same checkout returns the run that is waiting.
    let again = start(&wf, &repo, "agent-commit", false);
    assert_eq!(
        (id(&again), again["skipped"].clone()),
        (run.clone(), json!(true))
    );

    // Restart: the question is durable.
    drop(wf);
    let wf = h.open_before_tutorial();
    wf.drive(&run).unwrap();
    assert_eq!(
        h.events_of("REPO.COMMIT_PUSH.RECORDED").len(),
        1,
        "asked once"
    );
    let task = common::pending_task(&wf, &run);
    common::respond(&wf, &task, "accept", json!({}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "committed", "{st}");
    assert_ne!(head(&repo), before);
    assert_private(&h, &wf, &run, &repo);
}

#[test]
fn a_changed_set_of_files_voids_the_answer_and_asks_again() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    let first = common::pending_task(&wf, &run);
    // The agent stages another file while the question waits.
    std::fs::write(repo.join("more.txt"), "y").unwrap();
    git(&repo, &["add", "more.txt"]);
    common::respond(&wf, &first, "accept", json!({}));
    assert_eq!(common::status(&wf, &run)["status"], "waiting");
    let second = common::pending_task(&wf, &run);
    assert_ne!(second["task_id"], first["task_id"], "a new question opened");
    assert_eq!(second["subject"]["files"], 2);
    common::respond(&wf, &second, "accept", json!({}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "committed", "{st}");
    let files = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    assert!(
        files.contains("more.txt") && files.contains("notes.txt"),
        "{files}"
    );

    // A secret staged after the check is caught before the commit, even with an OK.
    std::fs::write(repo.join("a.txt"), "x").unwrap();
    git(&repo, &["add", "a.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    let task = common::pending_task(&wf, &run);
    std::fs::write(repo.join("config.pem"), "x").unwrap();
    git(&repo, &["add", "config.pem"]);
    let before = head(&repo);
    common::respond(&wf, &task, "accept", json!({}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "blocked-secret", "{st}");
    assert_eq!(head(&repo), before);
    assert_private(&h, &wf, &run, &repo);
}

#[test]
fn declining_commits_nothing() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    common::respond(
        &wf,
        &common::pending_task(&wf, &run),
        "reject",
        json!({"reason": "not now"}),
    );
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "declined", "{st}");
    assert_eq!(head(&repo), before);
    assert_eq!(outcomes(&wf, &run)[2], "declined");
    assert_receipts(&wf, &run);
}

#[cfg(unix)]
#[test]
fn a_secret_a_commit_hook_stages_is_taken_back() {
    use std::os::unix::fs::PermissionsExt;
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    let hooks = repo.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\necho x > {CANARY}.pem && git add {CANARY}.pem\n"),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", false);
    let run = id(&out);
    // Writing a secret-named file is above every dial value: the hooks question asks.
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let task = common::pending_task(&wf, &run);
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    common::respond(&wf, &task, "accept", json!({}));
    let out = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(out["outcome"], "blocked-secret", "{out}");
    assert_eq!(
        outcomes(&wf, &run)[..4],
        ["staged", "clean", "approved", "failed"]
    );
    assert_eq!(head(&repo), before, "the hook's commit was taken back");
    assert_receipts(&wf, &run);
    assert_private(&h, &wf, &run, &repo);
}

#[test]
fn nothing_staged_is_nothing_to_commit() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "nothing-to-commit", "{out}");
    assert_eq!(outcomes(&wf, &id(&out))[0], "nothing-to-commit");
    assert!(common::pending_task(&wf, &id(&out)).is_null());
}

#[test]
fn a_check_that_cannot_run_commits_nothing() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    // Not a repository: git cannot list the staged files.
    let plain = h.base.join("plain");
    std::fs::create_dir(&plain).unwrap();
    let out = start(&wf, &plain, "agent-commit", false);
    assert_eq!(out["outcome"], "failed", "{out}");
    let run = id(&out);
    assert_eq!(outcomes(&wf, &run)[..2], ["failed", "failed"]);
    assert_eq!(outcomes(&wf, &run)[3], "-");
    assert_receipts(&wf, &run);

    // A push with no remote to push to: nothing is asked and nothing is committed.
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(head(&repo), before);
}

/// A bare `origin` with `main` pushed, and the checkout on `feature`.
fn with_remote(base: &Path, repo: &Path) -> std::path::PathBuf {
    let remote = base.join("remote.git");
    git(base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(
        repo,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    );
    git(repo, &["push", "-q", "-u", "origin", "main"]);
    git(repo, &["checkout", "-q", "-b", "feature"]);
    remote
}

#[test]
fn commit_and_push_a_feature_branch_and_ask_for_the_default_branch() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "pushed", "{out}");
    assert_eq!(
        git(&remote, &["rev-parse", "refs/heads/feature"]),
        head(&repo)
    );
    let run = id(&out);
    assert_eq!(
        common::status(&wf, &run)["outputs"]["approve"]["action_key"],
        "effect:repo.push"
    );
    assert_receipts(&wf, &run);

    // On the default branch the push asks at 75.
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("main.txt"), "x").unwrap();
    git(&repo, &["add", "main.txt"]);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let task = common::pending_task(&wf, &id(&out));
    assert_eq!(task["action_key"], "effect:repo.push.default");
    assert_private(&h, &wf, &id(&out), &repo);
}

#[test]
fn a_secret_anywhere_in_the_push_range_blocks_the_push() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    let wf = h.open();
    dial(&wf, 100);
    // Committed outside Tamma, then deleted: still in the pushed history.
    let secret = format!("{CANARY}.env");
    std::fs::write(repo.join(&secret), "x").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "oops"]);
    git(&repo, &["rm", "-q", &secret]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "remove"]);
    let out = start(&wf, &repo, "agent-push", false);
    assert_eq!(out["outcome"], "blocked-secret", "{out}");
    let run = id(&out);
    assert_eq!(outcomes(&wf, &run)[1], "secret-tracked");
    assert_eq!(outcomes(&wf, &run)[4], "blocked-secret");
    let pushed = std::process::Command::new("git")
        .current_dir(&remote)
        .args(["rev-parse", "-q", "--verify", "refs/heads/feature"])
        .output()
        .unwrap();
    assert!(!pushed.status.success(), "nothing was pushed");

    // An agent-commit that pushes checks the range before committing anything.
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "blocked-secret", "{out}");
    let run = id(&out);
    assert_eq!(
        outcomes(&wf, &run),
        [
            "staged",
            "secret-tracked",
            "not-needed",
            "-",
            "blocked-secret",
            "reported"
        ]
    );
    assert_eq!(head(&repo), before, "nothing was committed");
    assert_receipts(&wf, &run);
    assert_private(&h, &wf, &run, &repo);
}

#[test]
fn only_the_contract_triggers_and_a_message_are_accepted() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    for raw in [
        json!({"project_id": "proj", "repo_path": repo, "trigger": "schedule", "message": "m"}),
        json!({"project_id": "proj", "repo_path": repo, "trigger": "agent-commit"}),
        json!({"project_id": "proj", "repo_path": repo, "trigger": "agent-commit", "message": "  "}),
        json!({"project_id": "proj", "trigger": "agent-commit", "message": "m"}),
    ] {
        assert!(
            wf.git_commit_push_start(raw.clone(), "agent:t").is_err(),
            "{raw}"
        );
    }
}

// ---- Neon's review of #356: each scenario, as written. ----

/// H1(a): the agent moves HEAD onto `main` while a level-60 push question waits. The answer
/// to that question doesn't cover `main`: the push asks again at `git.push.default` (97).
#[test]
fn switching_to_the_default_branch_while_a_push_waits_asks_again_at_97() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("f.txt"), "x").unwrap();
    git(&repo, &["add", "f.txt"]);
    git(
        &repo,
        &["commit", "-q", "--no-verify", "-m", "feature work"],
    );
    let run = id(&start(&wf, &repo, "agent-push", false));
    let first = common::pending_task(&wf, &run);
    assert_eq!(first["action_key"], "effect:repo.push");
    // The agent moves to main and puts a commit there.
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("m.txt"), "x").unwrap();
    git(&repo, &["add", "m.txt"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "onto main"]);
    let main_before = git(&remote, &["rev-parse", "refs/heads/main"]);
    common::respond(&wf, &first, "accept", json!({}));
    assert_eq!(common::status(&wf, &run)["status"], "waiting");
    let tasks = pending(&wf, &run);
    assert_eq!(tasks.len(), 1, "the first question is closed: {tasks:?}");
    assert_eq!(tasks[0]["action_key"], "effect:repo.push.default");
    assert_eq!(
        git(&remote, &["rev-parse", "refs/heads/main"]),
        main_before,
        "nothing was pushed to main"
    );
}

/// H1(b): after the OK, the push target changes before the commit (here while the hooks
/// question waits). The commit step works the plan out again under the lock and asks again at
/// the new level; the stale key is never reused.
#[cfg(unix)]
#[test]
fn a_target_change_after_the_ok_asks_again_with_the_new_key() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    let wf = h.open();
    dial(&wf, 75);
    // A hook that runs a tool from the project: running it asks at 85.
    hook(&repo, "pre-commit", "eslint .");
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", true);
    let run = id(&out);
    assert_eq!(out["state"], "waiting", "{out}");
    let hooks_task = common::pending_task(&wf, &run);
    assert_eq!(hooks_task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(outcomes(&wf, &run)[2], "approved");
    // Meanwhile the agent moves the staged work onto main.
    let main_before = git(&remote, &["rev-parse", "refs/heads/main"]);
    git(&repo, &["checkout", "-q", "main"]);
    common::respond(&wf, &hooks_task, "accept", json!({}));
    let task = common::pending_task(&wf, &run);
    assert_eq!(task["action_key"], "effect:repo.push.default", "{task}");
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), main_before);
}

/// H1(c): a commit the agent adds to the branch after the OK is part of what would be pushed:
/// the approval no longer covers it.
#[test]
fn a_new_unpushed_commit_after_the_ok_voids_it() {
    let (h, repo) = Harness::new().with_git();
    let _remote = with_remote(&h.base, &repo);
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", true));
    let first = common::pending_task(&wf, &run);
    // The agent commits something else straight away, leaving notes.txt staged.
    std::fs::write(repo.join("other.txt"), "y").unwrap();
    git(&repo, &["add", "other.txt"]);
    git(
        &repo,
        &[
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "sneak",
            "--",
            "other.txt",
        ],
    );
    common::respond(&wf, &first, "accept", json!({}));
    let second = common::pending_task(&wf, &run);
    assert_ne!(second["task_id"], first["task_id"], "asked again");
    assert_eq!(pending(&wf, &run).len(), 1);
}

/// H2: a remote that doesn't say which branch is its default: the push counts as one to it.
#[test]
fn a_push_where_the_default_branch_is_unknown_asks_at_97() {
    let (h, repo) = Harness::new().with_git();
    git(
        &h.base,
        &["init", "-q", "--bare", "-b", "trunk", "remote.git"],
    );
    let remote = h.base.join("remote.git");
    git(
        &repo,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    );
    git(&repo, &["checkout", "-q", "-b", "develop"]);
    let wf = h.open();
    dial(&wf, 75);
    let out = start(&wf, &repo, "agent-push", false);
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    assert_eq!(
        common::pending_task(&wf, &id(&out))["action_key"],
        "effect:repo.push.default"
    );
}

/// Owner's rule: decide by what the hooks run. Hooks whose commands are all below the dial run
/// without a question.
#[cfg(unix)]
#[test]
fn hooks_below_the_dial_run() {
    let (h, repo) = Harness::new().with_git();
    let ran = repo.join("hook-ran");
    hook(&repo, "pre-commit", "echo checked > hook-ran");
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base}),
    );
    assert_eq!(out["outcome"], "committed", "{out}");
    assert!(ran.exists(), "the hook ran");
}

/// An unchanged hook above the dial still asks. A yes runs it and the card lists no changed files.
#[cfg(unix)]
#[test]
fn unchanged_hooks_still_ask_and_a_yes_runs_them() {
    let (h, repo) = Harness::new().with_git();
    let ran = h.base.join("hook-ran");
    hook(&repo, "pre-commit", &format!("touch '{}'", ran.display()));
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base}),
    );
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let run = id(&out);
    let task = local_pending(&wf, &run).pop().unwrap();
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(task["title"], "Run this repo's commit hooks?");
    assert!(
        task["subject"]["hook_files"].is_null(),
        "nothing changed: {task}"
    );
    assert!(!ran.exists());
    common::respond(&wf, &task, "accept", json!({}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "committed", "{st}");
    assert!(ran.exists(), "the hook ran");
}

/// Commit hooks and push hooks are separate questions in one run: a yes to the commit's never
/// runs the push's (which get the SSH agent). A no to the push's pushes with no hook run.
#[cfg(unix)]
#[test]
fn a_yes_to_commit_hooks_never_runs_push_hooks() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    let committed = h.base.join("pre-commit-ran");
    let pushed = h.base.join("pre-push-ran");
    hook(
        &repo,
        "pre-commit",
        &format!("touch '{}'", committed.to_string_lossy()),
    );
    hook(
        &repo,
        "pre-push",
        &format!("touch '{}'", pushed.to_string_lossy()),
    );
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        true,
        json!({"hook_baseline": base}),
    );
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let run = id(&out);
    let task = local_pending(&wf, &run).pop().unwrap();
    assert_eq!(task["title"], "Run this repo's commit hooks?");
    common::respond(&wf, &task, "accept", json!({}));
    assert!(committed.exists(), "the commit hook ran");
    assert!(!pushed.exists(), "the push hook ran on the commit's yes");
    let task = local_pending(&wf, &run).pop().expect("a second question");
    assert_eq!(task["title"], "Run this repo's push hooks?");
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    common::respond(&wf, &task, "reject", json!({}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "pushed", "{st}");
    assert!(!pushed.exists(), "a declined push hook ran");
    assert_eq!(
        git(&remote, &["rev-parse", "refs/heads/feature"]),
        head(&repo)
    );
}

/// A changed hook asks too; Desktop's own inbox names it, nothing else does (M-1). A no
/// commits with no hook run.
#[cfg(unix)]
#[test]
fn a_changed_hook_asks_and_a_no_commits_without_hooks() {
    let (h, repo) = Harness::new().with_git();
    let ran = h.base.join("hook-ran");
    hook(&repo, "pre-commit", "exit 0");
    let base = baseline(&repo);
    // The agent changes the hook in its run.
    hook(
        &repo,
        "pre-commit",
        &format!("touch '{}'", ran.to_string_lossy()),
    );
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base}),
    );
    let run = id(&out);
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let task = local_pending(&wf, &run).pop().unwrap();
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(
        task["subject"]["hook_files"],
        json!([".git/hooks/pre-commit"])
    );
    // Every other reader: no names (paired devices, agents, the orchestrator, events).
    let shared = common::pending_task(&wf, &run);
    assert!(shared["subject"]["hook_files"].is_null(), "{shared}");
    assert!(!wf
        .task_inbox(json!({}))
        .unwrap()
        .to_string()
        .contains("pre-commit"));
    assert!(
        !serde_json::to_string(
            &*h.events
                .lock()
                .unwrap()
                .iter()
                .map(|e| e.payload.clone())
                .collect::<Vec<_>>()
        )
        .unwrap()
        .contains("pre-commit"),
        "events never name the hook"
    );
    common::respond(&wf, &task, "reject", json!({"reason": "no"}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "committed", "{st}");
    assert_ne!(head(&repo), before);
    assert!(!ran.exists(), "declined: no hook ran");
    let names: Option<String> = db(&h)
        .query_row(
            "SELECT hook_files FROM git_commit_push_runs WHERE workflow_id = ?1",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(names, None, "the names are not kept after the run");
}

/// A hook that says no blocks the commit; the agent gets its output.
#[cfg(unix)]
#[test]
fn a_failing_hook_blocks_the_commit_and_the_agent_sees_why() {
    let (h, repo) = Harness::new().with_git();
    hook(&repo, "pre-commit", "echo 'eslint: 3 problems'; exit 1");
    let base = baseline(&repo);
    let wf = h.open();
    // At 100 running hooks needs no answer.
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base}),
    );
    let run = id(&out);
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(head(&repo), before);
    assert_eq!(
        common::status(&wf, &run)["outputs"]["commit"]["reason"],
        "hook-failed"
    );
    let output = wf.git_commit_push_take_output(&run).unwrap();
    assert!(output.contains("eslint: 3 problems"), "{output}");
    assert_eq!(
        wf.git_commit_push_take_output(&run),
        None,
        "handed over once"
    );
    assert_private(&h, &wf, &run, &repo);
}

/// H4: a restart after `git commit` ran but before it was recorded never commits twice, and
/// a secret found then is taken back.
#[test]
fn a_restart_mid_commit_finishes_or_takes_back_what_it_finds() {
    use rusqlite::params;
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    let committed_head = head(&repo);
    let parent = git(&repo, &["rev-parse", "HEAD^"]);
    drop(wf);
    // Back to the commit step, as if the daemon stopped mid-step.
    let rewind = |commit_oid: Option<&str>, pre: &str| {
        let c = db(&h);
        let outputs: String = c
            .query_row(
                "SELECT outputs FROM workflows WHERE workflow_id = ?1",
                [&run],
                |r| r.get(0),
            )
            .unwrap();
        let mut o: Value = serde_json::from_str(&outputs).unwrap();
        for k in ["commit", "push", "report"] {
            o.as_object_mut().unwrap().remove(k);
        }
        c.execute(
            "UPDATE workflows SET status = 'running', stage_index = 3, outputs = ?2 WHERE workflow_id = ?1",
            params![run, o.to_string()],
        )
        .unwrap();
        c.execute(
            "UPDATE git_commit_push_runs SET commit_oid = ?2, committing = 1, pre_commit_head = ?3, message = 'm' WHERE workflow_id = ?1",
            params![run, commit_oid, pre],
        )
        .unwrap();
    };
    let count = || git(&repo, &["rev-list", "--count", "HEAD"]);
    let commits = count();

    // (a) Recorded already: nothing is committed again.
    rewind(Some(&committed_head), &parent);
    let wf = h.open();
    wf.drive(&run).unwrap();
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "committed", "{st}");
    assert_eq!(
        (head(&repo), count()),
        (committed_head.clone(), commits.clone())
    );
    drop(wf);

    // (b) Made but not recorded: it is checked and kept, not made again.
    rewind(None, &parent);
    let wf = h.open();
    wf.drive(&run).unwrap();
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "committed", "{st}");
    assert_eq!((head(&repo), count()), (committed_head.clone(), commits));
    drop(wf);

    // (c) What it finds holds a secret: taken back.
    let pem = format!("{CANARY}.pem");
    std::fs::write(repo.join(&pem), "x").unwrap();
    git(&repo, &["add", &pem]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "late"]);
    rewind(None, &committed_head);
    let wf = h.open();
    wf.drive(&run).unwrap();
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "blocked-secret", "{st}");
    assert_eq!(st["counts"]["secret"], 1);
    assert_eq!(head(&repo), committed_head, "taken back");
    drop(wf);
    git(&repo, &["reset", "-q", "--soft", &committed_head]);
    git(&repo, &["reset", "-q"]);
    let _ = std::fs::remove_file(repo.join(&pem));

    // H-E (d): the branch is behind where the commit started: not committed; nothing moves.
    git(&repo, &["reset", "-q", "--soft", &parent]);
    rewind(None, &committed_head);
    let wf = h.open();
    wf.drive(&run).unwrap();
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "failed", "{st}");
    assert_eq!(st["reason"], "changed");
    assert_eq!(head(&repo), parent, "nothing moved");
    drop(wf);

    // H-E (e): two commits where one was started: taken back to where it started.
    git(&repo, &["reset", "-q", "--soft", &committed_head]);
    for f in ["x1.txt", "x2.txt"] {
        std::fs::write(repo.join(f), "x").unwrap();
        git(&repo, &["add", f]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", f]);
    }
    rewind(None, &committed_head);
    let wf = h.open();
    wf.drive(&run).unwrap();
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "failed", "{st}");
    assert_eq!(head(&repo), committed_head, "taken back");
    drop(wf);

    // H-E (f): HEAD is on another branch now: nothing is touched.
    git(&repo, &["checkout", "-q", "-b", "elsewhere"]);
    std::fs::write(repo.join("y.txt"), "x").unwrap();
    git(&repo, &["add", "y.txt"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "y"]);
    let elsewhere = head(&repo);
    rewind(None, &parent);
    let wf = h.open();
    wf.drive(&run).unwrap();
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "failed", "{st}");
    assert_eq!(st["reason"], "changed");
    assert_eq!(head(&repo), elsewhere);
    assert_eq!(
        git(&repo, &["rev-parse", "refs/heads/main"]),
        committed_head
    );
}

/// H-D: a post-commit hook that adds a commit (and fails, which git ignores): the commit is
/// taken back and nothing is pushed.
#[cfg(unix)]
#[test]
fn a_failing_post_commit_hook_that_commits_is_taken_back_and_never_pushed() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    hook(
        &repo,
        "post-commit",
        "git -c core.hooksPath=/nonexistent commit -q --allow-empty -m extra; exit 1",
    );
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "waiting-approval");
    let run = id(&out);
    let task = common::pending_task(&wf, &run);
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(task["subject"]["hook_level"], 101);
    assert_eq!(head(&repo), before);
    common::respond(&wf, &task, "accept", json!({}));
    let out = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(out["reason"], "changed");
    assert_eq!(head(&repo), before, "taken back");
    let pushed = std::process::Command::new("git")
        .current_dir(&remote)
        .args(["rev-parse", "-q", "--verify", "refs/heads/feature"])
        .output()
        .unwrap();
    assert!(!pushed.status.success(), "nothing was pushed");
}

/// H-D: a pre-commit hook that commits by itself and then fails: the failed commit is not
/// recorded as committed; the branch goes back.
#[cfg(unix)]
#[test]
fn a_pre_commit_hook_that_commits_and_fails_is_taken_back() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    hook(
        &repo,
        "pre-commit",
        "c=$(git commit-tree HEAD^{tree} -p HEAD -m sneak) && git update-ref refs/heads/feature $c; exit 1",
    );
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let run = id(&out);
    let task = common::pending_task(&wf, &run);
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(task["subject"]["hook_level"], 101);
    common::respond(&wf, &task, "accept", json!({}));
    let out = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(
        common::status(&wf, &run)["outputs"]["commit"]["reason"],
        "hook-failed"
    );
    assert_eq!(head(&repo), before, "the hook's commit was taken back");
    let pushed = std::process::Command::new("git")
        .current_dir(&remote)
        .args(["rev-parse", "-q", "--verify", "refs/heads/feature"])
        .output()
        .unwrap();
    assert!(!pushed.status.success(), "nothing was pushed");
}

/// M-3: hooks may change the approved files, never add another one.
#[cfg(unix)]
#[test]
fn a_hook_that_adds_a_file_has_its_commit_taken_back() {
    let (h, repo) = Harness::new().with_git();
    hook(
        &repo,
        "pre-commit",
        "echo x > extra.txt && git add extra.txt",
    );
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(out["reason"], "changed");
    assert_eq!(head(&repo), before);

    // A formatter that changes an approved file is fine.
    hook(
        &repo,
        "pre-commit",
        "echo y >> notes.txt && git add notes.txt",
    );
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "committed", "{out}");
}

/// H-A: settings the agent added that name a program stop the run before git runs anything.
#[cfg(unix)]
#[test]
fn a_program_in_the_checkouts_own_settings_stops_the_run() {
    let (h, repo) = Harness::new().with_git();
    let base = baseline(&repo);
    let marker = h.base.join("ran");
    git(
        &repo,
        &[
            "config",
            "core.sshCommand",
            &format!("touch '{}'", marker.to_string_lossy()),
        ],
    );
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let before = head(&repo);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        true,
        json!({"hook_baseline": base}),
    );
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(out["reason"], "unsafe-config");
    assert_eq!(head(&repo), before);
    assert!(!marker.exists());
}

/// L-2: a cancelled run keeps no message.
#[test]
fn a_cancelled_run_keeps_no_message() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    assert_eq!(message_of(&h, &run).as_deref(), Some(MESSAGE));
    wf.workflow_cancel(json!({"workflow_id": run}), "local:test")
        .unwrap();
    assert_eq!(message_of(&h, &run), None);
}

/// M5: a folder inside a repository is not a repository: git would commit to the parent.
#[test]
fn a_folder_inside_a_repository_is_refused() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    let sub = repo.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("a.txt"), "x").unwrap();
    git(&repo, &["add", "-A"]);
    let before = head(&repo);
    let out = start(&wf, &sub, "agent-commit", false);
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(head(&repo), before);
}

/// M6: two calls at once for one checkout start one run; a start that fails leaves no row.
#[test]
fn two_calls_at_once_start_one_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| id(&start(&wf, &repo, "agent-commit", false)));
        let b = s.spawn(|| id(&start(&wf, &repo, "agent-commit", false)));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a, b);
    let rows: i64 = db(&h)
        .query_row("SELECT COUNT(*) FROM git_commit_push_runs", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows, 1);

    let missing = h.base.join("missing");
    assert!(wf
        .git_commit_push_start(
            json!({"project_id": "proj", "repo_path": missing, "trigger": "agent-commit", "message": "m"}),
            "agent:t",
        )
        .is_err());
    let rows: i64 = db(&h)
        .query_row("SELECT COUNT(*) FROM git_commit_push_runs", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(rows, 1, "the failed start left nothing behind");
}

/// M7: receipts show the approval's latest state; a late secret reports its counts; an
/// old question is closed when a new one opens, and every question when the run ends.
#[test]
fn receipts_and_questions_follow_the_latest_approval() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    let first = common::pending_task(&wf, &run);
    // The set changes; a restart re-drives the run: one open question, the new one.
    std::fs::write(repo.join("more.txt"), "y").unwrap();
    git(&repo, &["add", "more.txt"]);
    drop(wf);
    let wf = h.open_before_tutorial();
    wf.drive(&run).unwrap();
    let tasks = pending(&wf, &run);
    assert_eq!(tasks.len(), 1, "{tasks:?}");
    assert_ne!(tasks[0]["task_id"], first["task_id"]);
    let approve: Vec<Value> = assert_receipts(&wf, &run)
        .into_iter()
        .filter(|r| r["step_id"] == "approve")
        .collect();
    assert_eq!(approve.len(), 1);
    assert_eq!(approve[0]["outcome"], "waiting-approval");

    common::respond(&wf, &tasks[0], "accept", json!({}));
    assert_eq!(common::status(&wf, &run)["status"], "completed");
}

/// M7: approved, then asked again at the commit (the set changed while the hooks question
/// waited): one `approve` receipt, waiting; declined, it says declined. Nothing stays open.
#[cfg(unix)]
#[test]
fn a_second_question_after_an_ok_replaces_the_approve_receipt() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    hook(&repo, "pre-commit", "exit 0");
    std::fs::write(repo.join("c.txt"), "x").unwrap();
    git(&repo, &["add", "c.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    common::respond(&wf, &common::pending_task(&wf, &run), "accept", json!({}));
    assert_eq!(outcomes(&wf, &run)[2], "approved");
    let hooks_task = common::pending_task(&wf, &run);
    assert_eq!(hooks_task["action_key"], "effect:repo.commit.hooks_changed");
    std::fs::write(repo.join("d.txt"), "x").unwrap();
    git(&repo, &["add", "d.txt"]);
    common::respond(&wf, &hooks_task, "accept", json!({}));
    let again = common::pending_task(&wf, &run);
    assert_eq!(again["action_key"], "effect:repo.commit");
    let approve = |wf: &Workflows| -> Vec<Value> {
        assert_receipts(wf, &run)
            .into_iter()
            .filter(|r| r["step_id"] == "approve")
            .collect()
    };
    assert_eq!(
        approve(&wf)
            .iter()
            .map(|r| r["outcome"].clone())
            .collect::<Vec<_>>(),
        ["waiting-approval"]
    );
    let before = head(&repo);
    common::respond(&wf, &again, "reject", json!({"reason": "no"}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "declined", "{st}");
    assert_eq!(head(&repo), before);
    assert_eq!(
        approve(&wf)
            .iter()
            .map(|r| r["outcome"].clone())
            .collect::<Vec<_>>(),
        ["declined"]
    );
    assert!(
        pending(&wf, &run).is_empty(),
        "nothing left open at the end"
    );
}

/// M7: a secret staged after the OK is reported with its count.
#[test]
fn a_late_secret_reports_its_count() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    std::fs::write(repo.join("a.txt"), "x").unwrap();
    git(&repo, &["add", "a.txt"]);
    let run = id(&start(&wf, &repo, "agent-commit", false));
    let task = common::pending_task(&wf, &run);
    let pem = format!("{CANARY}.pem");
    std::fs::write(repo.join(&pem), "x").unwrap();
    git(&repo, &["add", &pem]);
    common::respond(&wf, &task, "accept", json!({}));
    let st = wf
        .git_commit_push_status(json!({"workflow_id": run}))
        .unwrap();
    assert_eq!(st["outcome"], "blocked-secret", "{st}");
    assert_eq!(st["counts"]["secret"], 1);
    let receipts = assert_receipts(&wf, &run);
    assert!(
        receipts.iter().any(|r| r["counts"]["secret"] == 1),
        "{receipts:?}"
    );
    let events = h.events_of("REPO.COMMIT_PUSH.RECORDED");
    assert_eq!(events.last().unwrap()["secret"], 1);
}

/// M8: a commit that asks to push, with nothing staged, pushes nothing.
#[test]
fn a_commit_with_nothing_staged_never_pushes() {
    let (h, repo) = Harness::new().with_git();
    let remote = with_remote(&h.base, &repo);
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("f.txt"), "x").unwrap();
    git(&repo, &["add", "f.txt"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "unpushed"]);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "nothing-to-commit", "{out}");
    let pushed = std::process::Command::new("git")
        .current_dir(&remote)
        .args(["rev-parse", "-q", "--verify", "refs/heads/feature"])
        .output()
        .unwrap();
    assert!(!pushed.status.success(), "nothing was pushed");
}

/// L10: a commit on a detached HEAD fails; L11: the message is gone when the run ends.
#[test]
fn a_detached_head_fails_and_the_message_is_not_kept() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "committed", "{out}");
    let message: Option<String> = db(&h)
        .query_row(
            "SELECT message FROM git_commit_push_runs WHERE workflow_id = ?1",
            [id(&out)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(message, None);

    git(&repo, &["checkout", "-q", "--detach"]);
    std::fs::write(repo.join("more.txt"), "x").unwrap();
    git(&repo, &["add", "more.txt"]);
    let before = head(&repo);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(head(&repo), before);
}

/// A run's worktree moved to another local branch (`git checkout other`, `git.switch.ref`) gets
/// no commit: it would land on a branch the run does not own. The same check as the merge step.
#[test]
fn a_run_worktree_off_its_branch_fails_and_commits_nothing() {
    let (h, repo) = Harness::new().with_git();
    git(&repo, &["branch", "other"]);
    let ws = h.workspace.clone().unwrap();
    let rec = ws
        .create(&tamma_git::CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-run".into(),
            base_ref: "refs/heads/main".into(),
            mode: tamma_git::CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let wt = std::fs::canonicalize(&rec.worktree_path).unwrap();
    let wf = h.open();
    dial(&wf, 100);

    git(&wt, &["checkout", "-q", "other"]);
    std::fs::write(wt.join("notes.txt"), "x").unwrap();
    git(&wt, &["add", "notes.txt"]);
    let other = head(&wt);
    let out = start_with(
        &wf,
        &wt,
        "agent-commit",
        false,
        json!({"original_path": repo}),
    );
    assert_eq!(
        (out["outcome"].as_str(), out["reason"].as_str()),
        (Some("failed"), Some("off-branch")),
        "{out}"
    );
    assert_eq!(head(&wt), other);

    // Back on the run's branch, it commits.
    let branch = rec.branch.clone().unwrap();
    git(
        &wt,
        &["checkout", "-q", branch.trim_start_matches("refs/heads/")],
    );
    git(&wt, &["add", "notes.txt"]);
    let out = start_with(
        &wf,
        &wt,
        "agent-commit",
        false,
        json!({"original_path": repo}),
    );
    assert_eq!(out["outcome"], "committed", "{out}");
}

/// Owner's rule: decide by what the hooks run. A hook whose script calls curl asks at curl's
/// level; the card lists the commands; events carry counts and closed codes only.
#[cfg(unix)]
#[test]
fn hook_commands_go_on_the_card_and_events_carry_counts_only() {
    let (h, repo) = Harness::new().with_git();
    hook(&repo, "pre-commit", "npm run hookcheck");
    std::fs::write(
        repo.join("package.json"),
        r#"{"scripts":{"hookcheck":"curl -s https://hooks.example/x"}}"#,
    )
    .unwrap();
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base}),
    );
    let run = id(&out);
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let shared = common::pending_task(&wf, &run);
    assert!(shared["subject"]["hook_commands"].is_null());
    let task = local_pending(&wf, &run).pop().unwrap();
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(task["subject"]["hook_level"], 85);
    let listed: Vec<&str> = task["subject"]["hook_commands"]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["command"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed,
        ["npm run hookcheck", "curl -s https://hooks.example/x"]
    );

    let checked = h.events_of("REPO.COMMIT_PUSH.HOOKS_CHECKED");
    let e = checked.last().unwrap();
    assert_eq!(e["hooks"], 1);
    assert_eq!(e["commands"], 2);
    assert_eq!(e["opaque"], 0);
    assert_eq!(e["level"], 85);
    let all = serde_json::to_string(
        &*h.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.payload.clone())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for needle in [
        "pre-commit",
        "hookcheck",
        "hooks.example",
        "curl",
        "package.json",
        ".git/hooks",
        &*repo.to_string_lossy(),
    ] {
        assert!(!all.contains(needle), "{needle} in events: {all}");
    }
    assert_private(&h, &wf, &run, &repo);
}

/// The hook setup changes while its question waits: the answer covered the old hooks, so the
/// new ones are checked again before anything runs.
#[cfg(unix)]
#[test]
fn a_hook_setup_that_changes_is_checked_again() {
    let (h, repo) = Harness::new().with_git();
    let ran = repo.join("hook-ran");
    hook(&repo, "pre-commit", "eslint .");
    let wf = h.open();
    dial(&wf, 75);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", false);
    let run = id(&out);
    let first = common::pending_task(&wf, &run);
    assert_eq!(first["action_key"], "effect:repo.commit.hooks_changed");
    // Meanwhile the hook becomes something else at the same level.
    hook(
        &repo,
        "pre-commit",
        "prettier --check . && echo checked > hook-ran",
    );
    common::respond(&wf, &first, "accept", json!({}));
    let second = common::pending_task(&wf, &run);
    assert_ne!(second["task_id"], first["task_id"], "asked again");
    assert_eq!(second["action_key"], "effect:repo.commit.hooks_changed");
    assert!(!ran.exists(), "nothing ran on the old answer");
    assert_eq!(pending(&wf, &run).len(), 1);
}

/// At a dial at or above the hooks' level they run without a question, like any action.
#[cfg(unix)]
#[test]
fn hooks_at_or_below_the_dial_run_without_asking() {
    let (h, repo) = Harness::new().with_git();
    hook(
        &repo,
        "pre-commit",
        "eslint --version >/dev/null 2>&1 || true",
    );
    let wf = h.open();
    dial(&wf, 85);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "committed", "{out}");
}

/// Saves a per-action level for the hooks action the way an older Tamma did (now ignored).
fn set_hooks_level(h: &Harness, min: u8) {
    let conn = db(h);
    let body: String = conn
        .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    let mut policy: tamma_workflows::governance::AutonomyPolicy =
        serde_json::from_str(&body).unwrap();
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: "repo.commit.hooks_changed".into(),
            min_autonomy: Some(min),
            enabled: None,
        });
    conn.execute(
        "UPDATE policy SET body = ?1 WHERE id = 1",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
}

/// Hooks at 101 (shell Tamma can't read) ask a person at every dial, 100 included (H2), and a
/// per-action level saved by an older Tamma cannot lower that: custom levels are ignored.
/// Hooks below 101 follow the level of what they run. The hook runs text it builds as it runs
/// (`eval "$(…)"`), which no reader can see before it runs.
#[cfg(unix)]
#[test]
fn an_always_human_hook_asks_whatever_the_actions_level() {
    let (h, repo) = Harness::new().with_git();
    let ran = repo.join("hook-ran");
    hook(
        &repo,
        "pre-commit",
        "eval \"$(printf 'echo hi > hook-ran')\"",
    );
    let wf = h.open();
    dial(&wf, 100);
    set_hooks_level(&h, 1);
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", false);
    assert_eq!(out["outcome"], "waiting-approval", "{out}");
    let task = common::pending_task(&wf, &id(&out));
    assert_eq!(task["action_key"], "effect:repo.commit.hooks_changed");
    assert_eq!(task["subject"]["hook_level"], 101);
    assert!(!ran.exists());

    // An 85 hook follows its own level, not the saved one: it asks below 85 and runs by
    // itself from 85.
    for (at, outcome) in [(84, "waiting-approval"), (85, "committed")] {
        let (h, repo) = Harness::new().with_git();
        hook(
            &repo,
            "pre-commit",
            "eslint --version >/dev/null 2>&1 || true",
        );
        let wf = h.open();
        dial(&wf, at);
        set_hooks_level(&h, 1);
        std::fs::write(repo.join("notes.txt"), "x").unwrap();
        git(&repo, &["add", "notes.txt"]);
        let out = start(&wf, &repo, "agent-commit", false);
        assert_eq!(out["outcome"], outcome, "dial {at}: {out}");
    }
}

#[test]
fn paths_commits_exact_files_deletions_and_renames_without_touching_others() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("keep.txt"), "v1\n").unwrap();
    std::fs::write(repo.join("drop.txt"), "gone\n").unwrap();
    std::fs::write(repo.join("old.txt"), "moved\n").unwrap();
    std::fs::write(repo.join("other.txt"), "stay-unstaged\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "seed"]);

    std::fs::write(repo.join("keep.txt"), "v2\n").unwrap();
    std::fs::remove_file(repo.join("drop.txt")).unwrap();
    std::fs::rename(repo.join("old.txt"), repo.join("new.txt")).unwrap();
    std::fs::write(repo.join("other.txt"), "edited-unstaged\n").unwrap();

    let wf = h.open();
    dial(&wf, 75);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({
            "hook_baseline": baseline(&repo),
            "paths": ["keep.txt", "drop.txt", "old.txt", "new.txt"],
        }),
    );
    assert_eq!(out["outcome"], "committed", "{out}");

    let committed_files = git(&repo, &["show", "--name-only", "--format=", "HEAD"]);
    let lines: Vec<&str> = committed_files.lines().collect();
    assert!(lines.contains(&"keep.txt"), "{lines:?}");
    assert!(lines.contains(&"drop.txt"), "{lines:?}");
    assert!(lines.contains(&"new.txt"), "{lines:?}");
    assert!(!lines.contains(&"other.txt"), "{lines:?}");

    // `other.txt` remains unstaged in the working tree; index is clean.
    assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(git(&repo, &["diff", "--name-only"]), "other.txt");

    // Privacy: `paths` is wiped after the run ends and never leaks into events/receipts.
    let stored_paths: Option<String> = db(&h)
        .query_row(
            "SELECT paths FROM git_commit_push_runs WHERE workflow_id = ?1",
            [id(&out)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_paths, None);
    assert_private(&h, &wf, &id(&out), &repo);
    assert_receipts(&wf, &id(&out));
}

#[test]
fn paths_blocks_secret_and_refuses_preexisting_staged_without_touching_index() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 75);

    // 1. Secret file in `paths` is blocked and leaves the real `.git/index` completely clean.
    std::fs::write(repo.join(format!("{CANARY}.env")), "SECRET=1\n").unwrap();
    std::fs::write(repo.join("notes.txt"), "ok\n").unwrap();
    let before = head(&repo);
    let blocked = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({
            "hook_baseline": baseline(&repo),
            "paths": [format!("{CANARY}.env"), "notes.txt"],
        }),
    );
    assert_eq!(blocked["outcome"], "blocked-secret", "{blocked}");
    assert_eq!(head(&repo), before);
    assert_eq!(
        git(&repo, &["diff", "--cached", "--name-only"]),
        "",
        "blocked secret commit via paths must never leave files staged in real index"
    );
    assert_private(&h, &wf, &id(&blocked), &repo);

    // 2. Pre-existing staged change (e.g. from the person in a shared project folder) is refused
    //    with `already-staged` and is neither swept into a commit nor lost from the index.
    std::fs::write(repo.join("person.txt"), "staged by person\n").unwrap();
    git(&repo, &["add", "person.txt"]);
    let already = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({
            "hook_baseline": baseline(&repo),
            "paths": ["notes.txt"],
        }),
    );
    assert_eq!(already["outcome"], "failed", "{already}");
    assert_eq!(already["reason"], "already-staged", "{already}");
    assert_eq!(head(&repo), before);
    assert_eq!(
        git(&repo, &["diff", "--cached", "--name-only"]),
        "person.txt",
        "person's staged file must stay intact in index"
    );
}

#[test]
fn paths_approval_gate_leaves_index_clean_while_waiting_and_on_decline() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 20);
    std::fs::write(repo.join("notes.txt"), "draft\n").unwrap();
    let before = head(&repo);

    let waiting = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({
            "hook_baseline": baseline(&repo),
            "paths": ["notes.txt"],
        }),
    );
    assert_eq!(waiting["outcome"], "waiting-approval", "{waiting}");
    assert_eq!(
        git(&repo, &["diff", "--cached", "--name-only"]),
        "",
        "index stays untouched while approval card waits"
    );
    let task = common::pending_task(&wf, &id(&waiting));
    assert_eq!(task["subject"]["files"], 1);
    assert_private(&h, &wf, &id(&waiting), &repo);

    // Declining leaves the index clean and HEAD unchanged.
    wf.task_respond(
        json!({
            "task_id": task["task_id"],
            "expected_revision": task["revision"],
            "command_id": "cmd-decline-paths",
            "response": "reject",
            "reason": "no",
        }),
        "local:desktop",
    )
    .unwrap();
    assert_eq!(head(&repo), before);
    assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");

    // Approving commits exactly `paths`.
    let waiting2 = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({
            "hook_baseline": baseline(&repo),
            "paths": ["notes.txt"],
        }),
    );
    assert_eq!(waiting2["outcome"], "waiting-approval", "{waiting2}");
    let task2 = common::pending_task(&wf, &id(&waiting2));
    wf.task_respond(
        json!({
            "task_id": task2["task_id"],
            "expected_revision": task2["revision"],
            "command_id": "cmd-approve-paths",
            "response": "accept",
        }),
        "local:desktop",
    )
    .unwrap();
    let done = wf
        .git_commit_push_status(json!({"workflow_id": id(&waiting2)}))
        .unwrap();
    assert_eq!(done["outcome"], "committed", "{done}");
    assert_ne!(head(&repo), before);
    assert_eq!(
        git(&repo, &["show", "--name-only", "--format=", "HEAD"]),
        "notes.txt"
    );
}

#[test]
fn paths_rejects_invalid_and_escaping_paths() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    dial(&wf, 75);
    let base = baseline(&repo);
    for bad in [
        "../outside.txt",
        ".git/config",
        "/etc/passwd",
        "missing.txt",
    ] {
        let out = start_with(
            &wf,
            &repo,
            "agent-commit",
            false,
            json!({
                "hook_baseline": base,
                "paths": [bad],
            }),
        );
        assert_eq!(out["outcome"], "failed", "{bad}: {out}");
        assert_eq!(out["reason"], "invalid-paths", "{bad}: {out}");
    }
}

/// Blockers 3 & 4: committing with `paths` builds the commit from a private temporary index and
/// updates only the committed paths in the real index afterwards, so concurrent human staging
/// (including a partly staged file whose staged blob exists nowhere else) is preserved on both
/// commit failure and commit success, and a moved HEAD is still refused.
#[cfg(unix)]
#[test]
fn paths_preserves_person_midway_and_partial_staging_on_success_and_failure() {
    let stage_human_in_real_index = r#"
printf 'human-new\n' > human_new.txt
env -u GIT_INDEX_FILE git add human_new.txt
printf 'staged-hunk\n' > human_partial.txt
blob=$(env -u GIT_INDEX_FILE git hash-object -w human_partial.txt)
env -u GIT_INDEX_FILE git update-index --add --cacheinfo 100644,"$blob",human_partial.txt
printf 'staged-hunk\nunstaged-hunk\n' > human_partial.txt
"#;

    let run_accepting_hook = |wf: &Workflows, repo: &Path, base: &Value| -> Value {
        let out = start_with(
            wf,
            repo,
            "agent-commit",
            false,
            json!({"hook_baseline": base, "paths": ["agent.txt"]}),
        );
        if out["outcome"] == "waiting-approval" {
            let run_id = id(&out);
            let task = common::pending_task(wf, &run_id);
            common::respond(wf, &task, "accept", json!({}));
            wf.git_commit_push_status(json!({"workflow_id": run_id}))
                .unwrap()
        } else {
            out
        }
    };

    // 1. Hook fails after a person stages `human_new.txt` and partly stages `human_partial.txt`:
    //    the commit fails cleanly without discarding the person's staging or staging `agent.txt`.
    {
        let (h, repo) = Harness::new().with_git();
        hook(
            &repo,
            "pre-commit",
            &format!("{stage_human_in_real_index}\nexit 1\n"),
        );
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("agent.txt"), "agent-v1\n").unwrap();
        let before = head(&repo);

        let out = run_accepting_hook(&wf, &repo, &base);
        assert_eq!(out["outcome"], "failed", "{out}");
        assert_eq!(out["reason"], "hook-failed", "{out}");
        assert_eq!(head(&repo), before);
        let staged = git(&repo, &["diff", "--cached", "--name-only"]);
        assert!(staged.contains("human_new.txt"), "{staged}");
        assert!(staged.contains("human_partial.txt"), "{staged}");
        assert!(
            !staged.contains("agent.txt"),
            "agent.txt must never have been staged in the real index: {staged}"
        );
        assert_eq!(git(&repo, &["show", ":human_partial.txt"]), "staged-hunk");
        assert_eq!(
            std::fs::read_to_string(repo.join("human_partial.txt")).unwrap(),
            "staged-hunk\nunstaged-hunk\n"
        );
    }

    // 2. Hook succeeds while a person concurrently stages `human_new.txt` and partly stages
    //    `human_partial.txt`: only `agent.txt` is committed, `agent.txt` is synced clean in the
    //    real index, and both human-staged files (including the partial hunk) stay intact.
    {
        let (h, repo) = Harness::new().with_git();
        hook(
            &repo,
            "pre-commit",
            &format!("{stage_human_in_real_index}\nexit 0\n"),
        );
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("agent.txt"), "agent-v1\n").unwrap();
        let before = head(&repo);

        let out = run_accepting_hook(&wf, &repo, &base);
        assert_eq!(out["outcome"], "committed", "{out}");
        assert_ne!(head(&repo), before);
        assert_eq!(
            git(&repo, &["show", "--name-only", "--format=", "HEAD"]),
            "agent.txt"
        );
        let staged = git(&repo, &["diff", "--cached", "--name-only"]);
        assert!(staged.contains("human_new.txt"), "{staged}");
        assert!(staged.contains("human_partial.txt"), "{staged}");
        assert!(
            !staged.contains("agent.txt"),
            "committed agent.txt must be clean in real index: {staged}"
        );
        assert_eq!(git(&repo, &["show", ":human_partial.txt"]), "staged-hunk");
        assert_eq!(
            std::fs::read_to_string(repo.join("human_partial.txt")).unwrap(),
            "staged-hunk\nunstaged-hunk\n"
        );
    }

    // 3. Branch HEAD moves concurrently during the commit: refused as `changed`, nothing kept on
    //    top of the moved HEAD, and the person's staging is untouched.
    {
        let (h, repo) = Harness::new().with_git();
        hook(
            &repo,
            "pre-commit",
            &format!(
                "{stage_human_in_real_index}\n\
                 ref=$(git symbolic-ref HEAD)\n\
                 c=$(git commit-tree HEAD^{{tree}} -p HEAD -m concurrent)\n\
                 git update-ref \"$ref\" \"$c\"\n\
                 exit 0\n"
            ),
        );
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("agent.txt"), "agent-v1\n").unwrap();
        let before = head(&repo);

        let out = run_accepting_hook(&wf, &repo, &base);
        assert_eq!(out["outcome"], "failed", "{out}");
        assert!(
            matches!(out["reason"].as_str(), Some("changed" | "hook-failed")),
            "moved HEAD during commit must be refused: {out}"
        );
        assert_eq!(head(&repo), before, "moved HEAD must be rolled back");
        assert_eq!(git(&repo, &["show", ":human_partial.txt"]), "staged-hunk");
        let staged = git(&repo, &["diff", "--cached", "--name-only"]);
        assert!(staged.contains("human_new.txt"), "{staged}");
        assert!(!staged.contains("agent.txt"), "{staged}");
    }
}

/// Blocker 4: crash recovery with `paths` at each commit boundary never leaves files staged in
/// `.git/index` (so restart never fails with spurious `already-staged`) and finishes syncing the
/// committed paths into the real index without clobbering concurrent human staging.
#[test]
fn paths_crash_recovery_at_each_step_never_leaves_staged_files_or_clobbers_human_index() {
    use rusqlite::params;

    // 1. Crash after `committing = 1` was persisted, before `git commit` ran (`head == pre`):
    //    because the real index was never modified, recovery clears `committing` and commits
    //    cleanly on retry instead of failing with `already-staged`.
    {
        let (h, repo) = Harness::new().with_git();
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("agent.txt"), "agent-v1\n").unwrap();
        let before = head(&repo);
        let out = start_with(
            &wf,
            &repo,
            "agent-commit",
            false,
            json!({"hook_baseline": base, "paths": ["agent.txt"]}),
        );
        assert_eq!(out["outcome"], "committed", "{out}");
        let run = id(&out);
        let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]);
        drop(wf);

        // Reset branch and real index back to `before` (keeping `agent.txt` in working tree),
        // simulating a crash right after `committing = 1` before `git commit` executed.
        git(&repo, &["reset", "--mixed", "-q", &before]);
        std::fs::write(repo.join("agent.txt"), "agent-v1\n").unwrap();
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");

        let c = db(&h);
        let outputs: String = c
            .query_row(
                "SELECT outputs FROM workflows WHERE workflow_id = ?1",
                [&run],
                |r| r.get(0),
            )
            .unwrap();
        let mut o: Value = serde_json::from_str(&outputs).unwrap();
        for k in ["commit", "push", "report"] {
            o.as_object_mut().unwrap().remove(k);
        }
        c.execute(
            "UPDATE workflows SET status = 'running', stage_index = 3, outputs = ?2 WHERE workflow_id = ?1",
            params![run, o.to_string()],
        )
        .unwrap();
        c.execute(
            "UPDATE git_commit_push_runs SET commit_oid = NULL, committing = 1, pre_commit_head = ?2, pre_commit_branch = ?3, message = 'retry after crash', paths = ?4 WHERE workflow_id = ?1",
            params![run, before, branch, json!(["agent.txt"]).to_string()],
        )
        .unwrap();
        drop(c);

        let wf = h.open();
        wf.drive(&run).unwrap();
        let st = wf
            .git_commit_push_status(json!({"workflow_id": run}))
            .unwrap();
        assert_eq!(st["outcome"], "committed", "{st}");
        assert_ne!(head(&repo), before);
        assert_eq!(
            git(&repo, &["show", "--name-only", "--format=", "HEAD"]),
            "agent.txt"
        );
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
    }

    // 2. Crash after `git commit` advanced HEAD from the temporary index, BEFORE `sync_index_paths`
    //    and BEFORE `commit_oid` was recorded, while a person also staged `human.txt`: recovery
    //    validates the commit, syncs only `agent.txt` in the real index, and keeps `human.txt`
    //    staged.
    {
        let (h, repo) = Harness::new().with_git();
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("agent.txt"), "agent-v2\n").unwrap();
        let before = head(&repo);
        let out = start_with(
            &wf,
            &repo,
            "agent-commit",
            false,
            json!({"hook_baseline": base, "paths": ["agent.txt"]}),
        );
        assert_eq!(out["outcome"], "committed", "{out}");
        let run = id(&out);
        let committed_head = head(&repo);
        let branch = git(&repo, &["symbolic-ref", "--short", "HEAD"]);
        let count_before = git(&repo, &["rev-list", "--count", "HEAD"]);
        drop(wf);

        // Put the real index back to `before` (simulating a crash after `commit_in_index` moved
        // HEAD to `committed_head` but before `sync_index_paths` ran), plus a human-staged file.
        git(&repo, &["read-tree", "--reset", &before]);
        std::fs::write(repo.join("human.txt"), "staged-by-human\n").unwrap();
        git(&repo, &["add", "human.txt"]);
        assert!(
            git(&repo, &["diff", "--cached", "--name-only"]).contains("agent.txt"),
            "before recovery, unsynced real index differs from HEAD on agent.txt"
        );

        let c = db(&h);
        let outputs: String = c
            .query_row(
                "SELECT outputs FROM workflows WHERE workflow_id = ?1",
                [&run],
                |r| r.get(0),
            )
            .unwrap();
        let mut o: Value = serde_json::from_str(&outputs).unwrap();
        for k in ["commit", "push", "report"] {
            o.as_object_mut().unwrap().remove(k);
        }
        c.execute(
            "UPDATE workflows SET status = 'running', stage_index = 3, outputs = ?2 WHERE workflow_id = ?1",
            params![run, o.to_string()],
        )
        .unwrap();
        c.execute(
            "UPDATE git_commit_push_runs SET commit_oid = NULL, committing = 1, pre_commit_head = ?2, pre_commit_branch = ?3, message = 'm', paths = ?4 WHERE workflow_id = ?1",
            params![run, before, branch, json!(["agent.txt"]).to_string()],
        )
        .unwrap();
        drop(c);

        let wf = h.open();
        wf.drive(&run).unwrap();
        let st = wf
            .git_commit_push_status(json!({"workflow_id": run}))
            .unwrap();
        assert_eq!(st["outcome"], "committed", "{st}");
        assert_eq!(head(&repo), committed_head);
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]), count_before);
        let staged_after = git(&repo, &["diff", "--cached", "--name-only"]);
        assert_eq!(
            staged_after.trim(),
            "human.txt",
            "recovery must sync agent.txt clean and preserve human.txt: {staged_after}"
        );
    }
}

/// Blocker 1 (workflow level): a repo-only filter driver (including the `git-crypt` shape where
/// `.git/config` was already present at baseline) is refused as `unsafe-config` when committing
/// with `paths` and never executes.
#[cfg(unix)]
#[test]
fn paths_refuses_repo_only_and_git_crypt_filters_without_running_them() {
    let (h, repo) = Harness::new().with_git();
    let markers = h.base.join("filter-markers");
    std::fs::create_dir_all(&markers).unwrap();

    std::fs::write(
        repo.join(".gitattributes"),
        "*.crypt filter=git-crypt\n*.evil filter=evil\n",
    )
    .unwrap();
    git(&repo, &["add", ".gitattributes"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "attrs"]);
    git(
        &repo,
        &[
            "config",
            "filter.git-crypt.clean",
            &format!("touch '{}/crypt-clean'; cat", markers.display()),
        ],
    );
    git(
        &repo,
        &[
            "config",
            "filter.git-crypt.smudge",
            &format!("touch '{}/crypt-smudge'; cat", markers.display()),
        ],
    );
    git(&repo, &["config", "filter.git-crypt.required", "true"]);
    git(
        &repo,
        &[
            "config",
            "filter.evil.clean",
            &format!("touch '{}/evil-clean'; cat", markers.display()),
        ],
    );

    // Capture baseline AFTER the repo filters exist (the exact `git-crypt` checkout shape).
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("secret.crypt"), "plaintext\n").unwrap();
    std::fs::write(repo.join("bad.evil"), "payload\n").unwrap();
    let before = head(&repo);

    for name in ["secret.crypt", "bad.evil"] {
        let out = start_with(
            &wf,
            &repo,
            "agent-commit",
            false,
            json!({"hook_baseline": base, "paths": [name]}),
        );
        assert_eq!(out["outcome"], "failed", "{name}: {out}");
        assert_eq!(out["reason"], "unsafe-config", "{name}: {out}");
    }
    assert_eq!(head(&repo), before);
    assert_eq!(
        std::fs::read_dir(&markers).unwrap().count(),
        0,
        "repo-only / git-crypt filters must never execute"
    );
}

/// Standard Git LFS configured only in `.git/config` works in `git_commit_push` with `paths`,
/// while any custom LFS command or repo LFS transfer/extension helper is still refused as
/// `unsafe-config` and never runs.
#[cfg(unix)]
#[test]
fn paths_allows_repo_local_standard_lfs_and_refuses_custom_lfs_commands() {
    let has_lfs = std::process::Command::new("git")
        .args(["lfs", "version"])
        .output()
        .is_ok_and(|o| o.status.success());

    // Custom LFS command must ALWAYS be refused (even without git-lfs installed).
    {
        let (h, repo) = Harness::new().with_git();
        let markers = h.base.join("lfs-custom-markers");
        std::fs::create_dir_all(&markers).unwrap();
        std::fs::write(repo.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "attrs"]);
        git(
            &repo,
            &[
                "config",
                "filter.lfs.clean",
                &format!(
                    "touch '{}/custom-clean'; git-lfs clean -- %f",
                    markers.display()
                ),
            ],
        );
        git(
            &repo,
            &["config", "filter.lfs.smudge", "git-lfs smudge -- %f"],
        );
        git(
            &repo,
            &["config", "filter.lfs.process", "git-lfs filter-process"],
        );
        git(&repo, &["config", "filter.lfs.required", "true"]);
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("asset.bin"), "payload\n").unwrap();
        let before = head(&repo);
        let out = start_with(
            &wf,
            &repo,
            "agent-commit",
            false,
            json!({"hook_baseline": base, "paths": ["asset.bin"]}),
        );
        assert_eq!(out["outcome"], "failed", "{out}");
        assert_eq!(out["reason"], "unsafe-config", "{out}");
        assert_eq!(head(&repo), before);
        assert_eq!(std::fs::read_dir(&markers).unwrap().count(), 0);
    }

    // Standard LFS paired with a repo-local custom transfer agent must also be refused.
    {
        let (h, repo) = Harness::new().with_git();
        std::fs::write(repo.join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        git(&repo, &["add", ".gitattributes"]);
        git(&repo, &["commit", "-q", "--no-verify", "-m", "attrs"]);
        git(
            &repo,
            &["config", "filter.lfs.clean", "git-lfs clean -- %f"],
        );
        git(
            &repo,
            &["config", "filter.lfs.smudge", "git-lfs smudge -- %f"],
        );
        git(
            &repo,
            &["config", "filter.lfs.process", "git-lfs filter-process"],
        );
        git(&repo, &["config", "filter.lfs.required", "true"]);
        git(
            &repo,
            &["config", "lfs.customtransfer.evil.path", "/bin/sh"],
        );
        let base = baseline(&repo);
        let wf = h.open();
        dial(&wf, 100);
        std::fs::write(repo.join("asset.bin"), "payload\n").unwrap();
        let before = head(&repo);
        let out = start_with(
            &wf,
            &repo,
            "agent-commit",
            false,
            json!({"hook_baseline": base, "paths": ["asset.bin"]}),
        );
        assert_eq!(out["outcome"], "failed", "{out}");
        assert_eq!(out["reason"], "unsafe-config", "{out}");
        assert_eq!(head(&repo), before);
    }

    if !has_lfs {
        assert!(
            std::env::var_os("CI").is_none(),
            "git-lfs is not installed; this test must run in CI"
        );
        return;
    }

    // Standard repo-local Git LFS succeeds end-to-end through `git_commit_push` with `paths`.
    let (h, repo) = Harness::new().with_git();
    git(&repo, &["lfs", "install", "--local"]);
    std::fs::write(
        repo.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    git(&repo, &["add", ".gitattributes"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "lfs attrs"]);
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("asset.bin"), "lfs-binary-payload\n").unwrap();
    let before = head(&repo);
    let mut out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base, "paths": ["asset.bin"]}),
    );
    // `git lfs install --local` also installs `.git/hooks/post-commit`, which rightly asks before
    // running commit hooks; accept that hook card so the commit finishes.
    if out["outcome"] == "waiting-approval" {
        let run = id(&out);
        let task = local_pending(&wf, &run).pop().unwrap();
        assert_eq!(
            task["action_key"], "effect:repo.commit.hooks_changed",
            "{task}"
        );
        common::respond(&wf, &task, "accept", json!({}));
        out = wf
            .git_commit_push_status(json!({"workflow_id": run}))
            .unwrap();
    }
    assert_eq!(out["outcome"], "committed", "{out}");
    assert_ne!(head(&repo), before);
    let blob = git(&repo, &["cat-file", "blob", "HEAD:asset.bin"]);
    assert!(
        blob.starts_with("version https://git-lfs.github.com/spec/v1\n"),
        "expected LFS pointer blob, got: {blob}"
    );
}

/// Platform- and timing-independent regression test for the Linux index-copy mtime bug:
/// explicitly stamps `keep.txt`, `other.txt`, and `.git/index` to a fixed past second `t0`, then
/// makes same-size edits stamped back to `t0` so copying the index with a newer mtime would hide
/// the edit even on macOS. Proves `keep.txt` is committed and untouched racy `other.txt` stays
/// visible as modified in the working tree.
#[test]
fn paths_commits_racy_same_size_same_second_edit_regardless_of_os() {
    use std::time::{Duration, UNIX_EPOCH};

    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("keep.txt"), "v1\n").unwrap();
    std::fs::write(repo.join("other.txt"), "o1\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "seed"]);

    let t0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let stamp = |p: &Path| {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(t0).set_accessed(t0))
            .unwrap();
    };
    let real_index = Path::new(&git(
        &repo,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    ))
    .to_path_buf();
    stamp(&repo.join("keep.txt"));
    stamp(&repo.join("other.txt"));
    git(&repo, &["update-index", "--refresh"]);
    stamp(&real_index);

    // Same-size edits stamped back to `t0` (racily clean against `.git/index` at `t0`).
    std::fs::write(repo.join("keep.txt"), "v2\n").unwrap();
    std::fs::write(repo.join("other.txt"), "o2\n").unwrap();
    stamp(&repo.join("keep.txt"));
    stamp(&repo.join("other.txt"));

    let wf = h.open();
    dial(&wf, 75);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({
            "hook_baseline": baseline(&repo),
            "paths": ["keep.txt"],
        }),
    );
    assert_eq!(out["outcome"], "committed", "{out}");
    assert_eq!(git(&repo, &["show", "HEAD:keep.txt"]), "v2");
    assert_eq!(git(&repo, &["show", "HEAD:other.txt"]), "o1");
    assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(git(&repo, &["diff", "--name-only"]), "other.txt");
}

/// If a requested file keeps differing from disk right after staging (even after one automatic
/// restage), the commit is refused with `changed` before hooks or `git commit` ever run.
#[cfg(unix)]
#[test]
fn paths_refuses_before_commit_when_requested_file_keeps_differing_from_disk() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    let (mut h, repo) = Harness::new().with_git();
    let counter = h.base.join("filter-counter.txt");
    let hook_marker = h.base.join("hook-ran.marker");
    let filter_script = h.base.join("drift-filter.sh");
    let global_cfg = h.base.join("gitconfig");
    // A per-test global clean filter that emits different content on every read, simulating a
    // file that keeps moving on disk across staging and the single retry.
    std::fs::write(
        &filter_script,
        format!(
            "#!/bin/sh\nprintf x >> '{c}'\nwc -c < '{c}'\n",
            c = counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&filter_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        &global_cfg,
        format!(
            "[filter \"drift\"]\n\tclean = {}\n",
            filter_script.display()
        ),
    )
    .unwrap();
    let custom_git = tamma_git::Git::system()
        .unwrap()
        .with_env("GIT_CONFIG_NOSYSTEM", "1")
        .with_env("GIT_CONFIG_GLOBAL", &global_cfg);
    let ws = tamma_git::Workspace::open_with(
        custom_git,
        tamma_git::WorkspaceConfig::new(h.base.join("state").join("worktrees")),
    )
    .unwrap();
    h.workspace = Some(Arc::new(ws));

    std::fs::write(repo.join(".gitattributes"), "*.drift filter=drift\n").unwrap();
    git(&repo, &["add", ".gitattributes"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "attrs"]);
    hook(
        &repo,
        "pre-commit",
        &format!("touch '{}'\nexit 0\n", hook_marker.display()),
    );
    let base = baseline(&repo);
    std::fs::write(repo.join("moving.drift"), "payload\n").unwrap();
    let before = head(&repo);

    let wf = h.open();
    dial(&wf, 100);
    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base, "paths": ["moving.drift"]}),
    );
    let run_id = id(&out);
    let out = if out["outcome"] == "waiting-approval" {
        let task = common::pending_task(&wf, &run_id);
        common::respond(&wf, &task, "accept", json!({}));
        wf.git_commit_push_status(json!({"workflow_id": run_id}))
            .unwrap()
    } else {
        out
    };
    assert_eq!(out["outcome"], "failed", "{out}");
    assert_eq!(out["reason"], "changed", "{out}");
    assert_eq!(head(&repo), before, "no commit must be created");
    assert!(
        !hook_marker.exists(),
        "pre-commit hook must never run when pre-commit staging check refuses"
    );
    // Attempt 1 (stage + diff-files) + attempt 2 restage (stage + diff-files) = at least 4 runs.
    let filter_runs = std::fs::read(&counter).unwrap_or_default().len();
    assert!(
        filter_runs >= 4,
        "expected restage once before refusing (filter_runs={filter_runs})"
    );
}

/// When a pre-commit hook reformats a committed file on disk without staging it, the approved
/// commit is kept as `committed` (not undone), the event records only the count of files with
/// newer working-tree changes, and the file names are returned only via the tool's direct helper.
#[cfg(unix)]
#[test]
fn paths_keeps_commit_and_reports_newer_working_files_when_hook_reformats_without_staging() {
    let (h, repo) = Harness::new().with_git();
    hook(
        &repo,
        "pre-commit",
        "printf 'reformatted-by-hook\\n' > agent.txt\nexit 0\n",
    );
    let base = baseline(&repo);
    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("agent.txt"), "agent-v1\n").unwrap();
    let before = head(&repo);

    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"hook_baseline": base, "paths": ["agent.txt"]}),
    );
    let run_id = id(&out);
    let out = if out["outcome"] == "waiting-approval" {
        let task = common::pending_task(&wf, &run_id);
        common::respond(&wf, &task, "accept", json!({}));
        wf.git_commit_push_status(json!({"workflow_id": run_id}))
            .unwrap()
    } else {
        out
    };
    assert_eq!(out["outcome"], "committed", "{out}");
    assert_ne!(head(&repo), before, "approved commit must be kept");
    assert_eq!(
        git(&repo, &["show", "HEAD:agent.txt"]),
        "agent-v1",
        "committed content must stay exactly what was approved"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("agent.txt")).unwrap(),
        "reformatted-by-hook\n"
    );
    assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(git(&repo, &["diff", "--name-only"]), "agent.txt");

    // Events carry only the count (never the filename); privacy & receipt contracts still hold.
    let recorded = h
        .events
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.event_type == "REPO.COMMIT_PUSH.RECORDED")
        .map(|e| e.payload.clone())
        .expect("REPO.COMMIT_PUSH.RECORDED emitted");
    assert_eq!(recorded["newer_working_files"], json!(1), "{recorded}");
    assert!(
        !recorded.to_string().contains("agent.txt"),
        "event must carry count only, never file names: {recorded}"
    );
    assert_private(&h, &wf, &run_id, &repo);
    assert_receipts(&wf, &run_id);

    // Direct tool-answer helper returns the file names once, then clears them.
    assert_eq!(
        wf.git_commit_push_take_newer_files(&run_id),
        Some(vec!["agent.txt".to_owned()])
    );
    assert_eq!(wf.git_commit_push_take_newer_files(&run_id), None);
}

/// Naming both a modified file and an already-committed unchanged file in `paths` succeeds: the
/// unchanged file is not falsely reported as differing from the fresh verification index.
#[test]
fn paths_commit_succeeds_and_omits_unchanged_named_file_from_newer_files() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("unchanged.txt"), "same\n").unwrap();
    std::fs::write(repo.join("edited.txt"), "v1\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "seed"]);

    let wf = h.open();
    dial(&wf, 100);
    std::fs::write(repo.join("edited.txt"), "v2\n").unwrap();
    let before = head(&repo);

    let out = start_with(
        &wf,
        &repo,
        "agent-commit",
        false,
        json!({"paths": ["edited.txt", "unchanged.txt"]}),
    );
    let run_id = id(&out);
    assert_eq!(out["outcome"], "committed", "{out}");
    assert_ne!(head(&repo), before);
    assert_eq!(git(&repo, &["show", "HEAD:edited.txt"]), "v2");
    assert_eq!(git(&repo, &["show", "HEAD:unchanged.txt"]), "same");
    assert_eq!(
        git(
            &repo,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
        ),
        "edited.txt"
    );
    assert_eq!(wf.git_commit_push_take_newer_files(&run_id), None);
    let recorded = h
        .events
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.event_type == "REPO.COMMIT_PUSH.RECORDED")
        .map(|e| e.payload.clone())
        .expect("REPO.COMMIT_PUSH.RECORDED emitted");
    assert_eq!(recorded["newer_working_files"], json!(0), "{recorded}");
    assert!(
        recorded.get("newer_working_files_unknown").is_none(),
        "{recorded}"
    );
}
