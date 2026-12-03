//! `repo-hygiene` v1: a local, name-only check that reports enums and counts only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{git, Harness};
use serde_json::json;

const CANARY: &str = "CANARY_HYG_7Q";

fn plant(repo: &std::path::Path) {
    std::fs::write(repo.join("config.pem"), "x").unwrap();
    git(repo, &["add", "config.pem"]);
    git(repo, &["commit", "-q", "--no-verify", "-m", "key"]);
    std::fs::write(repo.join(format!("{CANARY}.env")), "x").unwrap();
    std::fs::create_dir_all(repo.join("canary_dir_7Q/node_modules/x")).unwrap();
    std::fs::write(repo.join("canary_dir_7Q/node_modules/x/i.js"), "x").unwrap();
}

#[test]
fn definition_is_in_the_catalog_with_the_contract_step_ids() {
    let def = tamma_workflows::engine::definition("repo-hygiene").unwrap();
    assert_eq!(def.version, 1);
    let ids: Vec<&str> = def.stages.iter().map(|s| s.id()).collect();
    assert_eq!(
        ids,
        ["hygiene-check", "propose", "approve", "apply", "report"]
    );
    assert!(def.local_only());
    assert!(def.routing_roles().iter().all(|r| *r == "orchestrator"));
}

fn all_text(h: &Harness, wf: &tamma_workflows::Workflows, id: &str) -> Vec<String> {
    let mut out: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| serde_json::to_string(&e.payload).unwrap())
        .collect();
    out.push(common::status(wf, id).to_string());
    out.push(wf.task_inbox(json!({})).unwrap().to_string());
    out.push(
        wf.repo_hygiene_status(json!({"project_id": "proj"}))
            .unwrap()
            .to_string(),
    );
    out
}

fn assert_no_names(h: &Harness, wf: &tamma_workflows::Workflows, id: &str, repo: &std::path::Path) {
    let base = h.base.to_string_lossy().to_string();
    for text in all_text(h, wf, id) {
        let text = text.replace(&repo.to_string_lossy().to_string(), "");
        for needle in [CANARY, "canary_dir", "config.pem", base.as_str()] {
            assert!(!text.contains(needle), "{needle} leaked: {text}");
        }
    }
}

#[test]
fn a_run_asks_then_commits_the_fix_on_its_own_branch() {
    let (h, repo) = Harness::new().with_git();
    plant(&repo);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(repo.join(".git/index")).unwrap();
    // Before the automation tutorial: the check runs by itself, and the fix asks.
    let wf = h.open_before_tutorial();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "chat-request", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(out["state"], "waiting", "{out}");
    assert_eq!(out["outcome"], "needs-you");
    assert_eq!(
        out["counts"],
        json!({"secret": 2, "generated": 1, "local": 0})
    );
    let id = out["workflow_id"].as_str().unwrap().to_owned();
    let task = common::pending_task(&wf, &id);
    assert_eq!(task["action_key"], "effect:repo.untrack");
    assert_eq!(task["subject"]["kind"], "repo-hygiene");
    assert!(task["summary"]
        .as_str()
        .unwrap()
        .contains("Replace that secret"));
    assert_no_names(&h, &wf, &id, &repo);

    // The local-only view has the paths.
    let p = wf
        .repo_hygiene_proposal(json!({"workflow_id": id}))
        .unwrap();
    assert_eq!(p["untrack"], json!(["config.pem"]));
    assert_eq!(
        p["gitignore_added"],
        json!(["*.env", "node_modules/", "*.pem"]),
        "{p}"
    );
    assert_eq!(p["secret_warning"], true);

    // A restart while waiting: the approval is durable.
    drop(wf);
    let wf = h.open_before_tutorial();
    let task = common::pending_task(&wf, &id);
    common::respond(&wf, &task, "accept", json!({}));
    let st = common::status(&wf, &id);
    assert_eq!(st["status"], "completed", "{st}");
    let outcomes: Vec<_> = ["hygiene-check", "propose", "approve", "apply", "report"]
        .iter()
        .map(|s| st["outputs"][s]["outcome"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        outcomes,
        [
            "secret-tracked",
            "proposed",
            "approved",
            "applied",
            "reported"
        ]
    );
    // The person's checkout is never written: same HEAD, index and files.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), index);
    assert!(git(&repo, &["ls-files"]).contains("config.pem"));
    assert!(!repo.join(".gitignore").exists());
    assert!(repo.join("config.pem").exists());
    // `main` is checked out there, so the fix waits on its own branch.
    assert_eq!(st["outputs"]["apply"]["landing"], "ready_to_merge", "{st}");
    let branch = format!("tamma/{id}");
    assert_eq!(git(&repo, &["rev-parse", &format!("{branch}~1")]), head);
    assert!(!git(&repo, &["ls-tree", "-r", "--name-only", &branch]).contains("config.pem"));
    let gi = git(&repo, &["show", &format!("{branch}:.gitignore")]);
    assert!(gi.contains(tamma_git::hygiene::BLOCK_START) && gi.contains("*.pem"));
    assert_eq!(
        git(&repo, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1,
        "the scratch checkout is gone, its branch stays"
    );

    let done = wf
        .repo_hygiene_status(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(done["outcome"], "secret-tracked-rotate", "{done}");
    assert_eq!(done["secret_to_replace"], 1);
    assert_eq!(done["files_untracked"], 1);
    let e = h.events_of("REPO.HYGIENE.RECORDED").pop().unwrap();
    assert_eq!(e["outcome"], "secret-tracked-rotate");
    assert_eq!(
        (e["rulesAdded"].as_u64(), e["filesUntracked"].as_u64()),
        (Some(3), Some(1))
    );
    assert_no_names(&h, &wf, &id, &repo);

    // The person merges the fix; marked as replaced, the next check is clean.
    git(&repo, &["merge", "-q", &branch]);
    let again = wf
        .repo_hygiene_replaced(
            json!({"project_id": "proj", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(again["outcome"], "clean", "{again}");
    assert_eq!(again["secret_to_replace"], 0);
}

#[test]
fn a_changed_set_of_files_asks_again() {
    let (h, repo) = Harness::new().with_git();
    plant(&repo);
    let wf = h.open();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap().to_owned();
    let first = common::pending_task(&wf, &id);
    // The person edits .gitignore while the question waits.
    std::fs::write(repo.join(".gitignore"), "# mine\n").unwrap();
    common::respond(&wf, &first, "accept", json!({}));
    assert_eq!(common::status(&wf, &id)["status"], "waiting");
    let second = common::pending_task(&wf, &id);
    assert_ne!(second["task_id"], first["task_id"], "a new question opened");
    common::respond(&wf, &second, "accept", json!({}));
    let st = common::status(&wf, &id);
    assert_eq!(st["outputs"]["apply"]["outcome"], "applied", "{st}");
    let gi = std::fs::read_to_string(repo.join(".gitignore")).unwrap();
    assert_eq!(gi, "# mine\n", "the person's own .gitignore is left alone");
}

#[test]
fn declining_changes_nothing() {
    let (h, repo) = Harness::new().with_git();
    plant(&repo);
    let wf = h.open();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap().to_owned();
    common::respond(
        &wf,
        &common::pending_task(&wf, &id),
        "reject",
        json!({"reason": "not now"}),
    );
    let st = common::status(&wf, &id);
    assert_eq!(st["status"], "completed", "{st}");
    assert_eq!(st["outputs"]["approve"]["outcome"], "declined");
    assert_eq!(st["outputs"]["apply"]["outcome"], "skipped");
    assert!(git(&repo, &["ls-files"]).contains("config.pem"));
    assert!(!repo.join(".gitignore").exists());
    let s = wf
        .repo_hygiene_status(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(s["outcome"], "secret-tracked-rotate");
}

#[test]
fn keep_tracked_replaces_the_question_and_sticks() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("fixture.log"), "x").unwrap();
    git(&repo, &["add", "fixture.log"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "log"]);
    std::fs::write(repo.join("debug.log"), "x").unwrap();
    let wf = h.open();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap().to_owned();
    let first = common::pending_task(&wf, &id);
    assert_eq!(first["action_key"], "effect:repo.untrack");
    let p = wf
        .repo_hygiene_keep(json!({"workflow_id": id, "path": "fixture.log"}))
        .unwrap();
    assert_eq!(p["untrack"], json!([]), "{p}");
    let second = common::pending_task(&wf, &id);
    assert_ne!(second["task_id"], first["task_id"]);
    assert_eq!(second["action_key"], "effect:repo.ignore.add");
    common::respond(&wf, &second, "accept", json!({}));
    git(&repo, &["merge", "-q", &format!("tamma/{id}")]);
    assert!(git(&repo, &["ls-files"]).contains("fixture.log"));
    // Later checks leave the kept file alone.
    h.clock.advance(60_000);
    let later = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(later["outcome"], "clean", "{later}");
    assert!(wf
        .repo_hygiene_keep(json!({"workflow_id": id, "path": "nope.txt"}))
        .is_err());
}

#[test]
fn project_added_creates_the_weekly_schedule_once() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    for _ in 0..2 {
        wf.repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    }
    let list = wf.schedule_list(json!({})).unwrap();
    let ours: Vec<_> = list["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["schedule_id"] == "repo-hygiene:proj")
        .collect();
    assert_eq!(ours.len(), 1, "{list}");
    assert_eq!(ours[0]["trigger"]["expr"], "0 9 * * 1");
    assert_eq!(ours[0]["definition_id"], "repo-hygiene");
}

#[test]
fn project_opened_skips_a_recent_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let run = |trigger: &str| {
        wf.repo_hygiene_run(
            json!({"project_id": "proj", "trigger": trigger, "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap()
    };
    let first = run("project-opened");
    assert_eq!(first["skipped"], false);
    assert_eq!(first["outcome"], "clean");
    assert_eq!(run("project-opened")["skipped"], true);
    // A person asking always runs.
    assert_eq!(run("chat-request")["skipped"], false);
    h.clock.advance(11 * 60 * 1000);
    assert_eq!(run("project-opened")["skipped"], false);
    assert!(wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "nope"}),
            "local:test"
        )
        .is_err());
    assert_eq!(
        wf.repo_hygiene_status(json!({"project_id": "other"}))
            .unwrap()["state"],
        "none"
    );
}

#[test]
fn chat_request_through_workflow_start_runs_the_same_steps() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join(".DS_Store"), "x").unwrap();
    let wf = h.open();
    // At 90 adding an ignore rule (80) runs by itself.
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let s = wf
        .workflow_start(
            json!({"definition_id": "repo-hygiene", "project_id": "proj", "repo_path": repo}),
            "local:test",
        )
        .unwrap();
    assert_eq!(s["status"], "completed", "{s}");
    let st = wf
        .repo_hygiene_status(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(st["outcome"], "fixed", "{st}");
    assert_eq!(st["counts"]["local"], 1);
    assert_eq!(st["rules_added"], 1);
    assert_eq!(
        h.events_of("REPO.HYGIENE.RECORDED")[0]["trigger"],
        "chat-request"
    );
}

#[test]
fn an_unknown_project_ends_quietly() {
    let h = Harness::new();
    let wf = h.open();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-opened", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(out["skipped"], true, "{out}");
    assert_eq!(out["state"], "none", "{out}");
    assert_eq!(runs(&h), 0);
}

fn runs(h: &Harness) -> i64 {
    rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM workflows WHERE definition_id = 'repo-hygiene'",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn weekly(wf: &tamma_workflows::Workflows) -> serde_json::Value {
    let list = wf.schedule_list(json!({})).unwrap();
    list["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["schedule_id"] == "repo-hygiene:proj")
        .cloned()
        .unwrap_or_default()
}

#[test]
fn a_removed_project_stops_its_weekly_check() {
    use std::sync::{Arc, Mutex};
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let registered = Arc::new(Mutex::new(Some(repo.clone())));
    let lookup = registered.clone();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(lookup.lock().unwrap().clone())));
    let added = |wf: &tamma_workflows::Workflows| {
        wf.repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap()
    };
    added(&wf);
    assert_eq!(weekly(&wf)["enabled"], true);
    assert_eq!(runs(&h), 1);

    // project.remove
    *registered.lock().unwrap() = None;
    wf.repo_hygiene_forget("proj", "local:test").unwrap();
    assert_eq!(weekly(&wf)["enabled"], false);
    // Even a forced occurrence ends quietly, without a run or a look at the folder.
    let fired = wf
        .schedule_run_now(
            json!({"schedule_id": "repo-hygiene:proj", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(fired["state"], "skipped", "{fired}");
    let asked = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "chat-request", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(asked["skipped"], true, "{asked}");
    assert_eq!(runs(&h), 1);
    assert_eq!(
        wf.repo_hygiene_status(json!({"project_id": "proj"}))
            .unwrap()["state"],
        "done"
    );

    // Added again: the weekly check is back.
    *registered.lock().unwrap() = Some(repo.clone());
    h.clock.advance(60_000);
    added(&wf);
    assert_eq!(weekly(&wf)["enabled"], true);
}

#[test]
fn a_weekly_check_waits_for_the_one_already_asking() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("fixture.log"), "x").unwrap();
    git(&repo, &["add", "fixture.log"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "log"]);
    let wf = h.open();
    let first = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(first["state"], "waiting", "{first}");
    let fired = wf
        .schedule_run_now(
            json!({"schedule_id": "repo-hygiene:proj", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(fired["state"], "skipped_overlap", "{fired}");
    assert_eq!(runs(&h), 1);
    let st = wf
        .repo_hygiene_status(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(st["state"], "waiting", "{st}");
    assert_eq!(st["workflow_id"], first["workflow_id"]);
}

#[test]
fn keeping_the_last_file_ends_clean() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join("fixture.log"), "x").unwrap();
    git(&repo, &["add", "fixture.log"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "log"]);
    let wf = h.open();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(out["state"], "waiting", "{out}");
    let p = wf
        .repo_hygiene_keep(json!({"workflow_id": id, "path": "fixture.log"}))
        .unwrap();
    assert_eq!(p["gitignore_added"], json!([]), "{p}");
    let st = wf
        .repo_hygiene_status(json!({"project_id": "proj"}))
        .unwrap();
    assert_eq!(st["state"], "done", "{st}");
    assert_eq!(st["outcome"], "clean", "{st}");
    assert_eq!(st["counts"]["local"], 0, "{st}");
    assert!(git(&repo, &["ls-files"]).contains("fixture.log"));
}

#[derive(Debug, Default)]
struct RecordingCloud {
    started: std::sync::Mutex<Vec<String>>,
}

impl tamma_workflows::service::CloudPlanner for RecordingCloud {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
    fn start(
        &self,
        workflow: &tamma_workflows::engine::WorkflowRow,
        playbook: &str,
    ) -> tamma_workflows::Result<String> {
        self.started
            .lock()
            .unwrap()
            .push(format!("{}:{playbook}", workflow.definition_id));
        Ok("run-1".into())
    }
    fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
        Ok("running".into())
    }
    fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
}

#[test]
fn a_chat_request_stays_local_when_tamma_ai_is_on() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let (h, repo) = Harness::new().with_git();
    std::fs::write(repo.join(".env"), "x").unwrap();
    let wf = h.open();
    let cloud = std::sync::Arc::new(RecordingCloud::default());
    wf.set_cloud_planner(cloud.clone());
    let folder = repo.clone();
    wf.set_project_folder(std::sync::Arc::new(move |_| Ok(Some(folder.clone()))));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.chat.push(ChatReply {
        text: "Checking the repository.".into(),
        tool_calls: vec![ToolCall {
            tool: "workflow.start".into(),
            args: json!({"definition_id": "repo-hygiene", "playbook": "issue-to-pr"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let r = wf
        .orc_chat(
            json!({"text": "Check my repo for secrets", "project_id": "proj", "command_id": "c1"}),
            "local:test",
        )
        .unwrap();
    let started = &r["tool_results"][0];
    assert_eq!(started["status"], "completed", "{r}");
    let id = started["result"]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wf.drive(&id).unwrap();
    let st = common::status(&wf, &id);
    assert_eq!(st["definition_id"], "repo-hygiene", "{st}");
    assert_eq!(st["status"], "completed");
    assert!(
        cloud.started.lock().unwrap().is_empty(),
        "nothing went to Tamma AI"
    );
    let recorded = h.events_of("REPO.HYGIENE.RECORDED");
    assert_eq!(recorded[0]["trigger"], "chat-request");
    assert_eq!(recorded[0]["outcome"], "fixed");
}

#[test]
fn dry_runs_do_not_count_as_the_latest_check() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.workflow_start(
        json!({"definition_id": "repo-hygiene", "project_id": "proj", "repo_path": repo, "dry_run": true}),
        "local:test",
    )
    .unwrap();
    assert_eq!(
        wf.repo_hygiene_status(json!({"project_id": "proj"}))
            .unwrap()["state"],
        "none"
    );
}
