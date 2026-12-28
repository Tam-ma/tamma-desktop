//! D8-4 Linear sync / navigation / publication and D8-5 GitHub Projects v2 and Jira, all
//! against hermetic fakes.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{stacked_repo, Fx, GH_TOKEN_A, LINEAR_TOKEN};
use serde_json::{json, Value};

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn linear_sync_navigates_offline_and_resumes_incrementally() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    let run = fx.call("connector.sync.run", json!({"resource": "linear"}));
    assert_eq!(run["partial"], false, "linear sync reported a partial run");
    assert_eq!(run["streams"]["issues"]["seen"], 3);
    let synced = fx.of_type("TASK.ISSUE.SYNCED");
    assert_eq!(synced.len(), 3);
    let t = synced.iter().find(|p| p["issueKey"] == "ENG-2").unwrap();
    assert_eq!(t["taskId"], format!("linear:{}", demo.child_a));
    assert_eq!(t["task_id"], t["taskId"]);
    assert_eq!(t["priority"], "urgent");
    assert_eq!(t["status"], "in_progress");
    assert_eq!(t["milestoneId"], demo.milestone_alpha);
    assert_eq!(t["source"], "linear");
    assert_eq!(t["nativePriority"], 1);

    // Offline: navigation and filtered lists come from the cache.
    fx.fake.set_offline(true);
    let root = fx.call("tracker.linear.graph", json!({}));
    assert_eq!(
        ids(&root["graph"]["initiatives"]),
        vec![demo.initiative.clone()]
    );
    assert_eq!(
        root["graph"]["initiatives"][0]["projects"],
        json!([demo.project])
    );
    let init = fx.call("tracker.linear.graph", json!({"root": demo.initiative}));
    assert_eq!(ids(&init["node"]["projects"]), vec![demo.project.clone()]);
    let project = fx.call("tracker.linear.graph", json!({"root": demo.project}));
    let mut ms = ids(&project["node"]["milestones"]);
    ms.sort();
    assert_eq!(
        ms,
        vec![demo.milestone_alpha.clone(), demo.milestone_beta.clone()]
    );
    let milestone = fx.call(
        "tracker.linear.graph",
        json!({"root": demo.milestone_alpha}),
    );
    let mut alpha = ids(&milestone["node"]["issues"]);
    alpha.sort();
    assert_eq!(alpha, vec![demo.epic.clone(), demo.child_a.clone()]);
    let epic = fx.call("tracker.linear.graph", json!({"root": "ENG-1"}));
    assert_eq!(epic["node"]["children"].as_array().unwrap().len(), 2);
    let child = fx.call("tracker.linear.graph", json!({"root": demo.child_a}));
    assert_eq!(child["node"]["relations"]["blocks"], json!([demo.child_b]));
    assert_eq!(child["node"]["comments"].as_array().unwrap().len(), 1);
    let list = fx.call(
        "tracker.linear.issue.list",
        json!({"initiative_id": demo.initiative, "state": "started"}),
    );
    assert_eq!(list["issues"].as_array().unwrap().len(), 2);
    let list = fx.call(
        "tracker.linear.issue.list",
        json!({"parent_id": demo.epic, "query": "stack"}),
    );
    assert_eq!(ids(&list["issues"]), vec![demo.child_b.clone()]);
    let e = fx.err("connector.sync.run", json!({"resource": "linear"}));
    assert_eq!(e.stable_code(), Some("CONNECTOR.OFFLINE"));
    fx.fake.set_offline(false);

    // Incremental: only the changed issue is re-delivered.
    fx.fake
        .linear_rename_issue(&demo.child_b, "Stack merge resume");
    let before = fx.of_type("TASK.ISSUE.SYNCED").len();
    let run = fx.call(
        "connector.sync.run",
        json!({"resource": "linear", "streams": ["issues"]}),
    );
    assert_eq!(run["changed"], 1);
    assert_eq!(fx.of_type("TASK.ISSUE.SYNCED").len(), before + 1);

    // Partial GraphQL errors keep the page but mark the run partial.
    fx.fake
        .linear_partial_error("Comments", "comment author is private");
    let run = fx.call(
        "connector.sync.run",
        json!({"resource": "linear", "streams": ["comments"]}),
    );
    assert_eq!(run["partial"], true);
}

#[test]
fn linear_issue_updates_are_validated_against_the_cached_hierarchy() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    fx.call("connector.sync.run", json!({"resource": "linear"}));
    // A milestone of another project, another team's state, a parent cycle: all refused locally.
    let e = fx.err(
        "tracker.linear.issue.update",
        json!({"issue": "ENG-3", "milestone_id": demo.other_milestone}),
    );
    assert_eq!(e.stable_code(), Some("TRACKER.HIERARCHY_INVALID"));
    let e = fx.err(
        "tracker.linear.issue.update",
        json!({"issue": "ENG-3", "state_id": "lin-state-ops-todo"}),
    );
    assert_eq!(e.stable_code(), Some("TRACKER.HIERARCHY_INVALID"));
    let e = fx.err(
        "tracker.linear.issue.update",
        json!({"issue": demo.epic, "parent_id": demo.child_a}),
    );
    assert_eq!(e.stable_code(), Some("TRACKER.HIERARCHY_INVALID"));
    assert_eq!(fx.fake.count("IssueUpdate"), 0);
    let out = fx.call(
        "tracker.linear.issue.update",
        json!({"issue": "ENG-3", "state_id": demo.state_review, "milestone_id": demo.milestone_alpha, "priority": 2, "command_id": "u-1"}),
    );
    assert_eq!(out["task"]["status"], "in_review");
    assert_eq!(out["task"]["milestoneId"], demo.milestone_alpha);
    assert_eq!(
        fx.fake.linear_issue(&demo.child_b).unwrap()["state"]["id"],
        demo.state_review
    );
    let last = fx.of_type("TASK.ISSUE.SYNCED").pop().unwrap();
    assert_eq!(last["status"], "in_review");
    assert_eq!(last["priority"], "high");
}

#[test]
fn approved_revisions_publish_and_remote_edits_become_proposals() {
    let mut fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    let repo = stacked_repo(fx.dir.path());
    let repo_s = repo.to_string_lossy().to_string();
    let src = json!({"repo_path": repo_s, "path": "docs/design.md", "accepted_ref": "main"});

    // A revision not reachable from the accepted branch is never published.
    let e = fx.err(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": {"repo_path": repo_s, "path": "docs/design.md", "revision": "feat-b", "accepted_ref": "main"}}),
    );
    assert_eq!(e.stable_code(), Some("PUBLISH.NOT_ACCEPTED"));

    // Lost create response → uncertain; the retry finds the provenance marker, never duplicates.
    fx.faults.arm("publish.create.after_dispatch", 1);
    let e = fx.err(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.UNCERTAIN"));
    fx.restart();
    let out = fx.call(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    );
    assert_eq!(out["status"], "updated", "recovered publish did not update");
    assert_eq!(fx.fake.linear_documents().len(), 1);
    let doc = &fx.fake.linear_documents()[0];
    assert!(doc["content"]
        .as_str()
        .unwrap()
        .contains("<!-- tamma:publication document_id=docs/design.md"));
    let publication_id = out["publication"]["publication_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let remote_id = doc["id"].as_str().unwrap().to_owned();

    // A new accepted revision updates the same document.
    common::git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("docs/design.md"), "# Design\n\nRevision two.\n").unwrap();
    common::git(&repo, &["commit", "-q", "-am", "design v2"]);
    let out = fx.call(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src, "command_id": "pub-2"}),
    );
    assert_eq!(out["status"], "updated");
    assert!(fx.fake.linear_documents()[0]["content"]
        .as_str()
        .unwrap()
        .contains("Revision two."));

    // Someone edits the document in Linear: the next publish retains the edit as a proposal.
    fx.fake
        .linear_edit_document(&remote_id, "Edited in Linear by a teammate");
    std::fs::write(repo.join("docs/design.md"), "# Design\n\nRevision three.\n").unwrap();
    common::git(&repo, &["commit", "-q", "-am", "design v3"]);
    let e = fx.err(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    );
    assert_eq!(e.stable_code(), Some("PUBLISH.REMOTE_CONFLICT"));
    assert_eq!(
        fx.fake.linear_documents()[0]["content"],
        "Edited in Linear by a teammate",
        "never silently overwritten"
    );
    let rec = fx.call(
        "tracker.linear.doc.reconcile",
        json!({"publication_id": publication_id}),
    );
    let props = rec["proposals"].as_array().unwrap();
    assert_eq!(props.len(), 1);
    assert_eq!(props[0]["remote_body"], "Edited in Linear by a teammate");
    assert_eq!(rec["publication"]["status"], "conflict");
    let proposal_id = props[0]["proposal_id"].as_str().unwrap().to_owned();

    // keep_local republishes the accepted rendering; then the new revision publishes cleanly.
    let kept = fx.call(
        "tracker.linear.doc.reconcile",
        json!({"publication_id": publication_id, "proposal_id": proposal_id, "resolution": "keep_local"}),
    );
    assert_eq!(kept["publication"]["status"], "published");
    assert!(fx.fake.linear_documents()[0]["content"]
        .as_str()
        .unwrap()
        .contains("Revision two."));
    let out = fx.call(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    );
    assert_eq!(out["status"], "updated");
    assert!(fx.fake.linear_documents()[0]["content"]
        .as_str()
        .unwrap()
        .contains("Revision three."));

    // A remote deletion is a tombstone, never a silent recreation.
    fx.fake.linear_delete_document(&remote_id);
    std::fs::write(repo.join("docs/design.md"), "# Design\n\nRevision four.\n").unwrap();
    common::git(&repo, &["commit", "-q", "-am", "design v4"]);
    let e = fx.err(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "repo": src}),
    );
    assert_eq!(e.stable_code(), Some("PUBLISH.TOMBSTONED"));
    assert!(fx.fake.linear_documents().is_empty());
    assert!(fx
        .types()
        .iter()
        .any(|t| t == "TRACKER.LINEAR.DOCUMENT_CHANGED"));
}

#[test]
fn typed_documents_publish_only_when_accepted() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    fx.svc.set_document_source(Arc::new(|id: &str| {
        let state = if id == "doc-draft" { "draft" } else { "accepted" };
        Ok(json!({"state": state, "envelope": {"document_id": id, "document_type": "design", "lineage_id": "lin-1",
                  "schema_version": 1, "content_digest": "abc123", "body": {"summary": "Ship it", "risks": ["none"]}}}))
    }));
    let e = fx.err(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "document_id": "doc-draft"}),
    );
    assert_eq!(e.stable_code(), Some("PUBLISH.NOT_ACCEPTED"));
    let out = fx.call(
        "tracker.linear.doc.publish",
        json!({"linear_project_id": demo.project, "document_id": "doc-ok"}),
    );
    assert_eq!(out["status"], "created");
    let content = fx.fake.linear_documents()[0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(content.contains("## Summary") && content.contains("type=design"));
}

#[test]
fn github_projects_fields_are_discovered_and_updates_typed() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.fake.gh_add_project("PVT_demo", "Roadmap");
    fx.fake
        .gh_add_project_item("PVT_demo", "PVTI_1", "acme/app", 7, "Ship connectors");
    let fields = fx.call(
        "tracker.github_projects.fields",
        json!({"gh_project_id": "PVT_demo"}),
    );
    let f = fields["fields"].as_array().unwrap();
    assert!(f
        .iter()
        .any(|x| x["name"] == "Assignees" && x["writable"] == false));
    let sync = fx.call(
        "connector.sync.run",
        json!({"project_id": "proj", "resource": "github_project:PVT_demo"}),
    );
    assert_eq!(sync["items"], 1);
    let task = fx.of_type("TASK.ISSUE.SYNCED").pop().unwrap();
    assert_eq!(task["source"], "github");
    assert_eq!(task["status"], "todo");
    assert_eq!(task["taskId"], "github:PVTI_1");

    let e = fx.err("tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_ESTIMATE", "value": {"text": "five"}}));
    assert_eq!(e.stable_code(), Some("TRACKER.FIELD_INVALID"));
    let e = fx.err("tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_STATUS", "value": {"single_select_option_id": "opt_nope"}}));
    assert_eq!(e.stable_code(), Some("TRACKER.FIELD_INVALID"));
    let e = fx.err("tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_ASSIGNEES", "value": {"text": "x"}}));
    assert_eq!(e.stable_code(), Some("CONNECTOR.UNSUPPORTED"));
    assert_eq!(
        fx.fake.count("UpdateProjectV2ItemFieldValue")
            + fx.fake
                .requests()
                .iter()
                .filter(|r| r.body.as_ref().is_some_and(
                    |b| String::from_utf8_lossy(b).contains("UpdateProjectV2ItemFieldValue")
                ))
                .count(),
        0
    );

    fx.call("tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_ESTIMATE", "value": {"number": 5.0}}));
    let out = fx.call("tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_STATUS", "value": {"single_select_option_id": "opt_done"}, "command_id": "ghp-1"}));
    assert_eq!(out["value"]["name"], "Done");
    let values = fx.fake.gh_item_values("PVT_demo", "PVTI_1").to_string();
    assert!(
        values.contains("opt_done") && values.contains("5.0"),
        "project item keeps both field values"
    );
    let task = fx.of_type("TASK.ISSUE.SYNCED").pop().unwrap();
    assert_eq!(task["status"], "done");
    fx.call("tracker.github_projects.update", json!({"project_id": "proj", "gh_project_id": "PVT_demo", "item_id": "PVTI_1", "field_id": "PVT_demo_F_ESTIMATE", "value": {"clear": true}}));
    assert!(!fx
        .fake
        .gh_item_values("PVT_demo", "PVTI_1")
        .to_string()
        .contains("5.0"));
}

#[test]
fn jira_sprints_and_transitions_follow_discovered_metadata() {
    let fx = Fx::new();
    fx.bind_jira();
    fx.fake.jira_seed_demo("TAM");
    let sprints = fx.call("tracker.jira.sprints", json!({"project_key": "TAM"}));
    assert_eq!(sprints["board"]["type"], "scrum");
    assert_eq!(sprints["sprints"].as_array().unwrap().len(), 2);
    assert_eq!(sprints["fields"]["story_points_field"], "customfield_10016");
    let sync = fx.call(
        "connector.sync.run",
        json!({"resource": "jira_project:TAM"}),
    );
    assert_eq!(sync["issues"], 2);
    let t = fx
        .of_type("TASK.ISSUE.SYNCED")
        .into_iter()
        .find(|p| p["issueKey"] == "TAM-2")
        .unwrap();
    assert_eq!(t["status"], "in_progress");
    assert_eq!(t["source"], "jira");
    assert_eq!(t["milestoneId"], "10");

    let ts = fx.call("tracker.jira.transitions", json!({"issue_key": "TAM-2"}));
    assert_eq!(ts["transitions"].as_array().unwrap().len(), 2);
    // Unavailable from the current status.
    let e = fx.err(
        "tracker.jira.transition",
        json!({"issue_key": "TAM-2", "to_status": "Done"}),
    );
    assert_eq!(e.stable_code(), Some("TRACKER.TRANSITION_UNAVAILABLE"));
    let out = fx.call(
        "tracker.jira.transition",
        json!({"issue_key": "TAM-2", "to_status": "In Review", "expected_status": "In Progress", "sprint_id": 11, "command_id": "j-1"}),
    );
    assert_eq!(out["task"]["status"], "in_review");
    assert_eq!(out["task"]["milestoneId"], "11");
    // Done requires a resolution from the discovered allowed values.
    let e = fx.err(
        "tracker.jira.transition",
        json!({"issue_key": "TAM-2", "to_status": "Done"}),
    );
    assert_eq!(e.stable_code(), Some("TRACKER.FIELD_REQUIRED"));
    let e = fx.err(
        "tracker.jira.transition",
        json!({"issue_key": "TAM-2", "to_status": "Done", "fields": {"resolution": {"id": "99"}}}),
    );
    assert_eq!(e.stable_code(), Some("TRACKER.FIELD_INVALID"));
    let out = fx.call("tracker.jira.transition", json!({"issue_key": "TAM-2", "to_status": "Done", "fields": {"resolution": {"id": "10000"}}}));
    assert_eq!(out["task"]["status"], "done");
    assert_eq!(
        fx.fake.jira_issue("TAM-2").unwrap()["fields"]["status"]["name"],
        "Done"
    );
    let e = fx.err(
        "tracker.jira.transition",
        json!({"issue_key": "TAM-1", "to_status": "In Progress", "expected_status": "Done"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.REMOTE_ERROR"));
    assert!(fx.fake.secret_only_in_auth(common::JIRA_TOKEN));
    assert!(fx.fake.secret_only_in_auth(LINEAR_TOKEN));
}
