#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{client, Home};
use serde_json::json;

#[tokio::test]
async fn host_approvals_survive_restart_and_revocation_is_project_scoped() {
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    let mut entries = Vec::new();
    for (kind, host) in [
        ("secret", "exports.vendor.example"),
        ("lan", "spooler.local"),
    ] {
        let result = c
            .call(
                "governance.hosts.grant",
                json!({"project_id":"billing","kind":kind,"host":host.to_uppercase(),"port":443}),
            )
            .await
            .unwrap();
        entries.push((kind, host, result["entry_id"].as_str().unwrap().to_owned()));
    }
    d.shutdown().await;
    let d = home.start().await;
    let mut c = client(&d).await;
    for (kind, host, id) in entries {
        let list = c
            .call("governance.hosts.list", json!({"project_id":"billing"}))
            .await
            .unwrap();
        let row = list["approved"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["entry_id"] == id)
            .unwrap();
        assert_eq!(row["host"], host);
        assert_eq!(row["kind"], kind);
        assert_eq!(row["port"], 443);
        c.call(
            "governance.hosts.revoke",
            json!({"project_id":"other","entry_id":id}),
        )
        .await
        .unwrap_err();
        c.call(
            "governance.hosts.revoke",
            json!({"project_id":"billing","entry_id":id}),
        )
        .await
        .unwrap();
    }
    let list = c
        .call("governance.hosts.list", json!({"project_id":"billing"}))
        .await
        .unwrap();
    assert_eq!(list["approved"], json!([]));
    d.shutdown().await;
}
