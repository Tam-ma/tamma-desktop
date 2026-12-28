//! `tracker.issue.*`: one issue shape over GitHub and the Linear cache, governed and
//! idempotent updates, and metadata-only search for alert watchers.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Fx, GH_TOKEN_A, GH_TOKEN_B};
use serde_json::{json, Value};
use tamma_connectors::Decision;

fn seeded() -> Fx {
    let fx = Fx::new();
    fx.bind_github("gh-a", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.fake.gh_add_issue(
        "acme/app",
        7,
        "Login button does nothing",
        "Clicking Sign in on Safari has no effect.",
        &["bug", "web"],
    );
    fx.fake
        .gh_comment_issue("acme/app", 7, "carol", "Also on Firefox.");
    fx.fake.gh_link_issue_pr("acme/app", 7, 12);
    fx
}

#[test]
fn reads_a_github_issue_with_comments_and_linked_pull_requests() {
    let fx = seeded();
    let v = fx.call(
        "tracker.issue.read",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 7}),
    );
    let issue = &v["issue"];
    assert_eq!(issue["tracker"], "github");
    assert_eq!(issue["reference"], "acme/app#7");
    assert_eq!(issue["title"], "Login button does nothing");
    assert_eq!(issue["body"], "Clicking Sign in on Safari has no effect.");
    assert_eq!(issue["state"], "open");
    assert_eq!(issue["labels"], json!(["bug", "web"]));
    assert_eq!(issue["comments"][0]["author"], "carol");
    assert_eq!(issue["comments"][0]["body"], "Also on Firefox.");
    assert_eq!(issue["linked_prs"].as_array().unwrap().len(), 1);
    assert_eq!(issue["linked_prs"][0]["reference"], "acme/app#12");
    assert_eq!(issue["linked_prs_complete"], true);
}

#[test]
fn refuses_ambiguous_references_and_pull_requests() {
    let fx = seeded();
    let e = fx.err(
        "tracker.issue.read",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app"}),
    );
    assert!(
        e.to_string().contains("repo"),
        "code: {:?}",
        e.stable_code()
    );
    let e = fx.err(
        "tracker.issue.read",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 99}),
    );
    assert!(
        e.to_string().to_lowercase().contains("not found"),
        "code: {:?}",
        e.stable_code()
    );
}

#[test]
fn updates_state_labels_and_comments_once_per_command() {
    let fx = seeded();
    let params = json!({
        "account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 7,
        "state": "closed", "labels_add": ["fixed"], "labels_remove": ["web"],
        "comment": "Fixed in the latest build.", "link_pr": "acme/app#12",
        "command_id": "cmd-issue-7",
    });
    let v = fx.call("tracker.issue.update", params.clone());
    assert_eq!(v["state"], "closed");
    assert_eq!(v["labels"], json!(["bug", "fixed"]));
    let issue = fx.fake.gh_issue("acme/app", 7).unwrap();
    assert!(!issue.open);
    assert_eq!(issue.patches, 1);
    assert_eq!(issue.comments.len(), 2);
    assert_eq!(
        issue.comments[1].1,
        "Fixed in the latest build.\n\nLinked pull request: acme/app#12"
    );

    // The same command replays its receipt instead of posting again.
    let again = fx.call("tracker.issue.update", params);
    assert_eq!(again["replayed"], true);
    let issue = fx.fake.gh_issue("acme/app", 7).unwrap();
    assert_eq!(issue.patches, 1);
    assert_eq!(issue.comments.len(), 2);

    let settled = fx.of_type("TRACKER.MUTATION.SETTLED");
    let s = settled
        .iter()
        .find(|p| p["operation"] == "issue.update")
        .unwrap();
    assert_eq!(s["entity_id"], "acme/app#7");
    // Metadata only: the comment text never reaches an event.
    for p in fx.of_type("CONNECTOR.MUTATION.ADMITTED") {
        assert!(!p.to_string().contains("latest build"));
    }
    assert!(!s.to_string().contains("latest build"));
}

#[test]
fn updates_follow_the_connector_autonomy_gate() {
    let fx = Fx::with(Decision::Human);
    fx.bind_github("gh-a", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.fake.gh_add_issue("acme/app", 3, "Typo", "", &[]);
    let e = fx.err(
        "tracker.issue.update",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 3, "comment": "On it."}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    assert!(fx.fake.gh_issue("acme/app", 3).unwrap().comments.is_empty());
    fx.call(
        "tracker.issue.update",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 3, "comment": "On it.", "confirmed": true}),
    );
    assert_eq!(fx.fake.gh_issue("acme/app", 3).unwrap().comments.len(), 1);

    let e = fx.err(
        "tracker.issue.update",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "number": 3}),
    );
    assert!(
        e.to_string().contains("no issue changes"),
        "code: {:?}",
        e.stable_code()
    );
}

#[test]
fn search_lists_issue_keys_without_pull_requests_and_open_alerts() {
    let fx = seeded();
    fx.fake.gh_add_issue(
        "acme/app",
        8,
        "Crash on start",
        "CANARY_SEARCH_BODY",
        &["bug"],
    );
    fx.fake.gh_add_issue("acme/app", 9, "Docs", "", &["docs"]);
    fx.fake.gh_add_alert("acme/app", 4);
    let v = fx.call(
        "tracker.issue.search",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "labels": ["bug"]}),
    );
    let keys: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, vec!["#7", "#8"]);
    // Keys, titles, labels and times, for finding work: never bodies.
    assert_eq!(v["items"][1]["title"], "Crash on start");
    assert!(!v.to_string().contains("CANARY_SEARCH_BODY"));

    let v = fx.call(
        "tracker.issue.search",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "source": "security_alerts"}),
    );
    assert_eq!(v["items"][0]["key"], "alert:4");
    assert_eq!(v["items"][0]["number"], 4);
}

#[test]
fn reads_a_repository_id_and_nothing_else() {
    let fx = seeded();
    let v = fx.call(
        "tracker.github.repo_id",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app"}),
    );
    let id = v["repo_id"].as_u64().unwrap();
    assert!(id > 0);
    assert_eq!(v, json!({"repo_id": id}));
    let again = fx.call(
        "tracker.github.repo_id",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app"}),
    );
    assert_eq!(again["repo_id"], id);
    fx.err(
        "tracker.github.repo_id",
        json!({"account_id": "gh-a", "repo": "acme/missing"}),
    );
    fx.err(
        "tracker.github.repo_id",
        json!({"account_id": "gh-a", "repo": "not-a-repo"}),
    );
}

#[test]
fn repository_ids_use_a_github_account_on_the_remotes_host() {
    let fx = seeded();
    // A second GitHub account: without a binding the choice is ambiguous.
    fx.bind_github("gh-b", GH_TOKEN_B);
    let e = fx.err(
        "tracker.github.repo_id",
        json!({"project_id": "proj", "repo": "acme/app"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.ACCOUNT.AMBIGUOUS"));
    // An org binding for the repository's owner settles it.
    fx.call(
        "connector.account.bind",
        json!({"account_id": "gh-b", "kind": "github", "credential": {"secret": GH_TOKEN_B},
               "scopes": ["repo"], "bindings": [{"org": "Acme", "purpose": "forge"}]}),
    );
    let v = fx.call(
        "tracker.github.repo_id",
        json!({"project_id": "proj", "repo": "acme/app"}),
    );
    assert!(v["repo_id"].as_u64().is_some());
    // A remote on another host never uses a github.com account.
    let e = fx.err(
        "tracker.github.repo_id",
        json!({"project_id": "proj", "repo": "acme/app", "host": "ghe.example.com"}),
    );
    assert_eq!(e.stable_code(), Some("CONNECTOR.ACCOUNT.NOT_FOUND"));
    let e = fx.err(
        "tracker.github.repo_id",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "host": "ghe.example.com"}),
    );
    assert!(e.to_string().contains("not a GitHub account on"));
}

#[test]
fn reads_linear_issues_from_the_offline_cache() {
    let fx = Fx::new();
    fx.bind_linear();
    fx.fake.linear_seed_demo();
    fx.call("connector.sync.run", json!({"resource": "linear"}));
    let v = fx.call("tracker.issue.read", json!({"key": "ENG-2"}));
    let issue = &v["issue"];
    assert_eq!(issue["tracker"], "linear");
    assert_eq!(issue["reference"], "ENG-2");
    assert_eq!(issue["title"], "Connector accounts");
    assert_eq!(issue["state"], "open");
    assert_eq!(issue["comments"][0]["body"], "Looks good");
    assert_eq!(issue["comments"][0]["author"], "Ada");

    let v = fx.call("tracker.issue.search", json!({}));
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let item = |key: &str| items.iter().find(|i| i["key"] == key).unwrap().clone();
    // The epic has two open sub-issues, so it can never look ready to work on.
    let epic = item("ENG-1");
    assert_eq!(epic["title"], "Desktop epic");
    assert_eq!(epic["open_children"], 2);
    assert_eq!(epic["milestone"], "Alpha");
    assert_eq!(epic["parent"], Value::Null);
    let child = item("ENG-3");
    assert_eq!(child["open_children"], 0);
    assert_eq!(child["milestone"], "Beta");
    assert_eq!(child["parent"], "ENG-1");

    let e = fx.err(
        "tracker.issue.update",
        json!({"key": "ENG-2", "comment": "On it."}),
    );
    assert!(
        e.to_string().contains("not available yet"),
        "code: {:?}",
        e.stable_code()
    );
}

#[test]
fn files_an_issue_once_per_command_and_finds_it_by_its_labels() {
    let fx = seeded();
    let params = json!({
        "account_id": "gh-a", "project_id": "proj", "repo": "acme/app",
        "title": "Tech debt: self-review findings sum_order",
        "body": "## Findings\n- `sum_order` (minor, plan)\n",
        "labels": ["tech-debt", "tamma:p2"],
        "command_id": "file-issue:run-1",
    });
    let v = fx.call("tracker.issue.create", params.clone());
    let n = v["number"].as_u64().unwrap();
    assert_eq!(v["reference"], format!("acme/app#{n}"));
    assert_eq!(v["url"], format!("https://github.com/acme/app/issues/{n}"));
    let issue = fx.fake.gh_issue("acme/app", n).unwrap();
    assert_eq!(issue.body, "## Findings\n- `sum_order` (minor, plan)\n");
    assert_eq!(issue.labels, ["tech-debt", "tamma:p2"]);

    // A retry of the same command replays instead of filing a second issue.
    let again = fx.call("tracker.issue.create", params);
    assert_eq!(again["replayed"], true);
    assert!(fx.fake.gh_issue("acme/app", n + 1).is_none());

    let found = fx.call(
        "tracker.issue.search",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "labels": ["tech-debt"]}),
    );
    let items = found["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0]["title"],
        "Tech debt: self-review findings sum_order"
    );
    assert_eq!(
        items[0]["url"],
        format!("https://github.com/acme/app/issues/{n}")
    );
    // The body never reaches an event.
    for p in fx.of_type("CONNECTOR.MUTATION.ADMITTED") {
        assert!(!p.to_string().contains("sum_order` (minor"));
    }
}

#[test]
fn filing_follows_the_connector_autonomy_gate_and_refuses_bad_titles() {
    let fx = Fx::with(Decision::Human);
    fx.bind_github("gh-a", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let e = fx.err(
        "tracker.issue.create",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "title": "Known issue: x"}),
    );
    assert_eq!(e.stable_code(), Some("GOVERNANCE.CONFIRMATION_REQUIRED"));
    let e = fx.err(
        "tracker.issue.create",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "title": "a\nb", "confirmed": true}),
    );
    assert!(e.to_string().contains("title"));
}

#[test]
fn filing_posts_no_credential_or_home_path_whatever_the_caller_sent() {
    let fx = seeded();
    // Built at run time, so no secret scanner mistakes the test for a leak.
    let token = format!("ghp_{}", "x1".repeat(18));
    let home = format!("/Users/{}/work/app/.env", "pat-example");
    let v = fx.call(
        "tracker.issue.create",
        json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app",
               "title": format!("Known issue: login fails with {token}"),
               "body": format!("Seen in {home} with {token}.\n"),
               "labels": ["known-issue", "tamma:p2"], "command_id": "file-issue:scrub"}),
    );
    let issue = fx
        .fake
        .gh_issue("acme/app", v["number"].as_u64().unwrap())
        .unwrap();
    for text in [&issue.title, &issue.body] {
        assert!(!text.contains(&token));
        assert!(!text.contains("pat-example"));
    }
    assert!(issue.title.starts_with("Known issue: login fails with "));
    assert!(issue.body.starts_with("Seen in "), "{}", issue.body);
    assert_eq!(issue.author, "alice");
}

#[test]
fn filing_an_issue_needs_issue_writes() {
    let fx = Fx::new();
    fx.call(
        "connector.account.bind",
        json!({"account_id": "gh-ro", "kind": "github", "credential": {"secret": GH_TOKEN_A},
               "scopes": ["read:org"]}),
    );
    let e = fx.err(
        "tracker.issue.create",
        json!({"account_id": "gh-ro", "project_id": "proj", "repo": "acme/app", "title": "Tech debt: x",
               "confirmed": true}),
    );
    assert_eq!(e.data.as_ref().unwrap()["operation"], "issues");
}

#[test]
fn a_marked_issue_is_reused_only_when_this_account_filed_it_with_the_label() {
    let fx = seeded();
    let marker = "<!-- tamma:deferred:p1:0123456789abcdef -->";
    let body = format!("Findings\n\n{marker}");
    let find = |label: &str, marker: &str| {
        fx.call(
            "tracker.issue.find_marked",
            json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "label": label, "marker": marker}),
        )["found"]
            .clone()
    };
    // Someone else copied the marker, the title and the label: never reused.
    fx.fake.gh_add_issue_by(
        "acme/app",
        20,
        "mallory",
        "Tech debt: x",
        &body,
        &["tech-debt"],
    );
    // This account's issue with the label but without the marker, or with another label.
    fx.fake.gh_add_issue_by(
        "acme/app",
        21,
        "alice",
        "Tech debt: x",
        "Findings",
        &["tech-debt"],
    );
    fx.fake.gh_add_issue_by(
        "acme/app",
        22,
        "alice",
        "Tech debt: x",
        &body,
        &["known-issue"],
    );
    // Another repository's issue never counts.
    fx.fake.gh_add_issue_by(
        "other/app",
        23,
        "alice",
        "Tech debt: x",
        &body,
        &["tech-debt"],
    );
    assert!(find("tech-debt", marker).is_null());
    assert_eq!(find("known-issue", marker)["number"], 22);
    assert!(find("tech-debt", "<!-- tamma:deferred:p1:ffffffffffffffff -->").is_null());

    // Past the first page of 100 of this account's labelled issues.
    for n in 100..250 {
        fx.fake
            .gh_add_issue_by("acme/app", n, "alice", "Other", "Other", &["tech-debt"]);
    }
    fx.fake.gh_add_issue_by(
        "acme/app",
        400,
        "alice",
        "Tech debt: x",
        &body,
        &["tech-debt"],
    );
    let found = find("tech-debt", marker);
    assert_eq!(found["number"], 400);
    assert_eq!(found["reference"], "acme/app#400");
    assert_eq!(found["url"], "https://github.com/acme/app/issues/400");

    // Only a Tamma marker on one line.
    for bad in [
        "tamma:deferred:x",
        "<!-- tamma:x --> <!-- x -->",
        "<!-- other -->",
    ] {
        let e = fx.err(
            "tracker.issue.find_marked",
            json!({"account_id": "gh-a", "project_id": "proj", "repo": "acme/app", "label": "tech-debt", "marker": bad}),
        );
        assert!(e.to_string().contains("marker"));
    }
}
