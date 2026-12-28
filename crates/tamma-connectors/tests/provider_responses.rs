//! A partial provider reply must never be recorded as a completed mutation.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{stacked_repo, Fixed, Fx};
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_connectors::{
    http::{HttpRequest, HttpResponse, HttpTransport, TransportError},
    null_sink,
    testing::FakeProviders,
    Connectors, ConnectorsConfig,
};

#[derive(Debug)]
struct Reply {
    fake: Arc<FakeProviders>,
    operation: &'static str,
    result: Value,
}

impl HttpTransport for Reply {
    fn send(&self, r: &HttpRequest) -> Result<HttpResponse, TransportError> {
        if r.json_body()["operationName"] == self.operation || r.url.contains(self.operation) {
            Ok(HttpResponse::json(200, &self.result))
        } else {
            self.fake.send(r)
        }
    }
}

fn replace_reply(fx: &mut Fx, operation: &'static str, result: Value) {
    let mut cfg = ConnectorsConfig::new(fx.dir.path().join("connectors"));
    cfg.vault = Some(fx.vault.clone());
    cfg.governance = Arc::new(Fixed(fx.decision));
    cfg.transport = Arc::new(Reply {
        fake: fx.fake.clone(),
        operation,
        result,
    });
    fx.svc = Connectors::open(cfg, null_sink()).unwrap();
}

#[test]
fn unsuccessful_or_incomplete_issue_updates_leave_the_offline_projection_intact() {
    for (body, reason) in [
        (json!({"data":{}}), "Linear rejected the update"),
        (
            json!({"data":{"issueUpdate":{"success":true,"issue":{}}}}),
            "unexpected issue shape",
        ),
    ] {
        let mut fx = Fx::new();
        fx.bind_linear();
        let demo = fx.fake.linear_seed_demo();
        fx.call("connector.sync.run", json!({"resource":"linear"}));
        let params = json!({"root":demo.child_a});
        let before = fx.call("tracker.linear.graph", params.clone());
        replace_reply(&mut fx, "IssueUpdate", body);
        let refusal = fx.err(
            "tracker.linear.issue.update",
            json!({"issue":demo.child_a,"priority":3}),
        );
        assert!(refusal.message.contains(reason));
        assert!(fx.call("tracker.linear.graph", params)["node"] == before["node"]);
    }
}

#[test]
fn failed_document_mutations_preserve_the_last_published_revision() {
    for update in [false, true] {
        let mut fx = Fx::new();
        fx.bind_linear();
        let demo = fx.fake.linear_seed_demo();
        let repo = stacked_repo(fx.dir.path());
        let params = json!({"linear_project_id":demo.project,"repo":{"repo_path":repo,"path":"docs/design.md"}});
        let method = "tracker.linear.doc.publish";
        let before = if update {
            let published = fx.call(method, params.clone());
            std::fs::write(repo.join("docs/design.md"), "changed\n").unwrap();
            common::git(&repo, &["add", "docs/design.md"]);
            common::git(&repo, &["commit", "-m", "new revision"]);
            Some(published)
        } else {
            None
        };
        replace_reply(
            &mut fx,
            if update {
                "DocumentUpdate"
            } else {
                "DocumentCreate"
            },
            json!({"data":{}}),
        );
        let refusal = fx.err(method, params);
        assert!(refusal.stable_code() == Some("CONNECTOR.REMOTE_ERROR"));
        if let Some(old) = before {
            let state = fx.call(
                "tracker.linear.doc.reconcile",
                json!({"publication_id":old["publication"]["publication_id"]}),
            );
            assert!(state["publication"]["last_revision"] == old["publication"]["last_revision"]);
        } else {
            assert!(fx.fake.linear_documents().is_empty());
        }
    }
}

#[test]
fn a_project_field_mutation_without_an_item_id_reports_the_remote_refusal() {
    let mut fx = Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let project = "PVT_demo";
    fx.fake.gh_add_project(project, "Roadmap");
    fx.fake
        .gh_add_project_item(project, "PVTI_1", "acme/app", 7, "Test");
    let fields = fx.call(
        "tracker.github_projects.fields",
        json!({"gh_project_id":project}),
    );
    let field = fields["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["data_type"] == "ITERATION")
        .unwrap();
    replace_reply(&mut fx, "UpdateProjectV2ItemFieldValue", json!({"data":{}}));
    let update = json!({
        "project_id":"proj",
        "gh_project_id":project,
        "item_id":"PVTI_1",
        "field_id":field["id"],
        "value":{"iteration_id":"iter_1"}
    });
    let err = fx.err("tracker.github_projects.update", update);
    assert!(
        err.stable_code() == Some("CONNECTOR.REMOTE_ERROR")
            && err.message.contains("GitHub rejected the field update")
    );
}

#[test]
fn tracker_reads_identify_missing_records_and_keep_usable_string_labels() {
    let mut fx = Fx::new();
    fx.bind_github("gh", common::GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    fx.fake.gh_add_issue("acme/app", 7, "A", "body", &[]);
    replace_reply(&mut fx, "/repos/acme/app", json!({}));
    let failure = fx.err(
        "tracker.github.repo_id",
        json!({"project_id":"proj","repo":"acme/app","account_id":"gh"}),
    );
    assert!(failure.message == "GitHub did not return a repository id");
    replace_reply(
        &mut fx,
        "/repos/acme/app/issues/7",
        json!({"number":7,"title":"A","labels":["old",{"name":"new"},{}]}),
    );
    let issue = fx.call(
        "tracker.issue.read",
        json!({"project_id":"proj","repo":"acme/app","number":7,"account_id":"gh"}),
    );
    assert_eq!(issue["issue"]["labels"], json!(["old", "new"]));
    fx.bind_linear();
    replace_reply(&mut fx, "Issues", json!({"data":{}}));
    let report = fx.call(
        "connector.sync.run",
        json!({"resource":"linear","streams":["issues"]}),
    );
    assert!(
        report["partial"] == true
            && report["streams"]["issues"]["error"] == tamma_connectors::error::codes::PARTIAL
    );
}

#[test]
fn an_unrecognizable_jira_issue_after_transition_does_not_publish_an_updated_task() {
    let mut fx = Fx::new();
    fx.bind_jira();
    fx.fake.jira_seed_demo("TAM");
    replace_reply(&mut fx, "/rest/api/3/issue/TAM-2?fields=", json!({}));
    let err = fx.err(
        "tracker.jira.transition",
        json!({"issue_key":"TAM-2","to_status":"In Review"}),
    );
    assert!(err.message.contains("unexpected Jira issue shape"));
    assert!(fx
        .fake
        .jira_issue("TAM-2")
        .is_some_and(|i| i["fields"]["status"]["name"] == "In Review"));
}

#[test]
fn provider_pagination_exposes_the_next_distinct_project_or_issue() {
    let fx = Fx::new();
    fx.fake.gh_add_project("p", "Board");
    for (i, id) in ["one", "two"].iter().enumerate() {
        fx.fake
            .gh_add_project_item("p", id, "org/repo", i as u64 + 1, id);
    }
    fx.fake.jira_seed_demo("TAM");
    let send = |url: &str, body: Value| {
        let request = HttpRequest {
            method: "POST".into(),
            url: url.into(),
            headers: vec![(
                "Authorization".into(),
                format!("Bearer {}", common::GH_TOKEN_A),
            )],
            body: Some(serde_json::to_vec(&body).unwrap()),
        };
        fx.fake.send(&request).unwrap().parse_json().unwrap()
    };
    let github = |after: Value| {
        send(
            "https://api.github.com/graphql",
            json!({"operationName":"ProjectItems","variables":{"id":"p","first":1,"after":after}}),
        )["data"]["node"]["items"]
            .clone()
    };
    let first = github(Value::Null);
    let second = github(first["pageInfo"]["endCursor"].clone());
    assert!(
        first["nodes"][0]["id"] == "one"
            && second["nodes"][0]["id"] == "two"
            && second["pageInfo"]["hasNextPage"] == false
    );
    let jira = |token: Value| {
        send(
            "https://jira.test/rest/api/3/search/jql",
            json!({"jql":"project = \"TAM\"","maxResults":1,"nextPageToken":token}),
        )
    };
    let first = jira(Value::Null);
    let second = jira(first["nextPageToken"].clone());
    assert!(
        first["issues"][0]["key"].is_string()
            && second["issues"][0]["key"].is_string()
            && first["issues"][0]["key"] != second["issues"][0]["key"]
            && second["isLast"] == true
    );
    let refused = send(
        "https://api.linear.app/graphql",
        json!({"operationName":"Issues","variables":{"first":251}}),
    );
    assert!(
        refused["errors"][0]["message"]
            .as_str()
            .is_some_and(|s| s.contains("complexity"))
            && refused["data"].is_null()
    );
    let default_query = HttpRequest {
        method: "GET".into(),
        url: "https://api.github.com/repos/org/repo/issues".into(),
        headers: vec![(
            "authorization".into(),
            format!("Bearer {}", common::GH_TOKEN_A),
        )],
        body: None,
    };
    fx.fake.gh_add_issue("org/repo", 3, "Third", "", &[]);
    let issues = fx.fake.send(&default_query).unwrap().parse_json().unwrap();
    assert!(issues
        .as_array()
        .is_some_and(|rows| rows.len() == 1 && rows[0]["number"] == 3));
}

#[test]
fn jira_transition_accepts_matching_scalar_ids_and_reports_unknown_values() {
    let fields = json!({"transitions":[{"id":"done","name":"Done","to":{"id":"3","name":"Done"},"fields":{"resolution":{"required":true,"allowedValues":[{"id":"1"}]}}}]});
    let ts = tamma_connectors::jira::parse_transitions(&fields);
    let transition = &ts[0];
    assert!(
        tamma_connectors::jira::validate_transition(transition, &json!({"resolution":"1"})).is_ok()
    );
    let refusal =
        tamma_connectors::jira::validate_transition(transition, &json!({"resolution":"2"}))
            .unwrap_err();
    assert!(refusal.stable_code() == Some("TRACKER.FIELD_INVALID"));
}
