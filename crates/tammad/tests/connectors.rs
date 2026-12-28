//! Epic D8 end-to-end daemon tests over JSON-RPC — the release demo:
//!
//! * two GitHub accounts on the same host, explicit resolution, no secret leakage;
//! * an unpublished-parent branch stack, linked PRs, a check update, a selective job rerun and
//!   an interrupted stack merge resumed across a daemon restart with head verification;
//! * offline navigation of a cached Linear initiative → project → milestone → issue graph, an
//!   approved document publication and a remote edit retained as a conflict proposal;
//! * a typed GitHub Projects v2 field update and a Jira sprint move + transition.
//!
//! Hermetic: deterministic in-process fake providers (no sockets beyond the daemon's own
//! local IPC), a real store, real SQLite connector state, the real D4 Action Catalog and real
//! system Git.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_connectors::testing::FakeProviders;
use tamma_connectors::Faults;
use tammad::{Client, RunningDaemon};

const TOKEN_WORK: &str = "fake-gh-token-work-1111";
const TOKEN_OSS: &str = "fake-gh-token-oss-2222";
const TOKEN_LINEAR: &str = "fake-linear-key-3333";
const TOKEN_JIRA: &str = "fake-jira-token-4444";

struct Fx {
    home: Home,
    fake: Arc<FakeProviders>,
    faults: Arc<Faults>,
}

impl Fx {
    fn new() -> Fx {
        let fake = Arc::new(FakeProviders::new());
        fake.add_token(TOKEN_WORK, "101", "alice");
        fake.add_token(TOKEN_OSS, "102", "alice-oss");
        fake.add_token(TOKEN_LINEAR, "lin-user-1", "Ada");
        fake.add_token(TOKEN_JIRA, "jira-user-1", "Grace");
        Fx {
            home: Home::new(),
            fake,
            faults: Faults::new(),
        }
    }

    async fn start(&self) -> RunningDaemon {
        let mut config = self.home.config();
        config.connectors.transport = self.fake.clone();
        config.connectors.faults = self.faults.clone();
        config.schedule_tick = None;
        tammad::start(config).await.unwrap()
    }
}

async fn call(c: &mut Client, method: &str, params: Value) -> Value {
    c.call(method, params).await.unwrap_or_else(|e| {
        panic!(
            "{method} failed: rpc code {:?} {:?}",
            e.rpc().map(|r| r.code),
            e.rpc().map(|r| r.message.clone())
        )
    })
}

async fn call_err(c: &mut Client, method: &str, params: Value) -> tammad::ipc::rpc::RpcError {
    c.call(method, params)
        .await
        .unwrap_err()
        .rpc()
        .cloned()
        .unwrap_or_else(|| panic!("{method}: not an RPC error"))
}

fn stable(e: &tammad::ipc::rpc::RpcError) -> Option<&str> {
    e.data.as_ref()?.get("code")?.as_str()
}

async fn store_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = json!("0");
    loop {
        let page = call(
            c,
            "events.replay",
            json!({"after_seq": after, "limit": 128}),
        )
        .await;
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].clone();
    }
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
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

/// `main` plus a local-only stack `feat-a` → `feat-b`, and an accepted design doc.
fn stacked_repo(base: &Path) -> std::path::PathBuf {
    let repo = base.join("repo");
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // Repo-local identity: clean CI runners have no user config.
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(
        repo.join("docs/design.md"),
        "# Design\n\nAccepted design.\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    for (b, f) in [("feat-a", "a.txt"), ("feat-b", "b.txt")] {
        git(&repo, &["checkout", "-q", "-b", b]);
        std::fs::write(repo.join(f), "x\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", b]);
    }
    git(&repo, &["checkout", "-q", "main"]);
    repo
}

#[tokio::test]
async fn release_demo_forges_and_stacks() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let features = c.ack.clone().unwrap().capabilities.features;
    assert!(features.iter().any(|f| f == "connectors"), "{features:?}");

    // Two accounts on the same host.
    for (id, token) in [("gh-work", TOKEN_WORK), ("gh-oss", TOKEN_OSS)] {
        let out = call(&mut c, "connector.account.bind", json!({"account_id": id, "kind": "github", "credential": {"secret": token}, "scopes": ["repo", "project"]})).await;
        assert_eq!(out["account"]["host"], "github.com");
    }
    call(
        &mut c,
        "connector.project_repo.confirm",
        json!({"project_id": "proj", "host": "github.com", "repo": "acme/app"}),
    )
    .await;
    let e = call_err(&mut c, "forge.pr.list", json!({"repo": "acme/app"})).await;
    assert_eq!(stable(&e), Some("CONNECTOR.ACCOUNT.AMBIGUOUS"));
    let accounts = call(&mut c, "connector.account.list", json!({})).await;
    assert_eq!(accounts["accounts"].as_array().unwrap().len(), 2);

    // Unpublished-parent stack.
    let repo = stacked_repo(fx.home.dir.path());
    let repo_s = repo.to_string_lossy().to_string();
    let st = call(
        &mut c,
        "stack.create",
        json!({"repo_path": repo_s, "trunk": "main", "account_id": "gh-work", "repo": "acme/app",
        "legs": [{"branch": "feat-a"}, {"branch": "feat-b", "parent": "feat-a"}]}),
    )
    .await;
    let stack_id = st["stack"]["stack_id"].as_str().unwrap().to_owned();
    assert_eq!(
        st["observed"][0]["published"], false,
        "parent exists only locally"
    );
    for b in ["main", "feat-a", "feat-b"] {
        fx.fake
            .gh_set_branch("acme/app", b, &git(&repo, &["rev-parse", b]));
    }

    // PR creation is governed: v2 forge.pr.create is 65 → dial 60 requires human confirmation.
    call(&mut c, "governance.dial.set", json!({"value": 60})).await;
    let e = call_err(
        &mut c,
        "forge.pr.create",
        json!({"stack_id": stack_id, "account_id": "gh-work", "project_id": "proj"}),
    )
    .await;
    assert_eq!(stable(&e), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    let linked = call(&mut c, "forge.pr.create", json!({"stack_id": stack_id, "account_id": "gh-work", "project_id": "proj", "confirmed": true, "command_id": "link-1"})).await;
    assert_eq!(linked["created"].as_array().unwrap().len(), 2);
    assert_eq!(fx.fake.gh_pr("acme/app", 2).unwrap().base_ref, "feat-a");

    let read = call(
        &mut c,
        "forge.pr.read",
        json!({"account_id":"gh-work","project_id":"proj","repo":"acme/app","number":2}),
    )
    .await;
    assert_eq!(read["pr"]["base_ref"], "feat-a");
    let answer = "Reviewed the second invoice change";
    let params = json!({"account_id":"gh-work","project_id":"proj","repo":"acme/app","number":2,"thread_id":"27","body":answer,
        "confirmed":true,"command_id":"invoice-review-reply"});
    let posted = call(&mut c, "forge.pr.respond", params.clone()).await;
    let replay = call(&mut c, "forge.pr.respond", params).await;
    assert_eq!(posted["reply"]["id"], replay["reply"]["id"]);
    let deliveries: Vec<_> = fx
        .fake
        .requests()
        .into_iter()
        .filter(|r| r.url.ends_with("/pulls/2/comments/27/replies"))
        .collect();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].json_body()["body"], answer);

    // Check update + selective rerun (ci.run.trigger is automated at dial 75).
    let head_a = git(&repo, &["rev-parse", "feat-a"]);
    let job = fx.fake.gh_add_check(
        "acme/app",
        &head_a,
        "test",
        Some("failure"),
        true,
        "FAILED: flaky\n",
    );
    fx.fake.gh_add_check(
        "acme/app",
        &head_a,
        "external/lint",
        Some("success"),
        false,
        "",
    );
    let checks = call(
        &mut c,
        "forge.ci.checks",
        json!({"account_id": "gh-work", "project_id": "proj", "repo": "acme/app", "number": 1}),
    )
    .await;
    assert_eq!(checks["readiness"]["ready"], false);
    let logs = call(
        &mut c,
        "forge.ci.logs",
        json!({"account_id": "gh-work", "project_id": "proj", "repo": "acme/app", "job_id": job.to_string()}),
    )
    .await;
    assert!(logs["data"].as_str().unwrap().contains("flaky"));
    call(
        &mut c,
        "forge.ci.rerun",
        json!({"account_id": "gh-work", "project_id": "proj", "repo": "acme/app", "job_id": job.to_string()}),
    )
    .await;
    assert_eq!(fx.fake.count(&format!("/actions/jobs/{job}/rerun")), 1);
    let rerun = fx
        .fake
        .gh_checks("acme/app", &head_a)
        .into_iter()
        .rfind(|c| c.name == "test")
        .unwrap();
    fx.fake.gh_complete_check(rerun.id, "success");
    let checks = call(
        &mut c,
        "forge.ci.checks",
        json!({"account_id": "gh-work", "project_id": "proj", "repo": "acme/app", "number": 1}),
    )
    .await;
    assert_eq!(
        checks["readiness"]["ready"], true,
        "PR is not ready to merge"
    );

    // Interrupted stack merge: crash right after leg 1 is dispatched, then restart.
    fx.faults.arm("stack.merge.after_dispatch", 1);
    let e = call_err(
        &mut c,
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj", "confirmed": true}),
    )
    .await;
    assert_eq!(stable(&e), Some("CONNECTOR.UNCERTAIN"));
    drop(c);
    daemon.shutdown().await;

    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let status = call(&mut c, "stack.status", json!({"stack_id": stack_id})).await;
    assert_eq!(status["stack"]["status"], "interrupted");
    let done = call(
        &mut c,
        "stack.merge",
        json!({"stack_id": stack_id, "project_id": "proj", "confirmed": true}),
    )
    .await;
    assert_eq!(
        done["status"], "merged",
        "resumed stack merge did not finish"
    );
    assert_eq!(done["reconciled"], json!(["feat-a"]));
    assert_eq!(
        fx.fake.gh_pr("acme/app", 1).unwrap().merge_attempts,
        1,
        "leg 1 never re-merged"
    );
    let b = fx.fake.gh_pr("acme/app", 2).unwrap();
    assert!(b.merged && b.base_ref == "main");

    // Every connector event reached the store; no secret ever did.
    let events = store_events(&mut c).await;
    let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    for ty in [
        "CONNECTOR.ACCOUNT.CHANGED",
        "BRANCH_STACK.STATE.CHANGED",
        "PR.LINK.CHANGED",
        "CI.ATTEMPT.CHANGED",
        "CI.RERUN.REQUESTED",
        "BRANCH_STACK.MERGE.PROGRESSED",
        "PR.MERGE.SETTLED",
    ] {
        assert!(types.contains(&ty), "{ty} missing from the store");
    }
    let raw = serde_json::to_string(&events).unwrap();
    for t in [TOKEN_WORK, TOKEN_OSS] {
        assert!(!raw.contains(t));
        assert!(fx.fake.secret_only_in_auth(t));
    }
    let home = fx.home.dir.path().to_string_lossy().to_string();
    assert!(!raw.contains(&home), "no local paths in events");
    daemon.shutdown().await;
}

#[tokio::test]
async fn release_demo_trackers_and_publication() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    call(&mut c, "connector.account.bind", json!({"account_id": "linear", "kind": "linear", "credential": {"secret": TOKEN_LINEAR}, "scopes": ["read", "write"]})).await;
    call(&mut c, "connector.account.bind", json!({"account_id": "gh", "kind": "github", "credential": {"secret": TOKEN_WORK}, "scopes": ["repo", "project"]})).await;
    call(
        &mut c,
        "connector.project_repo.confirm",
        json!({"project_id": "proj", "host": "github.com", "repo": "acme/app"}),
    )
    .await;
    call(&mut c, "connector.account.bind", json!({"account_id": "jira", "kind": "jira", "host": "acme.atlassian.net", "credential": {"secret": TOKEN_JIRA, "username": "grace@example.invalid"}})).await;

    // Linear: sync, then navigate the cached graph offline.
    let demo = fx.fake.linear_seed_demo();
    let discovery = call(
        &mut c,
        "connector.account.resources",
        json!({"account_id": "linear"}),
    )
    .await;
    let resource = discovery["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "linear")
        .unwrap();
    let run = call(
        &mut c,
        "connector.sync.run",
        json!({"resource": resource["id"]}),
    )
    .await;
    assert_eq!(run["partial"], false);
    fx.fake.set_offline(true);
    let init = call(
        &mut c,
        "tracker.linear.graph",
        json!({"root": demo.initiative}),
    )
    .await;
    assert_eq!(init["node"]["projects"][0]["id"], demo.project);
    let project = call(
        &mut c,
        "tracker.linear.graph",
        json!({"root": demo.project}),
    )
    .await;
    assert_eq!(project["node"]["milestones"].as_array().unwrap().len(), 2);
    let ms = call(
        &mut c,
        "tracker.linear.graph",
        json!({"root": demo.milestone_beta}),
    )
    .await;
    assert_eq!(ms["node"]["issues"][0]["key"], "ENG-3");
    let issue = call(&mut c, "tracker.linear.graph", json!({"root": "ENG-3"})).await;
    assert_eq!(issue["node"]["parent"]["key"], "ENG-1");
    assert_eq!(
        issue["node"]["task"]["taskId"],
        format!("linear:{}", demo.child_b)
    );
    let issues = call(
        &mut c,
        "tracker.linear.issue.list",
        json!({"milestone_id": demo.milestone_alpha}),
    )
    .await;
    assert_eq!(issues["issues"].as_array().unwrap().len(), 2);
    fx.fake.set_offline(false);

    // Approved publication (tracker.issue.update is v2 level 60 → dial 55 requires confirmation).
    call(&mut c, "governance.dial.set", json!({"value": 55})).await;
    let repo = stacked_repo(fx.home.dir.path());
    let src = json!({"repo_path": repo.to_string_lossy(), "path": "docs/design.md", "accepted_ref": "main"});
    let e = call_err(
        &mut c,
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    )
    .await;
    assert_eq!(stable(&e), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    let out = call(
        &mut c,
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src, "confirmed": true}),
    )
    .await;
    assert_eq!(out["status"], "created");
    let pid = out["publication"]["publication_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let remote = fx.fake.linear_documents()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // A remote edit conflicts: retained as a proposal, never overwritten.
    fx.fake
        .linear_edit_document(&remote, "Teammate rewrote this in Linear");
    std::fs::write(repo.join("docs/design.md"), "# Design\n\nRevision two.\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "v2"]);
    let e = call_err(
        &mut c,
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src, "confirmed": true}),
    )
    .await;
    assert_eq!(stable(&e), Some("PUBLISH.REMOTE_CONFLICT"));
    assert_eq!(
        fx.fake.linear_documents()[0]["content"],
        "Teammate rewrote this in Linear"
    );
    let rec = call(
        &mut c,
        "tracker.linear.doc.reconcile",
        json!({"publication_id": pid}),
    )
    .await;
    assert_eq!(
        rec["proposals"][0]["remote_body"],
        "Teammate rewrote this in Linear"
    );
    assert_eq!(rec["proposals"][0]["status"], "open");

    // GitHub Projects v2 typed field update.
    fx.fake.gh_add_project("PVT_demo", "Roadmap");
    fx.fake
        .gh_add_project_item("PVT_demo", "PVTI_1", "acme/app", 3, "Connectors");
    let fields = call(
        &mut c,
        "tracker.github_projects.fields",
        json!({"gh_project_id": "PVT_demo"}),
    )
    .await;
    assert!(fields["fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["name"] == "Estimate" && f["data_type"] == "NUMBER"));
    call(
        &mut c,
        "connector.sync.run",
        json!({"project_id": "proj", "resource": "github_project:PVT_demo"}),
    )
    .await;
    let up = call(&mut c, "tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_STATUS", "value": {"single_select_option_id": "opt_progress"}, "confirmed": true})).await;
    assert_eq!(up["value"]["name"], "In Progress");

    // Jira sprint + transition.
    fx.fake.jira_seed_demo("TAM");
    let sprints = call(
        &mut c,
        "tracker.jira.sprints",
        json!({"project_key": "TAM"}),
    )
    .await;
    assert_eq!(sprints["sprints"][1]["id"], 11);
    let ts = call(
        &mut c,
        "tracker.jira.transitions",
        json!({"issue_key": "TAM-1"}),
    )
    .await;
    assert_eq!(ts["transitions"][0]["to_status"], "In Progress");
    let moved = call(&mut c, "tracker.jira.transition", json!({"issue_key": "TAM-1", "to_status": "In Progress", "sprint_id": 11, "confirmed": true})).await;
    assert_eq!(moved["task"]["status"], "in_progress");
    assert_eq!(moved["task"]["milestoneId"], "11");

    // The desktop task inbox shape arrives through the store.
    let events = store_events(&mut c).await;
    let synced: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "TASK.ISSUE.SYNCED")
        .map(|e| &e["payload"])
        .collect();
    assert!(synced
        .iter()
        .any(|p| p["source"] == "linear" && p["taskId"].as_str().unwrap().starts_with("linear:")));
    assert!(synced
        .iter()
        .any(|p| p["source"] == "github" && p["status"] == "in_progress"));
    assert!(synced.iter().any(|p| p["source"] == "jira"
        && p["issueKey"] == "TAM-1"
        && p["status"] == "in_progress"));
    let types: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    for ty in [
        "TRACKER.LINEAR.PAGE_COMMITTED",
        "TRACKER.LINEAR.DOCUMENT_CHANGED",
        "TRACKER.METADATA.CHANGED",
        "TRACKER.MUTATION.SETTLED",
        "CONNECTOR.SYNC.COMMITTED",
    ] {
        assert!(types.contains(&ty), "{ty} missing from the store");
    }
    let raw = serde_json::to_string(&events).unwrap();
    for t in [TOKEN_LINEAR, TOKEN_WORK, TOKEN_JIRA] {
        assert!(!raw.contains(t));
    }
    // Credentials live only in the 0600 file vault, never in the cache database.
    let db = std::fs::read(fx.home.dir.path().join("connectors/connectors.sqlite")).unwrap();
    assert!(!db
        .windows(TOKEN_LINEAR.len())
        .any(|w| w == TOKEN_LINEAR.as_bytes()));
    daemon.shutdown().await;
}

#[path = "connectors/issue_tools.rs"]
mod issue_tools;

#[tokio::test]
async fn connector_labels_join_discovered_accounts_without_duplicate_rows_or_logins() {
    use tamma_decide::env_floor::{load_labels, Environment, TargetKind, LABELS_FILE};
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    for (id, token, label) in [
        ("zzz", TOKEN_WORK, "Work"),
        ("aaa", TOKEN_OSS, "fixture@example.invalid"),
    ] {
        call(
            &mut c,
            "connector.account.bind",
            json!({"account_id":id,"kind":"github","label":label,
            "credential":{"secret":token},"scopes":["repo"]}),
        )
        .await;
    }
    let target = json!({"kind":"connector","name":"ZZZ","environment":"dev","read_only_role":true,"redacting":true});
    call(
        &mut c,
        "governance.environments.set",
        json!({"targets":[target]}),
    )
    .await;
    let view = call(&mut c, "governance.environments.list", json!({})).await;
    let rows: Vec<_> = view["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "connector")
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["name"], "aaa");
    assert_eq!(rows[0]["environment"], "prod");
    assert_eq!(rows[0]["detail"], "github · github.com");
    assert_eq!(rows[1]["name"], "zzz");
    assert_eq!(rows[1]["detail"], "github · github.com · Work");
    let labels = load_labels(&fx.home.root.path().join(LABELS_FILE));
    let (env, flags) = labels.resolve(TargetKind::Connector, Some("zzz"));
    assert_eq!(env, Environment::Dev);
    assert!(flags.read_only_role && flags.redacting);
    daemon.shutdown().await;
}

#[tokio::test]
async fn resources_and_repo_consent_require_desktop_user_session() {
    let fx = Fx::new();
    fx.fake.gh_set_branch("acme/app", "main", &"0".repeat(40));
    let daemon = fx.start().await;
    let mut desktop = client(&daemon).await;
    let mut plain = tammad::Client::connect_and_hello(daemon.endpoint(), "plain-cli")
        .await
        .unwrap();
    call(
        &mut desktop,
        "connector.account.bind",
        json!({"account_id": "gh", "kind": "github", "credential": {"secret": TOKEN_WORK}, "scopes": ["repo"]}),
    )
    .await;

    call(
        &mut desktop,
        "connector.account.bind",
        json!({"account_id": "linear", "kind": "linear", "credential": {"secret": TOKEN_LINEAR}, "scopes": ["read", "write"]}),
    )
    .await;
    fx.fake.linear_seed_demo();

    // Non-Desktop peers must be refused on connector.account.resources,
    // connector.project_repo.confirm, and connector.repo_consent.record.
    for (method, params) in [
        (
            "connector.account.resources",
            json!({"account_id": "linear"}),
        ),
        (
            "connector.project_repo.confirm",
            json!({"project_id": "proj", "host": "github.com", "repo": "acme/app"}),
        ),
        (
            "connector.repo_consent.record",
            json!({
                "run_id": "run-1",
                "host": "github.com",
                "repo": "other/repo",
                "action": "forge.pr.read",
                "access": "read",
                "decision": "allow"
            }),
        ),
    ] {
        let err = call_err(&mut plain, method, params.clone()).await;
        assert_eq!(
            stable(&err),
            Some(tammad::CODE_USER_SESSION_REQUIRED),
            "{method} must refuse non-Desktop peer"
        );
        // Desktop capability peer succeeds.
        call(&mut desktop, method, params).await;
    }
    daemon.shutdown().await;
}
