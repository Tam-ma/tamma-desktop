#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use tamma_core::ErrorCode;
use tamma_providers::hub::SwitchRouteSpec;
use tamma_threads::{NoProviders, ProviderPort};
use tamma_workflows::tools::ThreadSwitchSource;

#[test]
fn an_unconfigured_hub_has_no_ranked_candidates_and_reports_an_unavailable_switch() {
    let port = NoProviders;
    assert!(port.inventory().unwrap().is_empty());
    assert!(port.ranking("review", "project").unwrap().is_empty());
    let error = port
        .switch_route(SwitchRouteSpec {
            workflow_id: "thread".into(),
            project_id: "project".into(),
            role: "review".into(),
            stage_id: None,
            target_instance_id: None,
            target_model: None,
            next_fallback: true,
            allow_outside_fallback: false,
            authorized_kind: None,
            context: None,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    assert_eq!(
        error.data.unwrap()["code"],
        "DELEGATION.PROVIDERS_UNAVAILABLE"
    );
}

#[test]
fn a_missing_subagent_surfaces_its_thread_error_to_the_workflow() {
    let fixture = common::Fx::new();
    let error = fixture
        .threads()
        .role("project", "missing-thread")
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    assert_eq!(error.message, "thread `missing-thread` does not exist");
}

#[test]
fn the_thread_profile_reaches_the_provider_without_overriding_an_explicit_profile() {
    use serde_json::json;
    use std::sync::Arc;
    use tamma_providers::clock::SystemClock;

    for (arguments, expected) in [
        (vec!["serve"], vec!["serve", "--tools", "agent"]),
        (
            vec!["serve", "--tools=read_only"],
            vec!["serve", "--tools=read_only"],
        ),
        (
            vec!["serve", "--tools", "read_only"],
            vec!["serve", "--tools", "read_only"],
        ),
    ] {
        let servers = serde_json::from_value(json!([
            {"name":"other", "command":"fixture"},
            {"name":"tamma", "command":"fixture", "args":arguments}
        ]))
        .unwrap();
        let fx = common::Fx::with_servers(Arc::new(SystemClock), servers);
        let t = fx.threads();
        let created = common::ok(
            &t,
            "thread.create",
            json!({"project_id":"sample","role":"planner","title":"Plan"}),
        );
        let id = &created["thread_id"];
        common::ok(
            &t,
            "thread.queue",
            json!({"thread_id":id,"text":"Summarize the plan"}),
        );
        common::ok(&t, "thread.drive", json!({"thread_id":id}));
        let requests = fx.factory.account("claude-work").requests();
        let servers = &requests.last().unwrap().mcp_servers;
        let server = servers.iter().find(|s| s.name == "tamma").unwrap();
        assert_eq!(server.args, expected);
        let config = &server.env["TAMMA_AGENT_CONFIG"];
        assert!(!std::path::Path::new(config).exists());
        assert!(!server.env.contains_key("TAMMA_AGENT_TOKEN"));
    }
}
