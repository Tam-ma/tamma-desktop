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

#[test]
fn a_run_reports_counts_only_and_needs_no_tutorial_or_accounts() {
    let (h, repo) = Harness::new().with_git();
    plant(&repo);
    // Before the automation tutorial: a local check still runs by itself.
    let wf = h.open_before_tutorial();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "repo_path": repo, "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(out["state"], "done", "{out}");
    assert_eq!(out["outcome"], "secret-tracked-rotate");
    assert_eq!(
        out["counts"],
        json!({"secret": 2, "generated": 1, "local": 0})
    );
    assert_eq!(out["tracked_secret"], 1);

    let status = common::status(&wf, out["workflow_id"].as_str().unwrap());
    assert_eq!(status["status"], "completed");
    let outcomes: Vec<_> = ["hygiene-check", "propose", "approve", "apply", "report"]
        .iter()
        .map(|s| status["outputs"][s]["outcome"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        outcomes,
        [
            "secret-tracked",
            "nothing-to-propose",
            "not-needed",
            "skipped",
            "reported"
        ]
    );

    let recorded = h.events_of("REPO.HYGIENE.RECORDED");
    assert_eq!(recorded.len(), 1);
    let e = &recorded[0];
    assert_eq!(e["outcome"], "secret-tracked-rotate");
    assert_eq!(e["trigger"], "project-added");
    assert_eq!(
        (e["secret"].as_u64(), e["trackedSecret"].as_u64()),
        (Some(2), Some(1))
    );

    // No path or file name anywhere: events, run status, the status answer.
    let base = h.base.to_string_lossy().to_string();
    for text in h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| serde_json::to_string(&e.payload).unwrap())
        .chain([status.to_string(), out.to_string()].into_iter().map(|s| {
            // The run's own repo_path is in its local params, never in outputs.
            s.replace(&repo.to_string_lossy().to_string(), "")
        }))
    {
        for needle in [CANARY, "canary_dir", "config.pem", base.as_str()] {
            assert!(!text.contains(needle), "{needle} leaked: {text}");
        }
    }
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
    assert_eq!(st["outcome"], "needs-you");
    assert_eq!(st["counts"]["local"], 1);
    assert_eq!(
        h.events_of("REPO.HYGIENE.RECORDED")[0]["trigger"],
        "chat-request"
    );
}

#[test]
fn a_missing_folder_reports_failed() {
    let h = Harness::new();
    let wf = h.open();
    let out = wf
        .repo_hygiene_run(
            json!({"project_id": "proj", "trigger": "project-added", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(out["outcome"], "failed");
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
    assert_eq!(recorded[0]["outcome"], "needs-you");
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
