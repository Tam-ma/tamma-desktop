//! Work never starts on accounts the person did not choose: every entry point that starts
//! Chat or workflow work refuses with `ROLES.NEEDS_RANKING` (naming the project and the
//! missing roles) until the Roles page has a ranking. The Desktop turns that into the Roles
//! question; the CLI into an error that names Settings → Providers → Roles.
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
        e.message.contains("Settings → Providers → Roles"),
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
    assert_eq!(data["roles"], json!(["chat"]));
    let data = needs_ranking(
        c.call("orc.chat", json!({"text": "hello"}))
            .await
            .unwrap_err(),
    );
    assert_eq!(data["project_id"], "default");

    // Workflows and work approved from Chat need every role.
    let data = needs_ranking(
        c.call(
            "workflow.start",
            json!({"definition_id": "adl.plan", "issue_id": "i", "project_id": "shop"}),
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(data["roles"].as_array().unwrap().len(), 8, "{data}");
    needs_ranking(
        c.call(
            "orc.approve_start",
            json!({"project_id": "shop", "proposal_id": "p"}),
        )
        .await
        .unwrap_err(),
    );

    // One role still missing: that role is named, and nothing starts.
    let entries = json!([{"instance_id": "work", "model": ""}]);
    let roles: Vec<Value> = tamma_providers::roles::WORK_ROLES
        .iter()
        .filter(|w| w.id != "tester")
        .map(|w| json!({"role": w.id, "entries": entries}))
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
    assert_eq!(data["roles"], json!(["tester"]));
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
    assert_eq!(data["roles"].as_array().unwrap().len(), 8, "{data}");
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
        json!({"roles": [{"role": "chat", "entries": [{"instance_id": "work", "model": ""}]}]}),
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
