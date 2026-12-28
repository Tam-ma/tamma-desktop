//! Validate remote changes against the local metadata a tracker consumer sees.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{Fx, GH_TOKEN_A};
use serde_json::json;
use tamma_core::ErrorCode;

#[test]
fn linear_requires_cached_references_and_writes_the_selected_labels() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    fx.call("connector.sync.run", json!({"resource":"linear"}));
    let missing = fx.err("tracker.linear.graph", json!({"root":"missing"}));
    assert_eq!(missing.code, ErrorCode::NotFound);
    for (field, value) in [
        ("state_id", json!("missing")),
        ("milestone_id", json!("missing")),
        ("cycle_id", json!("missing")),
        ("parent_id", json!("missing")),
        ("label_ids", json!(["missing"])),
    ] {
        let refusal = fx.err(
            "tracker.linear.issue.update",
            json!({"issue":"ENG-3",(field):value}),
        );
        assert_eq!(refusal.code, ErrorCode::NotFound);
        assert!(refusal.message.contains("missing"));
    }
    assert_eq!(fx.fake.count("IssueUpdate"), 0);
    fx.call(
        "tracker.linear.issue.update",
        json!({"issue":"ENG-3","label_ids":[demo.label_bug]}),
    );
    let issue = fx.fake.linear_issue(&demo.child_b).unwrap();
    assert!(issue["labels"]["nodes"] == json!([{"id":demo.label_bug,"name":"bug"}]));
}

#[test]
fn github_project_metadata_survives_offline_and_governs_iteration_updates() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let project = "PVT_demo";
    fx.fake.gh_add_project(project, "Roadmap");
    fx.fake
        .gh_add_project_item(project, "PVTI_1", "acme/app", 7, "Test");
    let method = "tracker.github_projects.fields";
    let err = fx.err(method, json!({"gh_project_id":project,"refresh":false}));
    assert_eq!(err.code, ErrorCode::NotFound);
    let current = fx.call(method, json!({"gh_project_id":project}));
    fx.fake.set_offline(true);
    for refresh in [true, false] {
        let cache = fx.call(method, json!({"gh_project_id":project,"refresh":refresh}));
        assert!(
            cache["stale"] == true
                && cache["fields"] == current["fields"]
                && cache["project"]["title"] == "Roadmap"
        );
    }
    fx.fake.set_offline(false);
    let field = current["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["data_type"] == "ITERATION")
        .unwrap();
    let mut input = json!({"project_id":"proj","gh_project_id":project,"item_id":"PVTI_1","field_id":"missing","value":{"iteration_id":"iter_1"}});
    let refusal = fx.err("tracker.github_projects.update", input.clone());
    assert!(refusal.data.unwrap()["fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == field["id"]));
    input["field_id"] = field["id"].clone();
    let result = fx.call("tracker.github_projects.update", input);
    assert!(result["value"]["iteration_id"] == "iter_1" && result["value"]["title"] == "Sprint 1");
}

#[test]
fn jira_sprint_reads_distinguish_an_unknown_board_from_a_project_without_boards() {
    let fx = Fx::new();
    fx.bind_jira();
    fx.fake.jira_seed_demo("TAM");
    let method = "tracker.jira.sprints";
    let active = fx.call(method, json!({"project_key":"TAM"}));
    let by_id = fx.call(
        method,
        json!({"project_key":"TAM","board_id":active["board"]["id"]}),
    );
    assert!(active["sprints"] == by_id["sprints"] && by_id["board"] == active["board"]);
    let wrong = fx.err(method, json!({"project_key":"TAM","board_id":9999}));
    assert!(wrong.code == ErrorCode::NotFound && wrong.message.contains("9999"));
    let empty = fx.err(method, json!({"project_key":"EMPTY"}));
    assert!(empty.code == ErrorCode::NotFound && empty.message.contains("no boards"));
}

#[test]
fn offline_linear_search_requires_all_requested_labels_case_insensitively() {
    let fx = Fx::new();
    fx.bind_linear();
    let demo = fx.fake.linear_seed_demo();
    fx.call("connector.sync.run", json!({"resource":"linear"}));
    fx.call(
        "tracker.linear.issue.update",
        json!({"issue":"ENG-3","label_ids":[demo.label_bug]}),
    );
    fx.fake.set_offline(true);
    for (labels, count) in [(json!(["BUG"]), 1), (json!(["feature", "Bug"]), 0)] {
        let results = fx.call("tracker.issue.search", json!({"labels":labels}));
        let items = results["items"].as_array().unwrap();
        assert_eq!(items.len(), count);
        if count == 1 {
            assert!(items[0]["key"] == "ENG-3");
        }
    }
}

#[test]
fn resumed_linear_sync_uses_the_saved_cursor_and_account_host_for_legacy_bindings() {
    let fx = Fx::new();
    fx.bind_linear();
    fx.fake.linear_seed_demo();
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute(
        "UPDATE connector_accounts SET installation=NULL WHERE account_id='linear'",
        [],
    )
    .unwrap();
    db.execute("INSERT INTO sync_cursors(account_id,resource,stream,cursor,bootstrap_state) VALUES('linear','linear','issues','1','in_progress')",[]).unwrap();
    let report = fx.call(
        "connector.sync.run",
        json!({"resource":"linear","streams":["issues"]}),
    );
    assert!(
        report["streams"]["issues"]["seen"] == 2 && report["streams"]["issues"]["complete"] == true
    );
    let matching:i64=db.query_row("SELECT count(*) FROM cached_tracker_entities e JOIN connector_accounts a USING(account_id) WHERE e.kind='issue' AND e.tenant=a.host",[],|r|r.get(0)).unwrap();
    assert_eq!(matching, 2);
}

#[test]
fn incompatible_cached_field_schema_is_reported_before_sending_a_write() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.fake.gh_add_project("PVT_demo", "Roadmap");
    let method = "tracker.github_projects.fields";
    fx.call(method, json!({"gh_project_id":"PVT_demo"}));
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute(
        "UPDATE cached_tracker_entities SET fields='{}' WHERE kind='gh_project'",
        [],
    )
    .unwrap();
    let err = fx.err(method, json!({"gh_project_id":"PVT_demo","refresh":false}));
    assert!(err.code == ErrorCode::Internal && err.message.contains("encoding failure"));
}

#[test]
fn a_missing_vault_reference_or_changed_account_state_does_not_delete_other_generations() {
    let fx = Fx::new();
    fx.bind_github("gh", GH_TOKEN_A);
    fx.confirm_repo("proj", "github.com", "acme/app");
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute(
        "UPDATE connector_accounts SET vault_ref=NULL WHERE account_id='gh'",
        [],
    )
    .unwrap();
    let before = fx.fake.requests().len();
    let err = fx.err(
        "forge.pr.read",
        json!({"account_id":"gh","project_id":"proj","repo":"acme/app","number":1}),
    );
    assert!(err.stable_code() == Some("CONNECTOR.AUTH.EXPIRED"));
    assert_eq!(fx.fake.requests().len(), before);
    db.execute(
        "UPDATE connector_accounts SET status='suspended' WHERE account_id='gh'",
        [],
    )
    .unwrap();
    let err = fx.err("connector.account.remove", json!({"account_id":"gh"}));
    assert!(err.stable_code() == Some("CONNECTOR.BINDING.STALE_GENERATION"));
    assert!(!fx.vault.generations("gh").is_empty());
}

#[test]
fn bind_reports_a_lost_database_record_without_reporting_a_connected_account() {
    let fx = Fx::new();
    let db =
        rusqlite::Connection::open(fx.dir.path().join("connectors/connectors.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fixture_discard AFTER INSERT ON connector_accounts BEGIN DELETE FROM connector_accounts WHERE account_id=NEW.account_id; END;").unwrap();
    let error = fx.err(
        "connector.account.bind",
        json!({"kind":"github","account_id":"vanished","credential":{"secret":GH_TOKEN_A}}),
    );
    assert!(error.code == ErrorCode::Internal && error.message == "account vanished");
    let accounts = fx.call("connector.account.list", json!({}));
    assert!(accounts["accounts"].as_array().is_some_and(Vec::is_empty));
}
