//! `git-commit-push` v1: an agent's commit and push through the staged-secret guard. Every
//! answer, event, task and receipt carries enums and counts only.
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
    wf.git_commit_push_start(
        json!({
            "project_id": "proj",
            "repo_path": repo,
            "trigger": trigger,
            "source": "agent-tool",
            "message": MESSAGE,
            "push": push,
            "wait": true,
        }),
        "agent:thread-1",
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
    assert_eq!(out["outcome"], "blocked-secret", "{out}");
    let run = id(&out);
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

    // An agent-commit that pushes reruns the check over the range at the push step.
    std::fs::write(repo.join("notes.txt"), "x").unwrap();
    git(&repo, &["add", "notes.txt"]);
    let out = start(&wf, &repo, "agent-commit", true);
    assert_eq!(out["outcome"], "blocked-secret", "{out}");
    let run = id(&out);
    assert_eq!(
        outcomes(&wf, &run),
        [
            "staged",
            "clean",
            "approved",
            "committed",
            "blocked-secret",
            "reported"
        ]
    );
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
