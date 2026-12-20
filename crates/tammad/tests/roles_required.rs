//! Work never starts on accounts the person did not choose: every entry point that starts
//! Chat or workflow work refuses with `ROLES.NEEDS_RANKING` (naming the project and the
//! missing roles) until the Roles page has a ranking. The Desktop turns that into the Roles
//! question; the CLI into an error that names Settings → AI accounts → Roles.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{json, Value};
use tammad::ClientError;

fn needs_ranking(e: ClientError) -> Value {
    let ClientError::Rpc(e) = e else {
        panic!("{e:?}")
    };
    assert!(
        e.message.contains("Settings → AI accounts → Roles"),
        "{}",
        e.message
    );
    let data = e.data.unwrap();
    assert_eq!(data["code"], "ROLES.NEEDS_RANKING", "{data}");
    data
}

#[tokio::test]
async fn every_entry_point_asks_for_a_ranking_before_starting_work() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    c.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account_home": "isolated", "models": ["opus"]}),
    )
    .await
    .unwrap();

    // Chat needs the Chat ranking (for its project, the default one when none is given).
    let data = needs_ranking(
        c.call("orc.chat", json!({"text": "hello", "project_id": "shop"}))
            .await
            .unwrap_err(),
    );
    assert_eq!(data["project_id"], "shop");
    assert_eq!(data["roles"], json!(["orchestrator"]));
    let data = needs_ranking(
        c.call("orc.chat", json!({"text": "hello"}))
            .await
            .unwrap_err(),
    );
    assert_eq!(data["project_id"], "default");

    // A streamed turn is refused at once, not later from its worker.
    let data = needs_ranking(
        c.call(
            "provider.turn.start",
            json!({"workflow_id": "wf-stream", "project_id": "shop", "role": "tester", "input": "go"}),
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(data["roles"], json!(["tester"]));

    // A workflow needs the kinds of work its steps do, and only those: "Research and plan"
    // never tests or writes code. (Approved starts go through the same check where every
    // workflow starts; see tamma-workflows' start_needs_ranking.)
    let data = needs_ranking(
        c.call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "issue_id": "i", "project_id": "shop"}),
        )
        .await
        .unwrap_err(),
    );
    let named: Vec<&str> = data["roles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for needed in ["orchestrator", "researcher", "product_owner", "architect"] {
        assert!(named.contains(&needed), "{data}");
    }
    for unused in ["tester", "developer", "tech_writer", "ux_designer"] {
        assert!(!named.contains(&unused), "{data}");
    }

    // One role it uses still missing: that role is named, and nothing starts.
    let entries = json!([{"instance_id": "work", "model": ""}]);
    let roles: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .filter(|r| r.as_str() != "architect")
        .map(|r| json!({"role": r.as_str(), "entries": entries}))
        .collect();
    c.call("provider.roles.set", json!({"roles": roles}))
        .await
        .unwrap();
    let data = needs_ranking(
        c.call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "issue_id": "i", "project_id": "shop"}),
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(data["roles"], json!(["architect"]));
    assert_eq!(data["project_id"], "shop");

    // A dry run previews without starting anything, so it never asks.
    let dry = c
        .call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "issue_id": "i", "project_id": "shop", "dry_run": true}),
        )
        .await;
    if let Err(e) = dry {
        let ClientError::Rpc(e) = e else {
            panic!("{e:?}")
        };
        assert_ne!(
            e.data.as_ref().and_then(|d| d.get("code")),
            Some(&json!("ROLES.NEEDS_RANKING"))
        );
    }

    // The Roles view says the same thing the refusals do.
    let view = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(view["needs_ranking"], true, "{view}");
    daemon.shutdown().await;
}

/// The Roles page and the start check agree: a chain saved without a role (globally or for a
/// project) is not a ranking, so the page asks and nothing starts.
#[tokio::test]
async fn a_chain_without_a_role_never_counts_as_a_ranking() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    c.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account_home": "isolated", "models": ["opus"]}),
    )
    .await
    .unwrap();
    for (id, scope) in [("global", json!({})), ("shop", json!({"project": "shop"}))] {
        c.call(
            "provider.routing.chain.set",
            json!({"chain": {"id": id, "scope": scope, "entries": [{"instance_id": "work", "model": ""}]}}),
        )
        .await
        .unwrap();
    }
    let view = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(view["needs_ranking"], true, "{view}");
    let data = needs_ranking(
        c.call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "issue_id": "i", "project_id": "shop"}),
        )
        .await
        .unwrap_err(),
    );
    assert!(!data["roles"].as_array().unwrap().is_empty(), "{data}");
    let listed = c.call("workflow.list", json!({})).await.unwrap();
    assert!(
        listed["workflows"].as_array().unwrap().is_empty(),
        "{listed}"
    );
    daemon.shutdown().await;
}

/// Work started by something other than a person's click is checked too: with only Chat
/// ranked, a schedule firing now starts nothing (the check sits where every workflow starts).
#[tokio::test]
async fn a_schedule_never_starts_work_that_nobody_ranked() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    c.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account_home": "isolated", "models": ["opus"]}),
    )
    .await
    .unwrap();
    c.call(
        "provider.roles.set",
        json!({"roles": [{"role": "orchestrator", "entries": [{"instance_id": "work", "model": ""}]}]}),
    )
    .await
    .unwrap();
    c.call(
        "schedule.create",
        json!({"schedule_id": "nightly", "project_id": "shop", "definition_id": "adl.plan",
               "trigger": {"kind": "cron", "expr": "*/5 * * * *"}, "input": {"brief": "Plan."}}),
    )
    .await
    .unwrap();
    let _ = c
        .call(
            "schedule.run_now",
            json!({"schedule_id": "nightly", "command_id": "now-1"}),
        )
        .await;
    let listed = c.call("workflow.list", json!({})).await.unwrap();
    assert!(
        listed["workflows"].as_array().unwrap().is_empty(),
        "{listed}"
    );
    // Once every kind of work is ranked, the same schedule starts it.
    rank_every_role(&mut c, &[("work", "")]).await;
    c.call(
        "schedule.run_now",
        json!({"schedule_id": "nightly", "command_id": "now-2"}),
    )
    .await
    .unwrap();
    let listed = c.call("workflow.list", json!({})).await.unwrap();
    assert_eq!(listed["workflows"].as_array().unwrap().len(), 1, "{listed}");
    daemon.shutdown().await;
}

/// Someone upgrading from v0.1.12 saved an order for 11 steps; `repairer`, `devops`,
/// `security` and `ux-designer` came later. The upgrade sets those up from their own choices
/// (once, saying so), so their workflows and unattended schedules keep starting.
#[tokio::test]
async fn an_upgrade_from_v0_1_12_keeps_saved_work_starting() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    for id in ["work", "spare"] {
        c.call(
            "provider.account.register",
            json!({"instance_id": id, "driver": "claude", "account_home": "isolated", "models": ["opus"]}),
        )
        .await
        .unwrap();
    }
    // What v0.1.12's Settings saved: one `desktop-<step>` order per step it knew about.
    let v0_1_12 = [
        "researcher",
        "analyst",
        "planner",
        "tester",
        "implementer",
        "reviewer",
        "debugger",
        "orchestrator",
        "tech-writer",
        "architect",
        "triager",
    ];
    let chain = |role: &str| {
        let first = if role == "reviewer" { "spare" } else { "work" };
        json!({"id": format!("desktop-{role}"), "scope": {"role": role},
               "entries": [{"instance_id": first, "model": ""}]})
    };
    let mut chains: Vec<Value> = v0_1_12.iter().map(|r| chain(r)).collect();
    let first = chains.remove(0);
    c.call(
        "provider.routing.chain.set",
        json!({"chain": first, "additional_chains": chains}),
    )
    .await
    .unwrap();
    daemon.shutdown().await;

    // That state as v0.1.12 left it: no roles setup has run.
    let state_path = home.config().providers.providers_dir.join("state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let saved = state["chains"].as_object_mut().unwrap();
    saved.remove("roles_set_up");
    saved.remove("roles_setup_notice");
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let view = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(view["needs_ranking"], false, "{view}");
    assert_eq!(
        view["setup_notice"],
        json!(["devops", "pentester", "ux_designer"]),
        "{view}"
    );
    // Each role that had no order of its own took the one it used to share (the pentester:
    // the reviewer's; devops: the developer's); the UX designer took the developer's.
    let chain_of = |c: &Value, role: &str| {
        c["roles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == role)
            .unwrap()["entries"][0]["instance_id"]
            .clone()
    };
    assert_eq!(chain_of(&view, "pentester"), "spare");
    assert_eq!(chain_of(&view, "devops"), "work");
    assert_eq!(chain_of(&view, "ux_designer"), "work");
    // No older name is left as a role.
    assert!(!view["roles"].to_string().contains("triager"), "{view}");
    let revision = view["revision"].clone();

    // Their workflow and their schedule start.
    c.call(
        "workflow.start",
        json!({"definition_id": "adl.plan", "issue_id": "i", "project_id": "shop"}),
    )
    .await
    .unwrap();
    c.call(
        "schedule.create",
        json!({"schedule_id": "nightly", "project_id": "shop", "definition_id": "adl.plan",
               "trigger": {"kind": "cron", "expr": "*/5 * * * *"}, "input": {"brief": "Plan."}}),
    )
    .await
    .unwrap();
    c.call(
        "schedule.run_now",
        json!({"schedule_id": "nightly", "command_id": "now-1"}),
    )
    .await
    .unwrap();
    let listed = c.call("workflow.list", json!({})).await.unwrap();
    assert_eq!(listed["workflows"].as_array().unwrap().len(), 2, "{listed}");
    daemon.shutdown().await;

    // Opening again changes nothing: the setup runs once.
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let again = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(again["revision"], revision, "{again}");
    assert_eq!(again["setup_notice"], view["setup_notice"]);
    // Saving their roles retires the notice.
    rank_every_role(&mut c, &[("work", "")]).await;
    let saved = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(saved["setup_notice"], json!([]), "{saved}");
    daemon.shutdown().await;
}

/// A project's own order saved without a role is not turned into project rankings on upgrade:
/// the Roles page could neither show nor remove them, and they would shadow what the person
/// saves there. It is left unused (as routing already ignores it), the Roles view says so
/// once, and the global rankings saved afterwards decide that project's work.
#[tokio::test]
async fn a_projects_order_without_a_role_stays_unused_after_the_upgrade() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    for id in ["work", "spare"] {
        c.call(
            "provider.account.register",
            json!({"instance_id": id, "driver": "claude", "account_home": "isolated", "models": ["opus"]}),
        )
        .await
        .unwrap();
    }
    c.call(
        "provider.routing.chain.set",
        json!({
            "chain": {"id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
                      "entries": [{"instance_id": "work", "model": ""}]},
            "additional_chains": [{"id": "shop-all", "scope": {"project": "shop"},
                                   "entries": [{"instance_id": "spare", "model": ""}]}],
        }),
    )
    .await
    .unwrap();
    daemon.shutdown().await;
    let state_path = home.config().providers.providers_dir.join("state.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let saved = state["chains"].as_object_mut().unwrap();
    saved.remove("roles_set_up");
    saved.remove("roles_setup_notice");
    saved.remove("roles_setup_unused_projects");
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let view = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(view["setup_unused_projects"], json!(["shop"]), "{view}");
    assert_eq!(view["setup_notice"], json!([]), "{view}");
    // Nothing was added for the project: its work still asks for a ranking.
    assert_eq!(view["needs_ranking"], true, "{view}");
    let state: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    assert!(
        !state["chains"]["chains"]
            .as_object()
            .unwrap()
            .keys()
            .any(|k| k.ends_with("@shop")),
        "{state}"
    );
    // The person's global save decides the project's work, and retires the note.
    rank_every_role(&mut c, &[("work", "")]).await;
    let route = c
        .call(
            "provider.routing.chain.get",
            json!({"project_id": "shop", "role": "security"}),
        )
        .await
        .unwrap();
    assert_eq!(
        route["chain"]["entries"][0]["instance_id"], "work",
        "{route}"
    );
    let view = c
        .call("provider.roles.get", json!({"project_id": "shop"}))
        .await
        .unwrap();
    assert_eq!(view["setup_unused_projects"], json!([]), "{view}");
    daemon.shutdown().await;
}
