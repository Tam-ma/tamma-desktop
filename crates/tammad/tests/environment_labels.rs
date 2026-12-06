//! Environment labels written by Desktop feed the daemon's access-floor resolver.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_decide::env_floor::{load_labels, Environment, TargetKind, LABELS_FILE};

#[tokio::test]
async fn replace_labels_updates_the_floor_and_invalid_edits_preserve_it() {
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    let path = home.root.path().join(LABELS_FILE);
    for environment in Environment::ALL {
        let label = json!({"kind":"db", "name":"invoice-fixture", "environment":environment,
            "redacting":true, "read_only_role":true});
        c.call("governance.environments.set", json!({"targets":[label]}))
            .await
            .unwrap();
        let (resolved, flags) = load_labels(&path).resolve(TargetKind::Db, Some("INVOICE-FIXTURE"));
        assert_eq!(resolved, environment);
        assert!(flags.redacting && flags.read_only_role);
        let list = c
            .call("governance.environments.list", json!({}))
            .await
            .unwrap();
        let row = list["targets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "invoice-fixture")
            .unwrap();
        assert_eq!(row["environment"], environment.as_str());
        assert_eq!(row["labeled"], true);
    }
    let before = load_labels(&path);
    for bad in [
        Value::Null,
        json!({"targets":[{"kind":"db","environment":"dev","name":" "}]}),
        json!({"targets":[],"extra":true}),
    ] {
        assert_eq!(
            c.call("governance.environments.set", bad)
                .await
                .unwrap_err()
                .rpc()
                .unwrap()
                .kind(),
            Some(tamma_core::ErrorCode::InvalidRequest)
        );
        assert_eq!(load_labels(&path), before);
    }
    c.call("governance.environments.set", json!({"targets":[]}))
        .await
        .unwrap();
    assert!(load_labels(&path).targets.is_empty());
    let (resolved, flags) = load_labels(&path).resolve(TargetKind::Db, Some("invoice-fixture"));
    assert_eq!(resolved, Environment::Prod);
    assert!(!flags.redacting && !flags.read_only_role);
    d.shutdown().await;
}
